//! Nombre de equipo a partir de la IP de un espectador: consulta DNS inversa (PTR) al servidor de nombres
//! del sistema, que en una red doméstica suele ser el router y conoce los equipos que le piden dirección.
//! Solo para direcciones IPv4 privadas; el resultado se guarda un rato para no preguntar en cada refresco.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Mutex,
    time::Duration,
};

const TTL_OK: i64 = 600;
const TTL_MISS: i64 = 120;
const WAIT: Duration = Duration::from_millis(800);
const MAX_CACHE: usize = 1000;

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Consulta DNS de tipo PTR para una IPv4 (`4.3.2.1.in-addr.arpa`).
pub fn ptr_query(ip: Ipv4Addr, id: u16) -> Vec<u8> {
    let mut q = Vec::with_capacity(48);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // recursión deseada, una pregunta
    let o = ip.octets();
    for label in [o[3].to_string(), o[2].to_string(), o[1].to_string(), o[0].to_string(), "in-addr".into(), "arpa".into()] {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 12, 0, 1]); // fin del nombre, tipo PTR, clase IN
    q
}

/// Lee un nombre DNS (con compresión) desde `pos`. Devuelve el nombre y la posición tras él en el flujo original.
fn read_name(b: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let (mut out, mut after, mut jumps) = (String::new(), None, 0);
    loop {
        let len = *b.get(pos)? as usize;
        if len == 0 {
            return Some((out, after.unwrap_or(pos + 1)));
        }
        if len & 0xC0 == 0xC0 {
            let to = ((len & 0x3F) << 8) | *b.get(pos + 1)? as usize;
            after.get_or_insert(pos + 2);
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            pos = to;
            continue;
        }
        let label = b.get(pos + 1..pos + 1 + len)?;
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(std::str::from_utf8(label).ok()?);
        if out.len() > 253 {
            return None;
        }
        pos += 1 + len;
    }
}

/// Nombre de la primera respuesta PTR, si la respuesta es la de `id` y no trae error.
/// El nombre viene de la red: solo se aceptan letras, números, `.`, `-` y `_`.
pub fn parse_ptr(b: &[u8], id: u16) -> Option<String> {
    if b.len() < 12 || b[..2] != id.to_be_bytes() || b[2] & 0x80 == 0 || b[3] & 0x0F != 0 {
        return None;
    }
    let (questions, answers) = (u16::from_be_bytes([b[4], b[5]]), u16::from_be_bytes([b[6], b[7]]));
    let mut pos = 12;
    for _ in 0..questions {
        pos = read_name(b, pos)?.1 + 4;
    }
    for _ in 0..answers {
        pos = read_name(b, pos)?.1;
        let h = b.get(pos..pos + 10)?;
        let (kind, len) = (u16::from_be_bytes([h[0], h[1]]), u16::from_be_bytes([h[8], h[9]]) as usize);
        pos += 10;
        if kind == 12 {
            let name = read_name(b, pos)?.0;
            let name = name.trim_end_matches('.');
            let ok = !name.is_empty() && name.len() <= 80 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            return ok.then(|| name.to_string());
        }
        pos += len;
    }
    None
}

/// Servidores de nombres de `resolv.conf`.
pub fn nameservers(conf: &str) -> Vec<SocketAddr> {
    conf.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|v| v.trim().split('%').next()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .take(3)
        .collect()
}

/// Dominios de búsqueda de `resolv.conf` (`search lan`): se quitan del final del nombre («portatil.lan» → «portatil»).
pub fn search_domains(conf: &str) -> Vec<String> {
    conf.lines()
        .filter_map(|l| l.trim().strip_prefix("search").or_else(|| l.trim().strip_prefix("domain")))
        .flat_map(|v| v.split_whitespace().map(|d| format!(".{}", d.trim_matches('.').to_lowercase())).collect::<Vec<_>>())
        .filter(|d| d.len() > 1)
        .collect()
}

fn strip_domain(name: String, domains: &[String]) -> String {
    let low = name.to_lowercase();
    match domains.iter().find(|d| low.ends_with(d.as_str()) && low.len() > d.len()) {
        Some(d) => name[..name.len() - d.len()].to_string(),
        None => name,
    }
}

pub struct Names {
    servers: Vec<SocketAddr>,
    domains: Vec<String>,
    cache: Mutex<HashMap<Ipv4Addr, (Option<String>, i64)>>,
}

impl Names {
    pub fn new() -> Names {
        let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
        Names { servers: nameservers(&conf), domains: search_domains(&conf), cache: Mutex::new(HashMap::new()) }
    }

    /// Nombre del equipo con esa IP, si es una IPv4 privada y la red lo sabe.
    pub async fn resolve(&self, ip: &str) -> Option<String> {
        let ip: Ipv4Addr = ip.parse().ok()?;
        if !(ip.is_private() || ip.is_link_local()) || self.servers.is_empty() {
            return None;
        }
        let t = now();
        if let Some((name, until)) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&ip) {
            if *until > t {
                return name.clone();
            }
        }
        let mut name = None;
        for s in &self.servers {
            name = ask(*s, ip).await.map(|n| strip_domain(n, &self.domains));
            if name.is_some() {
                break;
            }
        }
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if c.len() >= MAX_CACHE {
            c.clear();
        }
        c.insert(ip, (name.clone(), t + if name.is_some() { TTL_OK } else { TTL_MISS }));
        name
    }
}

impl Default for Names {
    fn default() -> Self {
        Names::new()
    }
}

async fn ask(server: SocketAddr, ip: Ipv4Addr) -> Option<String> {
    let id = (now() as u16) ^ u16::from_be_bytes([ip.octets()[2], ip.octets()[3]]) ^ (std::process::id() as u16);
    let sock = tokio::net::UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await.ok()?;
    sock.connect(server).await.ok()?;
    sock.send(&ptr_query(ip, id)).await.ok()?;
    let mut buf = [0u8; 1024];
    let n = tokio::time::timeout(WAIT, sock.recv(&mut buf)).await.ok()?.ok()?;
    parse_ptr(&buf[..n], id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Respuesta con el nombre de la pregunta comprimido (puntero a la posición 12), como las de dnsmasq.
    fn reply(id: u16, rcode: u8, target: &[&str]) -> Vec<u8> {
        let mut r = ptr_query(Ipv4Addr::new(192, 168, 1, 30), id);
        r[2] = 0x81;
        r[3] = 0x80 | rcode;
        r[7] = if target.is_empty() { 0 } else { 1 };
        if !target.is_empty() {
            let mut rd = Vec::new();
            for l in target {
                rd.push(l.len() as u8);
                rd.extend_from_slice(l.as_bytes());
            }
            rd.push(0);
            r.extend_from_slice(&[0xC0, 12, 0, 12, 0, 1, 0, 0, 0, 60]);
            r.extend_from_slice(&(rd.len() as u16).to_be_bytes());
            r.extend_from_slice(&rd);
        }
        r
    }

    #[test]
    fn query_names_the_reversed_address() {
        let q = ptr_query(Ipv4Addr::new(192, 168, 1, 30), 0xBEEF);
        assert_eq!(&q[..2], &[0xBE, 0xEF]);
        assert_eq!(&q[12..], b"\x0230\x011\x03168\x03192\x07in-addr\x04arpa\x00\x00\x0c\x00\x01");
    }

    #[test]
    fn parses_a_ptr_answer() {
        assert_eq!(parse_ptr(&reply(7, 0, &["portatil-ana", "lan"]), 7).as_deref(), Some("portatil-ana.lan"));
    }

    #[test]
    fn rejects_errors_other_ids_and_odd_names() {
        assert_eq!(parse_ptr(&reply(7, 3, &[]), 7), None); // NXDOMAIN
        assert_eq!(parse_ptr(&reply(7, 0, &["pc", "lan"]), 8), None);
        assert_eq!(parse_ptr(&reply(7, 0, &["<script>", "lan"]), 7), None);
        assert_eq!(parse_ptr(&[0; 5], 0), None);
        // Puntero de compresión que se apunta a sí mismo: no se queda en bucle.
        let mut loopy = reply(7, 0, &["pc"]);
        let n = loopy.len();
        loopy[n - 4] = 0xC0;
        loopy[n - 3] = (n - 4) as u8;
        assert_eq!(parse_ptr(&loopy, 7), None);
    }

    #[test]
    fn reads_nameservers() {
        let s = nameservers("# comentario\nsearch lan\nnameserver 192.168.1.1\nnameserver fe80::1%eth0\n");
        assert_eq!(s, vec!["192.168.1.1:53".parse().unwrap(), "[fe80::1]:53".parse().unwrap()]);
    }

    #[test]
    fn strips_the_search_domain() {
        let d = search_domains("search lan casa.example
nameserver 192.168.1.1
");
        assert_eq!(d, vec![".lan", ".casa.example"]);
        assert_eq!(strip_domain("Minisforum-M1Pro.lan".into(), &d), "Minisforum-M1Pro");
        assert_eq!(strip_domain("nas.otra".into(), &d), "nas.otra");
        assert_eq!(strip_domain(".lan".into(), &d), ".lan");
    }

    /// Consulta real al servidor de nombres del sistema: `JINETERR_PTR_IP=192.168.1.30 cargo test live_lookup -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn live_lookup() {
        if let Ok(ip) = std::env::var("JINETERR_PTR_IP") {
            println!("{ip} -> {:?}", Names::new().resolve(&ip).await);
        }
    }

    #[tokio::test]
    async fn public_and_invalid_addresses_are_not_looked_up() {
        let n = Names { servers: vec!["127.0.0.1:9".parse().unwrap()], domains: Vec::new(), cache: Mutex::new(HashMap::new()) };
        assert_eq!(n.resolve("8.8.8.8").await, None);
        assert_eq!(n.resolve("no-es-ip").await, None);
        assert_eq!(n.resolve("::1").await, None);
    }
}
