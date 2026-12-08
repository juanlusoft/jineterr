//! Descifrado CENC propio: ejemplos reales empaquetados con Shaka (cifrado y en claro, mismo contenido).
use jineterr::cenc::{decrypt_segment, parse_key, strip_init};

const KEY: &str = "fedcba9876543210fedcba9876543210";

fn fx(n: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Cajas de nivel superior: (tipo, carga, posición).
fn top(b: &[u8]) -> Vec<(String, Vec<u8>, usize)> {
    let (mut o, mut v) = (0, vec![]);
    while o + 8 <= b.len() {
        let s = u32::from_be_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        v.push((String::from_utf8_lossy(&b[o + 4..o + 8]).to_string(), b[o + 8..o + s].to_vec(), o));
        o += s;
    }
    v
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn init_pierde_la_cifra() {
    for (n, orig) in [("enc_v_init.mp4", b"avc1"), ("enc_a_init.mp4", b"mp4a")] {
        let raw = fx(n);
        assert!(contains(&raw, b"sinf") && contains(&raw, b"encv") || contains(&raw, b"enca"));
        let (clear, info) = strip_init(&raw).unwrap();
        assert_eq!(info.iv_size, 8);
        assert!(!contains(&clear, b"sinf") && !contains(&clear, b"encv") && !contains(&clear, b"enca") && !contains(&clear, b"tenc"));
        assert!(contains(&clear, orig), "recupera el formato original");
        // sigue siendo una cadena de cajas bien formada
        let t = top(&clear);
        assert_eq!(t.iter().map(|b| b.0.as_str()).collect::<Vec<_>>().iter().filter(|x| **x == "moov").count(), 1);
        assert_eq!(t.iter().map(|b| b.1.len() + 8).sum::<usize>(), clear.len());
    }
}

#[test]
fn segmento_descifrado_igual_al_original_en_claro() {
    let key = parse_key(KEY).unwrap();
    for (init, enc, clr) in [("enc_v_init.mp4", "enc_v_seg.m4s", "clr_v_seg.m4s"), ("enc_a_init.mp4", "enc_a_seg.m4s", "clr_a_seg.m4s")] {
        let (_, info) = strip_init(&fx(init)).unwrap();
        let out = decrypt_segment(&fx(enc), &key, info).unwrap();
        let (clear, encr) = (fx(clr), fx(enc));
        let (mo, mc) = (top(&out), top(&clear));
        // mismos datos de muestra (mdat) que el original sin cifrar y distintos de los cifrados
        let mdat = |t: &Vec<(String, Vec<u8>, usize)>| t.iter().find(|b| b.0 == "mdat").unwrap().1.clone();
        assert_eq!(mdat(&mo), mdat(&mc), "{enc}: las muestras descifradas no coinciden");
        assert_ne!(mdat(&top(&encr)), mdat(&mc));
        // se han ido las cajas de cifrado y el data_offset de trun apunta al mdat nuevo
        for tag in [&b"senc"[..], b"saiz", b"saio"] {
            assert!(!contains(&out, tag), "{enc}: queda {}", String::from_utf8_lossy(tag));
        }
        let moof = mo.iter().find(|b| b.0 == "moof").unwrap();
        let trun = {
            let p = moof.1.windows(4).position(|w| w == b"trun").unwrap();
            &moof.1[p + 4..]
        };
        assert_eq!(u32::from_be_bytes(trun[0..4].try_into().unwrap()) & 1, 1, "trun con data_offset");
        let off = i32::from_be_bytes(trun[8..12].try_into().unwrap()) as usize;
        assert_eq!(off, moof.1.len() + 8 + 8, "data_offset = tamaño del moof + cabecera del mdat");
        let mdat_pos = mo.iter().find(|b| b.0 == "mdat").unwrap().2;
        assert_eq!(moof.2 + off, mdat_pos + 8, "data_offset apunta al primer byte de muestra");
        assert!(mo.iter().all(|b| b.0 != "sidx"), "el sidx se quita");
        assert_eq!(mo.iter().map(|b| b.1.len() + 8).sum::<usize>(), out.len(), "las cajas ocupan todo el segmento");
        assert_eq!(mo.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(), ["styp", "moof", "mdat"]);
    }
}

#[test]
fn clave_incorrecta_da_otros_datos() {
    let (_, info) = strip_init(&fx("enc_v_init.mp4")).unwrap();
    let bad = parse_key("00112233445566778899aabbccddeeff").unwrap();
    let good = decrypt_segment(&fx("enc_v_seg.m4s"), &parse_key(KEY).unwrap(), info).unwrap();
    let wrong = decrypt_segment(&fx("enc_v_seg.m4s"), &bad, info).unwrap();
    assert_eq!(good.len(), wrong.len());
    assert_ne!(good, wrong);
}

#[test]
fn segmento_en_claro_pasa_tal_cual_y_entradas_rotas_no_hacen_panic() {
    let key = parse_key(KEY).unwrap();
    let (_, info) = strip_init(&fx("enc_v_init.mp4")).unwrap();
    // «clear lead»: sin senc no hay nada que descifrar
    let clr = fx("clr_v_seg.m4s");
    assert_eq!(decrypt_segment(&clr, &key, info).unwrap(), clr);
    // basura y truncados: error, nunca panic
    let enc = fx("enc_v_seg.m4s");
    for n in [0usize, 3, 8, 20, 100, 500, enc.len() / 2, enc.len() - 1] {
        let _ = decrypt_segment(&enc[..n], &key, info);
    }
    let mut x: u32 = 12345;
    for _ in 0..200 {
        let junk: Vec<u8> = (0..300).map(|_| { x = x.wrapping_mul(1664525).wrapping_add(1013904223); (x >> 24) as u8 }).collect();
        let _ = decrypt_segment(&junk, &key, info);
        let _ = strip_init(&junk);
    }
    assert!(strip_init(&fx("clr_v_seg.m4s")).is_err(), "un segmento no es un init");
}

#[test]
fn claves_validas_e_invalidas() {
    assert!(parse_key("0123456789abcdef0123456789abcdef:fedcba9876543210fedcba9876543210").is_some());
    assert!(parse_key(KEY).is_some());
    assert!(parse_key("corta").is_none());
    assert!(parse_key("zz23456789abcdef0123456789abcdef").is_none());
    assert!(parse_key(&"ab".repeat(24)).is_none(), "AES-256 no soportado");
}
