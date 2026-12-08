//! Protocolo de descubrimiento de HDHomeRun (UDP 65001), tal y como lo implementa libhdhomerun.
//!
//! Paquete: `[tipo u16 BE][longitud u16 BE][etiquetas…][CRC32 LE]`. Cada etiqueta: `[id u8][longitud 1-2 bytes][valor]`.

pub const TYPE_DISCOVER_REQ: u16 = 0x0002;
pub const TYPE_DISCOVER_RPY: u16 = 0x0003;
const TAG_DEVICE_TYPE: u8 = 0x01;
const TAG_DEVICE_ID: u8 = 0x02;
const TAG_TUNER_COUNT: u8 = 0x10;
const TAG_LINEUP_URL: u8 = 0x27;
const TAG_BASE_URL: u8 = 0x2A;
pub const DEVICE_TYPE_TUNER: u32 = 1;
pub const DEVICE_TYPE_WILDCARD: u32 = 0xFFFF_FFFF;
pub const DEVICE_ID_WILDCARD: u32 = 0xFFFF_FFFF;

/// Los identificadores válidos llevan un dígito de control en el último nibble.
pub fn device_id_valid(id: u32) -> bool {
    const T: [u8; 16] = [0xA, 0x5, 0xF, 0x6, 0x7, 0xC, 0x1, 0xB, 0x9, 0x2, 0x8, 0xD, 0x4, 0x3, 0xE, 0x0];
    let n = |s: u32| ((id >> s) & 0xF) as usize;
    let c = T[n(28)] ^ n(24) as u8 ^ T[n(20)] ^ n(16) as u8 ^ T[n(12)] ^ n(8) as u8 ^ T[n(4)] ^ n(0) as u8;
    c == 0
}

/// Completa los 28 bits altos de `seed` con el dígito de control correcto.
pub fn make_device_id(seed: u32) -> u32 {
    let base = seed & 0xFFFF_FFF0;
    (0..16u32).map(|d| base | d).find(|id| device_id_valid(*id)).unwrap()
}

#[derive(Debug, PartialEq)]
pub struct Request {
    pub device_type: u32,
    pub device_id: u32,
}

fn crc(b: &[u8]) -> [u8; 4] {
    crc32fast::hash(b).to_le_bytes()
}

fn put_tag(out: &mut Vec<u8>, tag: u8, val: &[u8]) {
    out.push(tag);
    if val.len() < 0x80 {
        out.push(val.len() as u8);
    } else {
        out.push((val.len() & 0x7F) as u8 | 0x80);
        out.push((val.len() >> 7) as u8);
    }
    out.extend_from_slice(val);
}

fn seal(ty: u16, payload: Vec<u8>) -> Vec<u8> {
    let mut p = Vec::with_capacity(payload.len() + 8);
    p.extend_from_slice(&ty.to_be_bytes());
    p.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    p.extend_from_slice(&payload);
    let c = crc(&p);
    p.extend_from_slice(&c);
    p
}

/// Lee una petición de descubrimiento; `None` si no es válida (CRC, tipo o longitud).
pub fn parse_request(buf: &[u8]) -> Option<Request> {
    if buf.len() < 8 {
        return None;
    }
    let (body, tail) = buf.split_at(buf.len() - 4);
    if crc(body) != tail {
        return None;
    }
    let ty = u16::from_be_bytes([body[0], body[1]]);
    let len = u16::from_be_bytes([body[2], body[3]]) as usize;
    if ty != TYPE_DISCOVER_REQ || body.len() != 4 + len {
        return None;
    }
    let (mut device_type, mut device_id) = (DEVICE_TYPE_WILDCARD, DEVICE_ID_WILDCARD);
    let mut p = &body[4..];
    while p.len() >= 2 {
        let tag = p[0];
        let (l, skip) = if p[1] & 0x80 != 0 {
            if p.len() < 3 {
                return None;
            }
            ((p[1] & 0x7F) as usize | (p[2] as usize) << 7, 3)
        } else {
            (p[1] as usize, 2)
        };
        if p.len() < skip + l {
            return None;
        }
        let v = &p[skip..skip + l];
        if v.len() == 4 {
            let n = u32::from_be_bytes([v[0], v[1], v[2], v[3]]);
            match tag {
                TAG_DEVICE_TYPE => device_type = n,
                TAG_DEVICE_ID => device_id = n,
                _ => {}
            }
        }
        p = &p[skip + l..];
    }
    Some(Request { device_type, device_id })
}

/// ¿Esta petición nos concierne?
pub fn matches(req: &Request, my_id: u32) -> bool {
    (req.device_type == DEVICE_TYPE_TUNER || req.device_type == DEVICE_TYPE_WILDCARD) && (req.device_id == DEVICE_ID_WILDCARD || req.device_id == my_id)
}

pub fn build_reply(device_id: u32, tuners: u8, base_url: &str, lineup_url: &str) -> Vec<u8> {
    let mut p = Vec::new();
    put_tag(&mut p, TAG_DEVICE_TYPE, &DEVICE_TYPE_TUNER.to_be_bytes());
    put_tag(&mut p, TAG_DEVICE_ID, &device_id.to_be_bytes());
    put_tag(&mut p, TAG_TUNER_COUNT, &[tuners]);
    put_tag(&mut p, TAG_LINEUP_URL, lineup_url.as_bytes());
    put_tag(&mut p, TAG_BASE_URL, base_url.as_bytes());
    seal(TYPE_DISCOVER_RPY, p)
}

/// Petición como la que envía `hdhomerun_config discover` (para pruebas).
pub fn build_request(device_type: u32, device_id: u32) -> Vec<u8> {
    let mut p = Vec::new();
    put_tag(&mut p, TAG_DEVICE_TYPE, &device_type.to_be_bytes());
    put_tag(&mut p, TAG_DEVICE_ID, &device_id.to_be_bytes());
    seal(TYPE_DISCOVER_REQ, p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_ids() {
        for seed in [0u32, 1, 0xC1EA2B00, 0xDEADBEEF, 0x12345678, 0xFFFFFFF0] {
            let id = make_device_id(seed);
            assert!(device_id_valid(id), "{id:08X}");
            assert_eq!(id & 0xFFFF_FFF0, seed & 0xFFFF_FFF0);
        }
        // cambiar un solo nibble rompe el dígito de control
        let id = make_device_id(0x1234_5670);
        assert!(!device_id_valid(id ^ 0x1) && !device_id_valid(id ^ 0x100));
    }
    #[test]
    fn request_roundtrip_and_validation() {
        let r = build_request(DEVICE_TYPE_WILDCARD, DEVICE_ID_WILDCARD);
        assert_eq!(parse_request(&r), Some(Request { device_type: 0xFFFF_FFFF, device_id: 0xFFFF_FFFF }));
        let mut bad = r.clone();
        bad[5] ^= 0xFF;
        assert_eq!(parse_request(&bad), None, "CRC incorrecto");
        assert_eq!(parse_request(&r[..6]), None);
        assert_eq!(parse_request(&build_reply(1, 4, "http://a", "http://a/l")), None, "una respuesta no es una petición");
        let id = make_device_id(0xAB_CD_EF_00);
        assert!(matches(&parse_request(&build_request(DEVICE_TYPE_TUNER, id)).unwrap(), id));
        assert!(!matches(&parse_request(&build_request(DEVICE_TYPE_TUNER, id ^ 0x10)).unwrap(), id));
        assert!(!matches(&parse_request(&build_request(2, DEVICE_ID_WILDCARD)).unwrap(), id), "otro tipo de dispositivo");
    }
    #[test]
    fn reply_layout() {
        let r = build_reply(0x1234_5670, 4, "http://192.168.1.20:9192", "http://192.168.1.20:9192/lineup.json");
        assert_eq!(&r[0..2], &[0x00, 0x03]);
        let len = u16::from_be_bytes([r[2], r[3]]) as usize;
        assert_eq!(r.len(), 4 + len + 4);
        assert_eq!(&r[4..6], &[0x01, 0x04]); // etiqueta tipo de dispositivo
        assert_eq!(&r[6..10], &1u32.to_be_bytes());
        assert_eq!(&r[r.len() - 4..], &crc32fast::hash(&r[..r.len() - 4]).to_le_bytes());
        assert!(String::from_utf8_lossy(&r).contains("http://192.168.1.20:9192"));
    }
}
