//! Grabaciones programadas: guardan MPEG-TS en disco usando el proxy compartido.
use crate::{db::{Db, Recording, now}, hub::Hub, stream::Format};
use futures_util::StreamExt;
use std::{collections::HashMap, path::PathBuf, process::Stdio, sync::{Arc, Mutex}, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub struct Recorder {
    pub dir: PathBuf,
    active: Mutex<HashMap<i64, CancellationToken>>,
}

fn slug(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
    t.chars().take(40).collect()
}

impl Recorder {
    pub fn new(dir: PathBuf) -> Arc<Self> {
        std::fs::create_dir_all(&dir).ok();
        Arc::new(Recorder { dir, active: Mutex::new(HashMap::new()) })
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

    pub fn is_active(&self, id: i64) -> bool {
        self.active.lock().unwrap().contains_key(&id)
    }

    /// Bucle planificador: arranca las grabaciones cuya hora ha llegado.
    pub async fn scheduler(self: Arc<Self>, db: Arc<Db>, hub: Arc<Hub>) {
        db.sweep_recordings(now(), true);
        loop {
            db.sweep_recordings(now(), false);
            for r in db.due_recordings(now()) {
                let file = format!("{}-{}.ts", r.id, slug(&r.channel_name));
                if !db.claim_recording(r.id, &file) {
                    continue;
                }
                let token = CancellationToken::new();
                self.active.lock().unwrap().insert(r.id, token.clone());
                let (me, db, hub) = (self.clone(), db.clone(), hub.clone());
                tokio::spawn(async move {
                    let path = me.dir.join(&file);
                    let res = record(&r, &db, &hub, &path, &token).await;
                    let size = std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0);
                    match res {
                        Ok(()) if size > 0 => db.finish_recording(r.id, if token.is_cancelled() { "stopped" } else { "done" }, None, size, None),
                        Ok(()) => db.finish_recording(r.id, "failed", None, 0, Some("no se recibieron datos")),
                        Err(e) => db.finish_recording(r.id, "failed", None, size, Some(&e)),
                    }
                    me.active.lock().unwrap().remove(&r.id);
                });
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }
}

async fn record(r: &Recording, db: &Db, hub: &Arc<Hub>, path: &std::path::Path, cancel: &CancellationToken) -> Result<(), String> {
    let ch = db.channel(r.channel_id).ok_or("el canal ya no existe")?;
    let remaining = Duration::from_secs((r.stop - now()).max(1) as u64);
    let end = tokio::time::sleep(remaining);
    tokio::pin!(end);
    let srcs = db.proxy_sources(ch.id);
    match (!srcs.is_empty()).then_some(()) {
        Some(()) => {
            // Con ClearKey se reutiliza la sesión compartida: no abre otra conexión al origen.
            let mut stream = None;
            for attempt in 0..4 {
                match hub.subscribe(ch.id, &srcs, Format::Ts).await {
                    Ok(s) => {
                        stream = Some(Box::pin(s));
                        break;
                    }
                    Err(e) if attempt == 3 => return Err(e),
                    Err(_) => tokio::time::sleep(Duration::from_secs(5)).await,
                }
            }
            let mut stream = stream.unwrap();
            let mut f = tokio::fs::File::create(path).await.map_err(|e| e.to_string())?;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = &mut end => break,
                    next = stream.next() => match next {
                        Some(Ok(b)) => f.write_all(&b).await.map_err(|e| e.to_string())?,
                        _ => break,
                    }
                }
            }
            f.flush().await.map_err(|e| e.to_string())
        }
        None => {
            let mut child = tokio::process::Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-i", &ch.url, "-c", "copy", "-t", &remaining.as_secs().to_string(), "-f", "mpegts"])
                .arg(path)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| format!("no se pudo lanzar ffmpeg: {e}"))?;
            tokio::select! {
                _ = cancel.cancelled() => { let _ = child.kill().await; }
                _ = child.wait() => {}
            }
            Ok(())
        }
    }
}
