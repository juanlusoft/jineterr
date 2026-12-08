//! Descifrado CENC (AES-128-CTR, esquema `cenc`) de MP4 fragmentado, hecho aquí en vez de en ffmpeg.
//!
//! ffmpeg guarda información de cifrado por cada muestra y no la libera: con streams cifrados su
//! memoria crece sin parar (≈2 MB por minuto a 50 fps), mientras que con vídeo en claro se queda plana.
//! Este módulo (1) quita la cifra del `init` y (2) descifra cada segmento y elimina las cajas de
//! cifrado, de modo que ffmpeg recibe MP4 normal.
use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};

type Cipher = ctr::Ctr128BE<Aes128>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackInfo {
    /// Bytes de IV por muestra (8 o 16).
    pub iv_size: u8,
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

// ---------------------------------------------------------------- init

/// Quita la cifra del `init`: `encv`/`enca` pasan a su formato original (`frma`) y desaparece `sinf`.
/// Devuelve el `init` en claro y el tamaño de IV. Error si el esquema no es `cenc` de IV por muestra.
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
            for (sty, spay, _) in boxes(cpay)? {
                match &sty {
                    b"frma" if spay.len() >= 4 => orig = Some([spay[0], spay[1], spay[2], spay[3]]),
                    b"schm" if spay.len() >= 8 => {
                        if &spay[4..8] != b"cenc" {
                            return Err(format!("esquema {} no soportado", String::from_utf8_lossy(&spay[4..8])));
                        }
                    }
                    b"schi" => {
                        for (tty, tpay, _) in boxes(spay)? {
                            if &tty == b"tenc" && tpay.len() >= 24 {
                                // versión/flags(4) + 2 bytes (reservado o patrón) + protegido + tamaño de IV + KID(16)
                                let (prot, ivs) = (tpay[6], tpay[7]);
                                if prot != 1 || !(ivs == 8 || ivs == 16) {
                                    return Err("IV constante o no protegido: no soportado".into());
                                }
                                *info = Some(TrackInfo { iv_size: ivs });
                            }
                        }
                    }
                    _ => {}
                }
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

// ---------------------------------------------------------------- segmentos

struct Sample {
    pos: usize,
    size: usize,
}

/// Máximo de muestras aceptadas en un `trun`.
const MAX_SAMPLES: usize = 100_000;

/// Descifra un segmento (`moof`+`mdat`) y elimina `senc`/`saiz`/`saio`/`seig`.
pub fn decrypt_segment(seg: &[u8], key: &[u8; 16], info: TrackInfo) -> Result<Vec<u8>, String> {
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
            if n > MAX_SAMPLES {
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
        let count = be32(&senc[4..]) as usize;
        if count != samples.len() {
            return Err(format!("senc ({count}) y trun ({}) no coinciden", samples.len()));
        }
        let iv_n = info.iv_size as usize;
        let mut q = 8;
        for s in &samples {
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
            let end = s.pos.checked_add(s.size).ok_or("muestra fuera del segmento")?;
            let data = buf.get_mut(s.pos..end).ok_or("muestra fuera del segmento")?;
            let mut iv16 = [0u8; 16];
            iv16[..iv_n].copy_from_slice(iv);
            let mut c = Cipher::new(key.into(), (&iv16).into());
            if subs.is_empty() {
                c.apply_keystream(data);
            } else {
                let mut o = 0usize;
                for (clear, enc) in subs {
                    o = o.checked_add(clear).ok_or("subsample fuera de la muestra")?;
                    let end = o.checked_add(enc).ok_or("subsample fuera de la muestra")?;
                    c.apply_keystream(data.get_mut(o..end).ok_or("subsample fuera de la muestra")?);
                    o = end;
                }
            }
        }
        // reconstruir el traf sin las cajas de cifrado
        let mut body = Vec::with_capacity(payload.len());
        for (t, tp, _) in &kids {
            let drop = matches!(t, b"senc" | b"saiz" | b"saio")
                || (matches!(t, b"sbgp" | b"sgpd") && tp.len() >= 8 && &tp[4..8] == b"seig");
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
    let mut off = 0;
    while off < traf_body.len() {
        let (size, ty, h) = hdr(traf_body, off)?;
        if &ty == b"trun" {
            let p = off + h;
            if size - h >= 12 && be32(&traf_body[p..]) & 0x1 != 0 {
                let d = i32::from_be_bytes(traf_body[p + 8..p + 12].try_into().unwrap()) - removed as i32;
                traf_body[p + 8..p + 12].copy_from_slice(&d.to_be_bytes());
            }
        }
        off += size;
    }
    Ok(())
}

/// Clave ClearKey `KID:KEY` (o solo `KEY`) → 16 bytes, si es AES-128.
pub fn parse_key(key: &str) -> Option<[u8; 16]> {
    let k = key.rsplit(':').next()?;
    if k.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&k[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
