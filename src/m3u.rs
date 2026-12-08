//! Parser M3U con soporte de #KODIPROP/#EXTVLCOPT.
use crate::clearkey::{clearkey_from_kodiprops, with_clearkey_fragment};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Channel {
    pub name: String,
    pub group: String,
    pub logo: String,
    pub tvg_id: String,
    pub tvg_name: String,
    pub number: Option<i64>,
    /// Plantilla de catch-up (`{start_iso}`, `{end_iso}`…) y días que conserva el operador.
    pub catchup: Option<String>,
    pub catchup_days: Option<i64>,
    /// URL sin el fragmento de clave.
    pub url: String,
    pub key: Option<String>,
}

fn attr(line: &str, name: &str) -> String {
    let pat = format!("{name}=\"");
    line.find(&pat)
        .and_then(|i| {
            let rest = &line[i + pat.len()..];
            rest.find('"').map(|j| rest[..j].to_string())
        })
        .unwrap_or_default()
}

pub fn parse_m3u(text: &str) -> Vec<Channel> {
    let mut out = Vec::new();
    let mut pending: Option<(String, String, String, String, String, Option<i64>, Option<String>, Option<i64>)> = None;
    let mut kodi: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let name = rest.rsplit_once(',').map(|(_, n)| n.trim()).unwrap_or("").to_string();
            pending = Some((name, attr(rest, "group-title"), attr(rest, "tvg-logo"), attr(rest, "tvg-id"), attr(rest, "tvg-name"), attr(rest, "tvg-chno").parse().ok().filter(|n: &i64| *n > 0), Some(attr(rest, "catchup-source")).filter(|c| !c.is_empty()), attr(rest, "catchup-days").parse().ok().filter(|n: &i64| *n > 0)));
            kodi.clear();
        } else if let Some(rest) = line.strip_prefix("#KODIPROP:") {
            if pending.is_some() {
                kodi.push(rest.to_string());
            }
        } else if line.starts_with("http") || line.starts_with("rtsp") || line.starts_with("rtp") || line.starts_with("udp") {
            if let Some((name, group, logo, tvg_id, tvg_name, number, catchup, catchup_days)) = pending.take() {
                let key = clearkey_from_kodiprops(&kodi);
                out.push(Channel { name, group, logo, tvg_id, tvg_name, number, catchup, catchup_days, url: line.to_string(), key });
                kodi.clear();
            }
        }
    }
    out
}

impl Channel {
    /// URL con `#clearkey=` incluido, como la que usa el perfil de Dispatcharr.
    pub fn url_with_key(&self) -> String {
        match &self.key {
            Some(k) => with_clearkey_fragment(&self.url, k),
            None => self.url.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_kodiprop() {
        let m = "#EXTM3U\n#EXTINF:-1 tvg-chno=\"7\" catchup-source=\"http://c/{start_iso}-{end_iso}\" catchup-days=\"180\" tvg-logo=\"http://l/x.png\" group-title=\"Cine\",Canal 1\n#KODIPROP:inputstream.adaptive.license_type=clearkey\n#KODIPROP:inputstream.adaptive.license_key=0123456789abcdef0123456789abcdef:fedcba9876543210fedcba9876543210\nhttp://h/a.mpd\n#EXTINF:-1,Plano\nhttp://h/b.m3u8\n";
        let c = parse_m3u(m);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].name, "Canal 1");
        assert_eq!(c[0].group, "Cine");
        assert_eq!(c[0].number, Some(7));
        assert_eq!(c[0].catchup.as_deref(), Some("http://c/{start_iso}-{end_iso}"));
        assert_eq!((c[0].catchup_days, c[1].catchup_days, c[1].catchup.is_none()), (Some(180), None, true));
        assert_eq!(c[1].number, None);
        assert!(c[0].key.is_some());
        assert!(c[0].url_with_key().ends_with("#clearkey=0123456789abcdef0123456789abcdef:fedcba9876543210fedcba9876543210"));
        assert!(c[1].key.is_none());
    }
}
