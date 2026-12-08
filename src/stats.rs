//! Quién ve qué: registro de espectadores en vivo (usuario, IP, cliente, bytes enviados, bitrate),
//! límite de streams por usuario e historial al desconectarse.
use crate::db::{Db, NewHistory, now};
use bytes::Bytes;
use futures_util::Stream;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

/// Ventana (segundos) sobre la que se mide el bitrate de salida.
pub const RATE_WINDOW: i64 = 10;
/// Longitud máxima del User-Agent que se guarda.
pub const MAX_UA: usize = 200;

/// Quién abre el stream.
#[derive(Clone, Debug)]
pub struct Who {
    pub user_id: i64,
    pub user: String,
    pub ip: String,
    pub client: String,
    /// Cómo se autenticó: «sesión web», «token API» o «HDHomeRun abierto».
    pub via: &'static str,
}

impl Who {
    /// `user_id` 0 es el cliente HDHomeRun sin cuenta (Plex y similares).
    pub fn new(user_id: i64, username: &str, via: &'static str, ip: std::net::IpAddr, ua: Option<&str>) -> Who {
        let user = if user_id == 0 { "HDHomeRun (abierto)".to_string() } else { username.to_string() };
        Who { user_id, user, ip: ip.to_string(), client: clean_ua(ua), via }
    }
}

/// User-Agent recortado a `MAX_UA` caracteres y sin caracteres de control; vacío si no hay.
pub fn clean_ua(ua: Option<&str>) -> String {
    ua.unwrap_or("").chars().filter(|c| !c.is_control()).take(MAX_UA).collect()
}

struct Rec {
    who: Who,
    channel: i64,
    channel_name: String,
    /// Formato de la sesión del hub a la que pertenece: «ts» o «mp4».
    fmt: &'static str,
    /// «live», «timeshift» o «catchup».
    kind: &'static str,
    started: i64,
    bytes: AtomicU64,
    last_sample: AtomicI64,
    samples: Mutex<VecDeque<(i64, u64)>>,
}

/// Bits por segundo enviados en la ventana: de la muestra más antigua que quepa en ella hasta ahora.
pub fn rate_bps(samples: &VecDeque<(i64, u64)>, at: i64, total: u64) -> u64 {
    let from = at - RATE_WINDOW;
    match samples.iter().find(|(t, _)| *t >= from) {
        Some((t, b)) => total.saturating_sub(*b) * 8 / ((at - t).max(1) as u64),
        None => 0,
    }
}

impl Rec {
    /// Avisa a los webhooks (`stream.start` con el primer dato, `stream.stop` al soltarse con bytes y segundos).
    fn event(&self, name: &str, stop: Option<(u64, i64)>) {
        let i = crate::webhooks::StreamInfo {
            user: &self.who.user,
            user_id: self.who.user_id,
            channel: self.channel,
            channel_name: &self.channel_name,
            ip: &self.who.ip,
            client: &self.who.client,
            kind: self.kind,
            format: self.fmt,
        };
        crate::webhooks::emit(name, crate::webhooks::stream_data(&i, stop));
    }

    fn add(&self, n: usize) {
        let before = self.bytes.fetch_add(n as u64, Ordering::Relaxed);
        if before == 0 && n > 0 {
            self.event("stream.start", None);
        }
        let t = now();
        // Una muestra por segundo como mucho: no se toma el cerrojo en cada trozo.
        if self.last_sample.swap(t, Ordering::Relaxed) != t {
            let mut s = self.samples.lock().unwrap_or_else(|e| e.into_inner());
            s.push_back((t, before));
            while s.front().is_some_and(|(x, _)| *x < t - RATE_WINDOW) {
                s.pop_front();
            }
        }
    }

    fn info(&self, at: i64) -> WatcherInfo {
        let total = self.bytes.load(Ordering::Relaxed);
        let bitrate_bps = rate_bps(&self.samples.lock().unwrap_or_else(|e| e.into_inner()), at, total);
        WatcherInfo {
            user: self.who.user.clone(),
            user_id: self.who.user_id,
            ip: self.who.ip.clone(),
            client: self.who.client.clone(),
            via: self.who.via,
            channel: self.channel,
            channel_name: self.channel_name.clone(),
            format: self.fmt,
            kind: self.kind,
            since: self.started,
            bytes: total,
            bitrate_bps,
        }
    }
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct WatcherInfo {
    pub user: String,
    pub user_id: i64,
    pub ip: String,
    pub client: String,
    pub via: &'static str,
    pub channel: i64,
    pub channel_name: String,
    pub format: &'static str,
    pub kind: &'static str,
    pub since: i64,
    pub bytes: u64,
    pub bitrate_bps: u64,
}

pub struct Watchers {
    db: Arc<Db>,
    inner: Mutex<HashMap<u64, Arc<Rec>>>,
    next: AtomicU64,
}

impl Watchers {
    pub fn new(db: Arc<Db>) -> Arc<Watchers> {
        Arc::new(Watchers { db, inner: Mutex::new(HashMap::new()), next: AtomicU64::new(1) })
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Rec>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reserva un hueco de espectador. Con `max > 0` (y un usuario real) falla con un mensaje que empieza por
    /// «límite» si ese usuario ya tiene `max` streams abiertos. El hueco se libera al soltar la guarda.
    pub fn enter(self: &Arc<Self>, who: Who, channel: i64, channel_name: &str, fmt: &'static str, kind: &'static str, max: i64) -> Result<WatchGuard, String> {
        let mut m = self.map();
        if max > 0 && who.user_id > 0 {
            let open = m.values().filter(|r| r.who.user_id == who.user_id).count() as i64;
            if open >= max {
                return Err(format!("límite de {max} streams simultáneos para el usuario «{}» alcanzado", who.user));
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let rec = Arc::new(Rec {
            who,
            channel,
            channel_name: channel_name.to_string(),
            fmt,
            kind,
            started: now(),
            bytes: AtomicU64::new(0),
            last_sample: AtomicI64::new(0),
            samples: Mutex::new(VecDeque::new()),
        });
        m.insert(id, rec.clone());
        Ok(WatchGuard { id, rec, reg: self.clone() })
    }

    /// Espectadores abiertos ahora, por orden de llegada.
    pub fn snapshot(&self) -> Vec<WatcherInfo> {
        let at = now();
        let mut v: Vec<(u64, WatcherInfo)> = self.map().iter().map(|(id, r)| (*id, r.info(at))).collect();
        v.sort_by_key(|(id, _)| *id);
        v.into_iter().map(|(_, w)| w).collect()
    }

    /// Streams abiertos por ese usuario.
    pub fn open_for(&self, user_id: i64) -> usize {
        self.map().values().filter(|r| r.who.user_id == user_id).count()
    }
}

/// Mientras exista, el espectador cuenta; al soltarla se libera el hueco y se guarda en el historial.
pub struct WatchGuard {
    id: u64,
    rec: Arc<Rec>,
    reg: Arc<Watchers>,
}

impl WatchGuard {
    pub fn add(&self, n: usize) {
        self.rec.add(n);
    }
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.reg.map().remove(&self.id);
        let bytes = self.rec.bytes.load(Ordering::Relaxed);
        // Un intento que no llegó a recibir datos (canal caído, límite del hub) no es una visualización.
        if bytes == 0 {
            return;
        }
        let r = &self.rec;
        r.event("stream.stop", Some((bytes, now() - r.started)));
        self.reg.db.add_history(&NewHistory {
            username: r.who.user.clone(),
            user_id: r.who.user_id,
            channel_id: r.channel,
            channel_name: r.channel_name.clone(),
            kind: r.kind.to_string(),
            ip: r.who.ip.clone(),
            client: r.who.client.clone(),
            started_at: r.started,
            ended_at: now(),
            bytes: bytes as i64,
        });
    }
}

type Inner = Pin<Box<dyn Stream<Item = Result<Bytes, io::Error>> + Send>>;

/// Envuelve el cuerpo de una respuesta: cuenta los bytes enviados y mantiene la guarda hasta que el cliente
/// se desconecta (al soltarse el cuerpo).
pub struct Tracked {
    inner: Inner,
    guard: WatchGuard,
}

impl Tracked {
    pub fn new<S>(s: S, guard: WatchGuard) -> Tracked
    where
        S: Stream<Item = Result<Bytes, io::Error>> + Send + 'static,
    {
        Tracked { inner: Box::pin(s), guard }
    }
}

impl Stream for Tracked {
    type Item = Result<Bytes, io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let p = this.inner.as_mut().poll_next(cx);
        if let Poll::Ready(Some(Ok(b))) = &p {
            this.guard.add(b.len());
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use std::path::Path;

    fn reg() -> (Arc<Db>, Arc<Watchers>) {
        let db = Arc::new(Db::open(Path::new(":memory:")).unwrap());
        (db.clone(), Watchers::new(db))
    }

    fn who(id: i64, name: &str) -> Who {
        Who::new(id, name, "token API", "10.0.0.5".parse().unwrap(), Some("VLC/3.0"))
    }

    #[test]
    fn per_user_limit_counts_and_releases() {
        let (_db, w) = reg();
        let a1 = w.enter(who(1, "ana"), 10, "La 1", "ts", "live", 2).unwrap();
        let _a2 = w.enter(who(1, "ana"), 11, "La 2", "ts", "timeshift", 2).unwrap();
        let e = w.enter(who(1, "ana"), 12, "La 3", "ts", "catchup", 2).err().unwrap();
        assert!(e.starts_with("límite"), "{e}");
        // otro usuario no se ve afectado; sin límite (0) tampoco hay tope
        let _b = w.enter(who(2, "luis"), 10, "La 1", "ts", "live", 2).unwrap();
        let _libres: Vec<WatchGuard> = (0..5).map(|i| w.enter(who(3, "libre"), i, "x", "ts", "live", 0).unwrap()).collect();
        assert_eq!(w.open_for(1), 2);
        // al soltar la guarda se libera el hueco
        drop(a1);
        assert_eq!(w.open_for(1), 1);
        assert!(w.enter(who(1, "ana"), 12, "La 3", "ts", "catchup", 2).is_ok());
    }

    #[test]
    fn hdhr_client_has_no_limit_and_a_label() {
        let (_db, w) = reg();
        let h = Who::new(0, "hdhr", "HDHomeRun abierto", "192.168.1.9".parse().unwrap(), None);
        assert_eq!((h.user.as_str(), h.client.as_str()), ("HDHomeRun (abierto)", ""));
        let _g1 = w.enter(h.clone(), 1, "c", "ts", "live", 1).unwrap();
        let _g2 = w.enter(h, 1, "c", "ts", "live", 1).unwrap();
    }

    #[test]
    fn user_agent_is_cleaned() {
        let long = "a".repeat(500);
        assert_eq!(clean_ua(Some(&long)).chars().count(), MAX_UA);
        assert_eq!(clean_ua(Some("Mozilla\r\n<b>x</b>")), "Mozilla<b>x</b>");
        assert_eq!(clean_ua(None), "");
        let multi = "ñ".repeat(300);
        assert_eq!(clean_ua(Some(&multi)).chars().count(), MAX_UA, "se recorta por caracteres, sin partir UTF-8");
    }

    #[test]
    fn bitrate_over_window() {
        let mut s: VecDeque<(i64, u64)> = VecDeque::new();
        assert_eq!(rate_bps(&s, 100, 0), 0);
        s.push_back((90, 0));
        s.push_back((95, 500_000));
        // 10 s desde la muestra más antigua de la ventana: 1 MB en 10 s = 800 kb/s
        assert_eq!(rate_bps(&s, 100, 1_000_000), 800_000);
        // sin muestras dentro de la ventana (nadie lee): 0
        assert_eq!(rate_bps(&s, 200, 1_000_000), 0);
        // la muestra de hace 11 s ya no cuenta
        assert_eq!(rate_bps(&s, 101, 1_000_000), (1_000_000 - 500_000) * 8 / 6);
    }

    #[tokio::test]
    async fn tracked_stream_counts_bytes_and_writes_history() {
        let (db, w) = reg();
        let g = w.enter(who(7, "ana"), 42, "Canal 42", "ts", "live", 0).unwrap();
        let chunks: Vec<Result<Bytes, io::Error>> = vec![Ok(Bytes::from(vec![0u8; 1000])), Ok(Bytes::from(vec![0u8; 500]))];
        let mut t = Tracked::new(futures_util::stream::iter(chunks), g);
        assert_eq!(w.snapshot().len(), 1);
        while t.next().await.is_some() {}
        let s = w.snapshot();
        assert_eq!((s[0].bytes, s[0].user.as_str(), s[0].ip.as_str(), s[0].client.as_str(), s[0].channel), (1500, "ana", "10.0.0.5", "VLC/3.0", 42));
        assert_eq!(db.history_count(), 0, "mientras mira no hay fila de historial");
        drop(t); // el cliente se desconecta
        assert!(w.snapshot().is_empty());
        let h = db.history(10, None, None);
        assert_eq!(h.len(), 1);
        assert_eq!((h[0].user.as_str(), h[0].channel.as_str(), h[0].bytes, h[0].kind.as_str()), ("ana", "Canal 42", 1500, "live"));
    }

    #[test]
    fn attempt_without_data_is_not_history() {
        let (db, w) = reg();
        drop(w.enter(who(1, "ana"), 1, "c", "ts", "live", 0).unwrap());
        assert_eq!(db.history_count(), 0);
    }
}
