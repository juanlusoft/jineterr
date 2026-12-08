//! Proxy compartido: un solo ffmpeg por (canal, formato) para todos los espectadores.
use crate::stream::{self, Format};
use bytes::Bytes;
use futures_util::Stream;
use std::{
    collections::{HashMap, VecDeque},
    io::Write,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::broadcast};

/// Duración de cada trozo del búfer de timeshift.
const SEG_SECS: i64 = 6;
use tokio_util::sync::CancellationToken;

const GRACE: Duration = Duration::from_secs(8);
/// Cuánto se aparta una fuente tras fallar.
const PENALTY_SECS: i64 = 90;

/// Fuente reproducible: URL (MPD si lleva clave ClearKey; si no, cualquier stream que ffmpeg lea) y cuenta M3U
/// de la que viene (`None` en las manuales).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Src {
    pub url: String,
    pub key: Option<String>,
    pub account: Option<i64>,
    /// Máximo de conexiones simultáneas de la cuenta (0 = sin límite).
    pub account_max: usize,
    /// User-Agent de la cuenta, si lo tiene.
    pub user_agent: Option<String>,
    /// Perfil de stream del canal.
    pub profile: stream::Profile,
}

/// Conexiones en uso por cuenta (una sesión = una conexión al origen, con los espectadores que tenga).
#[derive(Clone, Default)]
pub struct Slots(Arc<Mutex<HashMap<i64, usize>>>);

/// Mientras exista, ocupa un hueco de la cuenta.
pub struct SlotGuard {
    slots: Slots,
    account: i64,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut m = self.slots.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.account) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.account);
            }
        }
    }
}

impl Slots {
    /// Reserva un hueco de la cuenta si hay sitio (comprobar y contar es una sola operación: sin carreras).
    pub fn reserve(&self, account: i64, max: usize) -> Option<SlotGuard> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(account).or_insert(0);
        if max > 0 && *n >= max {
            return None;
        }
        *n += 1;
        Some(SlotGuard { slots: self.clone(), account })
    }
    pub fn used(&self, account: i64) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&account).copied().unwrap_or(0)
    }
    pub fn snapshot(&self) -> HashMap<i64, usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}
/// Sin datos durante este tiempo la sesión se da por muerta y se recrea en la siguiente petición.
const STALL: Duration = Duration::from_secs(30);
/// Margen para el primer dato de una fuente directa antes de darla por caída y probar la siguiente.
const FIRST_DATA: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct Msg {
    data: Bytes,
    /// Inicio de fragmento (`moof`): punto desde el que un MP4 recién llegado puede empezar.
    frag_start: bool,
}

#[derive(Default)]
struct Init {
    bytes: Vec<u8>,
    ready: bool,
}


struct Seg {
    start: i64,
    path: PathBuf,
    len: u64,
}

/// Búfer circular en disco del directo reciente (solo MPEG-TS).
struct TsBuf {
    dir: PathBuf,
    window: i64,
    segs: VecDeque<Seg>,
    file: Option<std::fs::File>,
    n: u64,
}

impl TsBuf {
    fn write(&mut self, d: &[u8]) {
        let t = crate::db::now();
        if self.segs.back().is_none_or(|s| t - s.start >= SEG_SECS) {
            let path = self.dir.join(format!("seg-{}.ts", self.n));
            self.n += 1;
            self.file = std::fs::File::create(&path).ok();
            self.segs.push_back(Seg { start: t, path, len: 0 });
        }
        if let (Some(f), Some(s)) = (self.file.as_mut(), self.segs.back_mut()) {
            if f.write_all(d).is_ok() {
                s.len += d.len() as u64;
            }
        }
        while self.segs.len() > 1 && self.segs.front().is_some_and(|f| f.start < t - self.window - SEG_SECS) {
            if let Some(f) = self.segs.pop_front() {
                let _ = std::fs::remove_file(f.path);
            }
        }
    }
    /// Trozos (ruta, bytes válidos) desde el que contiene el instante «ahora − back».
    fn snapshot(&self, back: i64) -> Vec<(PathBuf, u64)> {
        let target = crate::db::now() - back;
        let idx = self.segs.iter().rposition(|s| s.start <= target).unwrap_or(0);
        self.segs.iter().skip(idx).map(|s| (s.path.clone(), s.len)).collect()
    }
    fn available(&self) -> i64 {
        self.segs.front().map(|s| crate::db::now() - s.start).unwrap_or(0).min(self.window)
    }
}

pub struct Session {
    tx: broadcast::Sender<Msg>,
    init: Mutex<Init>,
    viewers: AtomicUsize,
    bytes: AtomicU64,
    started: i64,
    cancel: CancellationToken,
    fmt: Format,
    ts: Option<Mutex<TsBuf>>,
    /// URL de la fuente en uso (para penalizarla si falla).
    src: String,
    /// ¿La fuente en uso lleva ClearKey (DASH descifrado) o va directa (ffmpeg `-c copy`)?
    clearkey: bool,
    stats: Arc<stream::Stats>,
}

#[derive(Default)]
pub struct Hub {
    sessions: tokio::sync::Mutex<HashMap<(i64, Format), Arc<Session>>>,
    /// Ventana de timeshift en segundos (0 = desactivado) y carpeta de trabajo.
    ts_window: i64,
    ts_dir: PathBuf,
    /// Fuentes que han fallado hace poco: (canal, url) → hasta cuándo se evitan.
    bad: Mutex<HashMap<(i64, String), i64>>,
    /// Máximo de streams simultáneos (0 = sin límite) y los que no pasan por una sesión compartida.
    max_streams: AtomicUsize,
    extra: Arc<AtomicUsize>,
    /// Huecos ocupados por cuenta (límite de conexiones de cada lista).
    slots: Slots,
    /// Un cerrojo por (canal, formato) mientras se arranca su sesión: quien llega a la vez espera a esa
    /// sesión en lugar de lanzar otra, y los demás canales no se quedan bloqueados.
    starting: Mutex<HashMap<(i64, Format), Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(serde::Serialize, Debug)]
pub struct SessionInfo {
    pub channel: i64,
    pub format: &'static str,
    pub viewers: usize,
    pub bytes: u64,
    pub started: i64,
    /// Diagnóstico del origen: segmentos bajados, errores, refrescos del MPD, segmentos perdidos y mayor espera (ms).
    pub segments: u64,
    pub seg_errors: u64,
    pub refreshes: u64,
    pub refresh_errors: u64,
    pub skipped: u64,
    pub max_gap_ms: u64,
    pub max_fetch_ms: u64,
    pub avg_fetch_ms: u64,
    pub slow_fetches: u64,
    pub decrypt_errors: u64,
    /// true = Jineterr descifra (ffmpeg recibe vídeo en claro y no acumula memoria).
    pub native_cenc: bool,
    /// Ruta de la sesión: «clearkey» (DASH descifrado) o «directo» (ffmpeg lee la URL y remuxa).
    pub kind: &'static str,
}

/// Parte `buf` en cajas MP4 completas; devuelve (caja, es_moof).
pub fn split_boxes(buf: &mut Vec<u8>) -> Vec<(Vec<u8>, [u8; 4])> {
    let mut out = Vec::new();
    loop {
        if buf.len() < 8 {
            break;
        }
        let size = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if size < 8 {
            buf.clear(); // flujo corrupto: se descarta
            break;
        }
        if buf.len() < size {
            break;
        }
        let ty = [buf[4], buf[5], buf[6], buf[7]];
        out.push((buf.drain(..size).collect(), ty));
    }
    out
}

/// Devuelve los paquetes TS completos (múltiplos de 188 bytes) y deja el resto en `buf`.
pub fn take_ts(buf: &mut Vec<u8>) -> Vec<u8> {
    let n = buf.len() / 188 * 188;
    buf.drain(..n).collect()
}

fn publish(sess: &Session, data: Vec<u8>, ty: Option<[u8; 4]>) {
    let mut init = sess.init.lock().unwrap();
    let mut frag_start = false;
    if let Some(t) = ty {
        match &t {
            b"ftyp" | b"moov" if !init.ready => init.bytes.extend_from_slice(&data),
            b"moof" => {
                frag_start = true;
                init.ready = true;
            }
            _ => {}
        }
    }
    if let Some(ts) = &sess.ts {
        ts.lock().unwrap().write(&data);
    }
    sess.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
    let _ = sess.tx.send(Msg { data: Bytes::from(data), frag_start });
}

/// Publica lo completo que haya en `buf` (paquetes TS o cajas MP4) y deja el resto.
fn emit(sess: &Session, buf: &mut Vec<u8>) {
    match sess.fmt {
        Format::Ts => {
            let d = take_ts(buf);
            if !d.is_empty() {
                publish(sess, d, None);
            }
        }
        Format::Mp4 => {
            for (b, ty) in split_boxes(buf) {
                publish(sess, b, Some(ty));
            }
        }
    }
}

/// Espera el primer dato de una fuente directa: ffmpeg arranca aunque la URL no responda, y sin esto el
/// failover no podría pasar a la siguiente fuente al abrir el canal.
async fn first_bytes(run: &mut stream::Running) -> Result<Vec<u8>, String> {
    let out = run.child.stdout.as_mut().ok_or("ffmpeg sin salida")?;
    let mut buf = vec![0u8; 64 * 1024];
    match tokio::time::timeout(FIRST_DATA, out.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => {
            buf.truncate(n);
            Ok(buf)
        }
        Ok(_) => Err("el origen no envió datos".into()),
        Err(_) => Err(format!("el origen no envió datos en {} s", FIRST_DATA.as_secs())),
    }
}

async fn pump(hub: Arc<Hub>, key: (i64, Format), sess: Arc<Session>, mut run: stream::Running, first: Vec<u8>, slot: Option<SlotGuard>) {
    let mut out = run.child.stdout.take().unwrap();
    let mut buf = first;
    emit(&sess, &mut buf);
    let mut chunk = vec![0u8; 64 * 1024];
    let mut last_data = std::time::Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut failed = false;
    loop {
        tokio::select! {
            _ = sess.cancel.cancelled() => break,
            _ = tick.tick() => if last_data.elapsed() > STALL { eprintln!("[hub] canal {} sin datos {}s: se cierra la sesión", key.0, STALL.as_secs()); failed = true; break },
            r = out.read(&mut chunk) => match r {
                Ok(0) | Err(_) => { failed = sess.bytes.load(Ordering::Relaxed) == 0 || crate::db::now() - sess.started < 20; break }
                Ok(n) => {
                    last_data = std::time::Instant::now();
                    buf.extend_from_slice(&chunk[..n]);
                    emit(&sess, &mut buf);
                }
            }
        }
    }
    if failed {
        hub.penalize(key.0, &sess.src);
    }
    sess.cancel.cancel();
    let mut map = hub.sessions.lock().await;
    if map.get(&key).is_some_and(|s| Arc::ptr_eq(s, &sess)) {
        map.remove(&key);
    }
    if let Some(ts) = &sess.ts {
        let _ = std::fs::remove_dir_all(&ts.lock().unwrap().dir);
    }
    drop(run); // mata ffmpeg y borra los FIFO
    drop(slot); // la conexión con el origen ya está cerrada: el hueco de la cuenta queda libre
}

/// Mientras exista, cuenta como un stream en uso.
pub struct ExtraGuard(Arc<AtomicUsize>);

impl Drop for ExtraGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct SubGuard(Arc<Session>);

impl Drop for SubGuard {
    fn drop(&mut self) {
        if self.0.viewers.fetch_sub(1, Ordering::SeqCst) == 1 {
            let s = self.0.clone();
            tokio::spawn(async move {
                tokio::time::sleep(GRACE).await;
                if s.viewers.load(Ordering::SeqCst) == 0 {
                    s.cancel.cancel();
                }
            });
        }
    }
}

enum Phase {
    /// Reproduce primero los trozos guardados y luego pasa al directo.
    Files { queue: VecDeque<(PathBuf, u64)>, cur: Option<(tokio::fs::File, u64)> },
    Live,
}

struct St {
    rx: broadcast::Receiver<Msg>,
    prefix: Option<Bytes>,
    need_frag: bool,
    phase: Phase,
    _guard: SubGuard,
}

impl Hub {
    pub async fn stats(&self) -> Vec<SessionInfo> {
        let mut v: Vec<_> = self
            .sessions
            .lock()
            .await
            .iter()
            .map(|((c, f), s)| SessionInfo {
                channel: *c,
                format: if *f == Format::Ts { "ts" } else { "mp4" },
                viewers: s.viewers.load(Ordering::SeqCst),
                bytes: s.bytes.load(Ordering::Relaxed),
                started: s.started,
                segments: s.stats.segments.load(Ordering::Relaxed),
                seg_errors: s.stats.seg_errors.load(Ordering::Relaxed),
                refreshes: s.stats.refreshes.load(Ordering::Relaxed),
                refresh_errors: s.stats.refresh_errors.load(Ordering::Relaxed),
                skipped: s.stats.skipped.load(Ordering::Relaxed),
                max_gap_ms: s.stats.max_gap_ms.load(Ordering::Relaxed),
                max_fetch_ms: s.stats.max_fetch_ms.load(Ordering::Relaxed),
                avg_fetch_ms: s.stats.sum_fetch_ms.load(Ordering::Relaxed) / s.stats.segments.load(Ordering::Relaxed).max(1),
                slow_fetches: s.stats.slow_fetches.load(Ordering::Relaxed),
                decrypt_errors: s.stats.decrypt_errors.load(Ordering::Relaxed),
                native_cenc: s.stats.native_cenc.load(Ordering::Relaxed),
                kind: if s.clearkey { "clearkey" } else { "directo" },
            })
            .collect();
        v.sort_by_key(|i| (i.channel, i.format));
        v
    }

    /// Se une a la sesión del canal (creándola si hace falta) y devuelve el flujo de bytes.
    pub fn new(timeshift_minutes: i64, dir: PathBuf) -> Hub {
        let _ = std::fs::remove_dir_all(&dir);
        Hub { sessions: Default::default(), ts_window: timeshift_minutes.max(0) * 60, ts_dir: dir, bad: Default::default(), max_streams: AtomicUsize::new(0), extra: Default::default(), slots: Default::default(), starting: Default::default() }
    }

    /// Conexiones en uso por cuenta.
    pub fn account_usage(&self) -> HashMap<i64, usize> {
        self.slots.snapshot()
    }

    pub fn set_max(&self, n: usize) {
        self.max_streams.store(n, Ordering::Relaxed);
    }

    pub fn max(&self) -> usize {
        self.max_streams.load(Ordering::Relaxed)
    }

    /// Streams en curso: sesiones compartidas (un ffmpeg por canal y formato) más los de un solo espectador.
    pub async fn active(&self) -> usize {
        self.sessions.lock().await.len() + self.extra.load(Ordering::Relaxed)
    }

    /// Reserva un hueco para un stream individual (catch-up, grabación o timeshift en navegador).
    pub async fn acquire_extra(&self) -> Result<ExtraGuard, String> {
        let max = self.max();
        if max > 0 && self.active().await >= max {
            return Err(format!("límite de {max} streams simultáneos alcanzado"));
        }
        self.extra.fetch_add(1, Ordering::Relaxed);
        Ok(ExtraGuard(self.extra.clone()))
    }

    pub fn timeshift_window(&self) -> i64 {
        self.ts_window
    }

    /// Segundos de directo guardados para el canal (0 si no hay sesión o está desactivado).
    pub async fn timeshift_available(&self, channel: i64) -> i64 {
        match self.sessions.lock().await.get(&(channel, Format::Ts)) {
            Some(s) => s.ts.as_ref().map(|t| t.lock().unwrap().available()).unwrap_or(0),
            None => 0,
        }
    }

    pub async fn subscribe(
        self: &Arc<Self>,
        channel: i64,
        sources: &[Src],
        fmt: Format,
    ) -> Result<impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static + use<>, String> {
        self.subscribe_back(channel, sources, fmt, None).await
    }

    /// Como `subscribe`, pero con `back` empieza esa cantidad de segundos atrás (solo TS con timeshift).
    pub async fn subscribe_back(
        self: &Arc<Self>,
        channel: i64,
        sources: &[Src],
        fmt: Format,
        back: Option<i64>,
    ) -> Result<impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static + use<>, String> {
        let k = (channel, fmt);
        if let Some(s) = self.live(&k).await {
            return Ok(Self::into_stream(Self::join(&s, back)));
        }
        let gate = self.starting.lock().unwrap().entry(k).or_default().clone();
        let res = {
            let _starting = gate.lock().await;
            self.open_session(k, sources, back).await
        };
        self.starting.lock().unwrap().remove(&k);
        res.map(Self::into_stream)
    }

    /// Sesión en marcha del canal y formato, si la hay.
    async fn live(&self, k: &(i64, Format)) -> Option<Arc<Session>> {
        self.sessions.lock().await.get(k).filter(|s| !s.cancel.is_cancelled()).cloned()
    }

    /// Arranca la sesión (o se une a la que otro acaba de arrancar). El cerrojo global de sesiones solo se
    /// toma para consultar e insertar, nunca mientras se descarga el MPD: una fuente lenta no frena al resto.
    async fn open_session(self: &Arc<Self>, k: (i64, Format), sources: &[Src], back: Option<i64>) -> Result<St, String> {
        if let Some(s) = self.live(&k).await {
            return Ok(Self::join(&s, back));
        }
        let (channel, fmt) = k;
        let limit = |n: usize| {
            let max = self.max();
            (max > 0 && n + self.extra.load(Ordering::Relaxed) >= max).then(|| format!("límite de {max} streams simultáneos alcanzado"))
        };
        if let Some(e) = limit(self.sessions.lock().await.len()) {
            return Err(e);
        }
        let (run, used, clearkey, first, slot) = self.start_first(channel, sources, fmt).await?;
        let mut map = self.sessions.lock().await;
        // Mientras se arrancaba pudieron abrirse otros canales: se vuelve a comprobar el límite.
        if let Some(e) = limit(map.len()) {
            return Err(e);
        }
        let (tx, _) = broadcast::channel(256);
        let s = Arc::new(Session {
            tx,
            init: Mutex::new(Init::default()),
            viewers: AtomicUsize::new(0),
            bytes: AtomicU64::new(0),
            started: crate::db::now(),
            cancel: CancellationToken::new(),
            fmt,
            ts: (self.ts_window > 0 && fmt == Format::Ts).then(|| {
                let dir = self.ts_dir.join(format!("{channel}-{}", crate::db::now()));
                let _ = std::fs::create_dir_all(&dir);
                Mutex::new(TsBuf { dir, window: self.ts_window, segs: VecDeque::new(), file: None, n: 0 })
            }),
            src: used,
            clearkey,
            stats: run.stats.clone(),
        });
        map.insert(k, s.clone());
        drop(map);
        // El primer espectador se suscribe antes de que empiece a leerse ffmpeg.
        let st = Self::join(&s, back);
        tokio::spawn(pump(self.clone(), k, s.clone(), run, first, slot));
        Ok(st)
    }

    /// Prueba las fuentes por orden (las penalizadas, al final) y arranca la primera que responde.
    /// Devuelve también los primeros bytes ya leídos de una fuente directa (vacío con ClearKey).
    /// Las fuentes de una cuenta que ya está en su límite de conexiones se saltan sin penalizarlas; el hueco
    /// se reserva antes de arrancar ffmpeg y se libera si la fuente falla.
    async fn start_first(&self, channel: i64, sources: &[Src], fmt: Format) -> Result<(stream::Running, String, bool, Vec<u8>, Option<SlotGuard>), String> {
        let now = crate::db::now();
        let (ok, bad): (Vec<&Src>, Vec<&Src>) = {
            let b = self.bad.lock().unwrap();
            sources.iter().partition(|s| b.get(&(channel, s.url.clone())).is_none_or(|until| *until <= now))
        };
        let mut last = String::from("el canal no tiene fuentes");
        let (mut tried, mut limited) = (0usize, 0usize);
        for s in ok.into_iter().chain(bad) {
            let slot = match s.account {
                Some(a) if s.account_max > 0 => match self.slots.reserve(a, s.account_max) {
                    Some(g) => Some(g),
                    None => {
                        eprintln!("[hub] canal {channel}: la cuenta {a} está en su límite de {} conexiones; se prueba la siguiente fuente", s.account_max);
                        limited += 1;
                        continue;
                    }
                },
                _ => None,
            };
            tried += 1;
            let opts = stream::Opts { user_agent: s.user_agent.clone(), profile: s.profile };
            let res = match stream::start_with(&s.url, s.key.as_deref(), Stdio::piped(), fmt, &opts).await {
                Ok(mut run) if s.key.is_none() => first_bytes(&mut run).await.map(|b| (run, b)),
                Ok(run) => Ok((run, Vec::new())),
                Err(e) => Err(e),
            };
            match res {
                Ok((run, first)) => return Ok((run, s.url.clone(), s.key.is_some(), first, slot)),
                Err(e) => {
                    eprintln!("[hub] canal {channel}: la fuente falla ({e}); se prueba la siguiente");
                    self.penalize(channel, &s.url);
                    last = e;
                }
            }
        }
        if tried == 0 && limited > 0 {
            return Err("límite de conexiones de la cuenta alcanzado: todas las fuentes del canal están en su máximo".into());
        }
        Err(last)
    }

    pub fn penalize(&self, channel: i64, url: &str) {
        let at = crate::db::now();
        let prev = self.bad.lock().unwrap().insert((channel, url.to_string()), at + PENALTY_SECS);
        // Webhook solo la primera vez que se aparta (una fuente que sigue fallando no genera un aviso por intento).
        if prev.is_none_or(|until| until <= at) {
            crate::webhooks::emit("source.failover", crate::webhooks::failover_data(channel, url));
        }
    }

    /// Apagado: cancela todas las sesiones (ffmpeg se mata, los FIFO y las carpetas de timeshift se borran) y espera
    /// hasta `wait` a que se vayan. Los espectadores ven el final del flujo.
    pub async fn shutdown(&self, wait: Duration) {
        let all: Vec<Arc<Session>> = self.sessions.lock().await.values().cloned().collect();
        for s in &all {
            s.cancel.cancel();
        }
        drop(all);
        let t0 = std::time::Instant::now();
        while t0.elapsed() < wait && !self.sessions.lock().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Margen para que cada `pump` suelte su ffmpeg (kill_on_drop) tras salir del mapa.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = std::fs::remove_dir_all(&self.ts_dir);
    }

    fn join(s: &Arc<Session>, back: Option<i64>) -> St {
        s.viewers.fetch_add(1, Ordering::SeqCst);
        let guard = SubGuard(s.clone());
        // Bajo el cerrojo de `init` nada se publica: la suscripción y la lectura son coherentes.
        let init = s.init.lock().unwrap();
        let rx = s.tx.subscribe();
        let (prefix, need_frag) = match s.fmt {
            Format::Ts => (None, false),
            Format::Mp4 if init.ready => (Some(Bytes::from(init.bytes.clone())), true),
            Format::Mp4 if init.bytes.is_empty() => (None, false),
            Format::Mp4 => (Some(Bytes::from(init.bytes.clone())), false),
        };
        let phase = match (back, &s.ts) {
            (Some(b), Some(ts)) if b > 0 => Phase::Files { queue: ts.lock().unwrap().snapshot(b).into(), cur: None },
            _ => Phase::Live,
        };
        St { rx, prefix, need_frag, phase, _guard: guard }
    }

    fn into_stream(st: St) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
        futures_util::stream::unfold(st, |mut st| async move {
            if let Some(p) = st.prefix.take() {
                return Some((Ok(p), st));
            }
            // Fase 1: trozos guardados (timeshift) hasta alcanzar el directo.
            loop {
                let Phase::Files { queue, cur } = &mut st.phase else { break };
                if cur.is_none() {
                    match queue.pop_front() {
                        Some((p, len)) => {
                            if let Ok(f) = tokio::fs::File::open(&p).await {
                                *cur = Some((f, len));
                            }
                            continue;
                        }
                        None => {
                            st.phase = Phase::Live;
                            break;
                        }
                    }
                }
                let (f, rem) = cur.as_mut().unwrap();
                if *rem == 0 {
                    *cur = None;
                    continue;
                }
                let mut buf = vec![0u8; (*rem).min(64 * 1024) as usize];
                match f.read(&mut buf).await {
                    Ok(k) if k > 0 => {
                        *rem -= k as u64;
                        buf.truncate(k);
                        return Some((Ok(Bytes::from(buf)), st));
                    }
                    _ => *cur = None,
                }
            }
            // Fase 2: directo. La sesión guarda su propio emisor, así que el canal no se cierra solo cuando
            // ffmpeg muere: hay que mirar también la cancelación o el cliente se quedaría colgado sin datos.
            let cancel = st._guard.0.cancel.clone();
            loop {
                let next = tokio::select! {
                    biased;
                    r = st.rx.recv() => r,
                    _ = cancel.cancelled() => return None,
                };
                match next {
                    Ok(m) => {
                        if st.need_frag {
                            if !m.frag_start {
                                continue;
                            }
                            st.need_frag = false;
                        }
                        return Some((Ok(m.data), st));
                    }
                    // Cliente demasiado lento o sesión cerrada: se corta la conexión.
                    Err(_) => return None,
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bx(ty: &[u8; 4], n: usize) -> Vec<u8> {
        let mut v = ((n + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend(std::iter::repeat_n(7u8, n));
        v
    }
    #[test]
    fn boxes_split_across_reads() {
        let mut all = bx(b"ftyp", 4);
        all.extend(bx(b"moof", 10));
        all.extend(bx(b"mdat", 100));
        let mut buf = Vec::new();
        let mut got = Vec::new();
        for ch in all.chunks(13) {
            buf.extend_from_slice(ch);
            got.extend(split_boxes(&mut buf));
        }
        assert!(buf.is_empty());
        assert_eq!(got.iter().map(|(_, t)| *t).collect::<Vec<_>>(), [*b"ftyp", *b"moof", *b"mdat"]);
        assert_eq!(got[2].0.len(), 108);
    }
    #[test]
    fn corrupt_box_is_dropped() {
        let mut buf = vec![0, 0, 0, 3, b'x', b'x', b'x', b'x', 1];
        assert!(split_boxes(&mut buf).is_empty());
        assert!(buf.is_empty());
    }
    fn src(url: &str, account: Option<i64>, max: usize) -> Src {
        Src { url: url.into(), account, account_max: max, ..Default::default() }
    }
    #[test]
    fn slots_count_per_account() {
        let s = Slots::default();
        let a = s.reserve(1, 2).unwrap();
        let _b = s.reserve(1, 2).unwrap();
        assert!(s.reserve(1, 2).is_none(), "tercera conexión: sobre el límite");
        assert!(s.reserve(2, 2).is_some(), "otra cuenta no se ve afectada");
        assert_eq!(s.used(1), 2);
        drop(a);
        assert_eq!(s.used(1), 1);
        assert!(s.reserve(1, 2).is_some());
        assert!(s.reserve(3, 0).is_some() && s.reserve(3, 0).is_some(), "0 = sin límite");
    }
    #[test]
    fn slots_no_race() {
        let s = Slots::default();
        let got: Vec<_> = (0..16)
            .map(|_| {
                let s = s.clone();
                std::thread::spawn(move || s.reserve(7, 3))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|h| h.join().unwrap())
            .collect();
        assert_eq!(got.len(), 3, "con 16 intentos a la vez solo caben 3");
        assert_eq!(s.used(7), 3);
        drop(got);
        assert_eq!(s.used(7), 0);
        assert!(s.snapshot().is_empty());
    }
    fn hub() -> Arc<Hub> {
        let dir = std::env::temp_dir().join(format!("jineterr-hubtest-{}-{:?}", std::process::id(), std::thread::current().id()));
        Arc::new(Hub::new(0, dir))
    }
    #[tokio::test]
    async fn start_first_skips_account_at_limit_without_penalty() {
        let h = hub();
        let _held = h.slots.reserve(1, 1).unwrap();
        // Solo hay una fuente y su cuenta está llena: error «límite» y la fuente no se penaliza.
        let e = h.start_first(5, &[src("http://a/1", Some(1), 1)], Format::Ts).await.err().unwrap();
        assert!(e.starts_with("límite"), "{e}");
        assert!(h.bad.lock().unwrap().is_empty());
        // La primera está llena, la segunda (de otra cuenta, aquí con un esquema que ffmpeg no abre) se prueba:
        // el error ya no es el del límite, y solo la segunda queda penalizada.
        let e = h.start_first(5, &[src("http://a/1", Some(1), 1), src("file:///x", Some(2), 1)], Format::Ts).await.err().unwrap();
        assert!(!e.starts_with("límite"), "{e}");
        let bad = h.bad.lock().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(bad, vec![(5, "file:///x".to_string())]);
        // El hueco reservado para la fuente que falló se liberó; el de la cuenta llena sigue ocupado.
        assert_eq!((h.slots.used(1), h.slots.used(2)), (1, 0));
    }
    #[tokio::test]
    async fn start_first_without_limit_ignores_slots() {
        let h = hub();
        let e = h.start_first(1, &[src("file:///x", Some(1), 0)], Format::Ts).await.err().unwrap();
        assert!(!e.starts_with("límite"));
        assert_eq!(h.slots.used(1), 0, "sin límite no se reserva nada");
        assert!(h.start_first(1, &[], Format::Ts).await.err().unwrap().contains("no tiene fuentes"));
    }
    #[test]
    fn ts_alignment() {
        let mut buf = vec![0x47; 400];
        assert_eq!(take_ts(&mut buf).len(), 376);
        assert_eq!(buf.len(), 24);
    }
}
