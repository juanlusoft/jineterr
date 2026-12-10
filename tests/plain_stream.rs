//! Ruta directa (sin ClearKey): ffmpeg lee un MPEG-TS por HTTP y lo reenvía remuxado por stdout.
//! Necesita `ffmpeg` en el PATH; si no está, la prueba se salta.
use jineterr::stream::{Format, start};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

fn has_ffmpeg() -> bool {
    std::process::Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

#[tokio::test]
async fn plain_http_ts_remux() {
    if !has_ffmpeg() {
        eprintln!("ffmpeg no está en el PATH: se salta la prueba de la ruta directa");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.ts");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=4:size=320x240:rate=25", "-f", "lavfi", "-i", "sine=frequency=440:duration=4", "-c:v", "mpeg2video", "-c:a", "mp2", "-f", "mpegts"])
        .arg(&src)
        .status()
        .unwrap()
        .success();
    assert!(ok, "no se pudo generar el MPEG-TS de prueba");
    let data = bytes::Bytes::from(std::fs::read(&src).unwrap());
    assert!(data.len() > 188 * 10);

    let app = axum::Router::new().route("/canal.ts", axum::routing::get(move || {
        let d = data.clone();
        async move { ([(axum::http::header::CONTENT_TYPE, "video/mp2t")], d) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let url = format!("http://{addr}/canal.ts");
    let mut run = start(&url, None, Stdio::piped(), Format::Ts).await.unwrap();
    assert!(!run.stats.native_cenc.load(std::sync::atomic::Ordering::Relaxed));
    let mut out = run.child.stdout.take().unwrap();
    let mut got = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let read = tokio::time::timeout(Duration::from_secs(30), async {
        while got.len() < 188 * 10 {
            let n = out.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
    })
    .await;
    assert!(read.is_ok(), "ffmpeg no entregó datos a tiempo");
    assert!(got.len() >= 188 * 10, "solo llegaron {} bytes", got.len());
    assert_eq!(got[0], 0x47, "byte de sincronía en 0");
    assert_eq!(got[188], 0x47, "byte de sincronía en 188");
    eprintln!("ruta directa: {} bytes de MPEG-TS recibidos, sincronía correcta", got.len());
    drop(run);
}

#[tokio::test]
async fn plain_rejects_local_files() {
    assert!(start("file:///etc/passwd", None, Stdio::piped(), Format::Ts).await.is_err());
    assert!(start("/etc/passwd", None, Stdio::null(), Format::Mp4).await.is_err());
}

/// Descarga de catch-up: el tramo se baja entero a la carpeta de grabaciones, se pasa a MKV y queda «done».
#[tokio::test]
async fn catchup_fetch_saves_a_finished_recording() {
    use jineterr::{db::{Db, now}, m3u::Channel, recorder::Recorder, stream::Opts};
    use std::sync::Arc;
    if !has_ffmpeg() {
        eprintln!("ffmpeg no está en el PATH: se salta la prueba de la descarga de catch-up");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("in.ts");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=4:size=320x240:rate=25", "-f", "lavfi", "-i", "sine=frequency=440:duration=4", "-c:v", "mpeg2video", "-c:a", "mp2", "-f", "mpegts"])
        .arg(&src)
        .status()
        .unwrap()
        .success();
    assert!(ok, "no se pudo generar el MPEG-TS de prueba");
    let data = bytes::Bytes::from(std::fs::read(&src).unwrap());
    let app = axum::Router::new().route("/pasado.ts", axum::routing::get(move || {
        let d = data.clone();
        async move { ([(axum::http::header::CONTENT_TYPE, "video/mp2t")], d) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let db = Arc::new(Db::open(std::path::Path::new(":memory:")).unwrap());
    let acc = db.add_account("A", None, 0);
    let c = Channel { name: "Canal".into(), group: "G".into(), logo: String::new(), tvg_id: String::new(), tvg_name: String::new(), number: None, catchup: None, catchup_days: None, url: "http://x/1".into(), key: None };
    db.sync_account(acc, &[c]);
    let ch = db.channels()[0].clone();
    let rec = Recorder::new(dir.path().join("rec"));
    let t = now();
    // Un programa de hace diez días: la fila nace ya «recording» y con su archivo.
    let r = db.try_add_catchup_recording(&ch, "Programa", t - 864_000, t - 860_400, t, "Canal").unwrap();
    assert_eq!((r.status.as_str(), r.file.clone(), r.catchup_at), ("recording", Some(format!("{}-Canal.ts", r.id)), Some(t)));
    assert!(db.due_recordings(t).is_empty(), "el planificador no la arranca");
    db.sweep_recordings(t, false);
    assert_eq!(db.recording(r.id).unwrap().status, "recording", "ni la da por perdida");

    assert!(rec.fetch(db.clone(), r.clone(), format!("http://{addr}/pasado.ts"), None, Opts::default(), ()));
    assert!(rec.is_active(r.id));
    for _ in 0..300 {
        if db.recording(r.id).unwrap().status != "recording" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let done = db.recording(r.id).unwrap();
    assert_eq!((done.status.as_str(), done.error.clone()), ("done", None));
    let file = done.file.clone().unwrap();
    assert!(file.ends_with(".mkv"), "pasa a MKV como las demás: {file}");
    assert!(done.size > 1000 && dir.path().join("rec").join(&file).is_file());
    assert!(!rec.is_active(r.id));
    // La retención cuenta desde que se pidió, no desde que se emitió el programa.
    assert!(jineterr::dvr::select_retention(std::slice::from_ref(&done), &Default::default(), 7, t + 86_400).is_empty());
    assert_eq!(jineterr::dvr::select_retention(std::slice::from_ref(&done), &Default::default(), 7, t + 8 * 86_400), vec![done.id]);

    // Si el operador no tiene el tramo, queda «failed» con el motivo.
    let r2 = db.try_add_catchup_recording(&ch, "No está", t - 7200, t - 3600, t, "Canal").unwrap();
    assert!(rec.fetch(db.clone(), r2.clone(), format!("http://{addr}/no-existe.ts"), None, Opts::default(), ()));
    for _ in 0..300 {
        if db.recording(r2.id).unwrap().status != "recording" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let bad = db.recording(r2.id).unwrap();
    assert_eq!((bad.status.as_str(), bad.error.as_deref()), ("failed", Some("no se recibieron datos")));
}

/// Descarga real de un tramo de catch-up (DASH, con o sin ClearKey): comprueba que termina sola al acabarse
/// los segmentos. No se ejecuta por defecto:
/// `JINETERR_CATCHUP_URL=... [JINETERR_CATCHUP_KEY=...] cargo test --test plain_stream live_catchup_fetch -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_catchup_fetch() {
    use jineterr::{db::{Db, now}, m3u::Channel, recorder::Recorder, stream::Opts};
    use std::sync::Arc;
    let url = std::env::var("JINETERR_CATCHUP_URL").expect("falta JINETERR_CATCHUP_URL");
    let key = std::env::var("JINETERR_CATCHUP_KEY").ok().filter(|k| !k.is_empty());
    let opts = Opts { user_agent: std::env::var("JINETERR_CATCHUP_UA").ok().filter(|k| !k.is_empty()), ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(std::path::Path::new(":memory:")).unwrap());
    let acc = db.add_account("A", None, 0);
    db.sync_account(acc, &[Channel { name: "Canal".into(), group: "G".into(), logo: String::new(), tvg_id: String::new(), tvg_name: String::new(), number: None, catchup: None, catchup_days: None, url: "http://x/1".into(), key: None }]);
    let ch = db.channels()[0].clone();
    let rec = Recorder::new(dir.path().join("rec"));
    let t = now();
    let r = db.try_add_catchup_recording(&ch, "Real", t - 7200, t - 3600, t, "Canal").unwrap();
    let t0 = std::time::Instant::now();
    assert!(rec.fetch(db.clone(), r.clone(), url, key, opts, ()));
    while db.recording(r.id).unwrap().status == "recording" && t0.elapsed() < Duration::from_secs(600) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let done = db.recording(r.id).unwrap();
    eprintln!("estado {} en {:.1} s, {} bytes, archivo {:?}, error {:?}", done.status, t0.elapsed().as_secs_f32(), done.size, done.file, done.error);
    assert_eq!(done.status, "done");
}
