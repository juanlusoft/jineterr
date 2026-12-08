//! Utilidades ClearKey: directivas #KODIPROP, normalización de clave y fragmento de URL.

pub const LICENSE_KEY: &str = "inputstream.adaptive.license_key";
pub const LICENSE_TYPE: &str = "inputstream.adaptive.license_type";
pub const DRM_LEGACY: &str = "inputstream.adaptive.drm_legacy";
pub const DRM: &str = "inputstream.adaptive.drm";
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

/// Máximo de pares KID:KEY que se aceptan en una clave.
pub const MAX_KEYS: usize = 32;

fn junk(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | ';')
}

/// Acepta las formas con las que las listas escriben la clave:
/// `KID:KEY`, `{KID:KEY}` (llaves sin comillas), `{"KID":"KEY"}`, el JSON de inputstream.adaptive
/// `{"keys":[{"kid":..,"k":..}]}` (en hexadecimal o en base64url), y tolera comillas, espacios y restos como una `\` final.
/// Puede haber varias claves (separadas por comas, o varias entradas en el JSON): se devuelven todas, sin KID
/// repetidos, como `KID:KEY,KID:KEY`. Con una sola queda `KID:KEY`, como antes.
pub fn normalize_key(license_key: &str) -> Option<String> {
    let value = license_key.trim().trim_matches(junk);
    let raw = if value.starts_with('{') {
        match serde_json::from_str::<serde_json::Value>(value) {
            Ok(data) => json_pairs(&data)?,
            // {KID:KEY} sin comillas: se quitan las llaves
            Err(_) => text_pairs(value.trim_matches(|c| c == '{' || c == '}' || junk(c)))?,
        }
    } else {
        text_pairs(value)?
    };
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (kid, key) in raw {
        let (kid, key) = (kid_hex(&kid)?, key_hex(&key)?);
        if !seen.contains(&kid) {
            out.push(format!("{kid}:{key}"));
            seen.push(kid);
        }
    }
    if out.is_empty() || out.len() > MAX_KEYS {
        return None;
    }
    // Orden fijo (por KID): el JSON no conserva el orden de sus claves y así el resultado no depende de la forma.
    out.sort();
    Some(out.join(","))
}

/// `KID:KEY,KID:KEY` → pares; cualquier trozo que no sea `KID:KEY` invalida la clave.
fn text_pairs(value: &str) -> Option<Vec<(String, String)>> {
    let mut v = Vec::new();
    for piece in value.split(',').map(|p| p.trim_matches(junk)).filter(|p| !p.is_empty()) {
        let parts: Vec<&str> = piece.split(':').map(|p| p.trim_matches(junk)).filter(|p| !p.is_empty()).collect();
        if parts.len() != 2 || v.len() > MAX_KEYS {
            return None;
        }
        v.push((parts[0].to_string(), parts[1].to_string()));
    }
    Some(v)
}

/// Pares de las formas JSON: `{"keys":[{"kid":..,"k":..}]}`, `{"KID":"KEY",..}` y la de
/// `inputstream.adaptive.drm`: `{"org.w3.clearkey":{"license":{"keyids":{"KID":"KEY"}}}}`.
fn json_pairs(data: &serde_json::Value) -> Option<Vec<(String, String)>> {
    let s = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).unwrap_or("").to_string();
    if let Some(keys) = data.get("keys").and_then(|k| k.as_array()) {
        return Some(keys.iter().take(MAX_KEYS + 1).map(|e| (s(e.get("kid").or_else(|| e.get("key_id"))), s(e.get("k").or_else(|| e.get("key"))))).collect());
    }
    let obj = data.as_object()?;
    if let Some((_, sys)) = obj.iter().find(|(n, _)| n.to_lowercase().contains("clearkey")) {
        return json_pairs(sys.get("license")?.get("keyids")?);
    }
    // Mapa KID → KEY; los campos que no son un KID (p. ej. `"type"`) se ignoran.
    Some(obj.iter().filter(|(k, _)| kid_hex(k).is_some()).take(MAX_KEYS + 1).filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
}

/// KID en hexadecimal (minúsculas): hexadecimal (también UUID con guiones) o base64url de 16 bytes.
fn kid_hex(s: &str) -> Option<String> {
    let h: String = if s.len() == 36 { s.chars().filter(|c| *c != '-').collect() } else { s.to_string() };
    let is_hex = !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit());
    if is_hex && h.len() == 32 {
        return Some(h.to_lowercase());
    }
    if let Some(b) = b64(s).filter(|b| b.len() == 16) {
        return Some(hex(&b));
    }
    is_hex.then(|| h.to_lowercase())
}

/// Clave en hexadecimal (minúsculas): 16, 24 o 32 bytes en hexadecimal, o 16 bytes en base64url
/// (22 caracteres, como en el JSON de inputstream.adaptive; nunca choca con 32 cifras hexadecimales).
fn key_hex(s: &str) -> Option<String> {
    if matches!(s.len(), 32 | 48 | 64) && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(s.to_lowercase());
    }
    b64(s).filter(|b| b.len() == 16).map(|b| hex(&b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Base64 (alfabeto URL o estándar, con o sin `=`) → bytes.
fn b64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    if s.is_empty() || s.len() % 4 == 1 || s.len() > 128 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Extrae la clave ClearKey de las `#KODIPROP` de una entrada, si la hay.
pub fn clearkey_from_kodiprops(raw: &[String]) -> Option<String> {
    let props = parse_kodiprops(raw);
    let Some(license_key) = prop(&props, LICENSE_KEY) else {
        // Kodi 21+: `drm_legacy=org.w3.clearkey|KID:KEY,KID:KEY` o `drm={"org.w3.clearkey":{"license":{"keyids":{..}}}}`.
        if let Some(legacy) = prop(&props, DRM_LEGACY) {
            let (system, keys) = legacy.split_once('|')?;
            let keys = keys.split('|').next()?;
            return if system.to_lowercase().contains("clearkey") { normalize_key(keys) } else { None };
        }
        let drm = prop(&props, DRM)?;
        return if drm.to_lowercase().contains("clearkey") { normalize_key(drm) } else { None };
    };
    let key = normalize_key(license_key)?;
    let ty = prop(&props, LICENSE_TYPE).unwrap_or("").to_lowercase();
    // «clearkey» a secas, o el nombre de sistema de clave del estándar de navegador («org.w3.clearkey»).
    if !ty.is_empty() && !ty.contains("clearkey") {
        return None;
    }
    Some(key)
}

/// Añade (o reemplaza) el fragmento `#clearkey=KID:KEY` (o `KID:KEY,KID:KEY`).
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
            format!("{{\"{KID}\":\"{KEY}\",\"type\":\"temporary\"}}"), // con campos que no son KID
            format!("{KID}:{KEY}\\"),                   // barra final sobrante
            format!(" \"{KID}:{KEY}\" "),
            format!("{KID}:{KEY},{KID}:{KEY}"),         // el mismo par repetido: una vez
            format!("{{\"keys\":[{{\"kid\":\"{KID}\",\"k\":\"{KEY}\"}}]}}"),
        ] {
            assert_eq!(normalize_key(&v), want, "{v}");
        }
        assert_eq!(normalize_key("{}"), None);
        assert_eq!(normalize_key("{hola:mundo}"), None);
        assert_eq!(normalize_key(&format!("{KID}:{}zz", &KEY[..30])), None, "no hexadecimal");
    }
    const KID2: &str = "00112233445566778899aabbccddeeff";
    const KEY2: &str = "ffeeddccbbaa99887766554433221100";
    // Los mismos valores en base64url sin relleno (como los escribe inputstream.adaptive).
    const KID_B64: &str = "ASNFZ4mrze8BI0VniavN7w";
    const KEY_B64: &str = "_ty6mHZUMhD-3LqYdlQyEA";
    const KID2_B64: &str = "ABEiM0RVZneImaq7zN3u_w";
    const KEY2_B64: &str = "_-7dzLuqmYh3ZlVEMyIRAA";

    #[test]
    fn varias_claves() {
        // ordenadas por KID (KID2 < KID)
        let want = Some(format!("{KID2}:{KEY2},{KID}:{KEY}"));
        for v in [
            format!("{KID}:{KEY},{KID2}:{KEY2}"),
            format!(" {KID}:{KEY} , {}:{} ,", KID2.to_uppercase(), KEY2),
            format!("{{{KID}:{KEY},{KID2}:{KEY2}}}"),
            format!("{{\"{KID}\":\"{KEY}\",\"{KID2}\":\"{KEY2}\"}}"),
            format!(r#"{{"keys":[{{"kty":"oct","k":"{KEY_B64}","kid":"{KID_B64}"}},{{"kty":"oct","k":"{KEY2_B64}","kid":"{KID2_B64}"}}],"type":"temporary"}}"#),
            format!(r#"{{"keys":[{{"kid":"{KID}","k":"{KEY}"}},{{"kid":"{KID2}","k":"{KEY2}"}}]}}"#),
            format!(r#"{{"org.w3.clearkey":{{"license":{{"keyids":{{"{KID}":"{KEY}","{KID2}":"{KEY2}"}}}}}}}}"#),
            // KID con guiones (UUID), como en el MPD
            format!("01234567-89ab-cdef-0123-456789abcdef:{KEY},{KID2}:{KEY2}"),
            // el mismo KID dos veces: gana el primero
            format!("{KID}:{KEY},{KID2}:{KEY2},{KID}:{KEY2}"),
        ] {
            assert_eq!(normalize_key(&v), want, "{v}");
        }
        // un solo par en base64url
        assert_eq!(normalize_key(&format!(r#"{{"keys":[{{"kty":"oct","k":"{KEY_B64}","kid":"{KID_B64}"}}]}}"#)), Some(format!("{KID}:{KEY}")));
        // un trozo inválido invalida la clave entera (mejor un error al importar que una clave a medias)
        assert_eq!(normalize_key(&format!("{KID}:{KEY},basura")), None);
        assert_eq!(normalize_key(&format!("{KID}:{KEY},{KID2}:corta")), None);
        assert_eq!(normalize_key(r#"{"keys":[{"kid":"x","k":"y"}]}"#), None);
        // tope de claves
        let many: Vec<String> = (0..=MAX_KEYS).map(|i| format!("{i:032x}:{KEY}")).collect();
        assert_eq!(normalize_key(&many.join(",")), None);
        assert!(normalize_key(&many[..MAX_KEYS].join(",")).is_some());
    }
    #[test]
    fn kodi_drm_nuevo() {
        let legacy = vec![format!("inputstream.adaptive.drm_legacy=org.w3.clearkey|{KID}:{KEY},{KID2}:{KEY2}")];
        assert_eq!(clearkey_from_kodiprops(&legacy), Some(format!("{KID2}:{KEY2},{KID}:{KEY}")));
        let wv = vec!["inputstream.adaptive.drm_legacy=com.widevine.alpha|https://lic/x".to_string()];
        assert_eq!(clearkey_from_kodiprops(&wv), None);
        let drm = vec![format!(r#"inputstream.adaptive.drm={{"org.w3.clearkey":{{"license":{{"keyids":{{"{KID}":"{KEY}"}}}}}}}}"#)];
        assert_eq!(clearkey_from_kodiprops(&drm), Some(format!("{KID}:{KEY}")));
        let drm_wv = vec![r#"inputstream.adaptive.drm={"com.widevine.alpha":{"license":{"server_url":"https://lic/x"}}}"#.to_string()];
        assert_eq!(clearkey_from_kodiprops(&drm_wv), None);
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
