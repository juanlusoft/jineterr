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

/// Cliente HTTP con el User-Agent de la cuenta (o el de navegador por defecto).
pub fn client_ua(ua: Option<&str>) -> reqwest::Client {
    reqwest::Client::builder().user_agent(ua.unwrap_or(UA)).timeout(Duration::from_secs(15)).build().unwrap()
}

/// Valida el User-Agent de una cuenta: vacío = ninguno; máximo 256 caracteres y sin caracteres de control.
pub fn clean_user_agent(ua: &str) -> Result<Option<String>, String> {
    let ua = ua.trim();
    if ua.is_empty() {
        return Ok(None);
    }
    if ua.chars().count() > 256 {
        return Err("el User-Agent no puede pasar de 256 caracteres".into());
    }
    if ua.chars().any(|c| c.is_control()) {
        return Err("el User-Agent no puede llevar caracteres de control".into());
    }
    Ok(Some(ua.to_string()))
}

/// Perfil de stream de un canal. Es un enumerado cerrado: no hay líneas de comando definidas por el usuario.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Copia directa de los códecs (`-c copy`).
    #[default]
    Copy,
    /// Vídeo H.264 y audio AAC: para orígenes que los reproductores no decodifican.
    Transcode,
    /// Vídeo copiado y audio recodificado a AAC (arregla AC3/EAC3).
    Audio,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Copy => "copy",
            Profile::Transcode => "transcode",
            Profile::Audio => "audio",
        }
    }
    /// Valor guardado en la base de datos; lo desconocido cae en `copy`.
    pub fn parse(s: &str) -> Profile {
        match s {
            "transcode" => Profile::Transcode,
            "audio" => Profile::Audio,
            _ => Profile::Copy,
        }
    }
    /// Opciones de códec de ffmpeg del perfil.
    pub fn codec_args(self) -> &'static [&'static str] {
        match self {
            Profile::Copy => &["-c", "copy"],
            Profile::Audio => &["-c:v", "copy", "-c:a", "aac", "-b:a", "128k"],
            Profile::Transcode => &["-c:v", "libx264", "-preset", "veryfast", "-c:a", "aac", "-b:a", "128k"],
        }
    }
}

/// Ajustes de la fuente al arrancar ffmpeg: User-Agent de la cuenta y perfil del canal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Opts {
    pub user_agent: Option<String>,
    pub profile: Profile,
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

/// Descifrado propio de una pista: `init` ya en claro, claves del canal y datos de cifrado de la pista.
#[derive(Clone)]
struct Native {
    keys: Arc<crate::cenc::KeySet>,
    init: Vec<u8>,
    info: crate::cenc::TrackInfo,
}

/// Cómo se descifra una pista: aquí (`native`) o en ffmpeg con `key_hex` (la clave de su KID).
struct Prep {
    native: Option<Native>,
    key_hex: String,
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
            // Un tramo cerrado (catch-up) no trae más: se suelta el FIFO para que ffmpeg vea el final y termine.
            if !src.cur.lock().unwrap().dynamic {
                return;
            }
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
                    Some(n) => match crate::cenc::decrypt_segment_keys(&b, &n.keys, n.info) {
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
/// En la ruta directa (sin clave) no hay alimentadores ni FIFO: solo el proceso de ffmpeg.
pub struct Running {
    pub child: Child,
    pub stats: Arc<Stats>,
    _guard: Option<DropGuard>,
    dir: Option<std::path::PathBuf>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(dir) = self.dir.clone() else { return };
        // Si ffmpeg ya no lee, los alimentadores pueden estar bloqueados escribiendo en el FIFO
        // (esa escritura no se puede cancelar). Se vacían los FIFO unos segundos para liberarlos.
        use std::os::unix::fs::OpenOptionsExt;
        let open = |n: &str| std::fs::OpenOptions::new().read(true).write(true).custom_flags(0o4000).open(dir.join(n)).ok();
        let fifos: Vec<std::fs::File> = ["v", "a"].iter().filter_map(|n| open(n)).collect();
        let _ = std::fs::remove_dir_all(&dir);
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

/// Con clave: DASH + ClearKey (FIFO y alimentadores). Sin clave: ffmpeg lee la URL directamente y remuxa.
pub async fn start(url: &str, key: Option<&str>, stdout: Stdio, fmt: Format) -> Result<Running, String> {
    start_with(url, key, stdout, fmt, &Opts::default()).await
}

/// Como `start`, con el User-Agent de la cuenta y el perfil del canal.
pub async fn start_with(url: &str, key: Option<&str>, stdout: Stdio, fmt: Format, opts: &Opts) -> Result<Running, String> {
    match key {
        Some(k) => start_clearkey(url, k, stdout, fmt, opts).await,
        None => start_plain(url, stdout, fmt, opts),
    }
}

/// Protocolos que ffmpeg puede abrir en la ruta directa: una lista hostil no puede hacerle leer archivos locales.
const PLAIN_WHITELIST: &str = "http,https,tcp,tls,crypto,rtsp,rtp,udp,httpproxy";

/// Esquema de la URL (en minúsculas) si la ruta directa lo admite.
pub fn plain_scheme(url: &str) -> Result<String, String> {
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    match scheme.as_str() {
        "http" | "https" | "rtsp" | "rtp" | "udp" => Ok(scheme),
        _ => Err(format!("esquema de URL no admitido: «{}»", if scheme.is_empty() { "ninguno" } else { scheme.as_str() })),
    }
}

/// Argumentos de ffmpeg para la ruta directa. La URL va como argumento suelto tras `-i` (nunca por un shell).
pub fn plain_args(url: &str, fmt: Format, opts: &Opts) -> Result<Vec<String>, String> {
    let scheme = plain_scheme(url)?;
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-protocol_whitelist", PLAIN_WHITELIST].iter().map(|s| s.to_string()).collect();
    // Estas opciones solo existen en el protocolo http: con rtsp/udp ffmpeg se negaría a abrir la entrada.
    if scheme == "http" || scheme == "https" {
        a.extend(["-user_agent", opts.user_agent.as_deref().unwrap_or(UA), "-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"].iter().map(|s| s.to_string()));
    }
    a.push("-i".into());
    a.push(url.to_string());
    a.extend(["-map", "0:v:0?", "-map", "0:a:0?"].iter().map(|s| s.to_string()));
    // En MP4 fragmentado el audio copiado de un MPEG-TS o HLS no entra tal cual (AAC en ADTS, AC3): ffmpeg
    // corta a las décimas de segundo. Esa salida es la del reproductor web, así que el audio va siempre a AAC.
    let profile = if fmt == Format::Mp4 && opts.profile == Profile::Copy { Profile::Audio } else { opts.profile };
    a.extend(profile.codec_args().iter().map(|s| s.to_string()));
    a.extend(["-muxdelay", "0", "-muxpreload", "0", "-flush_packets", "1"].iter().map(|s| s.to_string()));
    a.extend(
        match fmt {
            Format::Ts => ["-f", "mpegts"].as_slice(),
            Format::Mp4 => ["-f", "mp4", "-movflags", "frag_keyframe+empty_moov+default_base_moof"].as_slice(),
        }
        .iter()
        .map(|s| s.to_string()),
    );
    a.push("pipe:1".into());
    Ok(a)
}

fn start_plain(url: &str, stdout: Stdio, fmt: Format, opts: &Opts) -> Result<Running, String> {
    let args = plain_args(url, fmt, opts)?;
    let child = Command::new("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("no se pudo lanzar ffmpeg: {e}"))?;
    Ok(Running { child, stats: Default::default(), _guard: None, dir: None })
}

async fn start_clearkey(url: &str, key: &str, stdout: Stdio, fmt: Format, opts: &Opts) -> Result<Running, String> {
    let http = client_ua(opts.user_agent.as_deref());
    let streams = Source::fetch(&http, url).await?;
    let stats: Arc<Stats> = Default::default();
    let src = Source { http, url: url.to_string(), cur: Arc::new(Mutex::new(streams)), stats: stats.clone(), last_refresh: Arc::new(Mutex::new(std::time::Instant::now())) };
    let keys = Arc::new(crate::cenc::KeySet::parse(key)?);
    let (pv, pa) = prepare(&src, &keys).await?;
    let dir = std::env::temp_dir().join(format!("jineterr-{}-{}", std::process::id(), rand_id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let (vf, af) = (dir.join("v"), dir.join("a"));
    for f in [&vf, &af] {
        let ok = std::process::Command::new("mkfifo").arg(f).status().map_err(|e| e.to_string())?.success();
        if !ok {
            return Err("mkfifo falló".into());
        }
    }
    let native = pv.native.is_some() && pa.native.is_some();
    stats.native_cenc.store(native, Ordering::Relaxed);
    let token = CancellationToken::new();
    tokio::spawn(feed(src.clone(), true, vf.to_string_lossy().into(), token.clone(), pv.native));
    tokio::spawn(feed(src, false, af.to_string_lossy().into(), token.clone(), pa.native));
    // Con descifrado propio ffmpeg recibe MP4 en claro (y su memoria no crece); si no, descifra él,
    // con la clave del KID de cada pista (`-decryption_key` es una opción de cada entrada).
    let vargs: Vec<&str> = if native { vec![] } else { vec!["-decryption_key", &pv.key_hex] };
    let aargs: Vec<&str> = if native { vec![] } else { vec!["-decryption_key", &pa.key_hex] };
    let child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(&vargs)
        .args(["-f", "mp4", "-i"])
        .arg(&vf)
        .args(&aargs)
        .args(["-f", "mp4", "-i"])
        .arg(&af)
        .args(["-map", "0:v:0", "-map", "1:a:0"])
        .args(opts.profile.codec_args())
        .args(["-muxdelay", "0", "-muxpreload", "0", "-flush_packets", "1"])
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
    Ok(Running { child, stats, _guard: Some(token.drop_guard()), dir: Some(dir) })
}

/// Elige la clave de cada pista (vídeo, audio) por su KID —el del `tenc` del init o, si no, el
/// `default_KID` del MPD— y prepara el descifrado propio. Con varias claves y un KID sin clave, error.
/// El descifrado propio se usa solo si vale para las dos pistas (esquema `cenc`/`cbcs`/`cbc1`, clave
/// AES-128…); si no, descifra ffmpeg, como antes. Se desactiva con `JINETERR_NATIVE_CENC=0`.
async fn prepare(src: &Source, keys: &Arc<crate::cenc::KeySet>) -> Result<(Prep, Prep), String> {
    let disabled = std::env::var("JINETERR_NATIVE_CENC").is_ok_and(|v| v == "0");
    let mut res = Vec::new();
    for video in [true, false] {
        let tr = src.track(video);
        let what = if video { "vídeo" } else { "audio" };
        let raw = match src.http.get(&tr.init).send().await.and_then(|r| r.error_for_status()) {
            Ok(r) => r.bytes().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(e) = &raw {
            eprintln!("[jineterr] init de {what}: {e}");
        }
        let raw = raw.ok();
        let kid = raw.as_deref().and_then(crate::cenc::init_kid).filter(|k| *k != [0u8; 16]).or(tr.default_kid);
        let key = keys.for_kid(kid.as_ref()).map_err(|e| format!("{e} (pista de {what})"))?;
        let key_hex = crate::cenc::hex(key);
        let native = match raw.as_deref() {
            Some(b) if !disabled => match crate::cenc::strip_init(b) {
                Ok((init, mut info)) if key.len() == 16 => {
                    if let Some(k) = kid {
                        info.kid = k;
                    }
                    Some(Native { keys: keys.clone(), init, info })
                }
                Ok(_) => {
                    eprintln!("[jineterr] la clave de {what} no es AES-128; descifra ffmpeg");
                    None
                }
                Err(e) => {
                    eprintln!("[jineterr] descifrado propio no disponible ({e}); descifra ffmpeg");
                    None
                }
            },
            _ => None,
        };
        res.push(Prep { native, key_hex });
    }
    let (Some(mut a), Some(mut v)) = (res.pop(), res.pop()) else { return Err("pistas no preparadas".into()) };
    if v.native.is_none() || a.native.is_none() {
        v.native = None;
        a.native = None;
    }
    Ok((v, a))
}

fn rand_id() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_scheme_allowlist() {
        for u in ["http://a/b.ts", "HTTPS://a/b.m3u8", "rtsp://cam/1", "rtp://239.0.0.1:5000", "udp://@239.0.0.1:1234"] {
            assert!(plain_scheme(u).is_ok(), "{u}");
        }
        for u in ["file:///etc/passwd", "/etc/passwd", "concat:a|b", "subfile,,start,0,end,0,,:/etc/passwd", "ftp://x/y", "data:text/plain,hola", ""] {
            assert!(plain_scheme(u).is_err(), "{u}");
        }
    }
    #[test]
    fn plain_args_by_protocol() {
        let a = plain_args("http://h/x.ts", Format::Ts, &Opts::default()).unwrap();
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert_eq!(a[i + 1], "http://h/x.ts");
        assert!(a.iter().position(|x| x == "-reconnect").unwrap() < i, "opción de entrada");
        assert!(a.iter().position(|x| x == "-protocol_whitelist").unwrap() < i);
        assert!(a.contains(&UA.to_string()));
        assert_eq!(&a[a.len() - 3..], ["-f", "mpegts", "pipe:1"]);
        let r = plain_args("rtsp://cam/1", Format::Mp4, &Opts::default()).unwrap();
        assert!(!r.iter().any(|x| x.starts_with("-reconnect") || x == "-user_agent"), "solo para http");
        assert!(r.iter().any(|x| x == "frag_keyframe+empty_moov+default_base_moof"));
        // MP4 con perfil «copy»: el vídeo se copia y el audio pasa a AAC; en TS se copia todo.
        let i = r.iter().position(|x| x == "-c:a").unwrap();
        assert_eq!((r[i + 1].as_str(), r.contains(&"-c:v".to_string())), ("aac", true));
        assert!(a.windows(2).any(|w| w[0] == "-c" && w[1] == "copy"));
        assert!(plain_args("file:///etc/passwd", Format::Ts, &Opts::default()).is_err());
    }
    fn pos(a: &[String], x: &str) -> usize {
        a.iter().position(|v| v == x).unwrap()
    }
    #[test]
    fn plain_args_per_profile() {
        let arg = |p: Profile| plain_args("http://h/x.ts", Format::Ts, &Opts { user_agent: None, profile: p }).unwrap();
        let copy = arg(Profile::Copy);
        assert_eq!(&copy[pos(&copy, "-c")..pos(&copy, "-c") + 2], ["-c", "copy"]);
        let audio = arg(Profile::Audio);
        assert!(!audio.contains(&"-c".to_string()));
        assert_eq!(&audio[pos(&audio, "-c:v")..pos(&audio, "-c:v") + 4], ["-c:v", "copy", "-c:a", "aac"]);
        let tr = arg(Profile::Transcode);
        assert_eq!(&tr[pos(&tr, "-c:v")..pos(&tr, "-c:v") + 3], ["-c:v", "libx264", "-preset"]);
        assert!(tr.contains(&"veryfast".to_string()) && tr.contains(&"aac".to_string()));
        for a in [&copy, &audio, &tr] {
            // el códec va entre los -map y las opciones de salida, y la URL sigue siendo un argumento suelto
            assert!(pos(a, "-i") < pos(a, "-map") && pos(a, "-map") < pos(a, "-muxdelay"));
            assert_eq!(a[pos(a, "-i") + 1], "http://h/x.ts");
            assert_eq!(&a[a.len() - 3..], ["-f", "mpegts", "pipe:1"]);
        }
    }
    #[test]
    fn plain_args_user_agent() {
        let o = Opts { user_agent: Some("VLC/3.0".into()), profile: Profile::Copy };
        let a = plain_args("https://h/x.m3u8", Format::Ts, &o).unwrap();
        assert_eq!(a[pos(&a, "-user_agent") + 1], "VLC/3.0");
        assert!(!a.contains(&UA.to_string()));
        assert!(pos(&a, "-user_agent") < pos(&a, "-i"));
        let r = plain_args("udp://@239.0.0.1:1234", Format::Ts, &o).unwrap();
        assert!(!r.contains(&"-user_agent".to_string()), "solo http/https");
    }
    #[test]
    fn user_agent_validation() {
        assert_eq!(clean_user_agent("  VLC/3.0 ").unwrap().as_deref(), Some("VLC/3.0"));
        assert_eq!(clean_user_agent("   ").unwrap(), None);
        assert!(clean_user_agent(&"a".repeat(256)).is_ok());
        assert!(clean_user_agent(&"a".repeat(257)).is_err());
        assert!(clean_user_agent("a\r\nHost: x").is_err());
        assert!(clean_user_agent("a\0b").is_err());
    }
    #[test]
    fn profile_roundtrip() {
        for p in [Profile::Copy, Profile::Transcode, Profile::Audio] {
            assert_eq!(Profile::parse(p.as_str()), p);
            assert_eq!(serde_json::to_string(&p).unwrap(), format!("\"{}\"", p.as_str()));
            assert_eq!(serde_json::from_str::<Profile>(&format!("\"{}\"", p.as_str())).unwrap(), p);
        }
        assert_eq!(Profile::parse("rm -rf"), Profile::Copy);
        assert!(serde_json::from_str::<Profile>("\"-vf evil\"").is_err());
    }
}
