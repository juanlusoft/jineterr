//! Actualización desde el repositorio: consulta la última versión publicada en GitHub y, si el
//! administrador lo pide, descarga el binario, comprueba su SHA-256 y sustituye al que está en marcha.
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Repositorio del que salen las versiones.
pub const REPO: &str = "juanlusoft/jineterr";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Nombre del binario publicado para esta plataforma (solo se publica Linux x86-64 y arm64).
pub const ASSET: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("jineterr-x86_64-linux")
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some("jineterr-aarch64-linux")
} else {
    None
};
const MAX_BINARY: usize = 128 << 20;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Latest {
    pub version: String,
    /// Página de la versión en GitHub.
    pub url: String,
    pub notes: String,
    #[serde(skip)]
    pub binary: Option<String>,
    #[serde(skip)]
    pub checksum: Option<String>,
}

impl Latest {
    /// ¿Trae binario y suma de comprobación para esta plataforma?
    pub fn installable(&self) -> bool {
        self.binary.is_some() && self.checksum.is_some()
    }
}

/// `v1.2.3` o `1.2.3` → (1, 2, 3).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    let s = s.trim();
    let s = s.strip_prefix('v').unwrap_or(s);
    let mut it = s.split('.');
    let v = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some(v)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(l), Some(c)) if l > c)
}

/// Interpreta la respuesta de `releases/latest` de la API de GitHub.
pub fn parse_release(body: &[u8]) -> Result<Latest, String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| format!("respuesta de GitHub no válida: {e}"))?;
    let tag = v.get("tag_name").and_then(|t| t.as_str()).ok_or("la respuesta de GitHub no trae versión")?;
    let (a, b, c) = parse_version(tag).ok_or_else(|| format!("etiqueta de versión no reconocida: {tag}"))?;
    // Solo se aceptan descargas del propio repositorio.
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    let asset = |name: &str| -> Option<String> {
        v.get("assets")?
            .as_array()?
            .iter()
            .find(|x| x.get("name").and_then(|n| n.as_str()) == Some(name))?
            .get("browser_download_url")?
            .as_str()
            .filter(|u| u.starts_with(&prefix))
            .map(str::to_string)
    };
    Ok(Latest {
        version: format!("{a}.{b}.{c}"),
        url: v.get("html_url").and_then(|u| u.as_str()).unwrap_or("").to_string(),
        notes: v.get("body").and_then(|u| u.as_str()).unwrap_or("").chars().take(2000).collect(),
        binary: ASSET.and_then(|n| asset(n)),
        checksum: ASSET.and_then(|n| asset(&format!("{n}.sha256"))),
    })
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().user_agent(concat!("jineterr/", env!("CARGO_PKG_VERSION"))).timeout(Duration::from_secs(300)).build().unwrap()
}

/// Última versión publicada en el repositorio.
pub async fn latest() -> Result<Latest, String> {
    let resp = client()
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("no se pudo consultar GitHub: {e}"))?;
    match resp.status().as_u16() {
        200 => {}
        404 => return Err("el repositorio aún no tiene versiones publicadas".into()),
        n => return Err(format!("GitHub respondió HTTP {n}")),
    }
    let body = resp.bytes().await.map_err(|e| e.to_string())?;
    parse_release(&body)
}

async fn download(url: &str, max: usize) -> Result<Vec<u8>, String> {
    let dl = |e: reqwest::Error| format!("descarga fallida: {e}");
    let mut resp = client().get(url).send().await.map_err(dl)?.error_for_status().map_err(dl)?;
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(dl)? {
        if out.len() + chunk.len() > max {
            return Err("la descarga es más grande de lo esperado".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// ¿Coincide el SHA-256 de `data` con el del archivo `.sha256` (formato de `sha256sum`)?
pub fn checksum_matches(sum_file: &str, data: &[u8]) -> bool {
    let got: String = Sha256::digest(data).iter().map(|x| format!("{x:02x}")).collect();
    sum_file.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case(&got))
}

/// Descarga la versión, la verifica y sustituye el ejecutable. Devuelve su ruta para `restart`.
pub async fn install(l: &Latest) -> Result<PathBuf, String> {
    let (Some(bin_url), Some(sum_url)) = (&l.binary, &l.checksum) else {
        return Err("esa versión no publica un binario para este equipo: actualiza la imagen o compila desde el código".into());
    };
    // Se resuelve antes de tocar nada: tras el cambio, el enlace al ejecutable en marcha deja de ser válido.
    let exe = std::env::current_exe().map_err(|e| format!("no se localiza el ejecutable: {e}"))?;
    let sum = download(sum_url, 4096).await?;
    let bin = download(bin_url, MAX_BINARY).await?;
    if !checksum_matches(&String::from_utf8_lossy(&sum), &bin) {
        return Err("la suma SHA-256 del binario no coincide con la publicada; no se ha cambiado nada".into());
    }
    let version = l.version.clone();
    tokio::task::spawn_blocking(move || replace(&exe, &bin, &version).map(|_| exe)).await.map_err(|e| e.to_string())?
}

/// Escribe el binario junto al actual, comprueba que arranca y dice ser la versión esperada, y solo
/// entonces lo pone en su sitio (el cambio de nombre es atómico).
fn replace(exe: &Path, bin: &[u8], version: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = exe.with_extension("new");
    let w = |e: std::io::Error| format!("no se pudo escribir {}: {e}", tmp.display());
    std::fs::write(&tmp, bin).map_err(w)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(w)?;
    let mut ok = false;
    for _ in 0..3 {
        match std::process::Command::new(&tmp).arg("--version").output() {
            Ok(o) => {
                ok = o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == format!("jineterr {version}");
                break;
            }
            // «Text file busy»: otro hilo lanzaba un proceso mientras se escribía; se reintenta.
            Err(_) => std::thread::sleep(Duration::from_millis(300)),
        }
    }
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return Err("el binario descargado no arranca en este sistema; no se ha cambiado nada".into());
    }
    std::fs::rename(&tmp, exe).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("no se pudo sustituir {}: {e}", exe.display())
    })
}

/// Vuelve a ejecutar el programa (ya sustituido) con los mismos argumentos, en el mismo proceso.
pub fn restart(exe: &Path) -> ! {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("[update] no se pudo reiniciar ({err}); el proceso termina para que lo relance su gestor");
    std::process::exit(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version(" 10.0.1 "), Some((10, 0, 1)));
        for bad in ["", "1.2", "1.2.3.4", "v1.x.3", "latest"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
        assert!(is_newer("v1.10.0", "1.9.9") && is_newer("2.0.0", "1.99.99"));
        assert!(!is_newer("1.1.0", "1.1.0") && !is_newer("1.0.9", "1.1.0") && !is_newer("raro", "1.0.0"));
        assert!(parse_version(CURRENT).is_some(), "la versión del paquete debe ser X.Y.Z");
    }

    #[test]
    fn release_json() {
        let body = format!(
            r#"{{"tag_name":"v9.8.7","html_url":"https://github.com/{REPO}/releases/tag/v9.8.7","body":"Novedades",
            "assets":[{{"name":"jineterr-x86_64-linux","browser_download_url":"https://github.com/{REPO}/releases/download/v9.8.7/jineterr-x86_64-linux"}},
                      {{"name":"jineterr-x86_64-linux.sha256","browser_download_url":"https://github.com/{REPO}/releases/download/v9.8.7/jineterr-x86_64-linux.sha256"}},
                      {{"name":"jineterr-aarch64-linux","browser_download_url":"https://github.com/{REPO}/releases/download/v9.8.7/jineterr-aarch64-linux"}},
                      {{"name":"jineterr-aarch64-linux.sha256","browser_download_url":"https://github.com/{REPO}/releases/download/v9.8.7/jineterr-aarch64-linux.sha256"}}]}}"#
        );
        let l = parse_release(body.as_bytes()).unwrap();
        assert_eq!((l.version.as_str(), l.notes.as_str()), ("9.8.7", "Novedades"));
        assert_eq!(l.installable(), ASSET.is_some());
        // Una descarga que apunta fuera del repositorio no se acepta.
        let evil = r#"{"tag_name":"v9.8.7","assets":[{"name":"jineterr-x86_64-linux","browser_download_url":"https://example.com/x"},
            {"name":"jineterr-x86_64-linux.sha256","browser_download_url":"https://example.com/x.sha256"},
            {"name":"jineterr-aarch64-linux","browser_download_url":"https://example.com/y"},
            {"name":"jineterr-aarch64-linux.sha256","browser_download_url":"https://example.com/y.sha256"}]}"#;
        assert!(!parse_release(evil.as_bytes()).unwrap().installable());
        assert!(parse_release(b"{}").is_err() && parse_release(br#"{"tag_name":"nightly"}"#).is_err());
    }

    #[test]
    fn checksums() {
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  jineterr-x86_64-linux\n";
        assert!(checksum_matches(sum, b"abc"));
        assert!(checksum_matches(&sum.to_uppercase(), b"abc"));
        assert!(!checksum_matches(sum, b"abd") && !checksum_matches("", b"abc"));
    }
}
