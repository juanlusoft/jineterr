//! Catch-up: construye la URL de un tramo pasado a partir de la plantilla de la lista M3U.
use crate::epg::format_time;

/// `20261207093000 +0000` → `2026-12-07T09:30:00Z`.
pub fn iso(t: i64) -> String {
    let f = format_time(t);
    format!("{}-{}-{}T{}:{}:{}Z", &f[0..4], &f[4..6], &f[6..8], &f[8..10], &f[10..12], &f[12..14])
}

/// Sustituye los marcadores habituales de las plantillas de catch-up.
pub fn build_url(template: &str, start: i64, end: i64) -> String {
    template
        .replace("{start_iso}", &iso(start))
        .replace("{end_iso}", &iso(end))
        .replace("{utcend}", &end.to_string())
        .replace("{utc}", &start.to_string())
        .replace("{start}", &start.to_string())
        .replace("{end}", &end.to_string())
        .replace("{duration}", &(end - start).to_string())
}

/// Valida el tramo pedido: devuelve (inicio, fin) ajustados o un mensaje de error.
pub fn check_range(start: i64, end: i64, now: i64, days: Option<i64>) -> Result<(i64, i64), String> {
    let end = end.min(now - 30); // el operador aún no tiene lo más reciente
    if end <= start {
        return Err("el programa todavía no ha emitido nada que ver".into());
    }
    if end - start > 6 * 3600 {
        return Err("máximo 6 horas por petición".into());
    }
    let limit = days.unwrap_or(7).clamp(1, 400) * 86400;
    if start < now - limit {
        return Err(format!("fuera del límite del operador ({} días)", limit / 86400));
    }
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        let u = build_url("http://x/m.mpd?start={start_iso}&end={end_iso}&d={duration}&u={utc}-{utcend}", 1796635200, 1796638800);
        assert_eq!(u, "http://x/m.mpd?start=2026-12-07T09:20:00Z&end=2026-12-07T10:20:00Z&d=3600&u=1796635200-1796638800");
    }
    #[test]
    fn ranges() {
        let now = 1_800_000_000;
        assert_eq!(check_range(now - 7200, now - 3600, now, Some(180)), Ok((now - 7200, now - 3600)));
        assert_eq!(check_range(now - 3600, now + 3600, now, None), Ok((now - 3600, now - 30)), "recorta al presente");
        assert!(check_range(now - 10, now + 100, now, None).is_err(), "aún no emitido");
        assert!(check_range(now - 10 * 86400, now - 10 * 86400 + 60, now, Some(7)).is_err());
        assert!(check_range(now - 86400, now, now, None).is_err(), "más de 6 h");
    }
}
