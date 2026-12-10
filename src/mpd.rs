//! Lectura del MPD DASH (SegmentTemplate con SegmentTimeline o con `duration`, `$Time$`/`$Number$`, BaseURL).
type Result<T> = std::result::Result<T, String>;

/// Máximo de segmentos que se aceptan en la línea de tiempo de una pista.
const MAX_SEGMENTS: usize = 100_000;
/// Hacia atrás (s) desde el borde en directo con el que se arranca una ventana calculada.
const LIVE_BACK_SECS: f64 = 30.0;
/// Segmentos que se dejan sin listar justo antes del borde en directo (el CDN aún puede estar escribiéndolos).
const LIVE_MARGIN: f64 = 1.0;

#[derive(Debug, Clone)]
pub struct Track {
    pub kind: String,
    pub init: String,
    pub media: String,
    /// Segmentos (id, duración): `id` es el valor de `$Time$` o el número de segmento (`$Number$`).
    pub times: Vec<(u64, u64)>,
    pub base: String,
    pub query: String,
    /// `cenc:default_KID` del `ContentProtection` (de la Representation o, si no, del AdaptationSet).
    pub default_kid: Option<[u8; 16]>,
}

impl Track {
    /// Primer segmento posterior a `last` (o el primero de la ventana).
    pub fn next_after(&self, last: Option<u64>) -> Option<u64> {
        self.times.iter().map(|(t, _)| *t).find(|t| last.is_none_or(|l| *t > l))
    }
}

#[derive(Debug, Clone)]
pub struct Streams {
    pub video: Track,
    pub audio: Track,
    /// `type="dynamic"`: directo, el MPD va cambiando. Si no, es un tramo cerrado (catch-up) que se acaba.
    pub dynamic: bool,
}

/// Une una ruta relativa con el directorio base (acepta absolutas y `/ruta`).
pub fn join(base_dir: &str, rel: &str) -> String {
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    if rel.starts_with('/') {
        if let Some(i) = base_dir.find("://") {
            let host_end = base_dir[i + 3..].find('/').map(|j| i + 3 + j).unwrap_or(base_dir.len());
            return format!("{}{}", &base_dir[..host_end], rel);
        }
    }
    format!("{base_dir}{rel}")
}

/// Directorio de una URL (RFC 3986): sin consulta ni fragmento y acabado en `/`.
fn dir_of(url: &str) -> String {
    let u = url.split(['?', '#']).next().unwrap_or(url);
    if u.ends_with('/') {
        return u.to_string();
    }
    let host = u.find("://").map(|i| i + 3).unwrap_or(0);
    match u[host..].rfind('/') {
        Some(j) => u[..host + j + 1].to_string(),
        None if host > 0 => format!("{u}/"),
        None => u.to_string(),
    }
}

/// Resuelve el `<BaseURL>` hijo de `node` (si lo hay) contra `base`.
fn with_base_url(base: &str, node: roxmltree::Node) -> String {
    let url = node
        .children()
        .find(|c| c.has_tag_name("BaseURL"))
        .and_then(|b| b.text())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match url {
        Some(u) => dir_of(&join(base, u)),
        None => base.to_string(),
    }
}

/// Interpreta `Nombre` o `Nombre%0Nd` (formato printf) de un identificador `$...$`.
fn parse_ident(ident: &str) -> Option<(&str, usize)> {
    match ident.split_once('%') {
        None => Some((ident, 0)),
        Some((name, fmt)) => {
            let w = fmt.strip_suffix('d')?;
            let w: usize = if w.is_empty() { 0 } else { w.parse().ok()? };
            (w <= 32).then_some((name, w))
        }
    }
}

/// Sustituye los identificadores `$X$` / `$X%05d$` que `resolve` conoce; el resto queda tal cual.
/// `$$` se conserva (`unescape = false`) o pasa a `$` (`unescape = true`, última pasada).
fn expand(tpl: &str, unescape: bool, resolve: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut rest = tpl;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(r) = after.strip_prefix('$') {
            out.push_str(if unescape { "$" } else { "$$" });
            rest = r;
            continue;
        }
        let Some(j) = after.find('$') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let ident = &after[..j];
        match parse_ident(ident).and_then(|(n, w)| resolve(n).map(|v| format!("{v:0>w$}"))) {
            Some(v) => out.push_str(&v),
            None => {
                out.push('$');
                out.push_str(ident);
                out.push('$');
            }
        }
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    out
}

fn uses_ident(tpl: &str, name: &str) -> bool {
    tpl.contains(&format!("${name}$")) || tpl.contains(&format!("${name}%"))
}

/// `id` es el valor de `$Time$` o de `$Number$`, según use la plantilla.
pub fn segment_url(t: &Track, id: u64) -> String {
    let rel = expand(&t.media, true, &|n| matches!(n, "Time" | "Number").then(|| id.to_string()));
    format!("{}{}", join(&t.base, &rel), t.query)
}

fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 18 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Días desde 1970-01-01 de una fecha civil (algoritmo de H. Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Fecha-hora ISO-8601 (`2026-01-01T00:00:00[.fff][Z|±hh[:mm]]`) a segundos Unix. Sin zona = UTC.
pub fn parse_iso_datetime(s: &str) -> Option<f64> {
    let (date, time) = s.trim().split_once('T')?;
    let mut dp = date.split('-');
    let y = digits(dp.next()?)? as i64;
    let m = digits(dp.next()?)? as i64;
    let d = digits(dp.next()?)? as i64;
    if dp.next().is_some() || !(1..=12).contains(&m) || d < 1 {
        return None;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if d > dim {
        return None;
    }
    let (clock, zone) = match time.find(['Z', '+', '-']) {
        Some(i) => (&time[..i], &time[i..]),
        None => (time, ""),
    };
    let offset = match zone {
        "" | "Z" => 0,
        z => {
            let sign = if z.starts_with('-') { -1 } else if z.starts_with('+') { 1 } else { return None };
            let digs: String = z[1..].chars().filter(|c| *c != ':').collect();
            let (hh, mm) = match digs.len() {
                2 => (digits(&digs)?, 0),
                4 => (digits(&digs[..2])?, digits(&digs[2..])?),
                _ => return None,
            };
            if hh > 23 || mm > 59 {
                return None;
            }
            sign * (hh * 3600 + mm * 60) as i64
        }
    };
    let mut cp = clock.split(':');
    let hh = digits(cp.next()?)?;
    let mm = digits(cp.next()?)?;
    let sec = cp.next()?;
    if cp.next().is_some() {
        return None;
    }
    let (ss, frac) = match sec.split_once('.') {
        Some((a, f)) => (digits(a)?, format!("0.{}", { digits(f)?; f }).parse::<f64>().ok()?),
        None => (digits(sec)?, 0.0),
    };
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let days = days_from_civil(y, m, d);
    Some((days * 86_400 + (hh * 3600 + mm * 60 + ss) as i64 - offset) as f64 + frac)
}

/// Duración ISO-8601 (`PT6S`, `PT1M30.5S`, `P1DT2H`) a segundos. Año = 365 d y mes = 30 d (aproximado).
pub fn parse_iso_duration(s: &str) -> Option<f64> {
    let rest = s.trim().strip_prefix('P')?;
    let (mut in_time, mut seen, mut last) = (false, false, 0u8);
    let mut num = String::new();
    let mut total = 0f64;
    for c in rest.chars() {
        match c {
            'T' => {
                if in_time || !num.is_empty() {
                    return None;
                }
                in_time = true;
            }
            '0'..='9' | '.' => num.push(c),
            'Y' | 'M' | 'D' | 'H' | 'S' => {
                let (rank, mult) = match (c, in_time) {
                    ('Y', false) => (1, 365.0 * 86_400.0),
                    ('M', false) => (2, 30.0 * 86_400.0),
                    ('D', false) => (3, 86_400.0),
                    ('H', true) => (4, 3_600.0),
                    ('M', true) => (5, 60.0),
                    ('S', true) => (6, 1.0),
                    _ => return None,
                };
                if rank <= last || num.is_empty() {
                    return None;
                }
                last = rank;
                total += num.parse::<f64>().ok()? * mult;
                num.clear();
                seen = true;
            }
            _ => return None,
        }
    }
    if !num.is_empty() || !seen || (in_time && last < 4) || !total.is_finite() {
        return None;
    }
    Some(total)
}

/// `default_KID` (UUID, con o sin guiones) del primer `ContentProtection` hijo de `node` que lo lleve.
/// Se busca por nombre local: el prefijo (`cenc:`) varía de un MPD a otro.
fn default_kid(node: roxmltree::Node) -> Option<[u8; 16]> {
    node.children().filter(|n| n.has_tag_name("ContentProtection")).find_map(|cp| {
        let v = cp.attributes().find(|a| a.name() == "default_KID")?.value();
        let h: Vec<u8> = v.trim().bytes().filter(|c| *c != b'-').collect();
        if h.len() != 32 || !h.iter().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let mut k = [0u8; 16];
        for (i, pair) in h.chunks_exact(2).enumerate() {
            k[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(k)
    })
}

fn attr_u64(n: roxmltree::Node, a: &str) -> Result<Option<u64>> {
    match n.attribute(a) {
        None => Ok(None),
        Some(v) => v.trim().parse::<u64>().map(Some).map_err(|_| format!("{a} inválido")),
    }
}

/// Línea de tiempo expandida. Con `$Number$` el id es `start` + posición en el manifiesto.
fn timeline_times(segs: &[roxmltree::Node], numbered: bool, start: u64) -> Result<Vec<(u64, u64)>> {
    let num = |n: roxmltree::Node, a: &str| n.attribute(a).and_then(|v| v.parse::<i64>().ok());
    let mut times = Vec::new();
    let mut cursor = 0u64;
    for s in segs {
        let d = num(*s, "d").ok_or("S sin d")?.max(0) as u64;
        let mut t = num(*s, "t").map(|v| v.max(0) as u64).unwrap_or(cursor);
        for _ in 0..=num(*s, "r").unwrap_or(0).max(0) {
            // Un `r` desmesurado en el MPD no debe reservar memoria sin límite.
            if times.len() >= MAX_SEGMENTS {
                return Err("SegmentTimeline demasiado larga".into());
            }
            let id = if numbered { start.saturating_add(times.len() as u64) } else { t };
            times.push((id, d));
            t = t.saturating_add(d);
        }
        cursor = t;
    }
    Ok(times)
}

/// Segmentos `$Number$` de una plantilla con `duration` y sin línea de tiempo.
/// `live` = (segundos transcurridos desde el inicio del Period, timeShiftBufferDepth); `total` = duración del Period.
/// Aproximación en directo: segmento k disponible cuando `elapsed >= (k+1)*d`, se omite uno más junto al borde,
/// y se arranca como mucho `LIVE_BACK_SECS` atrás (o menos si el búfer es menor). `presentationTimeOffset` no cuenta
/// (solo desplaza las marcas de tiempo dentro del fragmento, no la numeración).
fn number_window(duration: u64, timescale: u64, start: u64, live: Option<(f64, Option<f64>)>, total: Option<f64>) -> Result<Vec<(u64, u64)>> {
    if duration == 0 || timescale == 0 {
        return Err("duration/timescale inválidos".into());
    }
    let d = duration as f64 / timescale as f64;
    let count_total = total.map(|t| (t / d).ceil().max(0.0));
    let (first, last) = match live {
        None => {
            let n = count_total.ok_or("MPD estático sin duración")?;
            if n < 1.0 {
                return Ok(Vec::new());
            }
            (0.0, n - 1.0)
        }
        Some((elapsed, tsbd)) => {
            if elapsed.is_nan() || elapsed < 0.0 {
                return Ok(Vec::new());
            }
            let mut last = (elapsed / d).floor() - 1.0 - LIVE_MARGIN;
            if let Some(n) = count_total {
                last = last.min(n - 1.0);
            }
            if last < 0.0 {
                return Ok(Vec::new());
            }
            let back = tsbd.unwrap_or(LIVE_BACK_SECS).min(LIVE_BACK_SECS);
            let first = ((elapsed - back) / d).ceil().max(0.0).min(last);
            (first, last)
        }
    };
    let n = last - first + 1.0;
    if n.is_nan() || n > MAX_SEGMENTS as f64 {
        return Err("demasiados segmentos en la ventana".into());
    }
    Ok(((first as u64)..=(last as u64)).map(|k| (start.saturating_add(k), duration)).collect())
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn parse_mpd(xml: &str, final_url: &str) -> Result<Streams> {
    parse_mpd_at(xml, final_url, now_secs())
}

/// Como `parse_mpd`, con la hora actual (segundos Unix) explícita; la usan las ventanas en directo por `duration`.
pub fn parse_mpd_at(xml: &str, final_url: &str, now: f64) -> Result<Streams> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let root = doc.root_element();
    let period = doc
        .descendants()
        .find(|n| n.has_tag_name("Period"))
        .ok_or("MPD sin Period")?;
    let no_query = final_url.split('?').next().unwrap();
    let base_dir = format!("{}/", no_query.rsplit_once('/').map(|(a, _)| a).unwrap_or(no_query));
    let query = final_url.split_once('?').map(|(_, q)| format!("?{q}")).unwrap_or_default();
    let mpd_base = with_base_url(&base_dir, root);
    let period_base = with_base_url(&mpd_base, period);
    let dynamic = root.attribute("type") == Some("dynamic");
    let period_start = match period.attribute("start") {
        None => Ok(0.0),
        Some(s) => parse_iso_duration(s).ok_or_else(|| "Period@start inválido".to_string()),
    };
    let (mut video, mut audio) = (None, None);
    for ad in period.children().filter(|n| n.has_tag_name("AdaptationSet")) {
        let ct = ad.attribute("contentType").unwrap_or("");
        if ct != "video" && ct != "audio" {
            continue;
        }
        if ct == "video"
            && (ad.children().any(|n| n.has_tag_name("EssentialProperty"))
                || ad.attribute("codingDependency") == Some("false"))
        {
            continue;
        }
        let Some(rep) = ad
            .children()
            .filter(|n| n.has_tag_name("Representation"))
            .max_by_key(|r| r.attribute("bandwidth").and_then(|b| b.parse::<u64>().ok()).unwrap_or(0))
        else {
            continue;
        };
        let Some(tpl) = rep
            .children()
            .chain(ad.children())
            .find(|n| n.has_tag_name("SegmentTemplate"))
        else {
            continue;
        };
        let bw = rep.attribute("bandwidth").unwrap_or("0");
        let rid = rep.attribute("id").unwrap_or("0");
        let media_raw = tpl.attribute("media").unwrap_or("");
        let numbered = uses_ident(media_raw, "Number");
        let timeline = tpl.children().find(|n| n.has_tag_name("SegmentTimeline"));
        let segs: Vec<_> = timeline
            .map(|tl| tl.children().filter(|n| n.has_tag_name("S")).collect())
            .unwrap_or_default();
        let start = attr_u64(tpl, "startNumber")?.unwrap_or(1);
        let times = if !segs.is_empty() {
            timeline_times(&segs, numbered, start)?
        } else if timeline.is_none() && numbered && tpl.attribute("duration").is_some() {
            let duration = attr_u64(tpl, "duration")?.unwrap_or(0);
            let timescale = attr_u64(tpl, "timescale")?.unwrap_or(1);
            let ps = period_start.clone()?;
            let mpd_dur = root.attribute("mediaPresentationDuration").and_then(parse_iso_duration);
            let total = match period.attribute("duration").and_then(parse_iso_duration) {
                Some(d) => Some(d),
                None => mpd_dur.map(|m| (m - ps).max(0.0)),
            };
            let live = if dynamic {
                let ast = root
                    .attribute("availabilityStartTime")
                    .and_then(parse_iso_datetime)
                    .ok_or("availabilityStartTime ausente o inválido")?;
                let tsbd = root.attribute("timeShiftBufferDepth").and_then(parse_iso_duration);
                Some((now - ast - ps, tsbd))
            } else {
                None
            };
            number_window(duration, timescale, start, live, total)?
        } else {
            continue;
        };
        let stat = |n: &str| match n {
            "Bandwidth" => Some(bw.to_string()),
            "RepresentationID" => Some(rid.to_string()),
            _ => None,
        };
        let init = expand(tpl.attribute("initialization").ok_or("sin initialization")?, true, &stat);
        let media = expand(tpl.attribute("media").ok_or("sin media")?, false, &stat);
        let base = with_base_url(&with_base_url(&period_base, ad), rep);
        let t = Track {
            kind: ct.to_string(),
            init: format!("{}{}", join(&base, &init), query),
            media,
            times,
            base,
            query: query.clone(),
            default_kid: default_kid(rep).or_else(|| default_kid(ad)),
        };
        if ct == "audio" {
            let spanish = matches!(ad.attribute("lang").map(|l| l.to_lowercase()), Some(l) if l == "es" || l == "spa" || l.starts_with("es-"));
            if audio.is_some() && !spanish {
                continue;
            }
            if spanish {
                audio = Some(t);
                continue;
            }
        }
        if ct == "video" { video = Some(t) } else { audio = Some(t) }
    }
    match (video, audio) {
        (Some(video), Some(audio)) => Ok(Streams { video, audio, dynamic }),
        _ => Err("MPD sin pista de vídeo o de audio utilizable".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MPD: &str = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"><Period>
<AdaptationSet contentType="video"><SegmentTemplate timescale="10000000" initialization="v-$Bandwidth$-init.mp4" media="v-$Bandwidth$-$Time$.m4s"><SegmentTimeline><S t="100" d="40" r="4"/></SegmentTimeline></SegmentTemplate>
<Representation bandwidth="1000"/><Representation bandwidth="3000"/></AdaptationSet>
<AdaptationSet contentType="audio" lang="spa"><SegmentTemplate initialization="a-init.mp4" media="a-$Time$.m4s"><SegmentTimeline><S t="100" d="20" r="9"/></SegmentTimeline></SegmentTemplate><Representation bandwidth="128"/></AdaptationSet>
</Period></MPD>"#;
    #[test]
    fn parses() {
        let s = parse_mpd(MPD, "http://h/p/m.mpd?tok=1").unwrap();
        assert_eq!(s.video.init, "http://h/p/v-3000-init.mp4?tok=1");
        assert_eq!(s.video.times.len(), 5);
        assert_eq!(s.video.next_after(Some(140)), Some(180));
        assert_eq!(segment_url(&s.video, 140), "http://h/p/v-3000-140.m4s?tok=1");
        assert_eq!(s.audio.times.len(), 10);
    }
    #[test]
    fn default_kid_de_content_protection() {
        let xml = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:cenc="urn:mpeg:cenc:2013"><Period>
<AdaptationSet contentType="video"><ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cbcs" cenc:default_KID="01234567-89AB-cdef-0123-456789abcdef"/><SegmentTemplate initialization="v.mp4" media="v-$Time$.m4s"><SegmentTimeline><S t="0" d="5"/></SegmentTimeline></SegmentTemplate><Representation bandwidth="1"/></AdaptationSet>
<AdaptationSet contentType="audio"><ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" cenc:default_KID="0123"/><SegmentTemplate initialization="a.mp4" media="a-$Time$.m4s"><SegmentTimeline><S t="0" d="5"/></SegmentTimeline></SegmentTemplate><Representation bandwidth="1"><ContentProtection xmlns:x="urn:mpeg:cenc:2013" schemeIdUri="urn:mpeg:dash:mp4protection:2011" x:default_KID="00112233445566778899aabbccddeeff"/></Representation></AdaptationSet>
</Period></MPD>"#;
        let s = parse_mpd_at(xml, "http://h/m.mpd", AST).unwrap();
        assert_eq!(s.video.default_kid, Some([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]));
        // el de la Representation manda; el del AdaptationSet («0123») no es válido y se ignora
        assert_eq!(s.audio.default_kid, Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]));
        assert_eq!(parse_mpd_at(MPD, "http://h/m.mpd", AST).unwrap().video.default_kid, None);
    }
    #[test]
    fn join_abs() {
        assert_eq!(join("http://h/p/", "/x/y"), "http://h/x/y");
        assert_eq!(join("http://h/p/", "http://o/z"), "http://o/z");
    }

    const AST: f64 = 1_767_225_600.0; // 2026-01-01T00:00:00Z
    const URL: &str = "http://h/p/m.mpd?x=1";

    /// MPD con la misma plantilla en vídeo y audio (los atributos de MPD van en `mpd`).
    fn mk(mpd: &str, tpl: &str) -> String {
        format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" {mpd}><Period><AdaptationSet contentType="video">{tpl}<Representation id="v1" bandwidth="1000"/></AdaptationSet><AdaptationSet contentType="audio" lang="es">{tpl}<Representation id="a1" bandwidth="64"/></AdaptationSet></Period></MPD>"#
        )
    }
    fn ids(t: &Track) -> Vec<u64> {
        t.times.iter().map(|x| x.0).collect()
    }
    fn tl(attrs: &str, media: &str) -> String {
        format!(
            r#"<SegmentTemplate timescale="1000" {attrs} initialization="$RepresentationID$-init.mp4" media="{media}"><SegmentTimeline><S t="0" d="2000" r="2"/><S d="1000"/></SegmentTimeline></SegmentTemplate>"#
        )
    }
    fn dur(attrs: &str) -> String {
        format!(r#"<SegmentTemplate {attrs} initialization="$RepresentationID$-init.mp4" media="$RepresentationID$-$Number$.m4s"/>"#)
    }
    const LIVE: &str = r#"type="dynamic" availabilityStartTime="2026-01-01T00:00:00Z""#;

    #[test]
    fn timeline_number_default_start() {
        let s = parse_mpd_at(&mk("", &tl("", "$RepresentationID$-$Number$.m4s")), URL, AST).unwrap();
        assert_eq!(ids(&s.video), vec![1, 2, 3, 4]);
        assert_eq!(s.video.times[3], (4, 1000));
        assert_eq!(s.video.next_after(Some(2)), Some(3));
        assert_eq!(s.video.init, "http://h/p/v1-init.mp4?x=1");
        assert_eq!(segment_url(&s.video, 3), "http://h/p/v1-3.m4s?x=1");
        assert_eq!(segment_url(&s.audio, 3), "http://h/p/a1-3.m4s?x=1");
    }
    #[test]
    fn timeline_number_start_number() {
        let s = parse_mpd_at(&mk("", &tl(r#"startNumber="10""#, "$RepresentationID$-$Number$.m4s")), URL, AST).unwrap();
        assert_eq!(ids(&s.video), vec![10, 11, 12, 13]);
        assert_eq!(s.video.next_after(Some(11)), Some(12));
        assert_eq!(segment_url(&s.video, 12), "http://h/p/v1-12.m4s?x=1");
    }
    #[test]
    fn number_padding_and_escape() {
        let s = parse_mpd_at(&mk("", &tl(r#"startNumber="5""#, "$RepresentationID$-$Number%05d$.m4s")), URL, AST).unwrap();
        assert_eq!(segment_url(&s.video, 7), "http://h/p/v1-00007.m4s?x=1");
        assert_eq!(segment_url(&s.video, 123456), "http://h/p/v1-123456.m4s?x=1");
        let s = parse_mpd_at(&mk("", &tl("", "t$$x-$Time%09d$.m4s")), URL, AST).unwrap();
        assert_eq!(ids(&s.video), vec![0, 2000, 4000, 6000]);
        assert_eq!(segment_url(&s.video, 4000), "http://h/p/t$x-000004000.m4s?x=1");
    }
    #[test]
    fn expand_edge_cases() {
        let f = |n: &str| (n == "Time").then(|| "42".to_string());
        assert_eq!(expand("a$Time$b", true, &f), "a42b");
        assert_eq!(expand("$Time%05d$", true, &f), "00042");
        assert_eq!(expand("$Time%x$", true, &f), "$Time%x$");
        assert_eq!(expand("$Time%99d$", true, &f), "$Time%99d$");
        assert_eq!(expand("$Other$-$Time$", true, &f), "$Other$-42");
        assert_eq!(expand("sin cierre $Time", true, &f), "sin cierre $Time");
        assert_eq!(expand("$$Time$$", true, &f), "$Time$");
        assert_eq!(expand("$$Time$$", false, &f), "$$Time$$");
        assert_eq!(expand("$Time$$Time$", true, &f), "4242");
    }
    #[test]
    fn live_duration_window() {
        let tpl = dur(r#"duration="6" startNumber="1""#);
        // e = 100 s: último disponible índice 15, se omite uno más -> 14; arranque ceil(70/6)=12 -> números 13..=15
        let xml = mk(&format!(r#"{LIVE} timeShiftBufferDepth="PT30S""#), &tpl);
        let s = parse_mpd_at(&xml, URL, AST + 100.0).unwrap();
        assert_eq!(ids(&s.video), vec![13, 14, 15]);
        assert_eq!(s.video.times[0], (13, 6));
        assert_eq!(s.video.next_after(None), Some(13));
        assert_eq!(segment_url(&s.video, 13), "http://h/p/v1-13.m4s?x=1");
        assert_eq!(segment_url(&s.audio, 15), "http://h/p/a1-15.m4s?x=1");
        // sin timeShiftBufferDepth: ~30 s por defecto
        let s = parse_mpd_at(&mk(LIVE, &tpl), URL, AST + 100.0).unwrap();
        assert_eq!(ids(&s.video), vec![13, 14, 15]);
        // búfer enorme: no se retrocede más de 30 s
        let s = parse_mpd_at(&mk(&format!(r#"{LIVE} timeShiftBufferDepth="P999D""#), &tpl), URL, AST + 100.0).unwrap();
        assert_eq!(ids(&s.video), vec![13, 14, 15]);
        // búfer menor que el margen: queda el último segmento seguro
        let s = parse_mpd_at(&mk(&format!(r#"{LIVE} timeShiftBufferDepth="PT12S""#), &tpl), URL, AST + 100.0).unwrap();
        assert_eq!(ids(&s.video), vec![15]);
        // Period@start desplaza el origen: e = 90 s -> último 13, primero ceil(60/6)=10 -> 11..=14
        let xml = mk(LIVE, &tpl).replace("<Period>", r#"<Period start="PT10S">"#);
        let s = parse_mpd_at(&xml, URL, AST + 100.0).unwrap();
        assert_eq!(ids(&s.video), vec![11, 12, 13, 14]);
        // timescale distinto
        let tpl2 = dur(r#"duration="12000" timescale="2000" startNumber="1""#);
        let s = parse_mpd_at(&mk(LIVE, &tpl2), URL, AST + 100.0).unwrap();
        assert_eq!(ids(&s.video), vec![13, 14, 15]);
        assert_eq!(s.video.times[0].1, 12000);
        // antes de empezar o con menos de dos segmentos producidos: ventana vacía, sin error
        assert!(parse_mpd_at(&mk(LIVE, &tpl), URL, AST - 50.0).unwrap().video.times.is_empty());
        assert!(parse_mpd_at(&mk(LIVE, &tpl), URL, AST + 10.0).unwrap().video.times.is_empty());
    }
    #[test]
    fn static_duration_all_segments() {
        let tpl = dur(r#"duration="6" startNumber="0""#);
        let s = parse_mpd_at(&mk(r#"type="static" mediaPresentationDuration="PT20S""#, &tpl), URL, AST).unwrap();
        assert_eq!(ids(&s.video), vec![0, 1, 2, 3]);
        assert!(!s.dynamic && parse_mpd_at(&mk(LIVE, &tpl), URL, AST + 100.0).unwrap().dynamic);
        assert_eq!(segment_url(&s.video, 3), "http://h/p/v1-3.m4s?x=1");
        // sin type = estático; duración al estilo P0Y0M0DT...
        let s = parse_mpd_at(&mk(r#"mediaPresentationDuration="P0Y0M0DT0H0M12.000S""#, &tpl), URL, AST).unwrap();
        assert_eq!(ids(&s.audio), vec![0, 1]);
        // sin duración conocida: error
        assert!(parse_mpd_at(&mk("", &tpl), URL, AST).is_err());
    }
    #[test]
    fn base_url_levels() {
        let xml = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"><BaseURL>cdn/</BaseURL><Period>
<AdaptationSet contentType="video"><BaseURL>video/</BaseURL><SegmentTemplate initialization="$RepresentationID$-init.mp4" media="$RepresentationID$-$Time$.m4s"><SegmentTimeline><S t="0" d="5"/></SegmentTimeline></SegmentTemplate><Representation id="v1" bandwidth="1"/></AdaptationSet>
<AdaptationSet contentType="audio" lang="es"><SegmentTemplate initialization="$RepresentationID$-init.mp4" media="$RepresentationID$-$Time$.m4s"><SegmentTimeline><S t="0" d="5"/></SegmentTimeline></SegmentTemplate><Representation id="a1" bandwidth="1"><BaseURL>http://other/z/</BaseURL></Representation></AdaptationSet>
</Period></MPD>"#;
        let s = parse_mpd_at(xml, "http://h/p/m.mpd?q=1", AST).unwrap();
        assert_eq!(s.video.init, "http://h/p/cdn/video/v1-init.mp4?q=1");
        assert_eq!(segment_url(&s.video, 0), "http://h/p/cdn/video/v1-0.m4s?q=1");
        assert_eq!(s.audio.init, "http://other/z/a1-init.mp4?q=1");
        assert_eq!(segment_url(&s.audio, 0), "http://other/z/a1-0.m4s?q=1");
        // BaseURL absoluta de ruta en el MPD y otra relativa en el Period
        let xml = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"><BaseURL>/abs/</BaseURL><Period><BaseURL>per</BaseURL>
<AdaptationSet contentType="video"><SegmentTemplate initialization="i.mp4" media="$Time$.m4s"><SegmentTimeline><S t="0" d="5"/></SegmentTimeline></SegmentTemplate><Representation bandwidth="1"/></AdaptationSet>
<AdaptationSet contentType="audio"><SegmentTemplate initialization="i.mp4" media="$Time$.m4s"><SegmentTimeline><S t="0" d="5"/></SegmentTimeline></SegmentTemplate><Representation bandwidth="1"/></AdaptationSet>
</Period></MPD>"#;
        let s = parse_mpd_at(xml, "http://h/p/m.mpd", AST).unwrap();
        // "per" sin barra final: se resuelve contra su directorio (RFC 3986)
        assert_eq!(s.video.init, "http://h/abs/i.mp4");
        assert_eq!(dir_of("http://h"), "http://h/");
        assert_eq!(dir_of("http://h/a/b?x=1"), "http://h/a/");
        assert_eq!(dir_of("http://h/a/"), "http://h/a/");
    }
    #[test]
    fn iso_datetime() {
        assert_eq!(parse_iso_datetime("2026-01-01T00:00:00Z"), Some(AST));
        assert_eq!(parse_iso_datetime("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_iso_datetime("2026-01-01T00:00:00.5Z"), Some(AST + 0.5));
        assert_eq!(parse_iso_datetime("2026-01-01T01:00:00+01:00"), Some(AST));
        assert_eq!(parse_iso_datetime("2025-12-31T19:00:00-0500"), Some(AST));
        assert_eq!(parse_iso_datetime("2026-01-01T00:00:00"), Some(AST));
        assert_eq!(parse_iso_datetime("2024-02-29T00:00:00Z"), Some(1_709_164_800.0));
        for bad in [
            "", "garbage", "2026-01-01", "2026-13-01T00:00:00Z", "2023-02-29T00:00:00Z", "2026-00-10T00:00:00Z",
            "2026-01-01T25:00:00Z", "2026-01-01T00:60:00Z", "2026-01-01T00:00:00+99", "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00Z", "2026-01-01T00:00:00+1", "2026-01-01T00:00:00X", "2026-01-01-05T00:00:00Z",
        ] {
            assert_eq!(parse_iso_datetime(bad), None, "{bad:?}");
        }
    }
    #[test]
    fn iso_duration() {
        assert_eq!(parse_iso_duration("PT6S"), Some(6.0));
        assert_eq!(parse_iso_duration("PT1M30.5S"), Some(90.5));
        assert_eq!(parse_iso_duration("P1DT2H"), Some(93_600.0));
        assert_eq!(parse_iso_duration("P0Y0M0DT0H3M30.000S"), Some(210.0));
        assert_eq!(parse_iso_duration("PT0S"), Some(0.0));
        assert_eq!(parse_iso_duration("P2D"), Some(172_800.0));
        for bad in ["", "P", "PT", "6S", "PT6", "PT6X", "P1DT", "PT1S1M", "PTS", "PT1.2.3S", "-PT5S", "PT5ST", "P1H", "PT1D"] {
            assert_eq!(parse_iso_duration(bad), None, "{bad:?}");
        }
    }
    #[test]
    fn absurd_inputs_are_bounded() {
        let live = |a: &str| parse_mpd_at(&mk(LIVE, &dur(a)), URL, AST + 100.0);
        assert!(live(r#"duration="0""#).is_err());
        assert!(live(r#"duration="6" timescale="0""#).is_err());
        assert!(live(r#"duration="x""#).is_err());
        // ventana de 30 s con segmentos de 1 us: más de MAX_SEGMENTS -> error, no bucle ni memoria sin límite
        assert!(live(r#"duration="1" timescale="1000000""#).is_err());
        // 1 ms: ~30000 segmentos, dentro del tope
        let s = live(r#"duration="1" timescale="1000""#).unwrap();
        assert!(!s.video.times.is_empty() && s.video.times.len() <= MAX_SEGMENTS);
        // estático gigantesco
        let tpl = dur(r#"duration="1""#);
        assert!(parse_mpd_at(&mk(r#"mediaPresentationDuration="PT999999H""#, &tpl), URL, AST).is_err());
        // en directo sin availabilityStartTime
        assert!(parse_mpd_at(&mk(r#"type="dynamic""#, &dur(r#"duration="6""#)), URL, AST).is_err());
        // r desmesurado en la línea de tiempo
        let big = r#"<SegmentTemplate initialization="i.mp4" media="$Number$.m4s"><SegmentTimeline><S t="0" d="1" r="999999999999"/></SegmentTimeline></SegmentTemplate>"#;
        assert!(parse_mpd_at(&mk("", big), URL, AST).is_err());
        assert!(number_window(u64::MAX, 1, u64::MAX, None, Some(1e300)).is_err());
        assert!(number_window(1, u64::MAX, 1, Some((1e300, None)), None).is_err());
    }
}
