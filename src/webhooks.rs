//! Webhooks (H10b): avisos de eventos a servicios externos (Home Assistant, ntfy, n8n…).
//!
//! Los eventos entran por una cola acotada (`emit` nunca bloquea: si está llena, se descarta y se cuenta), un
//! único trabajador los entrega con POST JSON y reintentos, y el resultado queda en la fila del webhook.
//! Los payloads llevan nombres e ids (canal, usuario, IP) pero nunca URL de origen, contraseñas, tokens ni claves.
use crate::db::{Db, DbResult, now};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;

/// Eventos a los que se puede suscribir un webhook.
pub const EVENTS: &[&str] = &[
    "stream.start",
    "stream.stop",
    "recording.start",
    "recording.done",
    "recording.failed",
    "account.refresh.ok",
    "account.refresh.failed",
    "epg.refresh.ok",
    "epg.refresh.failed",
    "source.failover",
    "update.available",
    "user.login.failed",
];

pub const MAX_URL: usize = 2048;
/// Webhooks como máximo.
pub const MAX_HOOKS: usize = 20;
/// Eventos pendientes de entrega como máximo; el resto se descarta.
pub const QUEUE_CAP: usize = 256;
/// Tiempo máximo de cada intento y número de intentos por evento.
pub const TIMEOUT: Duration = Duration::from_secs(5);
pub const ATTEMPTS: u32 = 3;
/// Esperas entre intentos.
pub const BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

// ---- HMAC-SHA256 (RFC 2104) sobre sha2: `hmac` no es dependencia directa ----

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut h = Sha256::new();
    h.update(ipad);
    h.update(msg);
    let inner = h.finalize();
    let mut h = Sha256::new();
    h.update(opad);
    h.update(&inner[..]);
    let mut out = [0u8; 32];
    out.copy_from_slice(&h.finalize());
    out
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Valor de la cabecera `X-Jineterr-Signature`.
pub fn signature(secret: &str, body: &[u8]) -> String {
    format!("sha256={}", hex(&hmac_sha256(secret.as_bytes(), body)))
}

// ---- Validación ----

pub fn validate_url(u: &str) -> Result<String, String> {
    let u = u.trim();
    if u.is_empty() {
        return Err("indica la URL del webhook".into());
    }
    if u.chars().count() > MAX_URL {
        return Err(format!("la URL no puede pasar de {MAX_URL} caracteres"));
    }
    if u.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("la URL no puede llevar espacios ni caracteres de control".into());
    }
    let parsed = reqwest::Url::parse(u).map_err(|_| "la URL no es válida".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("la URL debe empezar por http:// o https://".into());
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("la URL no tiene host".into());
    }
    Ok(u.to_string())
}

pub fn check_name(n: &str) -> Result<String, String> {
    let n = n.trim();
    if n.is_empty() || n.chars().count() > 100 || n.chars().any(|c| c.is_control()) {
        return Err("el nombre es obligatorio y admite hasta 100 caracteres".into());
    }
    Ok(n.to_string())
}

/// Secreto de firma: vacío = sin firma.
pub fn check_secret(s: &str) -> Result<Option<String>, String> {
    if s.chars().count() > 200 || s.chars().any(|c| c.is_control()) {
        return Err("el secreto admite hasta 200 caracteres, sin caracteres de control".into());
    }
    Ok(Some(s.to_string()).filter(|s| !s.is_empty()))
}

/// Lista de eventos válida: sin repetidos, cada uno conocido (o `*` para todos) y al menos uno.
pub fn parse_events(list: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for e in list.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
        if e != "*" && !EVENTS.contains(&e) {
            return Err(format!("evento desconocido: {e}"));
        }
        if !out.iter().any(|x| x == e) {
            out.push(e.to_string());
        }
    }
    if out.is_empty() {
        return Err("elige al menos un evento".into());
    }
    Ok(out)
}

/// ¿La lista de eventos incluye este?
pub fn wants(events: &[String], event: &str) -> bool {
    events.iter().any(|e| e == "*" || e == event)
}

// ---- Modelo y base de datos ----

#[derive(Debug, Clone)]
pub struct Hook {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub secret: Option<String>,
    pub events: Vec<String>,
    pub enabled: bool,
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub last_at: Option<i64>,
}

/// Lo que devuelve la API: nunca el secreto, solo si lo hay.
#[derive(Debug, Serialize, PartialEq)]
pub struct HookOut {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub has_secret: bool,
    pub events: Vec<String>,
    pub enabled: bool,
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub last_at: Option<i64>,
}

impl Hook {
    pub fn out(&self) -> HookOut {
        HookOut {
            id: self.id,
            name: self.name.clone(),
            url: self.url.clone(),
            has_secret: self.secret.is_some(),
            events: self.events.clone(),
            enabled: self.enabled,
            last_status: self.last_status,
            last_error: self.last_error.clone(),
            last_at: self.last_at,
        }
    }
    /// ¿Está activo y suscrito a este evento?
    pub fn wants(&self, event: &str) -> bool {
        self.enabled && wants(&self.events, event)
    }
}

const HCOLS: &str = "id,name,url,secret,events,enabled,last_status,last_error,last_at";

fn hrow(r: &rusqlite::Row) -> rusqlite::Result<Hook> {
    Ok(Hook {
        id: r.get(0)?,
        name: r.get(1)?,
        url: r.get(2)?,
        secret: r.get(3)?,
        events: r.get::<_, String>(4)?.split(',').map(str::trim).filter(|e| !e.is_empty()).map(str::to_string).collect(),
        enabled: r.get::<_, i64>(5)? != 0,
        last_status: r.get(6)?,
        last_error: r.get(7)?,
        last_at: r.get(8)?,
    })
}

impl Db {
    pub fn list_webhooks(&self) -> DbResult<Vec<Hook>> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {HCOLS} FROM webhooks ORDER BY id"))?;
        let rows = st.query_map([], hrow)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn webhook(&self, id: i64) -> DbResult<Option<Hook>> {
        let c = self.conn();
        Ok(c.query_row(&format!("SELECT {HCOLS} FROM webhooks WHERE id=?"), [id], hrow).optional()?)
    }

    /// Webhooks activos suscritos al evento. Si la base de datos falla, ninguno (el error ya se registró).
    pub fn webhooks_for(&self, event: &str) -> Vec<Hook> {
        self.list_webhooks().map(|v| v.into_iter().filter(|h| h.wants(event)).collect()).unwrap_or_default()
    }

    pub fn add_webhook(&self, name: &str, url: &str, secret: Option<&str>, events: &[String], enabled: bool) -> DbResult<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO webhooks(name,url,secret,events,enabled) VALUES(?,?,?,?,?)",
            params![name, url, secret, events.join(","), enabled as i64],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Cambia solo lo indicado; `secret`: `Some(None)` quita el secreto. `false` si no existe.
    pub fn update_webhook(&self, id: i64, name: Option<&str>, url: Option<&str>, secret: Option<Option<&str>>, events: Option<&[String]>, enabled: Option<bool>) -> DbResult<bool> {
        let c = self.conn();
        if c.query_row("SELECT 1 FROM webhooks WHERE id=?", [id], |_| Ok(())).optional()?.is_none() {
            return Ok(false);
        }
        if let Some(v) = name {
            c.execute("UPDATE webhooks SET name=? WHERE id=?", params![v, id])?;
        }
        if let Some(v) = url {
            c.execute("UPDATE webhooks SET url=? WHERE id=?", params![v, id])?;
        }
        if let Some(v) = secret {
            c.execute("UPDATE webhooks SET secret=? WHERE id=?", params![v, id])?;
        }
        if let Some(v) = events {
            c.execute("UPDATE webhooks SET events=? WHERE id=?", params![v.join(","), id])?;
        }
        if let Some(v) = enabled {
            c.execute("UPDATE webhooks SET enabled=? WHERE id=?", params![v as i64, id])?;
        }
        Ok(true)
    }

    pub fn delete_webhook(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM webhooks WHERE id=?", [id])? > 0)
    }

    /// Resultado de la última entrega.
    pub fn set_webhook_result(&self, id: i64, status: Option<u16>, error: Option<&str>) -> DbResult<()> {
        self.conn().execute("UPDATE webhooks SET last_status=?,last_error=?,last_at=? WHERE id=?", params![status.map(|s| s as i64), error, now(), id])?;
        Ok(())
    }
}

// ---- Datos de cada evento: solo nombres e ids, nunca secretos ni URL de origen ----

/// Quita de un texto de error cualquier URL (pueden llevar usuario, contraseña o token) y lo recorta.
pub fn scrub(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    loop {
        let lower = rest.to_ascii_lowercase();
        let pos = match (lower.find("http://"), lower.find("https://")) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match pos {
            None => {
                out.push_str(rest);
                break;
            }
            Some(p) => {
                out.push_str(&rest[..p]);
                let tail = &rest[p..];
                let end = tail.find(|c: char| c.is_whitespace() || ")\"'<>".contains(c)).unwrap_or(tail.len());
                out.push_str("[url]");
                rest = &tail[end..];
            }
        }
    }
    out.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// Solo el host (y puerto) de una URL de origen: sin usuario, contraseña, ruta ni query.
pub fn source_host(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit('@').next().unwrap_or(auth);
    host.chars().filter(|c| c.is_ascii_alphanumeric() || ".-:[]_".contains(*c)).take(100).collect()
}

pub struct StreamInfo<'a> {
    pub user: &'a str,
    pub user_id: i64,
    pub channel: i64,
    pub channel_name: &'a str,
    pub ip: &'a str,
    pub client: &'a str,
    /// «live», «timeshift» o «catchup»; y «ts» o «mp4».
    pub kind: &'a str,
    pub format: &'a str,
}

/// `stream.start` (sin `stop`) y `stream.stop` (con bytes enviados y segundos de visionado).
pub fn stream_data(i: &StreamInfo, stop: Option<(u64, i64)>) -> Value {
    let mut v = json!({
        "user": i.user, "user_id": i.user_id,
        "channel": { "id": i.channel, "name": i.channel_name },
        "ip": i.ip, "client": i.client, "kind": i.kind, "format": i.format,
    });
    if let Some((bytes, seconds)) = stop {
        v["bytes"] = json!(bytes);
        v["seconds"] = json!(seconds.max(0));
    }
    v
}

/// `recording.start`, `recording.done` y `recording.failed`.
pub fn recording_data(id: i64, channel: i64, channel_name: &str, title: &str, status: &str, size: Option<i64>, error: Option<&str>) -> Value {
    let mut v = json!({ "id": id, "channel": { "id": channel, "name": channel_name }, "title": title, "status": status });
    if let Some(s) = size {
        v["size"] = json!(s);
    }
    if let Some(e) = error {
        v["error"] = json!(scrub(e));
    }
    v
}

/// `account.refresh.ok` / `epg.refresh.ok` (con recuentos, si los hay) y `*.failed` (con el error ya sin URL).
pub fn refresh_data(id: i64, name: &str, counts: Option<Value>, error: Option<&str>) -> Value {
    let mut v = json!({ "id": id, "name": name });
    if let Some(c) = counts {
        v["result"] = c;
    }
    if let Some(e) = error {
        v["error"] = json!(scrub(e));
    }
    v
}

/// `source.failover`: el hub apartó una fuente del canal.
pub fn failover_data(channel: i64, url: &str) -> Value {
    json!({ "channel": { "id": channel }, "source_host": source_host(url) })
}

pub fn update_data(current: &str, latest: &str, release_page: &str) -> Value {
    json!({ "current": current, "latest": latest, "release_page": release_page })
}

pub fn login_failed_data(ip: &str, user: Option<&str>) -> Value {
    json!({ "ip": ip, "user": user })
}

/// Cuerpo JSON de la petición: `{event, time, data}`.
pub fn payload(event: &str, time: i64, data: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({ "event": event, "time": time, "data": data })).unwrap_or_default()
}

// ---- Cola acotada ----

#[derive(Debug)]
pub struct Event {
    pub name: String,
    pub time: i64,
    pub data: Value,
}

pub struct Queue {
    tx: mpsc::Sender<Event>,
    dropped: AtomicU64,
    /// Eventos en la cola o en entrega.
    pending: AtomicI64,
}

impl Queue {
    pub fn new(cap: usize) -> (Queue, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(cap);
        (Queue { tx, dropped: AtomicU64::new(0), pending: AtomicI64::new(0) }, rx)
    }

    /// Encola sin esperar. Con la cola llena (o sin trabajador) el evento se descarta y se cuenta.
    pub fn push(&self, e: Event) -> bool {
        self.pending.fetch_add(1, Ordering::SeqCst);
        match self.tx.try_send(e) {
            Ok(()) => true,
            Err(_) => {
                self.pending.fetch_sub(1, Ordering::SeqCst);
                let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n % 100 == 0 {
                    eprintln!("[webhooks] cola llena: {n} eventos descartados");
                }
                false
            }
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn pending(&self) -> i64 {
        self.pending.load(Ordering::SeqCst)
    }
}

static QUEUE: OnceLock<Queue> = OnceLock::new();

/// Arranca el trabajador y activa `emit`. Se llama una vez al iniciar el servidor.
pub fn start(db: Arc<Db>) {
    let (q, rx) = Queue::new(QUEUE_CAP);
    if QUEUE.set(q).is_ok() {
        tokio::spawn(worker(db, rx));
    }
}

/// Avisa de un evento. No bloquea nunca y no hace nada si los webhooks no están arrancados.
pub fn emit(event: &str, data: Value) {
    if let Some(q) = QUEUE.get() {
        q.push(Event { name: event.to_string(), time: now(), data });
    }
}

/// Eventos descartados por cola llena desde el arranque.
pub fn dropped() -> u64 {
    QUEUE.get().map(Queue::dropped).unwrap_or(0)
}

/// Espera (hasta `max`) a que se entreguen los eventos pendientes; se usa al apagar.
pub async fn drain(max: Duration) {
    let Some(q) = QUEUE.get() else { return };
    let t0 = std::time::Instant::now();
    while q.pending() > 0 && t0.elapsed() < max {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn worker(db: Arc<Db>, mut rx: mpsc::Receiver<Event>) {
    while let Some(ev) = rx.recv().await {
        crate::robust::guard("webhooks", handle(&db, &ev)).await;
        if let Some(q) = QUEUE.get() {
            q.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Entrega un evento a todos los webhooks suscritos, a la vez, y guarda el resultado de cada uno.
async fn handle(db: &Arc<Db>, ev: &Event) {
    let hooks = db.webhooks_for(&ev.name);
    if hooks.is_empty() {
        return;
    }
    let body = payload(&ev.name, ev.time, &ev.data);
    let c = client();
    let results = futures_util::future::join_all(hooks.iter().map(|h| deliver(c, h, &ev.name, &body, ATTEMPTS, &BACKOFF))).await;
    for (h, r) in hooks.iter().zip(results) {
        let _ = db.set_webhook_result(h.id, r.status, r.error.as_deref());
    }
}

// ---- Limitación de `user.login.failed` ----

/// Un aviso por clave (la IP) y ventana. Con la tabla llena de claves vigentes se descarta lo nuevo.
pub fn throttle_ok(m: &mut HashMap<String, i64>, key: &str, at: i64, window: i64, max_keys: usize) -> bool {
    if m.get(key).is_some_and(|t| at - *t < window) {
        return false;
    }
    if m.len() >= max_keys {
        m.retain(|_, t| at - *t < window);
    }
    if m.len() >= max_keys && !m.contains_key(key) {
        return false;
    }
    m.insert(key.to_string(), at);
    true
}

static LOGIN_SEEN: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

/// Un inicio de sesión fallido; como mucho un aviso por IP y minuto, para que un ataque de fuerza bruta no
/// se convierta en una avalancha de webhooks. `user` solo si esa cuenta existe (si no, podría ser una contraseña mal escrita).
pub fn login_failed(ip: &str, user: Option<&str>) {
    if QUEUE.get().is_none() {
        return;
    }
    let ok = {
        let mut m = LOGIN_SEEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        throttle_ok(&mut m, ip, now(), 60, 4096)
    };
    if ok {
        emit("user.login.failed", login_failed_data(ip, user));
    }
}

// ---- Entrega ----

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(concat!("jineterr/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("cliente HTTP de webhooks")
    })
}

#[derive(Debug, PartialEq)]
pub struct Delivery {
    pub status: Option<u16>,
    pub error: Option<String>,
    pub attempts: u32,
}

impl Delivery {
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// Un intento. `Err((reintentar, mensaje))`; el mensaje nunca incluye la URL.
async fn send_once(c: &reqwest::Client, hook: &Hook, event: &str, body: &[u8]) -> Result<u16, (bool, Option<u16>, String)> {
    let mut req = c.post(&hook.url).header("content-type", "application/json").header("X-Jineterr-Event", event).body(body.to_vec());
    if let Some(s) = hook.secret.as_deref().filter(|s| !s.is_empty()) {
        req = req.header("X-Jineterr-Signature", signature(s, body));
    }
    match req.send().await {
        Ok(r) => {
            // El cuerpo de la respuesta no se lee: se descarta con la conexión.
            let st = r.status().as_u16();
            drop(r);
            if (200..300).contains(&st) {
                Ok(st)
            } else if (300..400).contains(&st) {
                Err((false, Some(st), format!("HTTP {st}: las redirecciones no se siguen")))
            } else {
                Err((st >= 500 || st == 408 || st == 429, Some(st), format!("HTTP {st}")))
            }
        }
        Err(e) if e.is_timeout() => Err((true, None, format!("sin respuesta en {} s", TIMEOUT.as_secs()))),
        Err(e) if e.is_connect() => Err((true, None, "no se pudo conectar".to_string())),
        Err(_) => Err((true, None, "error de red".to_string())),
    }
}

/// Entrega con hasta `attempts` intentos (reintenta errores de red, 5xx, 408 y 429), esperando `backoff` entre ellos.
pub async fn deliver(c: &reqwest::Client, hook: &Hook, event: &str, body: &[u8], attempts: u32, backoff: &[Duration]) -> Delivery {
    let mut last: (Option<u16>, String) = (None, String::new());
    let mut n = 0;
    while n < attempts.max(1) {
        n += 1;
        match send_once(c, hook, event, body).await {
            Ok(st) => return Delivery { status: Some(st), error: None, attempts: n },
            Err((retry, st, msg)) => {
                last = (st, msg);
                if !retry || n >= attempts {
                    break;
                }
                tokio::time::sleep(backoff.get(n as usize - 1).or(backoff.last()).copied().unwrap_or_default()).await;
            }
        }
    }
    Delivery { status: last.0, error: Some(last.1), attempts: n }
}

/// Envío de prueba (un solo intento) para el botón «probar».
pub async fn send_test(db: &Db, hook: &Hook) -> Delivery {
    let data = json!({ "message": "Prueba de Jineterr", "webhook": hook.name });
    let body = payload("test", now(), &data);
    let r = deliver(client(), hook, "test", &body, 1, &[]).await;
    let _ = db.set_webhook_result(hook.id, r.status, r.error.as_deref());
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, extract::State, http::{HeaderMap, StatusCode}, routing::post};
    use std::path::Path;

    fn h(b: &[u8]) -> String {
        hex(b)
    }

    #[test]
    fn hmac_rfc4231_vectors() {
        // Casos de prueba 1, 2, 3, 4, 6 y 7 de la RFC 4231.
        assert_eq!(h(&hmac_sha256(&[0x0b; 20], b"Hi There")), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(h(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert_eq!(h(&hmac_sha256(&[0xaa; 20], &[0xdd; 50])), "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe");
        let k4: Vec<u8> = (1..=25).collect();
        assert_eq!(h(&hmac_sha256(&k4, &[0xcd; 50])), "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b");
        assert_eq!(h(&hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
        assert_eq!(
            h(&hmac_sha256(&[0xaa; 131], b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.")),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
        );
        assert_eq!(signature("Jefe", b"what do ya want for nothing?"), "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn event_filtering() {
        let ev = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(wants(&ev(&["stream.start", "recording.done"]), "recording.done"));
        assert!(!wants(&ev(&["stream.start"]), "stream.stop"), "no vale el prefijo");
        assert!(wants(&ev(&["*"]), "epg.refresh.failed"));
        let mut hook = Hook { id: 1, name: "n".into(), url: "http://x".into(), secret: None, events: ev(&["source.failover"]), enabled: true, last_status: None, last_error: None, last_at: None };
        assert!(hook.wants("source.failover") && !hook.wants("stream.start"));
        hook.enabled = false;
        assert!(!hook.wants("source.failover"), "desactivado no recibe nada");
        // lista de eventos al guardar
        assert_eq!(parse_events(&ev(&[" stream.start ", "stream.start", "*"])).unwrap(), ev(&["stream.start", "*"]));
        assert!(parse_events(&ev(&["stream.start", "nope"])).is_err());
        assert!(parse_events(&ev(&[])).is_err() && parse_events(&ev(&[" "])).is_err());
        assert!(parse_events(&ev(&["test"])).is_err(), "«test» solo se envía con el botón");
        assert!(EVENTS.iter().all(|e| parse_events(&[e.to_string()]).is_ok()));
    }

    #[test]
    fn db_roundtrip_and_filter() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let ev = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let a = db.add_webhook("HA", "http://192.168.1.5:8123/api/webhook/x", Some("s3"), &ev(&["stream.start", "stream.stop"]), true).unwrap();
        let b = db.add_webhook("ntfy", "https://ntfy.sh/t", None, &ev(&["*"]), false).unwrap();
        assert_eq!(db.webhooks_for("stream.start").iter().map(|h| h.id).collect::<Vec<_>>(), vec![a], "la b está desactivada");
        assert!(db.webhooks_for("recording.done").is_empty());
        assert!(db.update_webhook(b, None, None, None, None, Some(true)).unwrap());
        assert_eq!(db.webhooks_for("recording.done").iter().map(|h| h.id).collect::<Vec<_>>(), vec![b]);
        // el secreto no sale por la API; se puede quitar
        let out = db.webhook(a).unwrap().unwrap().out();
        assert!(out.has_secret && !serde_json::to_string(&out).unwrap().contains("s3"));
        assert!(db.update_webhook(a, Some("HA2"), None, Some(None), Some(&ev(&["*"])), None).unwrap());
        let w = db.webhook(a).unwrap().unwrap();
        assert_eq!((w.name.as_str(), w.secret.clone(), w.events.clone()), ("HA2", None, ev(&["*"])));
        assert!(!db.update_webhook(999, Some("x"), None, None, None, None).unwrap());
        db.set_webhook_result(a, Some(500), Some("HTTP 500")).unwrap();
        let w = db.webhook(a).unwrap().unwrap();
        assert_eq!((w.last_status, w.last_error.as_deref()), (Some(500), Some("HTTP 500")));
        assert!(w.last_at.is_some());
        assert!(db.delete_webhook(a).unwrap() && !db.delete_webhook(a).unwrap());
        assert_eq!(db.list_webhooks().unwrap().len(), 1);
    }

    #[test]
    fn payload_shape() {
        let data = json!({ "a": 1 });
        let v: Value = serde_json::from_slice(&payload("stream.start", 1700000000, &data)).unwrap();
        assert_eq!(v, json!({ "event": "stream.start", "time": 1700000000, "data": { "a": 1 } }));
    }

    /// Ningún payload lleva URL de origen, contraseñas, tokens ni claves, aunque se las demos a los constructores.
    #[test]
    fn payloads_hold_no_secrets() {
        let secretos = ["hunter2", "KID:KEY0123", "tok_abc123", "user:hunter2@", "get.php?username", "/live/ruta/secreta"];
        let url = "http://user:hunter2@proveedor.example:8080/live/ruta/secreta/1.m3u8?token=tok_abc123&key=KID:KEY0123";
        let err = format!("error sending request for url ({url}): connection refused");
        let info = StreamInfo { user: "ana", user_id: 3, channel: 7, channel_name: "La 1", ip: "10.0.0.5", client: "VLC/3.0", kind: "live", format: "ts" };
        let all = [
            stream_data(&info, None),
            stream_data(&info, Some((1500, 42))),
            recording_data(1, 7, "La 1", "Noticias", "failed", Some(10), Some(&err)),
            refresh_data(2, "Lista", Some(json!({ "added": 1, "updated": 2, "removed": 3 })), None),
            refresh_data(2, "Lista", None, Some(&err)),
            failover_data(7, url),
            login_failed_data("10.0.0.9", Some("ana")),
        ];
        for v in &all {
            let s = v.to_string();
            for x in secretos {
                assert!(!s.contains(x), "{x} en {s}");
            }
            let o = v.as_object().unwrap();
            for k in ["url", "key", "keys", "password", "token", "secret", "api_token", "clearkey"] {
                assert!(!o.contains_key(k), "campo {k} en {s}");
            }
        }
        assert_eq!(failover_data(7, url)["source_host"], "proveedor.example:8080");
        assert_eq!(failover_data(7, url)["channel"]["id"], 7);
        let stop = stream_data(&info, Some((1500, 42)));
        assert_eq!((stop["bytes"].clone(), stop["seconds"].clone(), stop["channel"]["name"].clone()), (json!(1500), json!(42), json!("La 1")));
        assert!(stream_data(&info, None).get("bytes").is_none());
        assert!(recording_data(1, 7, "La 1", "x", "failed", None, Some(&err))["error"].as_str().unwrap().contains("[url]"));
    }

    #[test]
    fn scrub_and_host() {
        assert_eq!(scrub("fallo en https://u:p@h/x?t=1 por red"), "fallo en [url] por red");
        assert_eq!(scrub("error (HTTP://a/b) y http://c/d"), "error ([url]) y [url]");
        assert_eq!(scrub("sin url\ncon salto"), "sin urlcon salto");
        assert_eq!(scrub(&"x".repeat(500)).chars().count(), 200);
        assert_eq!(source_host("https://user:pw@host.tv:8443/a/b?c=d"), "host.tv:8443");
        assert_eq!(source_host("http://h/x"), "h");
        assert_eq!(source_host("rtmp://[::1]:1935/live"), "[::1]:1935");
        assert_eq!(source_host("file:///etc/passwd"), "");
    }

    #[test]
    fn url_validation() {
        assert_eq!(validate_url(" http://192.168.1.5:8123/api/webhook/abc ").unwrap(), "http://192.168.1.5:8123/api/webhook/abc");
        assert!(validate_url("https://ntfy.sh/mi-tema").is_ok());
        assert!(validate_url("http://localhost:5678/webhook").is_ok(), "los destinos de la red local valen");
        assert!(validate_url("http://[::1]:8080/x").is_ok());
        for bad in ["", "   ", "ftp://x/y", "file:///etc/passwd", "javascript:alert(1)", "gopher://h/", "//h/x", "http://", "http://a b/", "http://h/\nx", "no es una url"] {
            assert!(validate_url(bad).is_err(), "{bad:?}");
        }
        let largo = format!("http://h/{}", "a".repeat(MAX_URL));
        assert!(validate_url(&largo).is_err());
        let justo = format!("http://h/{}", "a".repeat(MAX_URL - 9));
        assert_eq!(justo.chars().count(), MAX_URL);
        assert!(validate_url(&justo).is_ok());
        assert!(check_name("  ").is_err() && check_name(&"n".repeat(101)).is_err() && check_name(" ok ").unwrap() == "ok");
        assert_eq!(check_secret("").unwrap(), None);
        assert_eq!(check_secret("abc").unwrap().as_deref(), Some("abc"));
        assert!(check_secret(&"s".repeat(201)).is_err() && check_secret("a\nb").is_err());
    }

    #[test]
    fn full_queue_drops_without_blocking() {
        let (q, mut rx) = Queue::new(2);
        let ev = |i: i64| Event { name: "stream.start".into(), time: i, data: json!({}) };
        assert!(q.push(ev(1)) && q.push(ev(2)));
        // Con la cola llena (nadie consume) los siguientes se descartan al instante y se cuentan.
        assert!(!q.push(ev(3)) && !q.push(ev(4)) && !q.push(ev(5)));
        assert_eq!((q.dropped(), q.pending()), (3, 2));
        assert_eq!(rx.try_recv().unwrap().time, 1);
        // Hay hueco otra vez.
        assert!(q.push(ev(6)));
        assert_eq!(q.dropped(), 3);
        // Sin trabajador (receptor soltado) tampoco se bloquea.
        drop(rx);
        assert!(!q.push(ev(7)));
        assert_eq!(q.dropped(), 4);
        // `emit` sin arrancar los webhooks no hace nada ni falla.
        emit("stream.start", json!({}));
    }

    #[test]
    fn login_alerts_are_throttled_per_ip() {
        let mut m = HashMap::new();
        assert!(throttle_ok(&mut m, "1.1.1.1", 1000, 60, 10));
        assert!(!throttle_ok(&mut m, "1.1.1.1", 1030, 60, 10), "mismo IP dentro del minuto");
        assert!(throttle_ok(&mut m, "2.2.2.2", 1030, 60, 10), "otra IP sí");
        assert!(throttle_ok(&mut m, "1.1.1.1", 1060, 60, 10), "pasado el minuto vuelve a avisar");
        // tabla llena de claves vigentes: lo nuevo se descarta; al caducar se purga
        let mut m = HashMap::new();
        for i in 0..3 {
            assert!(throttle_ok(&mut m, &format!("ip{i}"), 100, 60, 3));
        }
        assert!(!throttle_ok(&mut m, "otra", 110, 60, 3));
        assert!(throttle_ok(&mut m, "otra", 200, 60, 3));
        assert!(m.len() <= 3);
    }

    type Seen = Arc<Mutex<Vec<(HeaderMap, Bytes)>>>;

    async fn ok_hook(State(seen): State<Seen>, headers: HeaderMap, body: Bytes) -> StatusCode {
        seen.lock().unwrap().push((headers, body));
        StatusCode::OK
    }

    /// Falla con 500 las dos primeras veces.
    async fn flaky(State(seen): State<Seen>, headers: HeaderMap, body: Bytes) -> StatusCode {
        let mut s = seen.lock().unwrap();
        s.push((headers, body));
        if s.len() < 3 { StatusCode::INTERNAL_SERVER_ERROR } else { StatusCode::OK }
    }

    async fn bad_request(State(seen): State<Seen>, headers: HeaderMap, body: Bytes) -> StatusCode {
        seen.lock().unwrap().push((headers, body));
        StatusCode::BAD_REQUEST
    }

    async fn redirect(State(seen): State<Seen>, headers: HeaderMap, body: Bytes) -> (StatusCode, [(&'static str, &'static str); 1]) {
        seen.lock().unwrap().push((headers, body));
        (StatusCode::FOUND, [("location", "/otra")])
    }

    async fn serve() -> (String, Seen) {
        let seen: Seen = Default::default();
        let app = Router::new().route("/ok", post(ok_hook)).route("/flaky", post(flaky)).route("/bad", post(bad_request)).route("/redir", post(redirect)).with_state(seen.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (format!("http://{addr}"), seen)
    }

    fn hook(url: String, secret: Option<&str>) -> Hook {
        Hook { id: 1, name: "t".into(), url, secret: secret.map(str::to_string), events: vec!["*".into()], enabled: true, last_status: None, last_error: None, last_at: None }
    }

    const FAST: [Duration; 2] = [Duration::from_millis(10), Duration::from_millis(10)];

    #[tokio::test]
    async fn delivery_signs_body_and_sets_headers() {
        let (base, seen) = serve().await;
        let c = client();
        let body = payload("recording.done", 1700000000, &json!({ "id": 4 }));
        let r = deliver(c, &hook(format!("{base}/ok"), Some("mi-secreto")), "recording.done", &body, 3, &FAST).await;
        assert_eq!(r, Delivery { status: Some(200), error: None, attempts: 1 });
        let s = seen.lock().unwrap();
        let (hd, got) = &s[0];
        assert_eq!(&got[..], &body[..]);
        assert_eq!(hd["x-jineterr-event"], "recording.done");
        assert_eq!(hd["content-type"], "application/json");
        assert_eq!(hd["x-jineterr-signature"].to_str().unwrap(), signature("mi-secreto", &body));
    }

    #[tokio::test]
    async fn delivery_without_secret_has_no_signature() {
        let (base, seen) = serve().await;
        let r = deliver(client(), &hook(format!("{base}/ok"), None), "test", b"{}", 1, &[]).await;
        assert!(r.ok());
        assert!(seen.lock().unwrap()[0].0.get("x-jineterr-signature").is_none());
    }

    #[tokio::test]
    async fn delivery_retries_server_errors_but_not_client_errors() {
        let (base, seen) = serve().await;
        let r = deliver(client(), &hook(format!("{base}/flaky"), None), "test", b"{}", 3, &FAST).await;
        assert_eq!((r.status, r.attempts, r.ok()), (Some(200), 3, true));
        assert_eq!(seen.lock().unwrap().len(), 3);
        let (base, seen) = serve().await;
        let r = deliver(client(), &hook(format!("{base}/bad"), None), "test", b"{}", 3, &FAST).await;
        assert_eq!((r.status, r.attempts, r.error.as_deref()), (Some(400), 1, Some("HTTP 400")), "un 4xx no se reintenta");
        assert_eq!(seen.lock().unwrap().len(), 1);
        // agotados los intentos: error con el último estado
        let (base, _) = serve().await;
        let r = deliver(client(), &hook(format!("{base}/nada"), None), "test", b"{}", 2, &FAST).await;
        assert_eq!((r.status, r.attempts), (Some(404), 1));
    }

    #[tokio::test]
    async fn delivery_does_not_follow_redirects() {
        let (base, seen) = serve().await;
        let r = deliver(client(), &hook(format!("{base}/redir"), None), "test", b"{}", 3, &FAST).await;
        assert_eq!((r.status, r.attempts), (Some(302), 1));
        assert!(r.error.unwrap().contains("redirecciones"));
        assert_eq!(seen.lock().unwrap().len(), 1, "no se pidió /otra ni se reintentó");
    }

    #[tokio::test]
    async fn unreachable_target_reports_error_without_the_url() {
        // Puerto cerrado: se reserva uno libre y se suelta.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let r = deliver(client(), &hook(format!("http://user:clave@127.0.0.1:{port}/secreto"), None), "test", b"{}", 2, &FAST).await;
        assert_eq!((r.status, r.attempts), (None, 2));
        let e = r.error.unwrap();
        assert!(!e.contains("clave") && !e.contains("secreto") && !e.contains("127.0.0.1"), "{e}");
    }

    #[tokio::test]
    async fn worker_delivers_to_subscribed_hooks_and_records_result() {
        let (base, seen) = serve().await;
        let db = Arc::new(Db::open(Path::new(":memory:")).unwrap());
        let a = db.add_webhook("a", &format!("{base}/ok"), Some("s"), &["stream.start".to_string()], true).unwrap();
        let b = db.add_webhook("b", &format!("{base}/ok"), None, &["stream.stop".to_string()], true).unwrap();
        let (q, mut rx) = Queue::new(8);
        assert!(q.push(Event { name: "stream.start".into(), time: 5, data: json!({ "user": "ana" }) }));
        let ev = rx.recv().await.unwrap();
        handle(&db, &ev).await;
        assert_eq!(seen.lock().unwrap().len(), 1, "solo el suscrito a stream.start");
        let (hd, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(hd["x-jineterr-event"], "stream.start");
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!((v["event"].as_str(), v["time"].as_i64(), v["data"]["user"].as_str()), (Some("stream.start"), Some(5), Some("ana")));
        assert_eq!(db.webhook(a).unwrap().unwrap().last_status, Some(200));
        assert_eq!(db.webhook(b).unwrap().unwrap().last_status, None);
    }
}
