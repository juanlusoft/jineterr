//! Lectura del MPD DASH (SegmentTemplate + SegmentTimeline).
type Result<T> = std::result::Result<T, String>;

/// Máximo de segmentos que se aceptan en la línea de tiempo de una pista.
const MAX_SEGMENTS: usize = 100_000;

#[derive(Debug, Clone)]
pub struct Track {
    pub kind: String,
    pub init: String,
    pub media: String,
    /// Segmentos (inicio, duración) con la línea de tiempo ya expandida.
    pub times: Vec<(u64, u64)>,
    pub base: String,
    pub query: String,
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

pub fn segment_url(t: &Track, time: u64) -> String {
    let rel = t.media.replace("$Time$", &time.to_string());
    format!("{}{}", join(&t.base, &rel), t.query)
}

pub fn parse_mpd(xml: &str, final_url: &str) -> Result<Streams> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let period = doc
        .descendants()
        .find(|n| n.has_tag_name("Period"))
        .ok_or("MPD sin Period")?;
    let no_query = final_url.split('?').next().unwrap();
    let base_dir = format!("{}/", no_query.rsplit_once('/').map(|(a, _)| a).unwrap_or(no_query));
    let query = final_url.split_once('?').map(|(_, q)| format!("?{q}")).unwrap_or_default();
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
        let segs: Vec<_> = tpl
            .children()
            .find(|n| n.has_tag_name("SegmentTimeline"))
            .map(|tl| tl.children().filter(|n| n.has_tag_name("S")).collect())
            .unwrap_or_default();
        if segs.is_empty() {
            continue;
        }
        let num = |n: roxmltree::Node, a: &str| n.attribute(a).and_then(|v| v.parse::<i64>().ok());
        let mut times = Vec::new();
        let mut cursor = 0u64;
        for s in &segs {
            let d = num(*s, "d").ok_or("S sin d")?.max(0) as u64;
            let mut t = num(*s, "t").map(|v| v.max(0) as u64).unwrap_or(cursor);
            for _ in 0..=num(*s, "r").unwrap_or(0).max(0) {
                // Un `r` desmesurado en el MPD no debe reservar memoria sin límite.
                if times.len() >= MAX_SEGMENTS {
                    return Err("SegmentTimeline demasiado larga".into());
                }
                times.push((t, d));
                t = t.saturating_add(d);
            }
            cursor = t;
        }
        let init = tpl.attribute("initialization").ok_or("sin initialization")?.replace("$Bandwidth$", bw).replace("$RepresentationID$", rid);
        let t = Track {
            kind: ct.to_string(),
            init: format!("{}{}", join(&base_dir, &init), query),
            media: tpl.attribute("media").ok_or("sin media")?.replace("$Bandwidth$", bw).replace("$RepresentationID$", rid),
            times,
            base: base_dir.clone(),
            query: query.clone(),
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
        (Some(video), Some(audio)) => Ok(Streams { video, audio }),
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
    fn join_abs() {
        assert_eq!(join("http://h/p/", "/x/y"), "http://h/x/y");
        assert_eq!(join("http://h/p/", "http://o/z"), "http://o/z");
    }
}
