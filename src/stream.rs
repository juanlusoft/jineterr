//! Descarga los segmentos DASH, los pasa por ffmpeg (descifrado CENC) y entrega MPEG-TS.
use crate::mpd::{Streams, Track, parse_mpd, segment_url};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use tokio_util::sync::{CancellationToken, DropGuard};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/137.0.0.0 Safari/537.36";

pub fn client() -> reqwest::Client {
    reqwest::Client::builder().user_agent(UA).timeout(Duration::from_secs(15)).build().unwrap()
}

pub fn client_long() -> reqwest::Client {
    reqwest::Client::builder().user_agent(UA).timeout(Duration::from_secs(180)).build().unwrap()
}

/// Contadores de diagnóstico de una sesión (para detectar microcortes).
#[derive(Default, Debug)]
pub struct Stats {
    pub segments: AtomicU64,
    pub seg_errors: AtomicU64,
    pub refreshes: AtomicU64,
    pub refresh_errors: AtomicU64,
    /// Segmentos que se perdieron porque salieron de la ventana del directo (corte real).
    pub skipped: AtomicU64,
    /// Mayor espera entre dos segmentos consecutivos escritos, en ms.
    pub max_gap_ms: AtomicU64,
    /// Descarga de segmentos: mayor duración y suma (para la media), en ms.
    pub max_fetch_ms: AtomicU64,
    pub sum_fetch_ms: AtomicU64,
    /// Segmentos cuya descarga tardó más de 1,5 s (CDN lento).
    pub slow_fetches: AtomicU64,
    /// Segmentos que no se pudieron descifrar (se omiten).
    pub decrypt_errors: AtomicU64,
    /// ¿Se descifra aquí (true) o lo hace ffmpeg (false)?
    pub native_cenc: std::sync::atomic::AtomicBool,
}

/// Descifrado CENC propio de una pista: `init` ya en claro, clave y tamaño de IV.
#[derive(Clone)]
struct Native {
    key: [u8; 16],
    init: Vec<u8>,
    info: crate::cenc::TrackInfo,
}

#[derive(Clone)]
struct Source {
    http: reqwest::Client,
    url: String,
    cur: Arc<Mutex<Streams>>,
    stats: Arc<Stats>,
    last_refresh: Arc<Mutex<std::time::Instant>>,
}

impl Source {
    async fn fetch(http: &reqwest::Client, url: &str) -> Result<Streams, String> {
        let resp = http.get(url).send().await.map_err(|e| e.to_string())?;
        let final_url = resp.url().to_string();
        let status = resp.status();
        let body = resp.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let msg: String = body.chars().take(80).collect();
            return Err(format!("el origen respondió HTTP {}: {}", status.as_u16(), msg.trim()));
        }
        parse_mpd(&body, &final_url)
    }
    async fn refresh(&self) {
        *self.last_refresh.lock().unwrap() = std::time::Instant::now();
        self.stats.refreshes.fetch_add(1, Ordering::Relaxed);
        match Self::fetch(&self.http, &self.url).await {
            Ok(s) => *self.cur.lock().unwrap() = s,
            Err(e) => {
                self.stats.refresh_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("[jineterr] no se pudo refrescar el MPD: {e}");
            }
        }
    }
    /// Vuelve a leer el MPD solo si pasó `min` desde la última lectura (el CDN actualiza cada ~2 s).
    async fn refresh_if_stale(&self, min: Duration) {
        if self.last_refresh.lock().unwrap().elapsed() >= min {
            self.refresh().await;
        }
    }
    fn track(&self, video: bool) -> Track {
        let s = self.cur.lock().unwrap();
        if video { s.video.clone() } else { s.audio.clone() }
    }
}

async fn feed(src: Source, video: bool, fifo: String, stop: CancellationToken, native: Option<Native>) {
    let mut f = match tokio::fs::OpenOptions::new().read(true).write(true).open(&fifo).await {
        Ok(f) => f,
        Err(e) => return eprintln!("[clearkey] fifo {fifo}: {e}"),
    };
    let get = |url: String| {
        let http = src.http.clone();
        async move { http.get(&url).send().await?.error_for_status()?.bytes().await }
    };
    let tr = src.track(video);
    if let Some(n) = &native {
        if f.write_all(&n.init).await.is_err() {
            return;
        }
    } else {
        match get(tr.init.clone()).await {
            Ok(b) => {
                if f.write_all(&b).await.is_err() {
                    return;
                }
            }
            Err(e) => return eprintln!("[jineterr] init: {e}"),
        }
    }
    let mut last: Option<u64> = None;
    let mut last_write = std::time::Instant::now();
    while !stop.is_cancelled() {
        let tr = src.track(video);
        let Some(t) = tr.next_after(last) else {
            tokio::select! { _ = stop.cancelled() => return, _ = tokio::time::sleep(Duration::from_millis(300)) => {} }
            // en directo el MPD cambia: se vuelve a leer
            src.refresh_if_stale(Duration::from_millis(1000)).await;
            continue;
        };
        let fetch_start = std::time::Instant::now();
        match get(segment_url(&tr, t)).await {
            Ok(b) => {
                let ms = fetch_start.elapsed().as_millis() as u64;
                src.stats.max_fetch_ms.fetch_max(ms, Ordering::Relaxed);
                src.stats.sum_fetch_ms.fetch_add(ms, Ordering::Relaxed);
                if ms > 1500 {
                    src.stats.slow_fetches.fetch_add(1, Ordering::Relaxed);
                }
                let data: Vec<u8> = match &native {
                    Some(n) => match crate::cenc::decrypt_segment(&b, &n.key, n.info) {
                        Ok(d) => d,
                        Err(e) => {
                            // Un segmento ilegible se salta (a lo sumo se nota una imagen rota hasta el siguiente fotograma clave).
                            if src.stats.decrypt_errors.fetch_add(1, Ordering::Relaxed) < 3 {
                                eprintln!("[jineterr] no se pudo descifrar un segmento ({e})");
                            }
                            last = Some(t);
                            continue;
                        }
                    },
                    None => b.to_vec(),
                };
                tokio::select! {
                    _ = stop.cancelled() => return,
                    r = f.write_all(&data) => if r.is_err() { return },
                }
                last = Some(t);
                src.stats.segments.fetch_add(1, Ordering::Relaxed);
                src.stats.max_gap_ms.fetch_max(last_write.elapsed().as_millis() as u64, Ordering::Relaxed);
                last_write = std::time::Instant::now();
            }
            Err(e) => {
                src.stats.seg_errors.fetch_add(1, Ordering::Relaxed);
                if matches!(e.status().map(|s| s.as_u16()), Some(403 | 404 | 410)) {
                    src.refresh().await;
                    // si el segmento ya salió de la ventana, se salta
                    if src.track(video).times.first().is_some_and(|(f, _)| *f > t) {
                        last = None;
                        src.stats.skipped.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
        }
    }
}

/// Mantiene vivos los alimentadores; al soltarlo se cancelan y se borran los FIFO.
pub struct Running {
    pub child: Child,
    pub stats: Arc<Stats>,
    _guard: DropGuard,
    dir: std::path::PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        // Si ffmpeg ya no lee, los alimentadores pueden estar bloqueados escribiendo en el FIFO
        // (esa escritura no se puede cancelar). Se vacían los FIFO unos segundos para liberarlos.
        use std::os::unix::fs::OpenOptionsExt;
        let open = |n: &str| std::fs::OpenOptions::new().read(true).write(true).custom_flags(0o4000).open(self.dir.join(n)).ok();
        let fifos: Vec<std::fs::File> = ["v", "a"].iter().filter_map(|n| open(n)).collect();
        let _ = std::fs::remove_dir_all(&self.dir);
        std::thread::spawn(move || {
            use std::io::Read;
            let mut fifos = fifos;
            let mut buf = vec![0u8; 64 * 1024];
            for _ in 0..60 {
                for f in fifos.iter_mut() {
                    while matches!(f.read(&mut buf), Ok(n) if n > 0) {}
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
}

/// Arranca ffmpeg con la clave y devuelve el proceso (stdout según `stdout`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Format {
    Ts,
    /// MP4 fragmentado: lo reproduce `<video>` en los navegadores.
    Mp4,
}

pub async fn start(url: &str, key: &str, stdout: Stdio, fmt: Format) -> Result<Running, String> {
    let http = client();
    let streams = Source::fetch(&http, url).await?;
    let stats: Arc<Stats> = Default::default();
    let src = Source { http, url: url.to_string(), cur: Arc::new(Mutex::new(streams)), stats: stats.clone(), last_refresh: Arc::new(Mutex::new(std::time::Instant::now())) };
    let dir = std::env::temp_dir().join(format!("jineterr-{}-{}", std::process::id(), rand_id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (vf, af) = (dir.join("v"), dir.join("a"));
    for f in [&vf, &af] {
        let ok = std::process::Command::new("mkfifo").arg(f).status().map_err(|e| e.to_string())?.success();
        if !ok {
            return Err("mkfifo falló".into());
        }
    }
    let dec = key.rsplit(':').next().unwrap_or(key).to_string();
    let (nv, na) = native_setup(&src, key).await;
    let native = nv.is_some() && na.is_some();
    stats.native_cenc.store(native, Ordering::Relaxed);
    let token = CancellationToken::new();
    tokio::spawn(feed(src.clone(), true, vf.to_string_lossy().into(), token.clone(), nv));
    tokio::spawn(feed(src, false, af.to_string_lossy().into(), token.clone(), na));
    // Con descifrado propio ffmpeg recibe MP4 en claro (y su memoria no crece); si no, descifra él.
    let kargs: Vec<&str> = if native { vec![] } else { vec!["-decryption_key", &dec] };
    let child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(&kargs)
        .args(["-f", "mp4", "-i"])
        .arg(&vf)
        .args(&kargs)
        .args(["-f", "mp4", "-i"])
        .arg(&af)
        .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy", "-muxdelay", "0", "-muxpreload", "0", "-flush_packets", "1"])
        .args(match fmt {
            Format::Ts => ["-f", "mpegts"].as_slice(),
            Format::Mp4 => ["-f", "mp4", "-movflags", "frag_keyframe+empty_moov+default_base_moof"].as_slice(),
        })
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("no se pudo lanzar ffmpeg: {e}"))?;
    Ok(Running { child, stats, _guard: token.drop_guard(), dir })
}

/// Prepara el descifrado propio de las dos pistas. `None` si no se puede (esquema distinto de `cenc`, clave
/// que no es AES-128…): entonces descifra ffmpeg, como antes. Se desactiva con `JINETERR_NATIVE_CENC=0`.
async fn native_setup(src: &Source, key: &str) -> (Option<Native>, Option<Native>) {
    if std::env::var("JINETERR_NATIVE_CENC").is_ok_and(|v| v == "0") {
        return (None, None);
    }
    let Some(k) = crate::cenc::parse_key(key) else { return (None, None) };
    let mut res = Vec::new();
    for video in [true, false] {
        let tr = src.track(video);
        let one = async {
            let b = src.http.get(&tr.init).send().await.map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?.bytes().await.map_err(|e| e.to_string())?;
            crate::cenc::strip_init(&b).map(|(init, info)| Native { key: k, init, info })
        }
        .await;
        match one {
            Ok(n) => res.push(Some(n)),
            Err(e) => {
                eprintln!("[jineterr] descifrado propio no disponible ({e}); descifra ffmpeg");
                return (None, None);
            }
        }
    }
    let a = res.pop().unwrap();
    (res.pop().unwrap(), a)
}

fn rand_id() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64
}
