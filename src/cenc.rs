//! Descifrado Common Encryption de MP4 fragmentado, hecho aquí en vez de en ffmpeg.
//!
//! ffmpeg guarda información de cifrado por cada muestra y no la libera: con streams cifrados su
//! memoria crece sin parar (≈2 MB por minuto a 50 fps), mientras que con vídeo en claro se queda plana.
//! Este módulo (1) quita la cifra del `init` y (2) descifra cada segmento y elimina las cajas de
//! cifrado, de modo que ffmpeg recibe MP4 normal.
//!
//! Esquemas: `cenc` (AES-128-CTR), `cbcs` (AES-128-CBC con patrón, IV constante o por muestra) y `cbc1`
//! (AES-128-CBC completo). `cens` y cualquier otro se dejan a ffmpeg. Puede haber varias claves: cada
//! muestra usa la de su KID (el del `tenc` o el de su grupo `seig`).
use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, KeyInit};
use ctr::cipher::{KeyIvInit, StreamCipher};

type Cipher = ctr::Ctr128BE<Aes128>;

/// Esquema de protección de la pista (`schm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// AES-128-CTR (subsamples).
    Cenc,
    /// AES-128-CBC con patrón de bloques; el IV vuelve a empezar en cada subsample.
    Cbcs,
    /// AES-128-CBC completo, encadenado a lo largo de la muestra.
    Cbc1,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackInfo {
    /// Bytes de IV por muestra (8 o 16; 0 = IV constante, solo en `cbcs`).
    pub iv_size: u8,
    pub scheme: Scheme,
    /// KID por defecto de la pista (`tenc`).
    pub kid: [u8; 16],
    /// Patrón de `cbcs`: bloques de 16 bytes cifrados y en claro (0:0 = todos los bloques enteros cifrados).
    pub crypt_byte_block: u8,
    pub skip_byte_block: u8,
    /// IV constante (con `iv_size` 0), completado con ceros hasta 16 bytes.
    pub constant_iv: [u8; 16],
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Lee la cabecera de la caja en `off`: (tamaño total, tipo, tamaño de cabecera).
fn hdr(buf: &[u8], off: usize) -> Result<(usize, [u8; 4], usize), String> {
    if off + 8 > buf.len() {
        return Err("caja truncada".into());
    }
    let s = be32(&buf[off..]) as usize;
    let ty = [buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]];
    let (size, h) = match s {
        1 => {
            if off + 16 > buf.len() {
                return Err("caja truncada".into());
            }
            (u64::from_be_bytes(buf[off + 8..off + 16].try_into().unwrap()) as usize, 16)
        }
        0 => (buf.len() - off, 8),
        n => (n, 8),
    };
    if size < h || off.checked_add(size).is_none_or(|end| end > buf.len()) {
        return Err(format!("tamaño de caja no válido ({})", String::from_utf8_lossy(&ty)));
    }
    Ok((size, ty, h))
}

/// Recorre las cajas de `buf` → (tipo, carga, desplazamiento de la caja).
fn boxes(buf: &[u8]) -> Result<Vec<([u8; 4], &[u8], usize)>, String> {
    let mut v = Vec::new();
    let mut off = 0;
    while off < buf.len() {
        let (size, ty, h) = hdr(buf, off)?;
        v.push((ty, &buf[off + h..off + size], off));
        off += size;
    }
    Ok(v)
}

fn put(out: &mut Vec<u8>, ty: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(ty);
    out.extend_from_slice(payload);
}

/// ¿Es un `sbgp`/`sgpd` de tipo `seig` (grupos de muestras con otra clave u otro IV)?
fn is_seig(payload: &[u8]) -> bool {
    payload.len() >= 8 && &payload[4..8] == b"seig"
}

// ---------------------------------------------------------------- init

/// Quita la cifra del `init`: `encv`/`enca` pasan a su formato original (`frma`) y desaparece `sinf`.
/// Devuelve el `init` en claro y los datos de cifrado de la pista. Error si el esquema no se descifra aquí
/// (`cens`, otros) o la configuración no es la esperada: entonces descifra ffmpeg.
pub fn strip_init(init: &[u8]) -> Result<(Vec<u8>, TrackInfo), String> {
    let mut info = None;
    let mut out = Vec::with_capacity(init.len());
    for (ty, payload, _) in boxes(init)? {
        if &ty == b"moov" {
            put(&mut out, &ty, &strip_seq(payload, &mut info)?);
        } else {
            put(&mut out, &ty, payload);
        }
    }
    Ok((out, info.ok_or("el init no está cifrado")?))
}

fn strip_seq(buf: &[u8], info: &mut Option<TrackInfo>) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(buf.len());
    for (ty, payload, _) in boxes(buf)? {
        match &ty {
            b"trak" | b"mdia" | b"minf" | b"stbl" => put(&mut out, &ty, &strip_seq(payload, info)?),
            b"stsd" if payload.len() >= 8 => {
                let mut p = payload[..8].to_vec();
                for (ety, epay, _) in boxes(&payload[8..])? {
                    match &ety {
                        b"encv" | b"enca" => p.extend(strip_entry(&ety, epay, info)?),
                        _ => put(&mut p, &ety, epay),
                    }
                }
                put(&mut out, &ty, &p);
            }
            // Grupos `seig` del propio init (válidos para todos los fragmentos): no se descifran aquí.
            b"sgpd" if is_seig(payload) => return Err("grupos seig en el init: no soportado".into()),
            _ => put(&mut out, &ty, payload),
        }
    }
    Ok(out)
}

fn strip_entry(ty: &[u8; 4], payload: &[u8], info: &mut Option<TrackInfo>) -> Result<Vec<u8>, String> {
    let fixed = if ty == b"encv" { 78 } else { 28 };
    if payload.len() < fixed {
        return Err("entrada de muestra corta".into());
    }
    let mut body = payload[..fixed].to_vec();
    let mut orig = None;
    for (cty, cpay, _) in boxes(&payload[fixed..])? {
        if &cty == b"sinf" {
            let mut scheme = None;
            let mut tenc = None;
            for (sty, spay, _) in boxes(cpay)? {
                match &sty {
                    b"frma" if spay.len() >= 4 => orig = Some([spay[0], spay[1], spay[2], spay[3]]),
                    b"schm" if spay.len() >= 8 => {
                        scheme = Some(match &spay[4..8] {
                            b"cenc" => Scheme::Cenc,
                            b"cbcs" => Scheme::Cbcs,
                            b"cbc1" => Scheme::Cbc1,
                            s => return Err(format!("esquema {} no soportado", String::from_utf8_lossy(s))),
                        });
                    }
                    b"schi" => {
                        for (tty, tpay, _) in boxes(spay)? {
                            if &tty == b"tenc" {
                                tenc = Some(tpay);
                            }
                        }
                    }
                    _ => {}
                }
            }
            // Sin `schm` se supone `cenc`, como hacía esta función antes.
            if let Some(t) = tenc {
                *info = Some(parse_tenc(t, scheme.unwrap_or(Scheme::Cenc))?);
            }
        } else {
            put(&mut body, &cty, cpay);
        }
    }
    let orig = orig.ok_or("falta frma")?;
    let mut out = Vec::new();
    put(&mut out, &orig, &body);
    Ok(out)
}

/// `tenc`: versión/flags(4), reservado(1), patrón (v1: cifrados<<4 | en claro), protegido(1), tamaño de IV(1),
/// KID(16) y, si el tamaño de IV es 0, tamaño del IV constante(1) + IV constante.
fn parse_tenc(t: &[u8], scheme: Scheme) -> Result<TrackInfo, String> {
    if t.len() < 24 {
        return Err("tenc corto".into());
    }
    let (crypt, skip) = if t[0] >= 1 { (t[5] >> 4, t[5] & 0x0f) } else { (0, 0) };
    let (prot, ivs) = (t[6], t[7]);
    if prot != 1 {
        return Err("pista no protegida: no soportado".into());
    }
    let mut kid = [0u8; 16];
    kid.copy_from_slice(&t[8..24]);
    let mut constant_iv = [0u8; 16];
    if ivs == 0 {
        constant_iv = read_constant_iv(t, 24)?;
    }
    check_params(scheme, ivs, crypt, skip)?;
    Ok(TrackInfo { iv_size: ivs, scheme, kid, crypt_byte_block: crypt, skip_byte_block: skip, constant_iv })
}

/// IV constante en `b[at..]`: tamaño (8 o 16) y bytes, completado con ceros hasta 16.
fn read_constant_iv(b: &[u8], at: usize) -> Result<[u8; 16], String> {
    let n = *b.get(at).ok_or("falta el IV constante")? as usize;
    if !(n == 8 || n == 16) {
        return Err(format!("IV constante de {n} bytes: no soportado"));
    }
    let src = b.get(at + 1..at + 1 + n).ok_or("falta el IV constante")?;
    let mut iv = [0u8; 16];
    iv[..n].copy_from_slice(src);
    Ok(iv)
}

/// Combinaciones que se descifran aquí; el resto se deja a ffmpeg.
fn check_params(scheme: Scheme, iv_size: u8, crypt: u8, skip: u8) -> Result<(), String> {
    match (scheme, iv_size) {
        (_, 8 | 16) | (Scheme::Cbcs, 0) => {}
        (_, n) => return Err(format!("IV de {n} bytes con este esquema: no soportado")),
    }
    let pattern_ok = match scheme {
        Scheme::Cbcs => !(crypt == 0 && skip != 0),
        // En `cenc` y `cbc1` no hay patrón: uno distinto de 0:0 sería `cens` o un archivo raro.
        Scheme::Cenc | Scheme::Cbc1 => crypt == 0 && skip == 0,
    };
    if !pattern_ok {
        return Err(format!("patrón de cifrado {crypt}:{skip} no soportado"));
    }
    Ok(())
}

/// KID por defecto (`tenc`) del `init`, aunque su esquema no se descifre aquí (para elegir la clave de ffmpeg).
pub fn init_kid(init: &[u8]) -> Option<[u8; 16]> {
    fn walk(buf: &[u8], depth: u8) -> Option<[u8; 16]> {
        if depth > 12 {
            return None;
        }
        for (ty, p, _) in boxes(buf).ok()? {
            let inner = match &ty {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"sinf" | b"schi" => p,
                b"stsd" => match p.get(8..) {
                    Some(x) => x,
                    None => continue,
                },
                b"encv" => match p.get(78..) {
                    Some(x) => x,
                    None => continue,
                },
                b"enca" => match p.get(28..) {
                    Some(x) => x,
                    None => continue,
                },
                b"tenc" if p.len() >= 24 => return p[8..24].try_into().ok(),
                _ => continue,
            };
            if let Some(k) = walk(inner, depth + 1) {
                return Some(k);
            }
        }
        None
    }
    walk(init, 0)
}

// ---------------------------------------------------------------- claves

/// Máximo de pares KID:KEY de una clave (lo mismo que acepta `clearkey::normalize_key`).
const MAX_KEYS: usize = crate::clearkey::MAX_KEYS;

/// Clave ClearKey de un canal: uno o varios pares KID:KEY (o una clave suelta, sin KID).
/// Sin `Debug` a propósito: las claves no se escriben en los registros.
#[derive(Clone)]
pub struct KeySet {
    pairs: Vec<(Option<[u8; 16]>, Vec<u8>)>,
}

impl KeySet {
    /// Una sola clave AES-128 sin KID (se usa para cualquier pista).
    pub fn single(key: [u8; 16]) -> KeySet {
        KeySet { pairs: vec![(None, key.to_vec())] }
    }

    /// Lee la clave guardada (`KID:KEY`, `KID:KEY,KID:KEY`, o cualquiera de las formas que entiende
    /// `clearkey::normalize_key`) o una clave suelta en hexadecimal.
    pub fn parse(spec: &str) -> Result<KeySet, String> {
        let norm = crate::clearkey::normalize_key(spec);
        let text = norm.as_deref().unwrap_or(spec.trim());
        let mut pairs = Vec::new();
        for piece in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if pairs.len() >= MAX_KEYS {
                return Err("demasiadas claves ClearKey".into());
            }
            let (kid, key) = match piece.rsplit_once(':') {
                Some((k, v)) => (Some(k), v),
                None => (None, piece),
            };
            let key = unhex(key).filter(|k| matches!(k.len(), 16 | 24 | 32)).ok_or("clave ClearKey no válida (KID:KEY)")?;
            let kid = kid.and_then(unhex).and_then(|k| <[u8; 16]>::try_from(k.as_slice()).ok());
            pairs.push((kid, key));
        }
        if pairs.is_empty() {
            return Err("clave ClearKey vacía".into());
        }
        Ok(KeySet { pairs })
    }

    /// Número de claves.
    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// Clave de `kid`. Si no está y solo hay una clave, se usa esa (como cuando solo había una);
    /// con varias, error que nombra el KID que falta.
    pub fn for_kid(&self, kid: Option<&[u8; 16]>) -> Result<&[u8], String> {
        if let Some(k) = kid {
            if let Some((_, key)) = self.pairs.iter().find(|(pk, _)| pk.as_ref() == Some(k)) {
                return Ok(key.as_slice());
            }
        }
        if self.pairs.len() == 1 {
            return Ok(self.pairs[0].1.as_slice());
        }
        Err(match kid {
            Some(k) => format!("falta la clave del KID {}", hex(k)),
            None => "hay varias claves y no se sabe el KID de la pista".into(),
        })
    }

    /// Clave AES-128 de `kid` (para el descifrado propio).
    pub fn aes128(&self, kid: &[u8; 16]) -> Result<[u8; 16], String> {
        <[u8; 16]>::try_from(self.for_kid(Some(kid))?).map_err(|_| "la clave no es AES-128".to_string())
    }
}

/// Bytes → hexadecimal en minúsculas.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Hexadecimal (hasta 64 cifras) → bytes.
fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || s.len() % 2 != 0 || s.len() > 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

// ---------------------------------------------------------------- AES

/// Descifra en CBC los bloques enteros de `data`; `prev` es el IV al entrar y el último bloque cifrado al salir.
/// Lo que sobra de 16 bytes queda igual.
fn cbc_blocks(aes: &Aes128, prev: &mut [u8; 16], data: &mut [u8]) {
    for blk in data.chunks_exact_mut(16) {
        let mut c = [0u8; 16];
        c.copy_from_slice(blk);
        aes.decrypt_block(GenericArray::from_mut_slice(blk));
        for (x, p) in blk.iter_mut().zip(prev.iter()) {
            *x ^= *p;
        }
        *prev = c;
    }
}

/// AES-128-CBC sin relleno: P_i = D(C_i) XOR C_(i-1), con C_0 = IV. Los bytes finales que no llegan
/// a un bloque quedan en claro.
pub fn cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let aes = <Aes128 as KeyInit>::new(key.into());
    let mut prev = *iv;
    cbc_blocks(&aes, &mut prev, data);
}

/// Patrón de `cbcs` en un tramo protegido: `crypt` bloques cifrados y `skip` en claro, repetido; la cadena CBC
/// salta los bloques en claro. Con `skip` 0 (o 0:0) todos los bloques enteros van cifrados.
/// El bloque parcial del final queda en claro.
fn cbc_pattern(aes: &Aes128, iv: &[u8; 16], data: &mut [u8], crypt: u8, skip: u8) {
    let mut prev = *iv;
    if crypt == 0 || skip == 0 {
        return cbc_blocks(aes, &mut prev, data);
    }
    let (c, s) = (crypt as usize * 16, skip as usize * 16);
    let whole = data.len() / 16 * 16;
    let mut o = 0;
    while o < whole {
        let end = (o + c).min(whole);
        cbc_blocks(aes, &mut prev, &mut data[o..end]);
        o = end + s;
    }
}

/// Descifra una muestra. `subs` = (bytes en claro, bytes protegidos) por subsample; vacío = muestra entera protegida.
fn decrypt_sample(data: &mut [u8], subs: &[(usize, usize)], scheme: Scheme, key: &[u8; 16], iv: &[u8; 16], crypt: u8, skip: u8) -> Result<(), String> {
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(subs.len().max(1));
    if subs.is_empty() {
        ranges.push((0, data.len()));
    } else {
        let mut o = 0usize;
        for &(clear, enc) in subs {
            o = o.checked_add(clear).ok_or("subsample fuera de la muestra")?;
            let end = o.checked_add(enc).ok_or("subsample fuera de la muestra")?;
            if end > data.len() {
                return Err("subsample fuera de la muestra".into());
            }
            ranges.push((o, end));
            o = end;
        }
    }
    match scheme {
        Scheme::Cenc => {
            // El contador sigue de un subsample al siguiente.
            let mut c = <Cipher as KeyIvInit>::new(key.into(), iv.into());
            for (a, b) in ranges {
                c.apply_keystream(&mut data[a..b]);
            }
        }
        Scheme::Cbc1 => {
            // Una sola cadena CBC para toda la muestra.
            let aes = <Aes128 as KeyInit>::new(key.into());
            let mut prev = *iv;
            for (a, b) in ranges {
                cbc_blocks(&aes, &mut prev, &mut data[a..b]);
            }
        }
        Scheme::Cbcs => {
            // El IV vuelve a empezar en cada subsample.
            let aes = <Aes128 as KeyInit>::new(key.into());
            for (a, b) in ranges {
                cbc_pattern(&aes, iv, &mut data[a..b], crypt, skip);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- segmentos

struct Sample {
    pos: usize,
    size: usize,
}

/// Máximo de muestras aceptadas en un fragmento (`traf`).
const MAX_SAMPLES: usize = 100_000;

/// Datos de cifrado de una muestra: los del `tenc` o los de su grupo `seig`.
#[derive(Clone, Copy)]
struct Params {
    protected: bool,
    iv_size: u8,
    kid: [u8; 16],
    crypt: u8,
    skip: u8,
    constant_iv: [u8; 16],
}

impl From<TrackInfo> for Params {
    fn from(i: TrackInfo) -> Params {
        Params { protected: true, iv_size: i.iv_size, kid: i.kid, crypt: i.crypt_byte_block, skip: i.skip_byte_block, constant_iv: i.constant_iv }
    }
}

/// Entradas de un `sgpd` de tipo `seig`: reservado(1), patrón(1), protegido(1), tamaño de IV(1), KID(16)
/// y, si protegido con IV 0, IV constante.
fn parse_seig_sgpd(p: &[u8], scheme: Scheme) -> Result<Vec<Params>, String> {
    let short = || "sgpd corto".to_string();
    if p.len() < 8 {
        return Err(short());
    }
    let version = p[0];
    let mut q = 8;
    let mut default_len = 0usize;
    if version == 1 {
        default_len = be32(p.get(q..q + 4).ok_or_else(short)?) as usize;
        q += 4;
    }
    if version >= 2 {
        q += 4;
    }
    let count = be32(p.get(q..q + 4).ok_or_else(short)?) as usize;
    q += 4;
    if count > MAX_SAMPLES {
        return Err(format!("sgpd con demasiadas entradas ({count})"));
    }
    let mut v = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        let len = if version == 1 && default_len == 0 {
            let l = be32(p.get(q..q + 4).ok_or_else(short)?) as usize;
            q += 4;
            Some(l)
        } else if version == 1 {
            Some(default_len)
        } else {
            None
        };
        let e = p.get(q..).ok_or_else(short)?;
        if e.len() < 20 {
            return Err(short());
        }
        let (crypt, skip) = (e[1] >> 4, e[1] & 0x0f);
        let protected = e[2] != 0;
        let iv_size = e[3];
        let mut kid = [0u8; 16];
        kid.copy_from_slice(&e[4..20]);
        let mut used = 20;
        let mut constant_iv = [0u8; 16];
        if protected {
            if iv_size == 0 {
                constant_iv = read_constant_iv(e, 20)?;
                used = 21 + e[20] as usize;
            }
            check_params(scheme, iv_size, crypt, skip)?;
        }
        let step = match len {
            Some(l) if l < used => return Err("entrada seig corta".into()),
            Some(l) => l,
            None => used,
        };
        q = q.checked_add(step).ok_or_else(short)?;
        v.push(Params { protected, iv_size, kid, crypt, skip, constant_iv });
    }
    Ok(v)
}

/// Índice de grupo de cada muestra según un `sbgp` de tipo `seig` (0 = valores del `tenc`).
fn parse_seig_sbgp(p: &[u8], n_samples: usize) -> Result<Vec<u32>, String> {
    let short = || "sbgp corto".to_string();
    if p.len() < 8 {
        return Err(short());
    }
    let mut q = if p[0] == 1 { 12 } else { 8 };
    let count = be32(p.get(q..q + 4).ok_or_else(short)?);
    q += 4;
    let mut idx = Vec::with_capacity(n_samples);
    for _ in 0..count {
        if idx.len() >= n_samples {
            break;
        }
        let e = p.get(q..q + 8).ok_or_else(short)?;
        q += 8;
        let (n, g) = (be32(e) as usize, be32(&e[4..]));
        let take = n.min(n_samples - idx.len());
        idx.extend(std::iter::repeat_n(g, take));
    }
    idx.resize(n_samples, 0);
    Ok(idx)
}

/// Descifra un segmento (`moof`+`mdat`) con una sola clave y elimina `senc`/`saiz`/`saio`/`seig`.
pub fn decrypt_segment(seg: &[u8], key: &[u8; 16], info: TrackInfo) -> Result<Vec<u8>, String> {
    decrypt_segment_keys(seg, &KeySet::single(*key), info)
}

/// Como `decrypt_segment`, eligiendo la clave de cada muestra por su KID.
pub fn decrypt_segment_keys(seg: &[u8], keys: &KeySet, info: TrackInfo) -> Result<Vec<u8>, String> {
    let mut buf = seg.to_vec();
    let top = boxes(seg)?;
    let (_, moof, moof_off) = top.iter().find(|(t, _, _)| t == b"moof").ok_or("no hay moof")?.clone();
    let mut removed_total = 0usize;
    let mut new_traf_bodies: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut other_children: Vec<([u8; 4], &[u8])> = Vec::new();

    for (ty, payload, _) in boxes(moof)? {
        if &ty != b"traf" {
            other_children.push((ty, payload));
            continue;
        }
        let kids = boxes(payload)?;
        // tfhd
        let tfhd = kids.iter().find(|(t, _, _)| t == b"tfhd").ok_or("falta tfhd")?.1;
        if tfhd.len() < 8 {
            return Err("tfhd corto".into());
        }
        let tfl = be32(tfhd) & 0x00FF_FFFF;
        if tfl & 0x1 != 0 {
            return Err("tfhd con base_data_offset: no soportado".into());
        }
        let mut p = 8;
        if tfl & 0x2 != 0 { p += 4 }
        if tfl & 0x8 != 0 { p += 4 }
        let default_size = if tfl & 0x10 != 0 { Some(be32(tfhd.get(p..p + 4).ok_or("tfhd corto")?) as usize) } else { None };
        // muestras (de todos los trun) y posición de sus datos
        let mut samples: Vec<Sample> = Vec::new();
        let mut next_pos = 0usize;
        for (t, tp, _) in &kids {
            if t != b"trun" {
                continue;
            }
            if tp.len() < 8 {
                return Err("trun corto".into());
            }
            let fl = be32(tp) & 0x00FF_FFFF;
            let n = be32(&tp[4..]) as usize;
            // Un segmento real trae unos cientos de muestras; un contador absurdo agotaría la memoria.
            if n > MAX_SAMPLES || samples.len() + n > MAX_SAMPLES {
                return Err(format!("trun con demasiadas muestras ({n})"));
            }
            let mut q = 8;
            let start = if fl & 0x1 != 0 {
                let d = i32::from_be_bytes(tp.get(q..q + 4).ok_or("trun corto")?.try_into().unwrap());
                q += 4;
                (moof_off as i64 + d as i64) as usize
            } else {
                next_pos
            };
            if fl & 0x4 != 0 { q += 4 }
            let mut pos = start;
            for _ in 0..n {
                if fl & 0x100 != 0 { q += 4 }
                let size = if fl & 0x200 != 0 {
                    let s = be32(tp.get(q..q + 4).ok_or("trun corto")?) as usize;
                    q += 4;
                    s
                } else {
                    default_size.ok_or("sin tamaño de muestra")?
                };
                if fl & 0x400 != 0 { q += 4 }
                if fl & 0x800 != 0 { q += 4 }
                samples.push(Sample { pos, size });
                pos = pos.checked_add(size).ok_or("muestra fuera del segmento")?;
            }
            next_pos = pos;
        }
        // senc
        // Sin `senc`: tramo en claro («clear lead») → el traf pasa tal cual.
        let Some(senc) = kids.iter().find(|(t, _, _)| t == b"senc").map(|k| k.1) else {
            let mut body = Vec::with_capacity(payload.len());
            for (t, tp, _) in &kids {
                put(&mut body, t, tp);
            }
            new_traf_bodies.push((new_traf_bodies.len(), body));
            continue;
        };
        if senc.len() < 8 {
            return Err("senc corto".into());
        }
        let sflags = be32(senc) & 0x00FF_FFFF;
        if sflags & 0x1 != 0 {
            return Err("senc con parámetros propios: no soportado".into());
        }
        let count = be32(&senc[4..]) as usize;
        if count != samples.len() {
            return Err(format!("senc ({count}) y trun ({}) no coinciden", samples.len()));
        }
        // Grupos `seig` del fragmento: muestras con otro KID, otro IV o sin cifrar.
        let local = match kids.iter().find(|(t, tp, _)| t == b"sgpd" && is_seig(tp)) {
            Some((_, tp, _)) => parse_seig_sgpd(tp, info.scheme)?,
            None => Vec::new(),
        };
        let groups = match kids.iter().find(|(t, tp, _)| t == b"sbgp" && is_seig(tp)) {
            Some((_, tp, _)) => parse_seig_sbgp(tp, samples.len())?,
            None => Vec::new(),
        };
        let default = Params::from(info);
        let mut q = 8;
        for (i, s) in samples.iter().enumerate() {
            let prm = match groups.get(i).copied().unwrap_or(0) {
                0 => default,
                g if g > 0x10000 => *local.get((g - 0x10001) as usize).ok_or("grupo seig fuera de rango")?,
                _ => return Err("grupo seig del init: no soportado".into()),
            };
            let iv_n = prm.iv_size as usize;
            let iv = senc.get(q..q + iv_n).ok_or("senc corto")?;
            q += iv_n;
            let mut subs: Vec<(usize, usize)> = Vec::new();
            if sflags & 0x2 != 0 {
                let c = u16::from_be_bytes(senc.get(q..q + 2).ok_or("senc corto")?.try_into().unwrap()) as usize;
                q += 2;
                for _ in 0..c {
                    let e = senc.get(q..q + 6).ok_or("senc corto")?;
                    subs.push((u16::from_be_bytes([e[0], e[1]]) as usize, be32(&e[2..]) as usize));
                    q += 6;
                }
            }
            if !prm.protected {
                continue;
            }
            let end = s.pos.checked_add(s.size).ok_or("muestra fuera del segmento")?;
            let data = buf.get_mut(s.pos..end).ok_or("muestra fuera del segmento")?;
            let mut iv16 = prm.constant_iv;
            if iv_n > 0 {
                iv16 = [0u8; 16];
                iv16[..iv_n].copy_from_slice(iv);
            }
            let key = keys.aes128(&prm.kid)?;
            decrypt_sample(data, &subs, info.scheme, &key, &iv16, prm.crypt, prm.skip)?;
        }
        // reconstruir el traf sin las cajas de cifrado
        let mut body = Vec::with_capacity(payload.len());
        for (t, tp, _) in &kids {
            let drop = matches!(t, b"senc" | b"saiz" | b"saio") || (matches!(t, b"sbgp" | b"sgpd") && is_seig(tp));
            if drop {
                removed_total += tp.len() + 8;
            } else {
                put(&mut body, t, tp);
            }
        }
        new_traf_bodies.push((new_traf_bodies.len(), body));
    }

    // Nada cifrado en este segmento (p. ej. «clear lead»): se devuelve tal cual.
    if removed_total == 0 {
        return Ok(seg.to_vec());
    }

    // moof nuevo: el data_offset de cada trun se acorta lo que se quitó
    let mut new_moof = Vec::new();
    let mut ti = 0;
    for (ty, payload, _) in boxes(moof)? {
        if &ty == b"traf" {
            let mut body = new_traf_bodies[ti].1.clone();
            ti += 1;
            patch_trun_offsets(&mut body, removed_total)?;
            put(&mut new_moof, b"traf", &body);
        } else {
            put(&mut new_moof, &ty, payload);
        }
    }
    let _ = other_children;

    let mut out = Vec::with_capacity(seg.len());
    // Cajas previas al moof (p. ej. `styp`); el `sidx` se quita porque tras descifrar sus tamaños quedarían desfasados.
    for (ty, payload, off) in &top {
        if *off >= moof_off {
            break;
        }
        if ty != b"sidx" {
            put(&mut out, ty, payload);
        }
    }
    put(&mut out, b"moof", &new_moof);
    let moof_end = moof_off + moof.len() + hdr(seg, moof_off)?.2;
    out.extend_from_slice(&buf[moof_end..]);
    Ok(out)
}

fn patch_trun_offsets(traf_body: &mut [u8], removed: usize) -> Result<(), String> {
    let removed = i32::try_from(removed).map_err(|_| "segmento demasiado grande".to_string())?;
    let mut off = 0;
    while off < traf_body.len() {
        let (size, ty, h) = hdr(traf_body, off)?;
        if &ty == b"trun" {
            let p = off + h;
            if size - h >= 12 && be32(&traf_body[p..]) & 0x1 != 0 {
                let d = i32::from_be_bytes(traf_body[p + 8..p + 12].try_into().unwrap())
                    .checked_sub(removed)
                    .ok_or("data_offset fuera de rango")?;
                traf_body[p + 8..p + 12].copy_from_slice(&d.to_be_bytes());
            }
        }
        off += size;
    }
    Ok(())
}

/// Clave ClearKey `KID:KEY` (o solo `KEY`) → 16 bytes, si es AES-128. Con varias claves, `KeySet::parse`.
pub fn parse_key(key: &str) -> Option<[u8; 16]> {
    let k = key.rsplit(':').next()?;
    if k.len() != 32 || !k.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&k[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
