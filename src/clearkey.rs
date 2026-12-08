//! Utilidades ClearKey: directivas #KODIPROP, normalización de clave y fragmento de URL.

pub const LICENSE_KEY: &str = "inputstream.adaptive.license_key";
pub const LICENSE_TYPE: &str = "inputstream.adaptive.license_type";
pub const FRAGMENT_PREFIX: &str = "clearkey=";

/// Devuelve las directivas `nombre=valor` (nombre en minúsculas, valor sin comillas).
pub fn parse_kodiprops(raw: &[String]) -> Vec<(String, String)> {
    raw.iter()
        .filter_map(|l| {
            let (n, v) = l.split_once('=')?;
            Some((n.trim().to_lowercase(), v.trim().trim_matches('"').to_string()))
        })
        .collect()
}

fn prop<'a>(props: &'a [(String, String)], name: &str) -> Option<&'a str> {
    props.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// Acepta las formas con las que las listas escriben la clave:
/// `KID:KEY`, `{KID:KEY}` (llaves sin comillas), `{"KID":"KEY"}`, el JSON de inputstream.adaptive
/// `{"keys":[{"kid":..,"k":..}]}`, y tolera comillas, espacios y restos como una `\` final.
/// Si hay varias claves separadas por comas, usa la primera.
pub fn normalize_key(license_key: &str) -> Option<String> {
    let junk = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';');
    let mut value = license_key.trim().trim_matches(junk).to_string();
    if value.starts_with('{') {
        value = match serde_json::from_str::<serde_json::Value>(&value) {
            Ok(data) => {
                if let Some(first) = data.get("keys").and_then(|k| k.as_array()).and_then(|a| a.first()) {
                    let get = |a: &str, b: &str| first.get(a).or_else(|| first.get(b)).and_then(|v| v.as_str()).unwrap_or("").to_string();
                    format!("{}:{}", get("kid", "key_id"), get("k", "key"))
                } else {
                    // {"KID":"KEY"}
                    let (k, v) = data.as_object()?.iter().next()?;
                    format!("{}:{}", k, v.as_str()?)
                }
            }
            // {KID:KEY} sin comillas: se quitan las llaves
            Err(_) => value.trim_matches(|c| c == '{' || c == '}' || junk(c)).to_string(),
        };
    }
    let value = value.split(',').next()?.trim_matches(junk).to_string();
    let parts: Vec<&str> = value.split(':').map(|p| p.trim_matches(junk)).filter(|p| !p.is_empty()).collect();
    if parts.len() != 2 {
        return None;
    }
    let (kid, key) = (parts[0], parts[1]);
    if !matches!(key.len(), 32 | 48 | 64) || !key.chars().all(|c| c.is_ascii_hexdigit()) || !kid.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("{}:{}", kid.to_lowercase(), key.to_lowercase()))
}

/// Extrae la clave ClearKey de las `#KODIPROP` de una entrada, si la hay.
pub fn clearkey_from_kodiprops(raw: &[String]) -> Option<String> {
    let props = parse_kodiprops(raw);
    let key = normalize_key(prop(&props, LICENSE_KEY)?)?;
    let ty = prop(&props, LICENSE_TYPE).unwrap_or("").to_lowercase();
    // «clearkey» a secas, o el nombre de sistema de clave del estándar de navegador («org.w3.clearkey»).
    if !ty.is_empty() && !ty.contains("clearkey") {
        return None;
    }
    Some(key)
}

/// Añade (o reemplaza) el fragmento `#clearkey=KID:KEY`.
pub fn with_clearkey_fragment(url: &str, key: &str) -> String {
    let (base, frag) = url.split_once('#').unwrap_or((url, ""));
    let mut frags: Vec<&str> =
        frag.split('&').filter(|f| !f.is_empty() && !f.starts_with(FRAGMENT_PREFIX)).collect();
    let k = format!("{FRAGMENT_PREFIX}{key}");
    frags.push(&k);
    format!("{base}#{}", frags.join("&"))
}

/// Separa la URL limpia de la clave (fragmento `#clearkey=` o `key_arg`).
pub fn split_key(url: &str, key_arg: Option<&str>) -> (String, Option<String>) {
    let (base, frag) = url.split_once('#').unwrap_or((url, ""));
    let mut key = key_arg.map(str::to_string);
    for item in frag.split('&') {
        if let Some(k) = item.strip_prefix(FRAGMENT_PREFIX) {
            if key.is_none() {
                key = Some(k.to_string());
            }
        }
    }
    (base.to_string(), key)
}

#[cfg(test)]
mod tests {
    use super::*;
    const KID: &str = "0123456789abcdef0123456789abcdef";
    const KEY: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn plain_key() {
        assert_eq!(normalize_key(&format!(" \"{KID}:{}\" ", KEY.to_uppercase())), Some(format!("{KID}:{KEY}")));
    }
    #[test]
    fn json_key() {
        let j = format!(r#"{{"keys":[{{"kid":"{KID}","k":"{KEY}"}}]}}"#);
        assert_eq!(normalize_key(&j), Some(format!("{KID}:{KEY}")));
    }
    #[test]
    fn formas_reales_de_listas() {
        let want = Some(format!("{KID}:{KEY}"));
        for v in [
            format!("{KID}:{KEY}"),
            format!("{{{KID}:{KEY}}}"),                 // {KID:KEY}
            format!("{{\"{KID}\":\"{KEY}\"}}"),         // {"KID":"KEY"}
            format!("{KID}:{KEY}\\"),                   // barra final sobrante
            format!(" \"{KID}:{KEY}\" "),
            format!("{KID}:{KEY},{KID}:{KEY}"),         // varias: la primera
            format!("{{\"keys\":[{{\"kid\":\"{KID}\",\"k\":\"{KEY}\"}}]}}"),
        ] {
            assert_eq!(normalize_key(&v), want, "{v}");
        }
        assert_eq!(normalize_key("{}"), None);
        assert_eq!(normalize_key("{hola:mundo}"), None);
        assert_eq!(normalize_key(&format!("{KID}:{}zz", &KEY[..30])), None, "no hexadecimal");
    }
    #[test]
    fn bad_keys() {
        assert_eq!(normalize_key("abc"), None);
        assert_eq!(normalize_key(&format!("{KID}:short")), None);
    }
    #[test]
    fn from_props() {
        let p = vec![
            "inputstream.adaptive.license_type=clearkey".to_string(),
            format!("inputstream.adaptive.license_key={KID}:{KEY}"),
        ];
        assert_eq!(clearkey_from_kodiprops(&p), Some(format!("{KID}:{KEY}")));
        // variante org.w3.clearkey (algunas listas la usan)
        let p3 = vec!["inputstream.adaptive.license_type=org.w3.clearkey".to_string(), format!("inputstream.adaptive.license_key={KID}:{KEY}")];
        assert_eq!(clearkey_from_kodiprops(&p3), Some(format!("{KID}:{KEY}")));
        let p2 = vec!["inputstream.adaptive.license_type=widevine".to_string(), format!("inputstream.adaptive.license_key={KID}:{KEY}")];
        assert_eq!(clearkey_from_kodiprops(&p2), None);
    }
    #[test]
    fn fragment_roundtrip() {
        let u = with_clearkey_fragment("http://x/a.mpd?t=1#foo=1&clearkey=old", &format!("{KID}:{KEY}"));
        assert_eq!(u, format!("http://x/a.mpd?t=1#foo=1&clearkey={KID}:{KEY}"));
        let (clean, k) = split_key(&u, None);
        assert_eq!(clean, "http://x/a.mpd?t=1");
        assert_eq!(k.unwrap(), format!("{KID}:{KEY}"));
    }
}
