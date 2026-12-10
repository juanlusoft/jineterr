//! Grabaciones programadas: guardan MPEG-TS en disco usando el proxy compartido.
//! Las descargas de catch-up (un programa ya emitido) van aparte, con su propio ffmpeg.
use crate::{db::{Db, Recording, now}, hub::Hub, stream::{Format, Opts}};
use futures_util::StreamExt;
use std::{collections::HashMap, path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub struct Recorder {
    pub dir: PathBuf,
    active: Mutex<HashMap<i64, CancellationToken>>,
    /// El servidor se está apagando: no se arrancan grabaciones y las que se cortan quedan como interrumpidas.
    shutting: AtomicBool,
}

/// Borra un archivo solo si, ya resueltos los enlaces y los `..`, queda dentro de `dir`. `true` si lo borró.
pub fn remove_in(dir: &std::path::Path, file: &str) -> bool {
    let (Ok(base), Ok(p)) = (dir.canonicalize(), dir.join(file).canonicalize()) else { return false };
    p.starts_with(&base) && p != base && p.is_file() && std::fs::remove_file(&p).is_ok()
}

/// Pasa una grabación terminada de MPEG-TS a Matroska sin recodificar. Devuelve el nombre del `.mkv` y su tamaño;
/// si ffmpeg no puede (pistas que MKV no admite, archivo dañado), el `.ts` se queda como estaba.
async fn to_mkv(dir: &std::path::Path, file: &str) -> Result<(String, i64), String> {
    let stem = file.strip_suffix(".ts").ok_or("no es un .ts")?;
    let (src, out) = (dir.join(file), format!("{stem}.mkv"));
    let tmp = dir.join(format!("{stem}.mkv.part"));
    // Primero con subtítulos; si alguno no cabe en MKV (teletexto), solo vídeo y audio.
    for maps in [&["-map", "0:v?", "-map", "0:a?", "-map", "0:s?"][..], &["-map", "0:v?", "-map", "0:a?"][..]] {
        let st = tokio::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-fflags", "+genpts", "-i"])
            .arg(&src)
            .args(maps)
            .args(["-c", "copy", "-f", "matroska"])
            .arg(&tmp)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|e| format!("no se pudo lanzar ffmpeg: {e}"))?;
        let size = std::fs::metadata(&tmp).map(|m| m.len() as i64).unwrap_or(0);
        if st.success() && size > 0 {
            std::fs::rename(&tmp, dir.join(&out)).map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&src);
            return Ok((out, size));
        }
        let _ = std::fs::remove_file(&tmp);
    }
    Err("ffmpeg no pudo pasarla a MKV".into())
}

pub fn slug(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    t.chars().take(40).collect()
}

impl Recorder {
    pub fn new(dir: PathBuf) -> Arc<Self> {
        std::fs::create_dir_all(&dir).ok();
        Arc::new(Recorder { dir, active: Mutex::new(HashMap::new()), shutting: AtomicBool::new(false) })
    }

    /// Detiene una grabación en curso conservando lo grabado.
    pub fn stop(&self, id: i64) -> bool {
        match self.active.lock().unwrap().get(&id) {
            Some(t) => {
                t.cancel();
                true
            }
            None => false,
        }
    }

    /// Apagado: no se programan más grabaciones, se cortan las que están en curso (se vacía lo ya recibido al archivo
    /// y la fila queda «failed» con el motivo) y se espera hasta `wait` a que terminen.
    pub async fn shutdown(&self, wait: Duration) {
        self.shutting.store(true, Ordering::SeqCst);
        for t in self.active.lock().unwrap_or_else(|e| e.into_inner()).values() {
            t.cancel();
        }
        let t0 = std::time::Instant::now();
        while t0.elapsed() < wait && !self.active.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn is_active(&self, id: i64) -> bool {
        self.active.lock().unwrap().contains_key(&id)
    }

    /// Bucle planificador: arranca las grabaciones cuya hora ha llegado.
    pub async fn scheduler(self: Arc<Self>, db: Arc<Db>, hub: Arc<Hub>) {
        // Al arrancar, lo que quedó «recording» de una caída o un reinicio pasa a «failed».
        crate::robust::guard("grabaciones", async { db.sweep_recordings(now(), true) }).await;
        loop {
            // Cada pasada va protegida: un fallo (p. ej. de la base de datos) se registra y el bucle sigue.
            crate::robust::guard("grabaciones", self.pass(&db, &hub)).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// Una pasada del planificador: marca las perdidas y arranca las que ya les toca.
    async fn pass(self: &Arc<Self>, db: &Arc<Db>, hub: &Arc<Hub>) {
        if self.shutting.load(Ordering::SeqCst) {
            return;
        }
        db.sweep_recordings(now(), false);
        for r in db.due_recordings(now()) {
            let file = format!("{}-{}.ts", r.id, slug(&r.channel_name));
            if !db.claim_recording(r.id, &file) {
                continue;
            }
            crate::webhooks::emit("recording.start", crate::webhooks::recording_data(r.id, r.channel_id, &r.channel_name, &r.title, "recording", None, None));
            let token = CancellationToken::new();
            self.active.lock().unwrap().insert(r.id, token.clone());
            let (me, db, hub) = (self.clone(), db.clone(), hub.clone());
            tokio::spawn(async move {
                let path = me.dir.join(&file);
                let res = record(&r, &db, &hub, &path, &token).await;
                // Cortada por el apagado antes de la hora de fin: no se da por buena.
                let interrupted = me.shutting.load(Ordering::SeqCst) && now() < r.stop - 2;
                me.finish(&db, &r, &file, res, token.is_cancelled(), interrupted).await;
            });
        }
    }

    /// Cierra una grabación: decide el estado, la pasa a MKV si toca, guarda el resultado y avisa a los webhooks.
    async fn finish(&self, db: &Db, r: &Recording, file: &str, res: Result<(), String>, cancelled: bool, interrupted: bool) {
        let size = std::fs::metadata(self.dir.join(file)).map(|m| m.len() as i64).unwrap_or(0);
        let (status, error): (&str, Option<String>) = match res {
            Ok(()) if interrupted => ("failed", Some("interrumpida por el apagado del servidor".to_string())),
            Ok(()) if size > 0 => (if cancelled { "stopped" } else { "done" }, None),
            Ok(()) => ("failed", Some("no se recibieron datos".to_string())),
            Err(e) => ("failed", Some(e)),
        };
        // Se graba en MPEG-TS (aguanta cortes y apagados) y, ya terminada, se pasa a MKV si así está ajustado.
        let (mut size, mut new_file) = (size, None);
        if status != "failed" && db.rec_format() == "mkv" && !self.shutting.load(Ordering::SeqCst) {
            match to_mkv(&self.dir, file).await {
                Ok((f, s)) => (size, new_file) = (s, Some(f)),
                Err(e) => eprintln!("[grabaciones] la grabación {} se queda en .ts: {e}", r.id),
            }
        }
        if let Err(e) = db.try_finish_recording(r.id, status, new_file.as_deref(), size, error.as_deref()) {
            eprintln!("[grabaciones] no se pudo guardar el final de la grabación {}: {e}", r.id);
        }
        let ev = if status == "failed" { "recording.failed" } else { "recording.done" };
        crate::webhooks::emit(ev, crate::webhooks::recording_data(r.id, r.channel_id, &r.channel_name, &r.title, status, Some(size), error.as_deref()));
        self.active.lock().unwrap().remove(&r.id);
    }

    /// Descarga a disco un programa ya emitido (catch-up). `r` ya está «recording» y con archivo
    /// (`Db::try_add_catchup_recording`); `slot` es el hueco del límite global, que se suelta al acabar.
    /// Va tan rápido como sirva el operador. Devuelve `false` si el servidor se está apagando.
    pub fn fetch(self: &Arc<Self>, db: Arc<Db>, r: Recording, url: String, key: Option<String>, opts: Opts, slot: impl Send + 'static) -> bool {
        let Some(file) = r.file.clone().filter(|_| !self.shutting.load(Ordering::SeqCst)) else { return false };
        crate::webhooks::emit("recording.start", crate::webhooks::recording_data(r.id, r.channel_id, &r.channel_name, &r.title, "recording", None, None));
        let token = CancellationToken::new();
        self.active.lock().unwrap().insert(r.id, token.clone());
        let me = self.clone();
        tokio::spawn(async move {
            let res = download(&url, key.as_deref(), &opts, &me.dir.join(&file), &token).await;
            drop(slot);
            // A medias por el apagado: no se da por buena (parada a mano sí se conserva, como «stopped»).
            let interrupted = me.shutting.load(Ordering::SeqCst);
            me.finish(&db, &r, &file, res, token.is_cancelled(), interrupted).await;
        });
        true
    }
}

/// Segundos sin recibir nada tras los que una descarga de catch-up se da por colgada.
const FETCH_STALL: Duration = Duration::from_secs(90);

/// Vuelca a `path` el tramo de catch-up de `url` (MPEG-TS) hasta que ffmpeg termina o se cancela.
async fn download(url: &str, key: Option<&str>, opts: &Opts, path: &std::path::Path, cancel: &CancellationToken) -> Result<(), String> {
    use tokio::io::AsyncReadExt;
    let mut run = crate::stream::start_with(url, key, std::process::Stdio::piped(), Format::Ts, opts).await?;
    let mut out = run.child.stdout.take().ok_or("ffmpeg no dio salida")?;
    let mut f = tokio::fs::File::create(path).await.map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            n = tokio::time::timeout(FETCH_STALL, out.read(&mut buf)) => match n {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => f.write_all(&buf[..n]).await.map_err(|e| e.to_string())?,
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_) => {
                    let _ = f.flush().await;
                    return Err("el operador dejó de enviar datos".into());
                }
            }
        }
    }
    f.flush().await.map_err(|e| e.to_string())
}

async fn record(r: &Recording, db: &Db, hub: &Arc<Hub>, path: &std::path::Path, cancel: &CancellationToken) -> Result<(), String> {
    let ch = db.channel(r.channel_id).ok_or("el canal ya no existe")?;
    let remaining = Duration::from_secs((r.stop - now()).max(1) as u64);
    let end = tokio::time::sleep(remaining);
    tokio::pin!(end);
    let srcs = db.proxy_sources(ch.id);
    // Se reutiliza la sesión compartida (con o sin ClearKey): no abre otra conexión al origen.
    // Si el directo se corta antes de la hora (origen parado, sesión recreada), se vuelve a
    // enganchar y se sigue en el mismo archivo; tras 4 intentos seguidos sin datos, se da por fallida.
    let mut f: Option<tokio::fs::File> = None;
    let mut fails = 0u32;
    let mut last_err = String::from("el origen dejó de emitir antes de terminar");
    'rec: loop {
        match hub.subscribe(ch.id, &srcs, Format::Ts).await {
            Ok(s) => {
                let mut stream = Box::pin(s);
                if f.is_none() {
                    f = Some(tokio::fs::File::create(path).await.map_err(|e| e.to_string())?);
                }
                let out = f.as_mut().unwrap();
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => break 'rec,
                        _ = &mut end => break 'rec,
                        next = stream.next() => match next {
                            Some(Ok(b)) => {
                                fails = 0;
                                out.write_all(&b).await.map_err(|e| e.to_string())?;
                            }
                            _ => break,
                        }
                    }
                }
            }
            Err(e) => last_err = e,
        }
        fails += 1;
        if fails >= 4 {
            if let Some(out) = f.as_mut() {
                let _ = out.flush().await;
            }
            return Err(last_err);
        }
        tokio::select! {
            _ = cancel.cancelled() => break 'rec,
            _ = &mut end => break 'rec,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    }
    match f.as_mut() {
        Some(out) => out.flush().await.map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Chan;
    use crate::m3u::Channel;
    use std::path::Path;

    fn setup() -> (Arc<Db>, Arc<Hub>, Arc<Recorder>, Chan, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(Path::new(":memory:")).unwrap());
        let a = db.add_account("A", None, 0);
        let c = Channel { name: "Canal".into(), group: "G".into(), logo: String::new(), tvg_id: String::new(), tvg_name: String::new(), number: None, catchup: None, catchup_days: None, url: "http://x/1".into(), key: None };
        db.sync_account(a, &[c]);
        let ch = db.channels()[0].clone();
        let hub = Arc::new(Hub::new(0, dir.path().join("ts")));
        let rec = Recorder::new(dir.path().join("rec"));
        (db, hub, rec, ch, dir)
    }

    /// Al arrancar el planificador, lo que quedó «recording» de una caída o un reinicio pasa a «failed» con el motivo;
    /// lo ya terminado y lo programado a futuro no se toca.
    #[tokio::test]
    async fn scheduler_start_marks_stale_recording_rows_failed() {
        let (db, hub, rec, ch, _d) = setup();
        let t = now();
        let stale = db.add_recording(&ch, "colgada", t - 600, t + 600);
        assert!(db.claim_recording(stale, "1-canal.ts"));
        let done = db.add_recording(&ch, "hecha", t - 3600, t - 1800);
        db.finish_recording(done, "done", Some("2.ts"), 10, None);
        let later = db.add_recording(&ch, "luego", t + 7200, t + 8000);
        assert_eq!(db.recording(stale).unwrap().status, "recording");

        let task = tokio::spawn(rec.clone().scheduler(db.clone(), hub));
        for _ in 0..100 {
            if db.recording(stale).unwrap().status != "recording" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        task.abort();
        let r = db.recording(stale).unwrap();
        assert_eq!((r.status.as_str(), r.error.as_deref()), ("failed", Some("interrumpida por un reinicio")));
        assert_eq!(db.recording(done).unwrap().status, "done");
        assert_eq!(db.recording(later).unwrap().status, "scheduled");
    }

    /// El apagado corta las grabaciones en curso, espera a que terminen y no deja arrancar otras.
    #[tokio::test]
    async fn shutdown_stops_active_recordings_and_scheduling() {
        let (db, hub, rec, ch, _d) = setup();
        let t = now();
        let due = db.add_recording(&ch, "ahora", t - 5, t + 600);
        let token = CancellationToken::new();
        rec.active.lock().unwrap().insert(999, token.clone());
        let (r2, t2) = (rec.clone(), token.clone());
        tokio::spawn(async move {
            t2.cancelled().await;
            r2.active.lock().unwrap().remove(&999);
        });
        let t0 = std::time::Instant::now();
        rec.shutdown(Duration::from_secs(2)).await;
        assert!(token.is_cancelled() && !rec.is_active(999));
        assert!(t0.elapsed() < Duration::from_secs(1), "no espera de más cuando ya han terminado");
        rec.pass(&db, &hub).await;
        assert_eq!(db.recording(due).unwrap().status, "scheduled", "con el apagado en marcha no arranca nada");
    }
}
