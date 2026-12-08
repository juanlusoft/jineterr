//! Descifrado CENC propio: ejemplos reales empaquetados con Shaka (cifrado y en claro, mismo contenido)
//! y, para `cbcs`, `cbc1`, varias claves y grupos `seig`, fragmentos sintéticos construidos y cifrados aquí
//! (con un cifrador escrito en la prueba y comprobado contra los vectores NIST SP 800-38A).
use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use jineterr::cenc::{KeySet, Scheme, cbc_decrypt, decrypt_segment, decrypt_segment_keys, init_kid, parse_key, strip_init};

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
    assert!(parse_key("ñ123456789abcdef0123456789abcde").is_none(), "no ASCII: sin panic");
}

// ---------------------------------------------------------------- fragmentos sintéticos

type Ctr = ctr::Ctr128BE<Aes128>;

const KID_V: &str = "0123456789abcdef0123456789abcdef";
const KEY_V: &str = "fedcba9876543210fedcba9876543210";
const KID_A: &str = "00112233445566778899aabbccddeeff";
const KEY_A: &str = "ffeeddccbbaa99887766554433221100";
// Los mismos en base64url (forma del JSON de inputstream.adaptive).
const KID_V_B64: &str = "ASNFZ4mrze8BI0VniavN7w";
const KEY_V_B64: &str = "_ty6mHZUMhD-3LqYdlQyEA";
const KID_A_B64: &str = "ABEiM0RVZneImaq7zN3u_w";
const KEY_A_B64: &str = "_-7dzLuqmYh3ZlVEMyIRAA";
const CONST_IV: &str = "0a0b0c0d0e0f00010203040506070809";

// NIST SP 800-38A: F.2.2 (CBC-AES128.Decrypt) y F.5.1 (CTR-AES128.Encrypt).
const NIST_KEY: &str = "2b7e151628aed2a6abf7158809cf4f3c";
const NIST_IV: &str = "000102030405060708090a0b0c0d0e0f";
const NIST_CTR: &str = "f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff";
const NIST_PT: &str = "6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e5130c81c46a35ce411e5fbc1191a0a52eff69f2445df4f9b17ad2b417be66c3710";
const NIST_CBC_CT: &str = "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b273bed6b8e3c1743b7116e69e222295163ff1caa1681fac09120eca307586e1a7";
const NIST_CTR_CT: &str = "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff5ae4df3edbd5d35e5b4f09020db03eab1e031dda2fbe03d1792170a0f3009cee";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect()
}

fn h16(s: &str) -> [u8; 16] {
    unhex(s).try_into().unwrap()
}

fn pad16(iv: &[u8]) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[..iv.len()].copy_from_slice(iv);
    v
}

/// Datos pseudoaleatorios deterministas.
fn data(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 24) as u8
        })
        .collect()
}

fn bx(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(ty);
    v.extend_from_slice(payload);
    v
}

/// Carga de una FullBox: versión, flags (24 bits) y el resto.
fn full(version: u8, flags: u32, rest: &[u8]) -> Vec<u8> {
    let mut v = vec![version];
    v.extend_from_slice(&flags.to_be_bytes()[1..]);
    v.extend_from_slice(rest);
    v
}

/// Caja `tenc` (con IV constante si `iv_size` es 0).
fn tenc(version: u8, crypt: u8, skip: u8, iv_size: u8, kid: &[u8; 16], const_iv: &[u8]) -> Vec<u8> {
    let mut r = vec![0, if version >= 1 { (crypt << 4) | skip } else { 0 }, 1, iv_size];
    r.extend_from_slice(kid);
    if iv_size == 0 {
        r.push(const_iv.len() as u8);
        r.extend_from_slice(const_iv);
    }
    bx(b"tenc", &full(version, 0, &r))
}

/// `init` cifrado mínimo: ftyp + moov(mvhd, trak/mdia/minf/stbl(stsd(encv|enca con sinf), extra)).
fn mk_init_with(video: bool, scheme: &[u8; 4], tenc_box: &[u8], stbl_extra: &[u8]) -> Vec<u8> {
    let (ety, fixed, orig): (&[u8; 4], usize, &[u8; 4]) = if video { (b"encv", 78, b"avc1") } else { (b"enca", 28, b"mp4a") };
    let mut schm = scheme.to_vec();
    schm.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    let sinf = bx(b"sinf", &[bx(b"frma", orig), bx(b"schm", &full(0, 0, &schm)), bx(b"schi", tenc_box)].concat());
    let mut entry = vec![0u8; fixed];
    entry.extend(bx(if video { b"avcC" } else { b"esds" }, &[1, 2, 3, 4]));
    entry.extend(sinf);
    let stsd = bx(b"stsd", &[full(0, 0, &1u32.to_be_bytes()), bx(ety, &entry)].concat());
    let stbl = bx(b"stbl", &[stsd, stbl_extra.to_vec()].concat());
    let trak = bx(b"trak", &bx(b"mdia", &bx(b"minf", &stbl)));
    [bx(b"ftyp", b"isom\0\0\0\0isom"), bx(b"moov", &[bx(b"mvhd", &[0u8; 100]), trak].concat())].concat()
}

fn mk_init(video: bool, scheme: &[u8; 4], tenc_box: &[u8]) -> Vec<u8> {
    mk_init_with(video, scheme, tenc_box, &[])
}

/// Muestra cifrada: datos, IV tal cual va en `senc` y subsamples (en claro, protegidos).
struct Smp {
    enc: Vec<u8>,
    iv: Vec<u8>,
    subs: Vec<(u16, u32)>,
}

/// Segmento styp + moof(mfhd, traf(tfhd, tfdt, trun, senc, saiz, saio, `extra`)) + mdat.
fn mk_seg(samples: &[Smp], use_subs: bool, extra: &[u8]) -> Vec<u8> {
    let moof_for = |off: i32| {
        let mut trun = (samples.len() as u32).to_be_bytes().to_vec();
        trun.extend_from_slice(&off.to_be_bytes());
        for s in samples {
            trun.extend_from_slice(&(s.enc.len() as u32).to_be_bytes());
        }
        let mut senc = (samples.len() as u32).to_be_bytes().to_vec();
        for s in samples {
            senc.extend_from_slice(&s.iv);
            if use_subs {
                senc.extend_from_slice(&(s.subs.len() as u16).to_be_bytes());
                for (c, e) in &s.subs {
                    senc.extend_from_slice(&c.to_be_bytes());
                    senc.extend_from_slice(&e.to_be_bytes());
                }
            }
        }
        let traf = [
            bx(b"tfhd", &full(0, 0x02_0000, &1u32.to_be_bytes())),
            bx(b"tfdt", &full(1, 0, &0u64.to_be_bytes())),
            bx(b"trun", &full(0, 0x201, &trun)),
            bx(b"senc", &full(0, if use_subs { 2 } else { 0 }, &senc)),
            bx(b"saiz", &full(0, 0, &[0, 0, 0, 0, 1])),
            bx(b"saio", &full(0, 0, &[0, 0, 0, 1, 0, 0, 0, 0])),
            extra.to_vec(),
        ]
        .concat();
        bx(b"moof", &[bx(b"mfhd", &full(0, 0, &1u32.to_be_bytes())), bx(b"traf", &traf)].concat())
    };
    // data_offset (desde el inicio del moof) = tamaño del moof + cabecera del mdat
    let len = moof_for(0).len();
    let moof = moof_for(len as i32 + 8);
    let mdat: Vec<u8> = samples.iter().flat_map(|s| s.enc.clone()).collect();
    [bx(b"styp", b"msdh\0\0\0\0msdh"), moof, bx(b"mdat", &mdat)].concat()
}

/// CBC hacia delante sobre los bloques enteros (cifrador de la prueba, independiente del de `cenc.rs`).
fn cbc_enc_blocks(aes: &Aes128, prev: &mut [u8; 16], data: &mut [u8]) {
    for blk in data.chunks_exact_mut(16) {
        for (x, p) in blk.iter_mut().zip(prev.iter()) {
            *x ^= *p;
        }
        aes.encrypt_block(GenericArray::from_mut_slice(blk));
        prev.copy_from_slice(blk);
    }
}

/// `cbcs` en un tramo protegido, contado en índices de bloque: `crypt` cifrados y `skip` en claro.
fn cbcs_enc_range(aes: &Aes128, iv: &[u8; 16], data: &mut [u8], crypt: usize, skip: usize) {
    let mut prev = *iv;
    let whole = data.len() / 16;
    let mut b = 0;
    while b < whole {
        let n = if crypt == 0 || skip == 0 { whole - b } else { crypt.min(whole - b) };
        cbc_enc_blocks(aes, &mut prev, &mut data[b * 16..(b + n) * 16]);
        b += n + skip;
    }
}

#[derive(Clone, Copy)]
enum Enc {
    Ctr,
    Cbcs(usize, usize),
    Cbc1,
}

/// Cifra una muestra como un empaquetador. `subs` vacío = muestra entera protegida.
fn encrypt(plain: &[u8], subs: &[(u16, u32)], how: Enc, key: &[u8; 16], iv: &[u8; 16]) -> Vec<u8> {
    let mut d = plain.to_vec();
    let mut ranges = vec![];
    if subs.is_empty() {
        ranges.push((0, d.len()));
    } else {
        let mut o = 0;
        for &(c, e) in subs {
            o += c as usize;
            ranges.push((o, o + e as usize));
            o += e as usize;
        }
        assert_eq!(o, d.len(), "los subsamples cubren la muestra");
    }
    let aes = <Aes128 as KeyInit>::new(key.into());
    match how {
        Enc::Ctr => {
            let mut c = <Ctr as KeyIvInit>::new(key.into(), iv.into());
            for (a, b) in ranges {
                c.apply_keystream(&mut d[a..b]);
            }
        }
        Enc::Cbc1 => {
            let mut prev = *iv;
            for (a, b) in ranges {
                cbc_enc_blocks(&aes, &mut prev, &mut d[a..b]);
            }
        }
        Enc::Cbcs(crypt, skip) => {
            for (a, b) in ranges {
                cbcs_enc_range(&aes, iv, &mut d[a..b], crypt, skip);
            }
        }
    }
    d
}

fn smp(plain: &[u8], subs: &[(u16, u32)], how: Enc, key: &[u8; 16], senc_iv: &[u8], iv16: &[u8; 16]) -> Smp {
    Smp { enc: encrypt(plain, subs, how, key, iv16), iv: senc_iv.to_vec(), subs: subs.to_vec() }
}

fn mdat_of(b: &[u8]) -> Vec<u8> {
    top(b).into_iter().find(|x| x.0 == "mdat").unwrap().1
}

/// Salida limpia: muestras en claro, sin cajas de cifrado y con el data_offset apuntando al mdat.
fn check_clean(out: &[u8], plain: &[u8]) {
    assert_eq!(mdat_of(out), plain, "las muestras descifradas no coinciden");
    for tag in [b"senc", b"saiz", b"saio", b"seig"] {
        assert!(!contains(out, tag), "queda {}", String::from_utf8_lossy(tag));
    }
    let t = top(out);
    let moof = t.iter().find(|b| b.0 == "moof").unwrap();
    let p = moof.1.windows(4).position(|w| w == b"trun").unwrap();
    let trun = &moof.1[p + 4..];
    let off = i32::from_be_bytes(trun[8..12].try_into().unwrap()) as usize;
    let mdat_pos = t.iter().find(|b| b.0 == "mdat").unwrap().2;
    assert_eq!(moof.2 + off, mdat_pos + 8, "data_offset apunta al primer byte de muestra");
    assert_eq!(t.iter().map(|b| b.1.len() + 8).sum::<usize>(), out.len());
}

/// Truncados y bytes cambiados en todas las posiciones: error o resultado, nunca panic.
fn no_panic(init: &[u8], seg: &[u8], keys: &KeySet) {
    let info = strip_init(init).unwrap().1;
    for n in 0..init.len() {
        let _ = strip_init(&init[..n]);
        let _ = init_kid(&init[..n]);
    }
    for n in 0..seg.len() {
        let _ = decrypt_segment_keys(&seg[..n], keys, info);
    }
    for i in 0..init.len() {
        for v in [0x00, 0xff, 0x80, 0x01] {
            let mut m = init.to_vec();
            m[i] = v;
            let _ = strip_init(&m);
            let _ = init_kid(&m);
        }
    }
    for i in 0..seg.len() {
        for v in [0x00, 0xff, 0x80, 0x01, 0x10] {
            let mut m = seg.to_vec();
            m[i] = v;
            let _ = decrypt_segment_keys(&m, keys, info);
        }
    }
}

#[test]
fn cbc_nist_sp800_38a() {
    let (key, iv) = (h16(NIST_KEY), h16(NIST_IV));
    let (pt, ct) = (unhex(NIST_PT), unhex(NIST_CBC_CT));
    let mut d = ct.clone();
    cbc_decrypt(&key, &iv, &mut d);
    assert_eq!(d, pt, "CBC escrito a mano frente a NIST");
    // el cifrador de las pruebas también da el vector: así las pruebas de ida y vuelta no se validan a sí mismas
    let mut e = pt.clone();
    cbc_enc_blocks(&<Aes128 as KeyInit>::new((&key).into()), &mut iv.clone(), &mut e);
    assert_eq!(e, ct);
    // bloque parcial final: queda igual
    let mut d2 = ct[..40].to_vec();
    cbc_decrypt(&key, &iv, &mut d2);
    assert_eq!(&d2[..32], &pt[..32]);
    assert_eq!(&d2[32..], &ct[32..40]);
    // CTR de la prueba frente a NIST
    let mut c = unhex(NIST_PT);
    <Ctr as KeyIvInit>::new((&key).into(), (&h16(NIST_CTR)).into()).apply_keystream(&mut c);
    assert_eq!(c, unhex(NIST_CTR_CT));
}

#[test]
fn vectores_nist_a_traves_del_segmento() {
    let key = h16(NIST_KEY);
    let kid = h16(KID_A);
    let pt = unhex(NIST_PT);
    // cbcs 0:0 con IV constante = CBC de la muestra entera
    let (_, info) = strip_init(&mk_init(false, b"cbcs", &tenc(1, 0, 0, 0, &kid, &h16(NIST_IV)))).unwrap();
    let seg = mk_seg(&[Smp { enc: unhex(NIST_CBC_CT), iv: vec![], subs: vec![] }], false, &[]);
    check_clean(&decrypt_segment(&seg, &key, info).unwrap(), &pt);
    // cbc1 con IV de 16 bytes por muestra
    let (_, info) = strip_init(&mk_init(false, b"cbc1", &tenc(0, 0, 0, 16, &kid, &[]))).unwrap();
    assert_eq!(info.scheme, Scheme::Cbc1);
    let seg = mk_seg(&[Smp { enc: unhex(NIST_CBC_CT), iv: unhex(NIST_IV), subs: vec![] }], false, &[]);
    check_clean(&decrypt_segment(&seg, &key, info).unwrap(), &pt);
    // cenc con IV de 16 bytes
    let (_, info) = strip_init(&mk_init(false, b"cenc", &tenc(0, 0, 0, 16, &kid, &[]))).unwrap();
    assert_eq!(info.scheme, Scheme::Cenc);
    let seg = mk_seg(&[Smp { enc: unhex(NIST_CTR_CT), iv: unhex(NIST_CTR), subs: vec![] }], false, &[]);
    check_clean(&decrypt_segment(&seg, &key, info).unwrap(), &pt);
}

#[test]
fn cbcs_video_patron_1_9_con_subsamples() {
    let (kid, key, civ) = (h16(KID_V), h16(KEY_V), h16(CONST_IV));
    let init = mk_init(true, b"cbcs", &tenc(1, 1, 9, 0, &kid, &civ));
    let (clear_init, info) = strip_init(&init).unwrap();
    assert_eq!((info.scheme, info.iv_size, info.crypt_byte_block, info.skip_byte_block), (Scheme::Cbcs, 0, 1, 9));
    assert_eq!((info.kid, info.constant_iv), (kid, civ));
    assert!(contains(&clear_init, b"avc1") && contains(&clear_init, b"avcC"));
    for tag in [b"sinf", b"encv", b"tenc", b"schm", b"frma"] {
        assert!(!contains(&clear_init, tag), "queda {}", String::from_utf8_lossy(tag));
    }
    assert_eq!(top(&clear_init).iter().map(|b| b.1.len() + 8).sum::<usize>(), clear_init.len());
    let shapes: Vec<Vec<(u16, u32)>> = vec![
        vec![(5, 405)],                  // 25 bloques (cifrados el 0, el 10 y el 20) + 5 bytes sueltos en claro
        vec![(10, 12), (3, 200)],        // subsample de 12 bytes (< 16: en claro) y otro con el IV reiniciado
        vec![(0, 32), (7, 0), (2, 170)], // tramo protegido vacío en medio
        vec![(4, 16 * 30)],              // 30 bloques exactos
    ];
    let (mut plains, mut smps) = (vec![], vec![]);
    for (i, subs) in shapes.iter().enumerate() {
        let n: usize = subs.iter().map(|(c, e)| *c as usize + *e as usize).sum();
        let p = data(n, i as u32 + 1);
        smps.push(smp(&p, subs, Enc::Cbcs(1, 9), &key, &[], &civ));
        plains.push(p);
    }
    // el cifrado toca solo los bloques del patrón
    assert_ne!(&smps[0].enc[5..21], &plains[0][5..21], "bloque 0 cifrado");
    assert_eq!(&smps[0].enc[21..165], &plains[0][21..165], "bloques 1..9 en claro");
    assert_ne!(&smps[0].enc[165..181], &plains[0][165..181], "bloque 10 cifrado");
    assert_eq!(&smps[0].enc[405..], &plains[0][405..], "bloque parcial final en claro");
    assert_eq!(&smps[1].enc[..25], &plains[1][..25], "subsample corto en claro");
    let seg = mk_seg(&smps, true, &[]);
    let out = decrypt_segment(&seg, &key, info).unwrap();
    check_clean(&out, &plains.concat());
    // con varias claves se elige la del KID de la pista
    let keys = KeySet::parse(&format!("{KID_A}:{KEY_A},{KID_V}:{KEY_V}")).unwrap();
    assert_eq!(decrypt_segment_keys(&seg, &keys, info).unwrap(), out);
    // con otro patrón sale otra cosa (el patrón del tenc se aplica de verdad)
    let mut other = info;
    other.skip_byte_block = 8;
    assert_ne!(mdat_of(&decrypt_segment(&seg, &key, other).unwrap()), plains.concat());
    no_panic(&init, &seg, &keys);
}

#[test]
fn cbcs_audio_0_0_iv_constante() {
    let (kid, key) = (h16(KID_A), h16(KEY_A));
    let civ8 = [1u8, 2, 3, 4, 5, 6, 7, 8]; // IV constante de 8 bytes: se completa con ceros
    let init = mk_init(false, b"cbcs", &tenc(1, 0, 0, 0, &kid, &civ8));
    let (clear_init, info) = strip_init(&init).unwrap();
    assert!(contains(&clear_init, b"mp4a") && !contains(&clear_init, b"enca") && !contains(&clear_init, b"sinf"));
    assert_eq!((info.iv_size, info.crypt_byte_block, info.skip_byte_block, info.constant_iv), (0, 0, 0, pad16(&civ8)));
    let (mut plains, mut smps) = (vec![], vec![]);
    for (i, n) in [100usize, 16, 7, 0, 333].into_iter().enumerate() {
        let p = data(n, 10 + i as u32);
        smps.push(smp(&p, &[], Enc::Cbcs(0, 0), &key, &[], &pad16(&civ8)));
        plains.push(p);
    }
    assert_ne!(&smps[0].enc[..96], &plains[0][..96], "6 bloques cifrados");
    assert_eq!(&smps[0].enc[96..], &plains[0][96..], "4 bytes en claro");
    assert_eq!(smps[2].enc, plains[2], "menos de un bloque: en claro");
    let seg = mk_seg(&smps, false, &[]);
    let out = decrypt_segment(&seg, &key, info).unwrap();
    check_clean(&out, &plains.concat());
    // `tenc` versión 0 (sin campo de patrón): igual
    let (_, info0) = strip_init(&mk_init(false, b"cbcs", &tenc(0, 0, 0, 0, &kid, &civ8))).unwrap();
    assert_eq!(decrypt_segment(&seg, &key, info0).unwrap(), out);
    no_panic(&init, &seg, &KeySet::single(key));
}

#[test]
fn cbc1_encadenado_entre_subsamples() {
    let (kid, key) = (h16(KID_V), h16(KEY_V));
    let init = mk_init(true, b"cbc1", &tenc(0, 0, 0, 16, &kid, &[]));
    let (_, info) = strip_init(&init).unwrap();
    let (mut plains, mut smps) = (vec![], vec![]);
    for (i, subs) in [vec![(16u16, 32u32), (5, 48)], vec![(3, 160)]].iter().enumerate() {
        let n: usize = subs.iter().map(|(c, e)| *c as usize + *e as usize).sum();
        let p = data(n, 30 + i as u32);
        let iv = data(16, 40 + i as u32);
        smps.push(smp(&p, subs, Enc::Cbc1, &key, &iv, &pad16(&iv)));
        plains.push(p);
    }
    let seg = mk_seg(&smps, true, &[]);
    check_clean(&decrypt_segment(&seg, &key, info).unwrap(), &plains.concat());
}

/// Muestras `cenc` de una pista con IV de 8 bytes y subsamples.
fn cenc_track(video: bool, kid: &[u8; 16], key: &[u8; 16], seed: u32) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let init = mk_init(video, b"cenc", &tenc(0, 0, 0, 8, kid, &[]));
    let (mut plains, mut smps) = (vec![], vec![]);
    for (i, subs) in [vec![(7u16, 100u32)], vec![(2, 30), (9, 41)], vec![]].iter().enumerate() {
        let n: usize = if subs.is_empty() { 77 } else { subs.iter().map(|(c, e)| *c as usize + *e as usize).sum() };
        let p = data(n, seed + i as u32);
        let iv = data(8, seed + 100 + i as u32);
        smps.push(smp(&p, subs, Enc::Ctr, key, &iv, &pad16(&iv)));
        plains.push(p);
    }
    // la muestra sin subsamples va entera cifrada: en senc lleva 0 subsamples
    (init, mk_seg(&smps, true, &[]), plains.concat())
}

#[test]
fn cenc_con_un_kid_para_video_y_otro_para_audio() {
    let (kv, ka) = (h16(KEY_V), h16(KEY_A));
    let (iv_kid, ia_kid) = (h16(KID_V), h16(KID_A));
    let (vinit, vseg, vplain) = cenc_track(true, &iv_kid, &kv, 1);
    let (ainit, aseg, aplain) = cenc_track(false, &ia_kid, &ka, 50);
    assert_eq!((init_kid(&vinit), init_kid(&ainit)), (Some(iv_kid), Some(ia_kid)));
    let (_, vi) = strip_init(&vinit).unwrap();
    let (_, ai) = strip_init(&ainit).unwrap();
    assert_eq!((vi.kid, ai.kid, vi.iv_size), (iv_kid, ia_kid, 8));
    let spec = format!("{KID_V}:{KEY_V},{KID_A}:{KEY_A}");
    let keys = KeySet::parse(&spec).unwrap();
    check_clean(&decrypt_segment_keys(&vseg, &keys, vi).unwrap(), &vplain);
    check_clean(&decrypt_segment_keys(&aseg, &keys, ai).unwrap(), &aplain);
    // la clave equivocada da otros datos (la elección por KID importa)
    let wrong = decrypt_segment(&aseg, &kv, ai).unwrap();
    assert_ne!(mdat_of(&wrong), aplain);
    // el KID sale del MPD si el tenc lo trae a cero (lo hace stream.rs): con el del audio, funciona
    let mut zero = ai;
    zero.kid = [0; 16];
    assert!(decrypt_segment_keys(&aseg, &keys, zero).is_err());
    zero.kid = ia_kid;
    check_clean(&decrypt_segment_keys(&aseg, &keys, zero).unwrap(), &aplain);
    no_panic(&vinit, &vseg, &keys);
}

#[test]
fn kid_sin_clave_da_error_con_el_kid() {
    let (ka, ia_kid) = (h16(KEY_A), h16(KID_A));
    let (ainit, aseg, aplain) = cenc_track(false, &ia_kid, &ka, 70);
    let (_, ai) = strip_init(&ainit).unwrap();
    let keys = KeySet::parse(&format!("{KID_V}:{KEY_V},{}:{KEY_A}", "ab".repeat(16))).unwrap();
    let e = keys.for_kid(Some(&ia_kid)).unwrap_err();
    assert!(e.contains(KID_A) && e.contains("falta la clave"), "{e}");
    let e = decrypt_segment_keys(&aseg, &keys, ai).err().unwrap();
    assert!(e.contains(KID_A), "{e}");
    // una sola clave (aunque su KID no coincida, o sin KID): se usa para todo, como antes
    for spec in [format!("{KID_V}:{KEY_A}"), KEY_A.to_string(), format!("{KID_A}:{KEY_A}")] {
        let one = KeySet::parse(&spec).unwrap();
        check_clean(&decrypt_segment_keys(&aseg, &one, ai).unwrap(), &aplain);
    }
}

#[test]
fn clave_unica_compatible_con_lo_guardado() {
    // La forma guardada hasta ahora (`KID:KEY`) descifra igual por las dos funciones.
    let keys = KeySet::parse(&format!("0123456789abcdef0123456789abcdef:{KEY}")).unwrap();
    assert_eq!(keys.len(), 1);
    for (init, enc) in [("enc_v_init.mp4", "enc_v_seg.m4s"), ("enc_a_init.mp4", "enc_a_seg.m4s")] {
        let (_, info) = strip_init(&fx(init)).unwrap();
        assert_eq!(info.scheme, Scheme::Cenc);
        assert_eq!(decrypt_segment_keys(&fx(enc), &keys, info).unwrap(), decrypt_segment(&fx(enc), &parse_key(KEY).unwrap(), info).unwrap());
        assert_eq!(init_kid(&fx(init)), Some(info.kid));
    }
}

#[test]
fn formatos_de_clave() {
    let (kv, ka) = (h16(KEY_V), h16(KEY_A));
    let (iv_kid, ia_kid) = (h16(KID_V), h16(KID_A));
    for spec in [
        format!("{KID_V}:{KEY_V},{KID_A}:{KEY_A}"),
        format!("{}:{}, {KID_A}:{KEY_A},", KID_V.to_uppercase(), KEY_V.to_uppercase()),
        format!("{{{KID_V}:{KEY_V},{KID_A}:{KEY_A}}}"),
        format!("{{\"{KID_V}\":\"{KEY_V}\",\"{KID_A}\":\"{KEY_A}\"}}"),
        format!(r#"{{"keys":[{{"kty":"oct","k":"{KEY_V_B64}","kid":"{KID_V_B64}"}},{{"kty":"oct","k":"{KEY_A_B64}","kid":"{KID_A_B64}"}}],"type":"temporary"}}"#),
        format!(r#"{{"keys":[{{"kid":"{KID_V}","k":"{KEY_V}"}},{{"kid":"{KID_A}","k":"{KEY_A}"}}]}}"#),
        format!(r#"{{"org.w3.clearkey":{{"license":{{"keyids":{{"{KID_V}":"{KEY_V}","{KID_A}":"{KEY_A}"}}}}}}}}"#),
        format!("01234567-89ab-cdef-0123-456789abcdef:{KEY_V},{KID_A}:{KEY_A}"),
    ] {
        let k = KeySet::parse(&spec).unwrap();
        assert_eq!(k.len(), 2, "{spec}");
        assert_eq!(k.for_kid(Some(&iv_kid)).unwrap(), &kv[..], "{spec}");
        assert_eq!(k.for_kid(Some(&ia_kid)).unwrap(), &ka[..], "{spec}");
        assert_eq!(k.aes128(&ia_kid).unwrap(), ka);
        let e = k.for_kid(Some(&[9u8; 16])).unwrap_err();
        assert!(e.contains("09090909090909090909090909090909"), "{e}");
        assert!(k.for_kid(None).is_err(), "varias claves y KID desconocido");
    }
    // una sola clave: vale para cualquier KID (como antes)
    for spec in [format!("{KID_V}:{KEY_V}"), KEY_V.to_string(), format!("{{\"{KID_V}\":\"{KEY_V}\"}}"), format!(r#"{{"keys":[{{"kty":"oct","k":"{KEY_V_B64}","kid":"{KID_V_B64}"}}]}}"#)] {
        let k = KeySet::parse(&spec).unwrap();
        assert_eq!(k.len(), 1, "{spec}");
        assert_eq!(k.for_kid(Some(&ia_kid)).unwrap(), &kv[..]);
        assert_eq!(k.for_kid(None).unwrap(), &kv[..]);
    }
    // AES-256: se acepta (la usaría ffmpeg) pero no vale para el descifrado propio
    let k = KeySet::parse(&format!("{KID_V}:{}", "ab".repeat(32))).unwrap();
    assert!(k.aes128(&iv_kid).is_err());
    let many = (0..40).map(|i| format!("{i:032x}:{KEY_V}")).collect::<Vec<_>>().join(",");
    for bad in [String::new(), "   ".into(), "zz".into(), "corta".into(), format!("{KID_V}:{KEY_V},basura"), many, "ñ".repeat(16)] {
        assert!(KeySet::parse(&bad).is_err(), "{bad}");
    }
}

/// `sgpd` de tipo `seig` (versión 1, entradas de 20 bytes) y `sbgp` (muestras, índice de grupo).
fn sgpd_seig(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut p = b"seig".to_vec();
    p.extend_from_slice(&20u32.to_be_bytes());
    p.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for e in entries {
        p.extend_from_slice(e);
    }
    bx(b"sgpd", &full(1, 0, &p))
}

fn seig_entry(protected: bool, iv_size: u8, kid: &[u8; 16]) -> Vec<u8> {
    let mut e = vec![0, 0, protected as u8, iv_size];
    e.extend_from_slice(kid);
    e
}

fn sbgp_seig(runs: &[(u32, u32)]) -> Vec<u8> {
    let mut p = b"seig".to_vec();
    p.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (n, g) in runs {
        p.extend_from_slice(&n.to_be_bytes());
        p.extend_from_slice(&g.to_be_bytes());
    }
    bx(b"sbgp", &full(0, 0, &p))
}

#[test]
fn grupos_seig_cambian_kid_y_protegido_por_muestra() {
    let (kv, ka) = (h16(KEY_V), h16(KEY_A));
    let (iv_kid, ia_kid) = (h16(KID_V), h16(KID_A));
    let init = mk_init(true, b"cenc", &tenc(0, 0, 0, 8, &iv_kid, &[]));
    let (_, info) = strip_init(&init).unwrap();
    // muestra 0: tenc (KID_V); 1: grupo 1 del fragmento (KID_A); 2: grupo 2 (sin cifrar); 3: tenc
    let (mut plains, mut smps) = (vec![], vec![]);
    for i in 0..4u32 {
        let p = data(90 + i as usize, 200 + i);
        let iv = data(8, 300 + i);
        let s = match i {
            1 => smp(&p, &[(4, 86 + i)], Enc::Ctr, &ka, &iv, &pad16(&iv)),
            2 => Smp { enc: p.clone(), iv: vec![], subs: vec![] },
            _ => smp(&p, &[(4, 86 + i)], Enc::Ctr, &kv, &iv, &pad16(&iv)),
        };
        smps.push(s);
        plains.push(p);
    }
    let groups = [sgpd_seig(&[seig_entry(true, 8, &ia_kid), seig_entry(false, 0, &[0; 16])]), sbgp_seig(&[(1, 0), (1, 0x10001), (1, 0x10002), (1, 0)])].concat();
    let seg = mk_seg(&smps, true, &groups);
    let keys = KeySet::parse(&format!("{KID_V}:{KEY_V},{KID_A}:{KEY_A}")).unwrap();
    check_clean(&decrypt_segment_keys(&seg, &keys, info).unwrap(), &plains.concat());
    // falta la clave del grupo: error con su KID
    let only_v = KeySet::parse(&format!("{KID_V}:{KEY_V},{}:{KEY_A}", "cd".repeat(16))).unwrap();
    assert!(decrypt_segment_keys(&seg, &only_v, info).err().unwrap().contains(KID_A));
    // índice de grupo del init (sin sgpd en el init): error, no panic
    let bad = mk_seg(&smps, true, &[sgpd_seig(&[seig_entry(true, 8, &ia_kid)]), sbgp_seig(&[(1, 0), (1, 1)])].concat());
    assert!(decrypt_segment_keys(&bad, &keys, info).is_err());
    // grupo fuera de rango y sgpd con contadores absurdos: error
    let bad = mk_seg(&smps, true, &[sgpd_seig(&[]), sbgp_seig(&[(4, 0x10005)])].concat());
    assert!(decrypt_segment_keys(&bad, &keys, info).is_err());
    let mut huge = b"seig".to_vec();
    huge.extend_from_slice(&20u32.to_be_bytes());
    huge.extend_from_slice(&u32::MAX.to_be_bytes());
    let bad = mk_seg(&smps, true, &[bx(b"sgpd", &full(1, 0, &huge)), sbgp_seig(&[(u32::MAX, 0x10001)])].concat());
    assert!(decrypt_segment_keys(&bad, &keys, info).is_err());
    no_panic(&init, &seg, &keys);
    // grupos seig en el propio init: lo descifra ffmpeg
    assert!(strip_init(&mk_init_with(true, b"cenc", &tenc(0, 0, 0, 8, &iv_kid, &[]), &sgpd_seig(&[seig_entry(true, 8, &ia_kid)]))).is_err());
}

#[test]
fn esquemas_y_configuraciones_no_soportados_van_a_ffmpeg() {
    let kid = h16(KID_V);
    for (scheme, t) in [
        (b"cens", tenc(1, 1, 9, 8, &kid, &[])),             // CTR con patrón
        (b"cenc", tenc(1, 1, 9, 8, &kid, &[])),             // cenc con patrón
        (b"cenc", tenc(0, 0, 0, 0, &kid, &[1; 16])),        // cenc con IV constante
        (b"cbcs", tenc(1, 0, 9, 0, &kid, &[1; 16])),        // patrón 0:9
        (b"cbcs", tenc(1, 1, 9, 0, &kid, &[1; 4])),         // IV constante de 4 bytes
        (b"cbcs", tenc(1, 1, 9, 4, &kid, &[])),             // IV por muestra de 4 bytes
        (b"cbc1", tenc(1, 1, 9, 16, &kid, &[])),            // cbc1 con patrón
        (b"abcd", tenc(0, 0, 0, 8, &kid, &[])),
    ] {
        let init = mk_init(true, scheme, &t);
        assert!(strip_init(&init).is_err(), "{}", String::from_utf8_lossy(scheme));
        // el KID sigue disponible para elegir la clave de ffmpeg
        assert_eq!(init_kid(&init), Some(kid));
    }
    // pista no protegida en el tenc
    let mut t = tenc(0, 0, 0, 8, &kid, &[]);
    t[8 + 6] = 0;
    assert!(strip_init(&mk_init(true, b"cenc", &t)).is_err());
}
