//! Xtream Codes (H3): lógica pura de la salida (`player_api.php`, `get.php`, `/live/...`) y de la entrada
//! (usar un proveedor Xtream como cuenta). Los manejadores HTTP están en `src/h3.rs` del binario.
use crate::{
    auth,
    db::{Chan, Db, MAX_ACCOUNT_STREAMS, User},
    epg::{self, Prog},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard},
};

// ---- Codificación ----

/// Codificación porcentual de un componente de URL: solo pasan las letras, los dígitos y `-._~`.
pub fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 estándar con relleno (los clientes Xtream esperan así los títulos y descripciones de la guía).
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { B64[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[(n & 63) as usize] as char } else { '=' });
    }
    out
}

// ---- Entrada: un proveedor Xtream como cuenta ----

/// Dirección base del servidor Xtream: añade `http://` si falta, quita parámetros, la barra final y
/// el nombre de un script (`/player_api.php`, `/get.php`…) o `/c` si el usuario pegó una dirección completa.
pub fn normalize_server(input: &str) -> Result<String, String> {
    let mut s = input.trim().to_string();
    if s.is_empty() {
        return Err("indica la dirección del servidor".into());
    }
    if !s.contains("://") {
        s = format!("http://{s}");
    }
    let lower = s.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("la dirección debe empezar por http:// o https://".into());
    }
    if let Some(i) = s.find(['?', '#']) {
        s.truncate(i);
    }
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("la dirección no puede llevar espacios".into());
    }
    s.truncate(s.trim_end_matches('/').len());
    for suf in ["/player_api.php", "/get.php", "/xmltv.php", "/panel_api.php", "/c"] {
        let cut = s.strip_suffix(suf).map(|p| p.trim_end_matches('/').len());
        if let Some(n) = cut {
            s.truncate(n);
            break;
        }
    }
    let host = s.split_once("://").map(|(_, r)| r).unwrap_or("");
    if host.is_empty() || host.starts_with('/') {
        return Err("falta el nombre del servidor".into());
    }
    Ok(s)
}

/// Direcciones de un proveedor Xtream para un usuario: la lista M3U, la guía XMLTV y la API.
#[derive(Debug, PartialEq)]
pub struct ProviderUrls {
    pub m3u: String,
    pub xmltv: String,
    pub api: String,
}

/// Construye las direcciones del proveedor con usuario y contraseña codificados (cualquier carácter vale).
pub fn provider_urls(server: &str, user: &str, pass: &str) -> Result<ProviderUrls, String> {
    let base = normalize_server(server)?;
    let user = user.trim();
    if user.is_empty() || pass.is_empty() {
        return Err("indica el usuario y la contraseña del proveedor".into());
    }
    let cred = format!("username={}&password={}", pct_encode(user), pct_encode(pass));
    Ok(ProviderUrls {
        m3u: format!("{base}/get.php?{cred}&type=m3u_plus&output=ts"),
        xmltv: format!("{base}/xmltv.php?{cred}"),
        api: format!("{base}/player_api.php?{cred}"),
    })
}

/// Lo que se aprovecha de la respuesta de `player_api.php` de un proveedor.
#[derive(Debug, PartialEq)]
pub struct ProviderInfo {
    /// `Some(false)` solo si el proveedor dice expresamente que no acepta las credenciales.
    pub auth: Option<bool>,
    /// Conexiones simultáneas que concede (`None` si no lo dice o es 0).
    pub max_connections: Option<i64>,
    pub status: Option<String>,
    pub exp_date: Option<i64>,
}

/// Interpreta la respuesta de `player_api.php` (los números llegan como número o como texto según el proveedor).
pub fn parse_provider_info(raw: &[u8]) -> Option<ProviderInfo> {
    let v: Value = serde_json::from_slice(raw).ok()?;
    let ui = v.get("user_info")?;
    let num = |k: &str| ui.get(k).and_then(|x| x.as_i64().or_else(|| x.as_str().and_then(|s| s.trim().parse::<i64>().ok())));
    let auth = ui.get("auth").map(|x| x.as_bool().or_else(|| num("auth").map(|n| n != 0)).unwrap_or(false));
    Some(ProviderInfo {
        auth,
        max_connections: num("max_connections").filter(|n| *n > 0).map(|n| n.min(MAX_ACCOUNT_STREAMS)),
        status: ui.get("status").and_then(|x| x.as_str()).map(str::to_string),
        exp_date: num("exp_date"),
    })
}

// ---- Salida: categorías ----

/// Clave de una categoría: el grupo sin espacios sobrantes y sin distinguir mayúsculas.
pub fn category_key(group: &str) -> String {
    group.trim().to_lowercase()
}

/// Identificador base de una categoría: los 31 primeros bits del SHA-256 de su clave (nunca 0).
fn category_base_id(key: &str) -> i64 {
    let d = Sha256::digest(key.as_bytes());
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) & 0x7FFF_FFFF;
    if n == 0 { 1 } else { n as i64 }
}

/// Categorías Xtream (una por grupo). El `category_id` sale del nombre del grupo, así que no cambia
/// al añadir o quitar otros grupos; solo si dos grupos chocaran en el hash (muy raro) el segundo, en
/// orden alfabético de la clave, toma el siguiente número libre.
#[derive(Debug, Default)]
pub struct Categories {
    ids: HashMap<String, i64>,
    names: HashMap<String, String>,
}

impl Categories {
    pub fn build<'a>(groups: impl Iterator<Item = &'a str>) -> Categories {
        let mut names: HashMap<String, String> = HashMap::new();
        for g in groups {
            names.entry(category_key(g)).or_insert_with(|| g.trim().to_string());
        }
        let mut keys: Vec<String> = names.keys().cloned().collect();
        keys.sort();
        let mut ids = HashMap::new();
        let mut used = HashSet::new();
        for k in keys {
            let mut id = category_base_id(&k);
            while !used.insert(id) {
                id = if id >= 0x7FFF_FFFF { 1 } else { id + 1 };
            }
            ids.insert(k, id);
        }
        Categories { ids, names }
    }

    pub fn id_of(&self, group: &str) -> i64 {
        let k = category_key(group);
        self.ids.get(&k).copied().unwrap_or_else(|| category_base_id(&k))
    }

    pub fn name_of(&self, group: &str) -> String {
        let n = self.names.get(&category_key(group)).map(String::as_str).unwrap_or(group.trim());
        if n.is_empty() { "Sin grupo".to_string() } else { n.to_string() }
    }
}

/// El canal se ofrece a este usuario: habilitado y en un grupo que puede ver.
fn listed(c: &Chan, u: &User) -> bool {
    c.enabled && u.sees_group(&c.group)
}

/// Clave de guía del canal en la salida XMLTV; si no tiene, una ficticia estable (igual que `xmltv.xml`).
pub fn epg_channel_id(c: &Chan) -> String {
    c.epg_key().map(String::from).unwrap_or_else(|| format!("jineterr.{}", c.id))
}

/// `get_live_categories`: solo las categorías con algún canal que el usuario pueda ver.
pub fn live_categories(cats: &Categories, chans: &[Chan], u: &User) -> Value {
    let mut seen = HashSet::new();
    let mut list: Vec<(String, i64)> = Vec::new();
    for c in chans.iter().filter(|c| listed(c, u)) {
        let id = cats.id_of(&c.group);
        if seen.insert(id) {
            list.push((cats.name_of(&c.group), id));
        }
    }
    list.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.1.cmp(&b.1)));
    Value::Array(list.into_iter().map(|(n, id)| json!({ "category_id": id.to_string(), "category_name": n, "parent_id": 0 })).collect())
}

/// `get_live_streams`: los canales que el usuario puede ver, con filtro opcional por `category_id`.
pub fn live_streams(chans: &[Chan], u: &User, cats: &Categories, category: Option<&str>) -> Value {
    // Un `category_id` que no es un número no coincide con ninguna categoría.
    let want: Option<Option<i64>> = category.map(|c| c.trim().parse::<i64>().ok());
    let mut out = Vec::new();
    for (i, c) in chans.iter().filter(|c| listed(c, u)).enumerate() {
        let cid = cats.id_of(&c.group);
        if let Some(w) = want {
            if w != Some(cid) {
                continue;
            }
        }
        let (archive, days) = if c.has_catchup { (1, c.catchup_days.unwrap_or(7).clamp(1, 400)) } else { (0, 0) };
        out.push(json!({
            "num": i + 1,
            "name": c.name,
            "stream_type": "live",
            "stream_id": c.id,
            "stream_icon": c.logo,
            "epg_channel_id": epg_channel_id(c),
            "added": "0",
            "is_adult": "0",
            "category_id": cid.to_string(),
            "category_ids": [cid],
            "custom_sid": "",
            "tv_archive": archive,
            "direct_source": "",
            "tv_archive_duration": days,
        }));
    }
    Value::Array(out)
}

// ---- Salida: usuario, servidor y guía ----

/// `YYYY-MM-DD HH:MM:SS` en UTC.
pub fn ts_string(t: i64) -> String {
    let f = epg::format_time(t);
    format!("{}-{}-{} {}:{}:{}", &f[0..4], &f[4..6], &f[6..8], &f[8..10], &f[10..12], &f[12..14])
}

/// Estado de la cuenta tal y como lo muestran las aplicaciones.
pub fn status_of(u: &User, at: i64) -> &'static str {
    if u.expired(at) { "Expired" } else { "Active" }
}

/// Usuario no válido o contraseña incorrecta.
pub fn auth_fail_json() -> Value {
    json!({ "user_info": { "auth": 0 } })
}

/// Cuenta caducada: se rechaza, pero se dice por qué.
pub fn expired_json(exp: Option<i64>) -> Value {
    json!({ "user_info": { "auth": 0, "status": "Expired", "exp_date": exp.map(|t| t.to_string()) } })
}

/// Separa el `Host` en nombre y puerto; sin puerto, el del esquema (80 o 443).
pub fn host_parts(host: &str, https: bool) -> (String, u16) {
    let dflt: u16 = if https { 443 } else { 80 };
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((h, tail)) = rest.split_once(']') {
            let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).unwrap_or(dflt);
            return (h.to_string(), port);
        }
    }
    if host.matches(':').count() == 1 {
        if let Some((h, p)) = host.split_once(':') {
            if let Ok(p) = p.parse::<u16>() {
                return (h.to_string(), p);
            }
        }
    }
    (host.to_string(), dflt)
}

pub fn server_info_json(host: &str, https: bool, at: i64) -> Value {
    let (h, port) = host_parts(host, https);
    json!({
        "url": h,
        "port": port.to_string(),
        "https_port": if https { port.to_string() } else { "443".to_string() },
        "server_protocol": if https { "https" } else { "http" },
        "rtmp_port": "0",
        "timezone": "UTC",
        "timestamp_now": at,
        "time_now": ts_string(at),
    })
}

/// Respuesta de `player_api.php` sin acción: `user_info` y `server_info`.
pub fn user_info_json(u: &User, password: &str, active_cons: usize, host: &str, https: bool, at: i64) -> Value {
    json!({
        "user_info": {
            "username": u.username,
            "password": password,
            "message": "",
            "auth": 1,
            "status": status_of(u, at),
            "exp_date": u.expires_at.map(|t| t.to_string()),
            "is_trial": "0",
            "active_cons": active_cons.to_string(),
            "max_connections": u.max_streams.max(0).to_string(),
            "allowed_output_formats": ["ts"],
        },
        "server_info": server_info_json(host, https, at),
    })
}

/// `get_short_epg` y `get_simple_data_table`: título y descripción en base64, como esperan los clientes.
pub fn epg_listings(progs: &[Prog], channel_id: &str, at: i64, archive: bool, limit: usize) -> Value {
    let list: Vec<Value> = progs
        .iter()
        .take(limit)
        .map(|p| {
            let now_playing: i32 = if p.start <= at && at < p.stop { 1 } else { 0 };
            let has_archive: i32 = if archive && p.stop <= at { 1 } else { 0 };
            json!({
                "id": p.start.to_string(),
                "epg_id": "0",
                "title": b64_encode(p.title.as_bytes()),
                "lang": "",
                "start": ts_string(p.start),
                "end": ts_string(p.stop),
                "description": b64_encode(p.desc.as_bytes()),
                "channel_id": channel_id,
                "start_timestamp": p.start.to_string(),
                "stop_timestamp": p.stop.to_string(),
                "now_playing": now_playing,
                "has_archive": has_archive,
            })
        })
        .collect();
    json!({ "epg_listings": list })
}

// ---- Salida: rutas de stream ----

/// Dirección de un canal en forma Xtream: `{base}/live/{usuario}/{contraseña}/{id}.ts`.
pub fn stream_url(base: &str, user: &str, pass: &str, id: i64) -> String {
    format!("{base}/live/{}/{}/{id}.ts", pct_encode(user), pct_encode(pass))
}

/// Último segmento de una ruta de stream: `123.ts` o `123`. Cualquier otra extensión (`.m3u8`…) no se sirve.
pub fn parse_stream_file(file: &str) -> Option<i64> {
    let n = file.strip_suffix(".ts").unwrap_or(file);
    if n.is_empty() || n.len() > 18 || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse::<i64>().ok().filter(|v| *v > 0)
}

/// Inicio de un catch-up Xtream: `YYYY-MM-DD:HH-MM` (con segundos opcionales: `…HH-MM-SS`), en UTC.
pub fn parse_start(s: &str) -> Option<i64> {
    let (d, t) = s.split_once(':')?;
    let dp: Vec<&str> = d.split('-').collect();
    let tp: Vec<&str> = t.split('-').collect();
    if dp.len() != 3 || !(2..=3).contains(&tp.len()) {
        return None;
    }
    if dp[0].len() != 4 || dp[1].len() != 2 || dp[2].len() != 2 || tp.iter().any(|x| x.len() != 2) {
        return None;
    }
    if !dp.iter().chain(tp.iter()).all(|x| x.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let ss = tp.get(2).copied().unwrap_or("00");
    epg::parse_time(&format!("{}{}{}{}{}{} +0000", dp[0], dp[1], dp[2], tp[0], tp[1], ss))
}

// ---- Autenticación por URL ----

/// Tiempo de vida de una credencial verificada y tope de entradas de la caché.
pub const CRED_TTL: i64 = 300;
pub const CRED_MAX: usize = 1000;

/// Caché pequeña de credenciales ya verificadas (la contraseña va con argon2 y verificarla en cada
/// petición de stream sería caro). La clave es el SHA-256 de usuario y contraseña; no se guarda la contraseña.
/// Cada acierto se vuelve a comprobar contra la base de datos (ver `authenticate`), así que cambiar la
/// contraseña, borrar al usuario o cambiarle los límites surte efecto al instante.
#[derive(Default)]
pub struct CredCache {
    m: Mutex<HashMap<String, (i64, String, i64)>>,
}

impl CredCache {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, (i64, String, i64)>> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// (id de usuario, hash de su contraseña) si la entrada existe y no ha caducado.
    pub fn get(&self, key: &str, at: i64) -> Option<(i64, String)> {
        let mut m = self.lock();
        let found = m.get(key).map(|(id, h, t)| (at - *t < CRED_TTL, *id, h.clone()));
        match found {
            Some((true, id, h)) => Some((id, h)),
            Some((false, _, _)) => {
                m.remove(key);
                None
            }
            None => None,
        }
    }

    pub fn put(&self, key: &str, id: i64, hash: &str, at: i64) {
        let mut m = self.lock();
        if m.len() >= CRED_MAX && !m.contains_key(key) {
            m.retain(|_, v| at - v.2 < CRED_TTL);
            if m.len() >= CRED_MAX {
                let oldest = m.iter().min_by_key(|(_, v)| v.2).map(|(k, _)| k.clone());
                if let Some(k) = oldest {
                    m.remove(&k);
                }
            }
        }
        m.insert(key.to_string(), (id, hash.to_string(), at));
    }

    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Registro de intentos fallidos: el mismo que usa `/api/login`, con la clave `ip|usuario`.
pub const ATTEMPT_WINDOW: i64 = 300;
pub const ATTEMPT_MAX: u32 = 10;
pub const MAX_ATTEMPT_KEYS: usize = 4096;

pub fn attempts_key(ip: &str, username: &str) -> String {
    format!("{ip}|{}", username.to_lowercase())
}

pub fn attempts_blocked(m: &HashMap<String, (u32, i64)>, key: &str, at: i64) -> bool {
    m.get(key).is_some_and(|e| at - e.1 <= ATTEMPT_WINDOW && e.0 >= ATTEMPT_MAX)
}

pub fn attempts_fail(m: &mut HashMap<String, (u32, i64)>, key: String, at: i64) {
    if m.len() >= MAX_ATTEMPT_KEYS {
        m.retain(|_, e| at - e.1 <= ATTEMPT_WINDOW);
    }
    if m.len() < MAX_ATTEMPT_KEYS || m.contains_key(&key) {
        let e = m.entry(key).or_insert((0, at));
        if at - e.1 > ATTEMPT_WINDOW {
            *e = (0, at);
        }
        e.0 += 1;
    }
}

/// Por qué se rechaza una petición con credenciales en la URL.
#[derive(Debug, PartialEq)]
pub enum AuthErr {
    /// Usuario o contraseña incorrectos.
    Invalid,
    /// Demasiados intentos fallidos desde esa IP con ese usuario.
    Blocked,
    /// Credenciales correctas pero la cuenta caducó (con su fecha).
    Expired(Option<i64>),
}

/// Comprueba usuario y contraseña de una URL Xtream. Bloqueante (argon2 en un fallo de caché): llamar desde `spawn_blocking`.
pub fn authenticate(db: &Db, cache: &CredCache, attempts: &Mutex<HashMap<String, (u32, i64)>>, ip: &str, username: &str, password: &str, at: i64) -> Result<User, AuthErr> {
    // Lo que no podría existir ni se verifica ni llega al registro de intentos.
    if !auth::valid_username(username) || !auth::valid_password(password) {
        return Err(AuthErr::Invalid);
    }
    let akey = attempts_key(ip, username);
    let blocked = attempts_blocked(&attempts.lock().unwrap_or_else(|e| e.into_inner()), &akey, at);
    if blocked {
        return Err(AuthErr::Blocked);
    }
    let ckey = auth::token_hash(&format!("{username}\0{password}"));
    let cached = cache.get(&ckey, at).and_then(|(id, hash)| db.user_by_id(id).filter(|u| u.hash == hash));
    let user = match cached {
        Some(u) => u,
        None => match db.user_by_name(username).filter(|u| auth::verify_password(password, &u.hash)) {
            Some(u) => {
                cache.put(&ckey, u.id, &u.hash, at);
                u
            }
            None => {
                attempts_fail(&mut attempts.lock().unwrap_or_else(|e| e.into_inner()), akey, at);
                return Err(AuthErr::Invalid);
            }
        },
    };
    attempts.lock().unwrap_or_else(|e| e.into_inner()).remove(&akey);
    if user.expired(at) {
        return Err(AuthErr::Expired(user.expires_at));
    }
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn b64_decode(s: &str) -> Vec<u8> {
        let mut bits = 0u32;
        let mut n = 0;
        let mut out = Vec::new();
        for c in s.bytes().filter(|c| *c != b'=') {
            let v = B64.iter().position(|x| *x == c).unwrap() as u32;
            bits = (bits << 6) | v;
            n += 6;
            if n >= 8 {
                n -= 8;
                out.push(((bits >> n) & 0xFF) as u8);
            }
        }
        out
    }

    fn chan(id: i64, name: &str, group: &str) -> Chan {
        Chan {
            id,
            account_id: 1,
            name: name.into(),
            group: group.into(),
            logo: format!("http://l/{id}.png"),
            tvg_id: String::new(),
            tvg_name: String::new(),
            url: "http://x".into(),
            key: None,
            has_key: false,
            number: None,
            enabled: true,
            position: id,
            epg_id: None,
            catchup_source: None,
            catchup_days: None,
            has_catchup: false,
            extra_sources: 0,
            profile: Default::default(),
        }
    }

    fn user(admin: bool, groups: &[&str], exp: Option<i64>) -> User {
        User { id: 7, username: "ana".into(), admin, hash: String::new(), api_token: String::new(), max_streams: 2, expires_at: exp, groups: groups.iter().map(|g| g.to_string()).collect() }
    }

    #[test]
    fn percent_encoding() {
        assert_eq!(pct_encode("abcXYZ019-._~"), "abcXYZ019-._~");
        assert_eq!(pct_encode("a b&c=d/e?f#g%h+i"), "a%20b%26c%3Dd%2Fe%3Ff%23g%25h%2Bi");
        assert_eq!(pct_encode("ñ€"), "%C3%B1%E2%82%AC");
        assert_eq!(pct_encode("p@ss:w\"rd'"), "p%40ss%3Aw%22rd%27");
    }

    #[test]
    fn base64() {
        for (i, o) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy"), ("foob", "Zm9vYg==")] {
            assert_eq!(b64_encode(i.as_bytes()), o);
        }
        let s = "Telediario 1ª edición — ñandú";
        assert_eq!(b64_decode(&b64_encode(s.as_bytes())), s.as_bytes());
    }

    #[test]
    fn server_normalization() {
        assert_eq!(normalize_server("proveedor.tv:8080").unwrap(), "http://proveedor.tv:8080");
        assert_eq!(normalize_server("  https://p.tv/ ").unwrap(), "https://p.tv");
        assert_eq!(normalize_server("http://p.tv:80/player_api.php?username=a&password=b").unwrap(), "http://p.tv:80");
        assert_eq!(normalize_server("http://p.tv/get.php/").unwrap(), "http://p.tv");
        assert_eq!(normalize_server("http://p.tv/c/").unwrap(), "http://p.tv");
        assert_eq!(normalize_server("http://p.tv/prefijo/xmltv.php").unwrap(), "http://p.tv/prefijo");
        for bad in ["", "   ", "ftp://p.tv", "http://", "http:///x", "http://p .tv"] {
            assert!(normalize_server(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn provider_url_building() {
        let u = provider_urls("p.tv:8080/", "juan", "x").unwrap();
        assert_eq!(u.m3u, "http://p.tv:8080/get.php?username=juan&password=x&type=m3u_plus&output=ts");
        assert_eq!(u.xmltv, "http://p.tv:8080/xmltv.php?username=juan&password=x");
        assert_eq!(u.api, "http://p.tv:8080/player_api.php?username=juan&password=x");
        // caracteres raros: nada puede colarse como separador de parámetros
        let u = provider_urls("http://p.tv", " u&ser ", "p&w=d#/ñ%20 ?").unwrap();
        assert_eq!(u.m3u, "http://p.tv/get.php?username=u%26ser&password=p%26w%3Dd%23%2F%C3%B1%2520%20%3F&type=m3u_plus&output=ts");
        assert!(u.xmltv.ends_with("&password=p%26w%3Dd%23%2F%C3%B1%2520%20%3F"));
        assert!(provider_urls("p.tv", "", "x").is_err() && provider_urls("p.tv", "u", "").is_err() && provider_urls("", "u", "p").is_err());
    }

    #[test]
    fn provider_info_parsing() {
        let i = parse_provider_info(br#"{"user_info":{"auth":1,"status":"Active","exp_date":"1767225600","max_connections":"3"},"server_info":{}}"#).unwrap();
        assert_eq!((i.auth, i.max_connections, i.status.as_deref(), i.exp_date), (Some(true), Some(3), Some("Active"), Some(1767225600)));
        let i = parse_provider_info(br#"{"user_info":{"auth":0}}"#).unwrap();
        assert_eq!((i.auth, i.max_connections), (Some(false), None));
        let i = parse_provider_info(br#"{"user_info":{"max_connections":2,"exp_date":null}}"#).unwrap();
        assert_eq!((i.auth, i.max_connections, i.exp_date), (None, Some(2), None));
        let i = parse_provider_info(br#"{"user_info":{"max_connections":"0"}}"#).unwrap();
        assert_eq!(i.max_connections, None, "0 no es un límite");
        let i = parse_provider_info(br#"{"user_info":{"max_connections":"999999"}}"#).unwrap();
        assert_eq!(i.max_connections, Some(MAX_ACCOUNT_STREAMS));
        assert!(parse_provider_info(b"<html>").is_none() && parse_provider_info(b"[]").is_none());
    }

    #[test]
    fn category_ids_are_deterministic() {
        let a = Categories::build(["Cine", "Deportes", "cine ", ""].into_iter());
        let b = Categories::build(["Zeta", "Deportes", "Cine"].into_iter());
        assert_eq!(a.id_of("Cine"), b.id_of("Cine"), "no depende de qué otros grupos haya");
        assert_eq!(a.id_of("CINE"), a.id_of(" cine"), "sin distinguir mayúsculas ni espacios");
        assert_ne!(a.id_of("Cine"), a.id_of("Deportes"));
        assert_eq!(a.name_of("cine"), "Cine", "se conserva la primera grafía");
        assert_eq!(a.name_of(""), "Sin grupo");
        let id = a.id_of("Cine");
        assert!(id > 0 && id <= 0x7FFF_FFFF);
    }

    #[test]
    fn many_categories_get_distinct_ids() {
        let names: Vec<String> = (0..3000).map(|i| format!("Grupo {i}")).collect();
        let c = Categories::build(names.iter().map(String::as_str));
        let ids: HashSet<i64> = names.iter().map(|n| c.id_of(n)).collect();
        assert_eq!(ids.len(), 3000);
    }

    #[test]
    fn live_categories_shape_and_visibility() {
        let chans = vec![chan(1, "Peli", "Cine"), chan(2, "Futbol", "Deportes"), { let mut c = chan(3, "Apagado", "Música"); c.enabled = false; c }, chan(4, "Suelto", "")];
        let cats = Categories::build(chans.iter().map(|c| c.group.as_str()));
        let v = live_categories(&cats, &chans, &user(false, &[], None));
        let names: Vec<&str> = v.as_array().unwrap().iter().map(|c| c["category_name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Cine", "Deportes", "Sin grupo"], "ordenadas por nombre; sin las de canales deshabilitados");
        let first = &v[0];
        assert_eq!(first["category_id"], cats.id_of("Cine").to_string());
        assert_eq!(first["parent_id"], 0);
        let only = live_categories(&cats, &chans, &user(false, &["cine"], None));
        assert_eq!(only.as_array().unwrap().len(), 1, "solo los grupos visibles");
        assert_eq!(live_categories(&cats, &chans, &user(true, &["cine"], None)).as_array().unwrap().len(), 3, "el administrador ve todo");
    }

    #[test]
    fn live_streams_shape_filter_and_groups() {
        let mut con_archivo = chan(2, "Futbol", "Deportes");
        con_archivo.has_catchup = true;
        con_archivo.catchup_days = Some(5);
        con_archivo.tvg_id = "fut.es".into();
        let mut sin_dias = chan(3, "Liga", "Deportes");
        sin_dias.has_catchup = true;
        let chans = vec![chan(1, "Peli", "Cine"), con_archivo, sin_dias, { let mut c = chan(4, "Apagado", "Cine"); c.enabled = false; c }];
        let cats = Categories::build(chans.iter().map(|c| c.group.as_str()));
        let u = user(false, &[], None);
        let all = live_streams(&chans, &u, &cats, None);
        assert_eq!(all.as_array().unwrap().len(), 3, "los deshabilitados no salen");
        let f = &all[1];
        assert_eq!(f["stream_id"], 2);
        assert_eq!(f["name"], "Futbol");
        assert_eq!(f["stream_type"], "live");
        assert_eq!(f["stream_icon"], "http://l/2.png");
        assert_eq!(f["epg_channel_id"], "fut.es");
        assert_eq!(f["num"], 2);
        assert_eq!(f["direct_source"], "");
        assert_eq!((f["tv_archive"].as_i64(), f["tv_archive_duration"].as_i64()), (Some(1), Some(5)));
        assert_eq!(f["category_id"], cats.id_of("Deportes").to_string());
        assert_eq!(all[0]["epg_channel_id"], "jineterr.1", "sin tvg-id se usa la clave ficticia, igual que xmltv");
        assert_eq!((all[0]["tv_archive"].as_i64(), all[0]["tv_archive_duration"].as_i64()), (Some(0), Some(0)));
        assert_eq!(all[2]["tv_archive_duration"], 7, "sin días declarados, los 7 que se aplican al pedir el tramo");
        // filtro por categoría
        let dep = live_streams(&chans, &u, &cats, Some(&cats.id_of("Deportes").to_string()));
        assert_eq!(dep.as_array().unwrap().len(), 2);
        assert_eq!(dep[0]["num"], 2, "la numeración no cambia al filtrar");
        assert!(live_streams(&chans, &u, &cats, Some("12345")).as_array().unwrap().is_empty());
        assert!(live_streams(&chans, &u, &cats, Some("abc")).as_array().unwrap().is_empty());
        // grupos visibles del usuario
        let solo_cine = user(false, &["CINE"], None);
        let v = live_streams(&chans, &solo_cine, &cats, None);
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["name"], "Peli");
        assert!(live_streams(&chans, &solo_cine, &cats, Some(&cats.id_of("Deportes").to_string())).as_array().unwrap().is_empty(), "el filtro de categoría no amplía lo permitido");
        assert_eq!(live_streams(&chans, &user(true, &["Cine"], None), &cats, None).as_array().unwrap().len(), 3);
    }

    #[test]
    fn user_and_server_info_shape() {
        let u = user(false, &[], Some(1_800_000_000));
        let v = user_info_json(&u, "secreto", 1, "tv.ejemplo.com:8443", true, 1_700_000_000);
        let ui = &v["user_info"];
        assert_eq!((ui["username"].as_str(), ui["password"].as_str(), ui["auth"].as_i64()), (Some("ana"), Some("secreto"), Some(1)));
        assert_eq!((ui["status"].as_str(), ui["exp_date"].as_str(), ui["is_trial"].as_str()), (Some("Active"), Some("1800000000"), Some("0")));
        assert_eq!((ui["active_cons"].as_str(), ui["max_connections"].as_str()), (Some("1"), Some("2")));
        assert_eq!(ui["allowed_output_formats"], json!(["ts"]), "solo se anuncia lo que se sirve");
        let si = &v["server_info"];
        assert_eq!((si["url"].as_str(), si["port"].as_str(), si["https_port"].as_str(), si["server_protocol"].as_str()), (Some("tv.ejemplo.com"), Some("8443"), Some("8443"), Some("https")));
        assert_eq!((si["timezone"].as_str(), si["timestamp_now"].as_i64(), si["time_now"].as_str()), (Some("UTC"), Some(1_700_000_000), Some("2023-11-14 22:13:20")));
        // sin caducidad: exp_date nulo; sin https: https_port por defecto
        let v = user_info_json(&user(false, &[], None), "x", 0, "192.168.1.20:9192", false, 0);
        assert!(v["user_info"]["exp_date"].is_null());
        assert_eq!((v["server_info"]["port"].as_str(), v["server_info"]["https_port"].as_str(), v["server_info"]["server_protocol"].as_str()), (Some("9192"), Some("443"), Some("http")));
        // caducada: el estado lo dice
        assert_eq!(status_of(&user(false, &[], Some(10)), 11), "Expired");
        assert_eq!(auth_fail_json(), json!({ "user_info": { "auth": 0 } }));
        assert_eq!(expired_json(Some(5))["user_info"], json!({ "auth": 0, "status": "Expired", "exp_date": "5" }));
    }

    #[test]
    fn host_header_parsing() {
        assert_eq!(host_parts("192.168.1.20:9192", false), ("192.168.1.20".into(), 9192));
        assert_eq!(host_parts("tv.ejemplo.com", true), ("tv.ejemplo.com".into(), 443));
        assert_eq!(host_parts("tv.ejemplo.com", false), ("tv.ejemplo.com".into(), 80));
        assert_eq!(host_parts("[::1]:9192", false), ("::1".into(), 9192));
        assert_eq!(host_parts("[fe80::1]", true), ("fe80::1".into(), 443));
        assert_eq!(host_parts("host:abc", false), ("host:abc".into(), 80));
        assert_eq!(host_parts("localhost", false), ("localhost".into(), 80));
    }

    #[test]
    fn epg_listing_shape_and_base64() {
        let at = 1_700_000_000;
        let progs = vec![
            Prog { channel: "x".into(), start: at - 3600, stop: at - 60, title: "Pasado".into(), desc: String::new() },
            Prog { channel: "x".into(), start: at - 60, stop: at + 3600, title: "Ñandú: el noticiero".into(), desc: "Con «tildes»".into() },
            Prog { channel: "x".into(), start: at + 3600, stop: at + 7200, title: "Luego".into(), desc: "d".into() },
        ];
        let v = epg_listings(&progs, "x", at, true, 2);
        let l = v["epg_listings"].as_array().unwrap();
        assert_eq!(l.len(), 2, "respeta el límite");
        assert_eq!((l[0]["now_playing"].as_i64(), l[0]["has_archive"].as_i64()), (Some(0), Some(1)));
        assert_eq!((l[1]["now_playing"].as_i64(), l[1]["has_archive"].as_i64()), (Some(1), Some(0)));
        assert_eq!(b64_decode(l[1]["title"].as_str().unwrap()), "Ñandú: el noticiero".as_bytes());
        assert_eq!(b64_decode(l[1]["description"].as_str().unwrap()), "Con «tildes»".as_bytes());
        assert_eq!(l[0]["description"], "", "descripción vacía = base64 vacío");
        assert_eq!((l[1]["channel_id"].as_str(), l[1]["start"].as_str(), l[1]["end"].as_str()), (Some("x"), Some("2023-11-14 22:12:20"), Some("2023-11-14 23:13:20")));
        assert_eq!(l[1]["start_timestamp"], (at - 60).to_string());
        assert_eq!(epg_listings(&progs, "x", at, false, 10)["epg_listings"][0]["has_archive"], 0, "sin catch-up no hay archivo");
        assert_eq!(epg_listings(&[], "x", at, false, 4), json!({ "epg_listings": [] }));
    }

    #[test]
    fn stream_paths() {
        assert_eq!(parse_stream_file("123.ts"), Some(123));
        assert_eq!(parse_stream_file("123"), Some(123));
        for bad in ["", ".ts", "0.ts", "-1.ts", "12.m3u8", "12.ts.ts", "a.ts", "1 2.ts", "12.mp4", "99999999999999999999.ts", "+5.ts"] {
            assert_eq!(parse_stream_file(bad), None, "{bad:?}");
        }
        assert_eq!(stream_url("http://h:9192", "ana", "p@ss/w d", 42), "http://h:9192/live/ana/p%40ss%2Fw%20d/42.ts");
        // lo que se codifica al generar es lo que axum decodifica al recibir
        assert_eq!(stream_url("https://tv", "ñ", "x", 1), "https://tv/live/%C3%B1/x/1.ts");
    }

    #[test]
    fn catchup_start_parsing() {
        assert_eq!(parse_start("2026-12-07:09-30"), Some(1796635800));
        assert_eq!(parse_start("2026-12-07:09-30-15"), Some(1796635815));
        assert_eq!(parse_start("1970-01-01:00-00"), Some(0));
        for bad in ["", "2026-12-07", "2026-12-07:09", "2026-12-07:09:30", "2026-13-07:09-30", "2026-12-07:25-30", "2026-12-07:09-61", "26-12-07:09-30", "2026-12-07:9-30", "2026-12-0x:09-30", "2026-12-07:09-30-15-01"] {
            assert_eq!(parse_start(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn credential_cache_hit_expiry_clear_and_cap() {
        let c = CredCache::default();
        assert!(c.is_empty() && c.get("k", 0).is_none());
        c.put("k", 3, "hash", 1000);
        assert_eq!(c.get("k", 1000), Some((3, "hash".to_string())));
        assert_eq!(c.get("k", 1000 + CRED_TTL - 1), Some((3, "hash".to_string())), "sigue valiendo justo antes del límite");
        assert_eq!(c.get("k", 1000 + CRED_TTL), None, "caducada");
        assert!(c.is_empty(), "la caducada se retira");
        c.put("a", 1, "h", 0);
        c.put("b", 2, "h", 0);
        c.clear();
        assert!(c.get("a", 1).is_none() && c.is_empty(), "invalidación total");
        // tope: nunca más de CRED_MAX; al llenarse se retiran las caducadas y, si no hay, la más antigua
        c.put("k0", 0, "h", 1000);
        for i in 1..CRED_MAX {
            c.put(&format!("k{i}"), i as i64, "h", 1050);
        }
        assert_eq!(c.len(), CRED_MAX);
        c.put("nueva", 9, "h", 1100);
        assert_eq!(c.len(), CRED_MAX);
        assert!(c.get("k0", 1100).is_none(), "se fue la más antigua");
        assert!(c.get("nueva", 1100).is_some() && c.get("k1", 1100).is_some());
        c.put("nueva", 10, "h2", 1100);
        assert_eq!((c.len(), c.get("nueva", 1100)), (CRED_MAX, Some((10, "h2".to_string()))), "reponer una clave no desaloja otra");
        c.put("otra", 1, "h", CRED_TTL * 10);
        assert_eq!(c.len(), 1, "con todo caducado se purga");
    }

    #[test]
    fn failed_attempts_registry() {
        let mut m = HashMap::new();
        let k = attempts_key("1.2.3.4", "Ana");
        assert_eq!(k, "1.2.3.4|ana");
        for _ in 0..ATTEMPT_MAX - 1 {
            attempts_fail(&mut m, k.clone(), 100);
        }
        assert!(!attempts_blocked(&m, &k, 100));
        attempts_fail(&mut m, k.clone(), 101);
        assert!(attempts_blocked(&m, &k, 101));
        assert!(!attempts_blocked(&m, &attempts_key("9.9.9.9", "ana"), 101), "el bloqueo es por IP y usuario");
        assert!(!attempts_blocked(&m, &k, 100 + ATTEMPT_WINDOW + 1), "se levanta con el tiempo");
        attempts_fail(&mut m, k.clone(), 100 + ATTEMPT_WINDOW + 5);
        assert_eq!(m[&k].0, 1, "una ventana nueva reinicia la cuenta");
        // el registro no crece sin límite
        let mut m = HashMap::new();
        for i in 0..MAX_ATTEMPT_KEYS + 50 {
            attempts_fail(&mut m, format!("ip|{i}"), 10);
        }
        assert_eq!(m.len(), MAX_ATTEMPT_KEYS);
    }

    fn fixture() -> (Db, CredCache, Mutex<HashMap<String, (u32, i64)>>, String) {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let hash = auth::hash_password("clave-buena");
        (db, CredCache::default(), Mutex::new(HashMap::new()), hash)
    }

    #[test]
    fn authenticate_success_cache_and_invalidation() {
        let (db, cache, att, hash) = fixture();
        let id = db.create_user("ana", &hash, false, "tok").unwrap();
        let at = 1_000_000;
        let u = authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at).unwrap();
        assert_eq!(u.id, id);
        assert_eq!(cache.len(), 1, "la verificación queda en la caché");
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at + 10).unwrap().id, id, "acierto de caché");
        // los límites cambiados se notan al instante (se relee el usuario)
        db.set_user_limits(id, Some(3), None, Some(&["Cine".to_string()][..]));
        let u = authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at + 11).unwrap();
        assert_eq!((u.max_streams, u.groups), (3, vec!["Cine".to_string()]));
        // contraseña equivocada: no entra, ni aunque la buena esté en la caché
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-mala1", at).unwrap_err(), AuthErr::Invalid);
        // cambiar la contraseña invalida la entrada
        db.set_password(id, &auth::hash_password("clave-nueva"));
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at + 12).unwrap_err(), AuthErr::Invalid);
        assert!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-nueva", at + 13).is_ok());
        // borrar al usuario también
        db.delete_user(id);
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-nueva", at + 14).unwrap_err(), AuthErr::Invalid);
        // vaciar la caché obliga a verificar de nuevo
        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn authenticate_refuses_expired_and_bad_input() {
        let (db, cache, att, hash) = fixture();
        let id = db.create_user("ana", &hash, false, "tok").unwrap();
        let at = 2_000_000;
        db.set_user_limits(id, None, Some(Some(at - 1)), None);
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at).unwrap_err(), AuthErr::Expired(Some(at - 1)));
        // sigue caducada aunque la credencial esté en la caché
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at + 1).unwrap_err(), AuthErr::Expired(Some(at - 1)));
        // con la caducidad en el futuro vuelve a entrar; al llegar la fecha, otra vez fuera
        db.set_user_limits(id, None, Some(Some(at + 100)), None);
        assert!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at + 2).is_ok());
        assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", "ana", "clave-buena", at + 100).unwrap_err(), AuthErr::Expired(Some(at + 100)));
        // entradas imposibles: ni se verifican ni se anotan
        let larga = "x".repeat(300);
        for (u, p) in [("", "clave-buena"), ("a b", "clave-buena"), ("ana", ""), ("ana", "corta"), ("ana", larga.as_str())] {
            assert_eq!(authenticate(&db, &cache, &att, "1.1.1.1", u, p, at).unwrap_err(), AuthErr::Invalid);
        }
        assert!(att.lock().unwrap().is_empty());
        // una caducada con contraseña mala es simplemente incorrecta (no revela que existe)
        assert_eq!(authenticate(&db, &cache, &att, "2.2.2.2", "ana", "clave-mala1", at).unwrap_err(), AuthErr::Invalid);
    }

    #[test]
    fn authenticate_rate_limits_failures() {
        let (db, cache, att, _) = fixture();
        let at = 3_000_000;
        for _ in 0..ATTEMPT_MAX {
            assert_eq!(authenticate(&db, &cache, &att, "3.3.3.3", "fantasma", "cualquiera", at).unwrap_err(), AuthErr::Invalid);
        }
        assert_eq!(authenticate(&db, &cache, &att, "3.3.3.3", "fantasma", "cualquiera", at + 1).unwrap_err(), AuthErr::Blocked);
        assert_eq!(authenticate(&db, &cache, &att, "4.4.4.4", "fantasma", "cualquiera", at + 1).unwrap_err(), AuthErr::Invalid, "otra IP no está bloqueada");
        assert_eq!(authenticate(&db, &cache, &att, "3.3.3.3", "fantasma", "cualquiera", at + ATTEMPT_WINDOW + 1).unwrap_err(), AuthErr::Invalid, "pasada la ventana se puede volver a intentar");
    }
}
