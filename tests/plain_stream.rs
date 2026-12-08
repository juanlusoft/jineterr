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
