//! SSDP/UPnP: anuncio y respuesta a búsquedas para que Plex descubra el sintonizador.
//! (Plex busca `upnp:rootdevice` por multicast y luego pide `LOCATION` → `device.xml`.)

pub const GROUP: &str = "239.255.255.250";
pub const PORT: u16 = 1900;
const DEVICE_TYPE: &str = "urn:schemas-upnp-org:device:MediaServer:1";

/// UUID estable derivado del identificador del dispositivo.
pub fn uuid(device_id: u32) -> String {
    format!("{device_id:08X}-0000-0000-0000-{device_id:012X}")
}

/// Cabecera `ST` de una petición M-SEARCH, si lo es.
pub fn parse_msearch(buf: &[u8]) -> Option<String> {
    let t = std::str::from_utf8(buf).ok()?;
    let mut lines = t.lines();
    if !lines.next()?.to_ascii_uppercase().starts_with("M-SEARCH") {
        return None;
    }
    let mut man_ok = false;
    let mut st = None;
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        match k.trim().to_ascii_uppercase().as_str() {
            "MAN" => man_ok = v.contains("ssdp:discover"),
            "ST" => st = Some(v.trim().to_string()),
            _ => {}
        }
    }
    if man_ok { st } else { None }
}

/// Objetivos (ST/NT) que anunciamos y con los que respondemos a una búsqueda `st`.
pub fn targets_for(st: &str, uuid: &str) -> Vec<String> {
    let own = format!("uuid:{uuid}");
    match st {
        "ssdp:all" => vec!["upnp:rootdevice".into(), own, DEVICE_TYPE.into()],
        "upnp:rootdevice" => vec!["upnp:rootdevice".into()],
        DEVICE_TYPE => vec![DEVICE_TYPE.into()],
        s if s == own => vec![own],
        _ => vec![],
    }
}

fn usn(uuid: &str, target: &str) -> String {
    if target.starts_with("uuid:") { target.to_string() } else { format!("uuid:{uuid}::{target}") }
}

/// Respuesta unicast a un M-SEARCH.
pub fn search_response(location: &str, uuid: &str, target: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nEXT:\r\nLOCATION: {location}\r\nSERVER: Linux/5.0 UPnP/1.0 Jineterr/1.0\r\nST: {target}\r\nUSN: {}\r\n\r\n",
        usn(uuid, target)
    )
}

/// Aviso periódico (`ssdp:alive`) por multicast.
pub fn notify_alive(location: &str, uuid: &str, target: &str) -> String {
    format!(
        "NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nCACHE-CONTROL: max-age=1800\r\nLOCATION: {location}\r\nNT: {target}\r\nNTS: ssdp:alive\r\nSERVER: Linux/5.0 UPnP/1.0 Jineterr/1.0\r\nUSN: {}\r\n\r\n",
        usn(uuid, target)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn msearch() {
        let m = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nST: upnp:rootdevice\r\nMX: 5\r\n\r\n";
        assert_eq!(parse_msearch(m).as_deref(), Some("upnp:rootdevice"));
        assert_eq!(parse_msearch(b"NOTIFY * HTTP/1.1\r\nNT: x\r\n\r\n"), None);
        assert_eq!(parse_msearch(b"M-SEARCH * HTTP/1.1\r\nST: ssdp:all\r\n\r\n"), None, "sin MAN no vale");
        assert_eq!(parse_msearch(&[0xff, 0xfe, 0x00]), None);
    }
    #[test]
    fn targets_and_messages() {
        let u = uuid(0x838C7E25);
        assert_eq!(u, "838C7E25-0000-0000-0000-0000838C7E25");
        assert_eq!(targets_for("upnp:rootdevice", &u), vec!["upnp:rootdevice"]);
        assert_eq!(targets_for("ssdp:all", &u).len(), 3);
        assert!(targets_for("urn:ses-com:device:SatIPServer:1", &u).is_empty());
        assert_eq!(targets_for(&format!("uuid:{u}"), &u).len(), 1);
        let r = search_response("http://192.168.1.20:80/device.xml", &u, "upnp:rootdevice");
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n") && r.contains("LOCATION: http://192.168.1.20:80/device.xml") && r.contains("USN: uuid:838C7E25-0000-0000-0000-0000838C7E25::upnp:rootdevice") && r.ends_with("\r\n\r\n"));
        let n = notify_alive("http://x/device.xml", &u, "upnp:rootdevice");
        assert!(n.starts_with("NOTIFY * HTTP/1.1") && n.contains("NTS: ssdp:alive") && n.contains("NT: upnp:rootdevice"));
        assert!(notify_alive("l", &u, &format!("uuid:{u}")).contains(&format!("USN: uuid:{u}\r\n")));
    }
}
