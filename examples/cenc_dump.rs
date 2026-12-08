//! Solo para validar: cenc_dump <KEY|KID:KEY> <init> <segmento>... > salida.mp4
use std::io::Write;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let key = jineterr::cenc::parse_key(&a[0]).expect("clave AES-128 de 32 hex");
    let (init, info) = jineterr::cenc::strip_init(&std::fs::read(&a[1]).unwrap()).expect("init");
    eprintln!("init en claro: {} bytes, IV {} bytes", init.len(), info.iv_size);
    let mut o = std::io::stdout().lock();
    o.write_all(&init).unwrap();
    let mut errs = 0;
    for f in &a[2..] {
        match jineterr::cenc::decrypt_segment(&std::fs::read(f).unwrap(), &key, info) {
            Ok(s) => o.write_all(&s).unwrap(),
            Err(e) => {
                errs += 1;
                eprintln!("{f}: {e}");
            }
        }
    }
    eprintln!("{} segmentos, {} con error", a.len() - 2, errs);
}
