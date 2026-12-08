//! XMLTV: lectura de programación (soporta .gz) y fechas `YYYYMMDDHHMMSS +ZZZZ`.
use quick_xml::{Reader, events::Event};
use std::io::Read;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Prog {
    pub channel: String,
    pub start: i64,
    pub stop: i64,
    pub title: String,
    pub desc: String,
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

/// Formato XMLTV en UTC: `20261207203000 +0000`.
pub fn format_time(t: i64) -> String {
    let (y, m, d) = civil_from_days(t.div_euclid(86400));
    let r = t.rem_euclid(86400);
    format!("{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000", r / 3600, r % 3600 / 60, r % 60)
}

pub fn xml_escape(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// Convierte `20261207203000 +0100` (zona opcional, por defecto UTC) a segundos Unix.
pub fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (dt, tz) = match s.split_once(' ') {
        Some((a, b)) => (a, b.trim()),
        None => (s, ""),
    };
    if dt.len() < 8 || !dt.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| dt.get(r).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (h, mi, se) = (n(8..10).unwrap_or(0), n(10..12).unwrap_or(0), n(12..14).unwrap_or(0));
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut off = 0;
    if tz.len() >= 5 && (tz.starts_with('+') || tz.starts_with('-')) {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let hh: i64 = tz.get(1..3)?.parse().ok()?;
        let mm: i64 = tz.get(3..5)?.parse().ok()?;
        off = sign * (hh * 3600 + mm * 60);
    }
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se - off)
}

/// Tamaño máximo de un XMLTV ya descomprimido (un `.gz` pequeño puede expandirse sin límite).
pub const MAX_XMLTV_BYTES: u64 = 768 << 20;

pub fn maybe_gunzip(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    gunzip_limited(bytes, MAX_XMLTV_BYTES)
}

fn gunzip_limited(bytes: Vec<u8>, max: u64) -> Result<Vec<u8>, String> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..]).take(max + 1).read_to_end(&mut out).map_err(|e| format!("gzip: {e}"))?;
        if out.len() as u64 > max {
            return Err(format!("la guía descomprimida supera el máximo de {} MB", max >> 20));
        }
        Ok(out)
    } else {
        Ok(bytes)
    }
}

/// Canal declarado en la guía: su id y todos sus nombres.
#[derive(Debug, Clone, PartialEq)]
pub struct EpgChannel {
    pub id: String,
    pub names: Vec<String>,
}

pub struct Parsed {
    pub progs: Vec<Prog>,
    pub channels: Vec<EpgChannel>,
}

/// Normaliza un nombre para compararlo: sin acentos, minúsculas, sin signos y sin sufijos de calidad.
pub fn norm_name(s: &str) -> String {
    let mut t: String = s
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            '+' => 'P',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    t = t.replace('P', " plus ");
    let words: Vec<&str> = t.split_whitespace().filter(|w| !matches!(*w, "hd" | "fhd" | "uhd" | "sd" | "4k" | "hevc")).collect();
    words.concat()
}

pub fn parse_xmltv(bytes: &[u8]) -> Result<Vec<Prog>, String> {
    parse_xmltv_full(bytes).map(|p| p.progs)
}

pub fn parse_xmltv_full(bytes: &[u8]) -> Result<Parsed, String> {
    let mut rd = Reader::from_reader(bytes);
    let mut buf = Vec::new();
    let mut out = Vec::new();
    let mut chans: Vec<EpgChannel> = Vec::new();
    let mut cur_ch: Option<EpgChannel> = None;
    let mut in_dn = false;
    let mut cur: Option<Prog> = None;
    let mut field: Option<&'static str> = None;
    loop {
        match rd.read_event_into(&mut buf).map_err(|e| format!("XML inválido: {e}"))? {
            Event::Start(e) => match e.name().as_ref() {
                b"channel" => {
                    let id = e.attributes().flatten().find(|a| a.key.as_ref() == b"id").and_then(|a| a.unescape_value().ok().map(|v| v.to_string()));
                    cur_ch = id.filter(|i| !i.is_empty()).map(|id| EpgChannel { id, names: Vec::new() });
                }
                b"display-name" if cur_ch.is_some() => {
                    in_dn = true;
                    if let Some(c) = cur_ch.as_mut() {
                        c.names.push(String::new());
                    }
                }
                b"programme" => {
                    let (mut ch, mut st, mut sp) = (String::new(), None, None);
                    for a in e.attributes().flatten() {
                        let v = a.unescape_value().map_err(|e| e.to_string())?.to_string();
                        match a.key.as_ref() {
                            b"channel" => ch = v,
                            b"start" => st = parse_time(&v),
                            b"stop" => sp = parse_time(&v),
                            _ => {}
                        }
                    }
                    cur = match (st, sp) {
                        (Some(start), Some(stop)) if !ch.is_empty() && stop > start => Some(Prog { channel: ch, start, stop, title: String::new(), desc: String::new() }),
                        _ => None,
                    };
                }
                b"title" if cur.as_ref().is_some_and(|p| p.title.is_empty()) => field = Some("title"),
                b"desc" if cur.as_ref().is_some_and(|p| p.desc.is_empty()) => field = Some("desc"),
                _ => {}
            },
            Event::Text(t) => {
                if in_dn {
                    if let Some(n) = cur_ch.as_mut().and_then(|c| c.names.last_mut()) {
                        n.push_str(&t.unescape().map_err(|e| e.to_string())?);
                    }
                }
                if let (Some(p), Some(f)) = (cur.as_mut(), field) {
                    let txt = t.unescape().map_err(|e| e.to_string())?;
                    if f == "title" { p.title.push_str(&txt) } else { p.desc.push_str(&txt) }
                }
            }
            // Texto en `<![CDATA[…]]>`: va literal, sin entidades que resolver.
            Event::CData(t) => {
                let txt = String::from_utf8_lossy(&t.into_inner()).into_owned();
                if in_dn {
                    if let Some(n) = cur_ch.as_mut().and_then(|c| c.names.last_mut()) {
                        n.push_str(&txt);
                    }
                }
                if let (Some(p), Some(f)) = (cur.as_mut(), field) {
                    if f == "title" { p.title.push_str(&txt) } else { p.desc.push_str(&txt) }
                }
            }
            Event::End(e) => match e.name().as_ref() {
                b"display-name" => in_dn = false,
                b"channel" => {
                    if let Some(c) = cur_ch.take() {
                        chans.push(c);
                    }
                }
                b"title" | b"desc" => field = None,
                b"programme" => {
                    if let Some(p) = cur.take() {
                        out.push(p);
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(Parsed { progs: out, channels: chans })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn times() {
        assert_eq!(parse_time("19700101000000 +0000"), Some(0));
        assert_eq!(parse_time("20261207203000 +0100"), parse_time("20261207193000 +0000"));
        assert_eq!(parse_time("20000229120000 -0500"), Some(951825600 + 5 * 3600));
        assert_eq!(parse_time("basura"), None);
        assert_eq!(parse_time("20261307000000"), None);
    }
    #[test]
    fn format_roundtrip() {
        for t in [0, 951825600, 1796634686, 4102444800, 1709164800] {
            assert_eq!(parse_time(&format_time(t)), Some(t), "t={t}");
        }
        assert_eq!(format_time(0), "19700101000000 +0000");
        assert_eq!(xml_escape("a<b>&\"c\"\u{1}"), "a&lt;b&gt;&amp;&quot;c&quot;");
    }
    #[test]
    fn xml() {
        let x = r#"<?xml version="1.0"?><tv><channel id="a.es"><display-name>A</display-name></channel>
<programme start="20261207200000 +0000" stop="20261207210000 +0000" channel="a.es"><title lang="es">Noticias &amp; más</title><desc>Resumen</desc></programme>
<programme start="x" stop="y" channel="a.es"><title>malo</title></programme>
<programme start="20261207210000 +0000" stop="20261207220000 +0000" channel="a.es"><title>Cine</title></programme></tv>"#;
        let p = parse_xmltv(x.as_bytes()).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].title, "Noticias & más");
        assert_eq!(p[0].desc, "Resumen");
        assert_eq!(p[1].stop - p[1].start, 3600);
    }
    #[test]
    fn channels_and_names() {
        let x = r#"<tv><channel id="La 1 HD"><display-name>La 1</display-name><display-name lang="es">La 1 HD</display-name></channel><channel id="x"><display-name>Cañón TV &amp; Más</display-name></channel></tv>"#;
        let p = parse_xmltv_full(x.as_bytes()).unwrap();
        assert_eq!(p.channels.len(), 2);
        assert_eq!(p.channels[0].names, ["La 1", "La 1 HD"]);
        assert_eq!(p.channels[1].names, ["Cañón TV & Más"]);
        assert_eq!(norm_name("La 1 HD"), norm_name("LA 1"));
        assert_eq!(norm_name("Canal+ Estrenos FHD"), norm_name("canal plus estrenos"));
        assert_eq!(norm_name("Cañón"), "canon");
        assert_ne!(norm_name("La 1"), norm_name("La 2"));
    }
    #[test]
    fn gz() {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(b"<tv/>").unwrap();
        assert_eq!(maybe_gunzip(e.finish().unwrap()).unwrap(), b"<tv/>");
        assert_eq!(maybe_gunzip(b"<tv/>".to_vec()).unwrap(), b"<tv/>");
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn cdata_titles_are_read() {
        let xml = r#"<tv><channel id="a"><display-name><![CDATA[Canal & Uno]]></display-name></channel>
            <programme start="20261207200000 +0000" stop="20261207210000 +0000" channel="a">
            <title><![CDATA[Cine <clásico>]]></title><desc><![CDATA[Una & otra]]></desc></programme></tv>"#;
        let p = parse_xmltv_full(xml.as_bytes()).unwrap();
        assert_eq!(p.channels[0].names, vec!["Canal & Uno".to_string()]);
        assert_eq!((p.progs[0].title.as_str(), p.progs[0].desc.as_str()), ("Cine <clásico>", "Una & otra"));
    }

    #[test]
    fn gunzip_is_bounded() {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&vec![b'a'; 10_000]).unwrap();
        let gz = enc.finish().unwrap();
        assert_eq!(gunzip_limited(gz.clone(), 10_000).unwrap().len(), 10_000);
        assert!(gunzip_limited(gz, 9_999).is_err());
        assert_eq!(maybe_gunzip(b"<tv/>".to_vec()).unwrap(), b"<tv/>");
    }
}
