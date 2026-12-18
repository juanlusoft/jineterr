use axum::{
    Json, Router,
    body::Body,
    extract::{Extension, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, patch, post},
};
use jineterr::{
    clearkey::split_key,
    auth,
    db::{Account, Chan, Db, NowNext, Patch, SyncResult, User, EpgSource, now},
    epg,
    hub::{Hub, SessionInfo},
    recorder::Recorder,
    m3u::parse_m3u,
    stats::{Tracked, WatchGuard, WatcherInfo, Watchers, Who},
    stream,
};
use serde::Deserialize;
use std::{collections::HashMap, path::PathBuf, process::Stdio, sync::{Arc, Mutex}};

mod h3;
mod h10;
mod h78;

#[derive(Clone)]
struct App {
    db: Arc<Db>,
    attempts: Arc<Mutex<HashMap<String, (u32, i64)>>>,
    hub: Arc<Hub>,
    rec: Arc<Recorder>,
    data: PathBuf,
    hdhr_udp: Arc<std::sync::atomic::AtomicBool>,
    /// Última consulta de versión al repositorio (momento, resultado), para no repetirla en cada visita.
    update: Arc<Mutex<Option<(i64, jineterr::update::Latest)>>>,
    /// Quién está viendo qué (límite por usuario, estadísticas e historial).
    watch: Arc<Watchers>,
    /// Nombres de equipo de las IP de los espectadores (DNS inverso, con caché).
    names: Arc<jineterr::names::Names>,
}

/// Cómo se autenticó la petición (se inserta en la petición junto al usuario).
#[derive(Clone, Copy)]
struct AuthVia(&'static str);

/// Quién pide el stream: usuario, cómo entró, IP del cliente y User-Agent.
fn who_of(u: &User, via: AuthVia, peer: std::net::SocketAddr, h: &HeaderMap) -> Who {
    Who::new(u.id, &u.username, via.0, peer.ip(), h.get(header::USER_AGENT).and_then(|v| v.to_str().ok()))
}

/// El canal es visible para el usuario (si no, se responde 404: no se revela que existe).
fn chan_ok(u: &User, c: &Chan) -> bool {
    u.sees_group(&c.group)
}

fn some_opt<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

type ApiErr = (StatusCode, String);

/// Un error de base de datos como respuesta: 409 si una restricción se violó (duplicado…), 500 en cualquier otro caso.
/// Las URL que da el administrador se piden con reqwest: sin esquema http(s) fallarían con un error críptico.
fn http_url(u: &str) -> Result<(), ApiErr> {
    let u = u.trim();
    let rest = u.strip_prefix("http://").or_else(|| u.strip_prefix("https://"));
    if rest.is_some_and(|r| !r.is_empty() && !r.starts_with('/')) && u.len() <= 4096 {
        Ok(())
    } else {
        Err((StatusCode::BAD_REQUEST, "la URL debe empezar por http:// o https://".into()))
    }
}

fn dbe(e: jineterr::db::DbErr) -> ApiErr {
    (if e.conflict { StatusCode::CONFLICT } else { StatusCode::INTERNAL_SERVER_ERROR }, e.msg)
}

const UI: &str = include_str!("../static/index.html");

async fn ui() -> Html<&'static str> {
    Html(UI)
}


fn admin(u: &User) -> Result<(), ApiErr> {
    if u.admin { Ok(()) } else { Err((StatusCode::FORBIDDEN, "solo para administradores".into())) }
}

fn cookie_token(h: &HeaderMap) -> Option<String> {
    let c = h.get(header::COOKIE)?.to_str().ok()?;
    c.split(';').find_map(|p| p.trim().strip_prefix("ck_session=").map(str::to_string))
}

fn bearer(h: &HeaderMap) -> Option<String> {
    h.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ").map(str::to_string)
}

fn query_token(req: &Request) -> Option<String> {
    req.uri().query()?.split('&').find_map(|p| p.strip_prefix("token=").map(str::to_string))
}

/// Usuario de una sesión web o de un token de API, y cuál de los dos era. Una cuenta caducada no entra.
fn lookup(a: &App, t: &str) -> Option<(User, &'static str)> {
    a.db.session_user(&auth::token_hash(t))
        .map(|u| (u, "sesión web"))
        .or_else(|| a.db.user_by_api_token(t).map(|u| (u, "token API")))
        .filter(|(u, _)| !u.expired(now()))
}

async fn require_auth(State(a): State<App>, mut req: Request, next: Next) -> Response {
    let user = [cookie_token(req.headers()), bearer(req.headers()), query_token(&req)]
        .into_iter()
        .flatten()
        .find_map(|t| lookup(&a, &t));
    // HDHomeRun «abierto»: un token propio vale solo para ver canales y leer la guía, nunca para la API.
    let user = user.or_else(|| {
        // Streams y guía: lo único que necesita un cliente HDHomeRun como Plex.
        if !(req.uri().path().starts_with("/stream/") || req.uri().path() == "/xmltv.xml") {
            return None;
        }
        let cfg = hdhr_cfg(&a);
        let ok = cfg.open && query_token(&req).as_deref() == Some(cfg.token.as_str());
        if ok && req.uri().path() == "/xmltv.xml" {
            // Para saber si Plex ha vuelto a pedir la guía (ver «Si Plex no lo encuentra» en el README).
            let ip = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_string()).unwrap_or_default();
            eprintln!("[hdhr] GET /xmltv.xml desde {ip}");
        }
        ok.then(|| (User { id: 0, username: "hdhr".into(), admin: false, hash: String::new(), api_token: String::new(), max_streams: 0, expires_at: None, groups: Vec::new() }, "HDHomeRun abierto"))
    });
    match user {
        Some((u, via)) => {
            req.extensions_mut().insert(u);
            req.extensions_mut().insert(AuthVia(via));
            next.run(req).await
        }
        None => (StatusCode::UNAUTHORIZED, "no autenticado").into_response(),
    }
}

struct HdhrCfg {
    /// Tipo de fuente que se declara a Plex: «Antenna» (guía por país y código postal) o «Cable».
    source: String,
    open: bool,
    token: String,
    id: u32,
}

/// Configuración de HDHomeRun; el identificador y el token se generan la primera vez.
fn hdhr_cfg(a: &App) -> HdhrCfg {
    let id = match a.db.get_setting("hdhr_id").and_then(|v| u32::from_str_radix(&v, 16).ok()).filter(|i| jineterr::hdhr::device_id_valid(*i)) {
        Some(i) => i,
        None => {
            let i = jineterr::hdhr::make_device_id(u32::from_str_radix(&auth::random_token()[..8], 16).unwrap());
            a.db.set_setting("hdhr_id", &format!("{i:08X}"));
            i
        }
    };
    let token = a.db.get_setting("hdhr_token").unwrap_or_else(|| {
        let t = auth::random_token();
        a.db.set_setting("hdhr_token", &t);
        t
    });
    let source = a.db.get_setting("hdhr_source").filter(|v| v == "Cable").unwrap_or_else(|| "Antenna".into());
    HdhrCfg { source, open: a.db.get_setting("hdhr_open").as_deref() == Some("1"), token, id }
}

fn session_response(a: &App, u: &User, h: &HeaderMap) -> Result<Response, ApiErr> {
    let t = auth::random_token();
    a.db.try_create_session(&auth::token_hash(&t), u.id, 30 * 86400).map_err(dbe)?;
    Ok((
        [(header::SET_COOKIE, format!("ck_session={t}; HttpOnly; SameSite=Strict; Path=/; Max-Age=2592000{}", if is_https(h) { "; Secure" } else { "" }))],
        Json(serde_json::json!({ "username": u.username, "admin": u.admin })),
    )
        .into_response())
}

async fn status(State(a): State<App>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "setup_needed": a.db.user_count() == 0, "version": jineterr::update::CURRENT }))
}

#[derive(Deserialize)]
struct Cred {
    username: String,
    password: String,
}

async fn setup(State(a): State<App>, h: HeaderMap, Json(c): Json<Cred>) -> Result<Response, ApiErr> {
    if a.db.user_count() > 0 {
        return Err((StatusCode::CONFLICT, "ya hay usuarios configurados".into()));
    }
    check_new(&c.username, &c.password)?;
    let id = a.db.create_user(&c.username, &auth::hash_password(&c.password), true, &auth::random_token()).map_err(dbe)?;
    session_response(&a, &a.db.user_by_id(id).unwrap(), &h)
}

fn check_new(user: &str, pw: &str) -> Result<(), ApiErr> {
    if !auth::valid_username(user) {
        return Err((StatusCode::BAD_REQUEST, "usuario no válido (letras, números, . _ - @)".into()));
    }
    if !auth::valid_password(pw) {
        return Err((StatusCode::BAD_REQUEST, "la contraseña debe tener al menos 6 caracteres".into()));
    }
    Ok(())
}

/// Entradas máximas del registro de intentos fallidos (se purgan las caducadas al llenarse).
const MAX_ATTEMPT_KEYS: usize = 4096;

async fn login(State(a): State<App>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, Json(c): Json<Cred>) -> Result<Response, ApiErr> {
    let bad = || (StatusCode::UNAUTHORIZED, "usuario o contraseña incorrectos".to_string());
    // Un nombre que no podría existir no llega a guardarse en el registro de intentos.
    if !auth::valid_username(&c.username) {
        jineterr::webhooks::login_failed(&peer.ip().to_string(), None);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        return Err(bad());
    }
    // El límite va por (IP, usuario): quien falla desde su equipo no bloquea a ese usuario en los demás.
    let key = format!("{}|{}", peer.ip(), c.username.to_lowercase());
    {
        let m = a.attempts.lock().unwrap();
        if m.get(&key).is_some_and(|e| now() - e.1 <= 300 && e.0 >= 10) {
            return Err((StatusCode::TOO_MANY_REQUESTS, "demasiados intentos, espera unos minutos".into()));
        }
    }
    // Una cuenta caducada responde igual que una contraseña equivocada (y cuenta como intento fallido):
    // un mensaje propio confirmaría a quien prueba contraseñas que ha acertado.
    let ok = a.db.user_by_name(&c.username).filter(|u| auth::verify_password(&c.password, &u.hash) && !u.expired(now()));
    match ok {
        Some(u) => {
            a.attempts.lock().unwrap().remove(&key);
            session_response(&a, &u, &h)
        }
        None => {
            {
                let mut m = a.attempts.lock().unwrap();
                let t = now();
                if m.len() >= MAX_ATTEMPT_KEYS {
                    m.retain(|_, e| t - e.1 <= 300);
                }
                if m.len() < MAX_ATTEMPT_KEYS || m.contains_key(&key) {
                    let e = m.entry(key).or_insert((0, t));
                    if t - e.1 > 300 {
                        *e = (0, t);
                    }
                    e.0 += 1;
                }
            }
            // Webhook `user.login.failed` (limitado a uno por IP y minuto); el usuario solo si esa cuenta existe.
            jineterr::webhooks::login_failed(&peer.ip().to_string(), a.db.user_by_name(&c.username).map(|u| u.username).as_deref());
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            Err(bad())
        }
    }
}

async fn logout(State(a): State<App>, h: HeaderMap) -> Response {
    if let Some(t) = cookie_token(&h) {
        if let Err(e) = a.db.try_delete_session(&auth::token_hash(&t)) {
            eprintln!("[sesión] no se pudo cerrar la sesión: {e}");
        }
    }
    ([(header::SET_COOKIE, format!("ck_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{}", if is_https(&h) { "; Secure" } else { "" }))], StatusCode::NO_CONTENT).into_response()
}

async fn me(State(a): State<App>, Extension(u): Extension<User>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "id": u.id, "username": u.username, "admin": u.admin, "api_token": u.api_token, "timeshift_minutes": a.hub.timeshift_window() / 60, "max_streams": u.max_streams, "expires_at": u.expires_at, "groups": u.groups }))
}

async fn regen_token(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<serde_json::Value>, ApiErr> {
    let t = auth::random_token();
    a.db.try_set_api_token(u.id, &t).map_err(dbe)?;
    Ok(Json(serde_json::json!({ "api_token": t })))
}

#[derive(Deserialize)]
struct PwChange {
    old: String,
    new: String,
}

async fn change_password(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<PwChange>) -> Result<StatusCode, ApiErr> {
    if !auth::verify_password(&b.old, &u.hash) {
        return Err((StatusCode::UNAUTHORIZED, "contraseña actual incorrecta".into()));
    }
    check_new(&u.username, &b.new)?;
    a.db.try_set_password(u.id, &auth::hash_password(&b.new)).map_err(dbe)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_users(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<Vec<User>>, ApiErr> {
    admin(&u)?;
    Ok(Json(a.db.users()))
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    password: String,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    max_streams: Option<i64>,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    groups: Option<Vec<String>>,
}

/// Valida los límites de un usuario: máximo de streams (0..=1000) y lista de grupos (sin repetidos).
fn check_limits(max_streams: Option<i64>, groups: Option<Vec<String>>) -> Result<(Option<i64>, Option<Vec<String>>), ApiErr> {
    if max_streams.is_some_and(|m| !(0..=1000).contains(&m)) {
        return Err((StatusCode::BAD_REQUEST, "máximo de streams: de 0 (sin límite) a 1000".into()));
    }
    let groups = match groups {
        Some(g) => {
            if g.len() > 1000 || g.iter().any(|x| x.chars().count() > 200) {
                return Err((StatusCode::BAD_REQUEST, "lista de grupos no válida".into()));
            }
            // Sin repetidos (sin distinguir mayúsculas) y sin espacios sobrantes.
            let mut seen = std::collections::HashSet::new();
            Some(g.into_iter().map(|x| x.trim().to_string()).filter(|x| seen.insert(x.to_lowercase())).collect())
        }
        None => None,
    };
    Ok((max_streams, groups))
}

async fn add_user(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<NewUser>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    check_new(&b.username, &b.password)?;
    let (max, groups) = check_limits(b.max_streams, b.groups)?;
    let id = a.db.create_user(&b.username, &auth::hash_password(&b.password), b.admin, &auth::random_token()).map_err(dbe)?;
    a.db.try_set_user_limits(id, max, b.expires_at.map(Some), groups.as_deref()).map_err(dbe)?;
    Ok(Json(serde_json::json!({ "id": id })))
}

#[derive(Deserialize)]
struct UserPatch {
    max_streams: Option<i64>,
    /// Ausente = no se toca; `null` = sin caducidad; número = segundos Unix.
    #[serde(default, deserialize_with = "some_opt")]
    expires_at: Option<Option<i64>>,
    groups: Option<Vec<String>>,
}

/// Cambia los límites de un usuario: streams simultáneos, caducidad y grupos visibles.
async fn patch_user(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<UserPatch>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    let target = a.db.user_by_id(id).ok_or((StatusCode::NOT_FOUND, "usuario no encontrado".into()))?;
    let (max, groups) = check_limits(b.max_streams, b.groups)?;
    // Nadie se queda sin administradores por una caducidad puesta sin querer.
    if let Some(Some(t)) = b.expires_at {
        if target.admin && t <= now() && a.db.active_admins_except(id, now()) == 0 {
            return Err((StatusCode::CONFLICT, "no se puede caducar al último administrador activo".into()));
        }
    }
    a.db.try_set_user_limits(id, max, b.expires_at, groups.as_deref()).map_err(dbe)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_user(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    if id == u.id {
        return Err((StatusCode::BAD_REQUEST, "no puedes borrarte a ti mismo".into()));
    }
    Ok(if a.db.try_delete_user(id).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

#[derive(Deserialize)]
struct NewPw {
    password: String,
}

async fn reset_password(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<NewPw>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    check_new("x", &b.password)?;
    Ok(if a.db.try_set_password(id, &auth::hash_password(&b.password)).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

/// Tamaño máximo de una lista M3U y de una guía XMLTV descargadas (esta, aún comprimida).
const MAX_M3U_BYTES: usize = 64 << 20;
const MAX_EPG_BYTES: usize = 256 << 20;

/// Descarga con tope de tamaño: un origen que no deja de enviar datos no agota la memoria.
async fn fetch_limited(http: reqwest::Client, url: &str, max: usize) -> Result<Vec<u8>, ApiErr> {
    let gw = |e: reqwest::Error| (StatusCode::BAD_GATEWAY, e.to_string());
    let mut resp = http.get(url).send().await.map_err(gw)?.error_for_status().map_err(gw)?;
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(gw)? {
        if out.len() + chunk.len() > max {
            return Err((StatusCode::BAD_GATEWAY, format!("la descarga supera el máximo de {} MB", max >> 20)));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn fetch_epg(url: &str) -> Result<Vec<u8>, ApiErr> {
    fetch_limited(stream::client_long(), url, MAX_EPG_BYTES).await
}

async fn import_epg(a: &App, id: i64, raw: Vec<u8>) -> Result<usize, ApiErr> {
    let progs = tokio::task::spawn_blocking(move || epg::maybe_gunzip(raw).and_then(|b| epg::parse_xmltv_full(&b)))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if progs.progs.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "el XMLTV no contiene programas".into()));
    }
    let db = a.db.clone();
    tokio::task::spawn_blocking(move || {
        let n = db.try_replace_epg(id, &progs.progs, &progs.channels)?;
        db.try_automap()?; // solo rellena canales sin enlazar
        db.scan_rec_rules(now()); // guía nueva: las reglas de grabación buscan coincidencias
        Ok::<usize, jineterr::db::DbErr>(n)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(dbe)
}

async fn automap(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<jineterr::db::AutoMap>, ApiErr> {
    admin(&u)?;
    let db = a.db.clone();
    let r = tokio::task::spawn_blocking(move || db.try_automap()).await.map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(r.map_err(dbe)?))
}

async fn epg_sources(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<Vec<EpgSource>>, ApiErr> {
    admin(&u)?; // las URL de las guías pueden llevar credenciales
    Ok(Json(a.db.epg_sources()))
}

#[derive(Deserialize)]
struct NewEpg {
    name: String,
    url: Option<String>,
    text: Option<String>,
    #[serde(default)]
    refresh_hours: i64,
}

async fn add_epg_source(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<NewEpg>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let raw = match (&b.text, &b.url) {
        (Some(t), _) => t.clone().into_bytes(),
        (None, Some(u)) => {
            http_url(u)?;
            fetch_epg(u).await?
        }
        _ => return Err((StatusCode::BAD_REQUEST, "indica url o text".into())),
    };
    let id = a.db.try_add_epg_source(&b.name, b.url.as_deref(), b.refresh_hours).map_err(dbe)?;
    match import_epg(&a, id, raw).await {
        Ok(n) => Ok(Json(serde_json::json!({ "id": id, "programmes": n }))),
        Err(e) => {
            let _ = a.db.try_delete_epg_source(id);
            Err(e)
        }
    }
}

async fn refresh_epg(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let src = a.db.epg_source(id).ok_or((StatusCode::NOT_FOUND, "fuente no encontrada".into()))?;
    let url = src.url.ok_or((StatusCode::BAD_REQUEST, "la fuente no tiene URL".into()))?;
    let r = async { import_epg(&a, id, fetch_epg(&url).await?).await }.await;
    epg_event(id, &src.name, &r);
    Ok(Json(serde_json::json!({ "programmes": r? })))
}

async fn delete_epg_source(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(if a.db.try_delete_epg_source(id).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

/// Webhook `epg.refresh.ok` / `epg.refresh.failed`.
fn epg_event(id: i64, name: &str, r: &Result<usize, ApiErr>) {
    use jineterr::webhooks::{emit, refresh_data};
    match r {
        Ok(n) => emit("epg.refresh.ok", refresh_data(id, name, Some(serde_json::json!({ "programmes": n })), None)),
        Err((_, e)) => emit("epg.refresh.failed", refresh_data(id, name, None, Some(e))),
    }
}

/// Webhook `account.refresh.ok` / `account.refresh.failed`.
fn account_event(id: i64, name: &str, r: &Result<SyncResult, ApiErr>) {
    use jineterr::webhooks::{emit, refresh_data};
    match r {
        Ok(s) => emit("account.refresh.ok", refresh_data(id, name, Some(serde_json::json!({ "added": s.added, "updated": s.updated, "removed": s.removed })), None)),
        Err((_, e)) => emit("account.refresh.failed", refresh_data(id, name, None, Some(e))),
    }
}

/// Programa actual y siguiente por canal (clave: id de canal).
async fn epg_now(State(a): State<App>, Extension(u): Extension<User>) -> Json<std::collections::HashMap<i64, NowNext>> {
    let map = a.db.now_next(now());
    Json(
        a.db.channels()
            .iter()
            .filter(|c| chan_ok(&u, c))
            .filter_map(|c| Some((c.id, map.get(c.epg_key()?)?.clone())))
            .collect(),
    )
}

#[derive(Deserialize)]
struct GuideQ {
    hours: Option<i64>,
    /// Horas hacia atrás (para catch-up).
    back: Option<i64>,
}

#[derive(Deserialize)]
struct GuideAllQ {
    from: Option<i64>,
    to: Option<i64>,
}

#[derive(serde::Serialize)]
struct GuideItem {
    start: i64,
    stop: i64,
    title: String,
    desc: String,
}

/// Programación de todos los canales visibles en una ventana de tiempo (máx. 24 h): `{ "<id de canal>": [programas] }`.
async fn guide_all(State(a): State<App>, Extension(u): Extension<User>, axum::extract::Query(q): axum::extract::Query<GuideAllQ>) -> Json<std::collections::HashMap<i64, Vec<GuideItem>>> {
    let from = q.from.unwrap_or_else(|| now() - 3600);
    let to = q.to.unwrap_or(from + 6 * 3600).min(from + 24 * 3600).max(from + 60);
    let mut by_key: std::collections::HashMap<String, Vec<GuideItem>> = std::collections::HashMap::new();
    for p in a.db.programmes_between(from, to) {
        let desc: String = p.desc.chars().take(400).collect();
        by_key.entry(p.channel).or_default().push(GuideItem { start: p.start, stop: p.stop, title: p.title, desc });
    }
    let mut out = std::collections::HashMap::new();
    for c in a.db.channels().into_iter().filter(|c| chan_ok(&u, c)) {
        if let Some(items) = c.epg_key().and_then(|k| by_key.get(k)) {
            out.insert(c.id, items.iter().map(|i| GuideItem { start: i.start, stop: i.stop, title: i.title.clone(), desc: i.desc.clone() }).collect());
        }
    }
    Json(out)
}

async fn guide(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, axum::extract::Query(q): axum::extract::Query<GuideQ>) -> Result<Json<Vec<epg::Prog>>, ApiErr> {
    let ch = a.db.channel(id).filter(|c| chan_ok(&u, c)).ok_or((StatusCode::NOT_FOUND, "canal no encontrado".into()))?;
    let t = now();
    Ok(Json(ch.epg_key().map(|k| a.db.programmes_for(k, t - q.back.unwrap_or(0).clamp(0, 168) * 3600, t + q.hours.unwrap_or(24).clamp(1, 168) * 3600)).unwrap_or_default()))
}

async fn list(State(a): State<App>, Extension(u): Extension<User>) -> Json<Vec<Chan>> {
    let mut chans: Vec<Chan> = a.db.channels().into_iter().filter(|c| chan_ok(&u, c)).collect();
    if !u.admin {
        // La URL de origen (con las credenciales del operador, si las lleva) es solo para administradores.
        for c in &mut chans {
            c.url.clear();
        }
    }
    Json(chans)
}

async fn fetch_text(url: &str, ua: Option<&str>) -> Result<String, ApiErr> {
    let raw = fetch_limited(stream::client_ua(ua), url, MAX_M3U_BYTES).await?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Parsea y sincroniza en un hilo aparte: con listas grandes tarda y no debe frenar al servidor.
async fn sync(a: &App, id: i64, text: String) -> Result<SyncResult, ApiErr> {
    let db = a.db.clone();
    tokio::task::spawn_blocking(move || {
        let ch = parse_m3u(&text);
        if ch.is_empty() {
            return Err((StatusCode::BAD_REQUEST, "no se encontraron canales en la lista".to_string()));
        }
        db.try_sync_account(id, &ch).map_err(dbe)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

/// Cuenta con las conexiones que tiene ahora abiertas hacia su origen.
#[derive(serde::Serialize)]
struct AccountOut {
    #[serde(flatten)]
    acc: Account,
    in_use: usize,
}

async fn accounts(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<Vec<AccountOut>>, ApiErr> {
    admin(&u)?; // las URL de las listas suelen llevar el usuario y la contraseña del operador
    let usage = a.hub.account_usage();
    Ok(Json(a.db.accounts().into_iter().map(|acc| AccountOut { in_use: usage.get(&acc.id).copied().unwrap_or(0), acc }).collect()))
}

#[derive(Deserialize)]
struct NewAccount {
    name: String,
    url: Option<String>,
    text: Option<String>,
    #[serde(default)]
    refresh_hours: i64,
    /// Máximo de streams simultáneos (0 = sin límite).
    #[serde(default)]
    max_streams: i64,
    user_agent: Option<String>,
}

async fn add_account(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<NewAccount>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let ua = jineterr::db::check_account_opts(Some(b.max_streams), b.user_agent.as_deref()).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let text = match (&b.text, &b.url) {
        (Some(t), _) => t.clone(),
        (None, Some(u)) => {
            http_url(u)?;
            fetch_text(u, ua.as_deref()).await?
        }
        _ => return Err((StatusCode::BAD_REQUEST, "indica url o text".into())),
    };
    if parse_m3u(&text).is_empty() {
        return Err((StatusCode::BAD_REQUEST, "no se encontraron canales en la lista".into()));
    }
    let id = a.db.try_add_account(&b.name, b.url.as_deref(), b.refresh_hours).map_err(dbe)?;
    a.db.try_set_account_opts(id, b.max_streams, ua.as_deref()).map_err(dbe)?;
    let r = sync(&a, id, text).await?;
    Ok(Json(serde_json::json!({ "id": id, "result": r })))
}

async fn refresh_account(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<SyncResult>, ApiErr> {
    admin(&u)?;
    let acc = a.db.account(id).ok_or((StatusCode::NOT_FOUND, "cuenta no encontrada".into()))?;
    let url = acc.url.ok_or((StatusCode::BAD_REQUEST, "la cuenta no tiene URL (lista pegada)".into()))?;
    let r = async { sync(&a, id, fetch_text(&url, acc.user_agent.as_deref()).await?).await }.await;
    account_event(id, &acc.name, &r);
    Ok(Json(r?))
}

/// Edita una cuenta: nombre, intervalo de refresco, límite de streams y User-Agent (solo lo indicado).
async fn update_account(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(mut p): Json<jineterr::db::AccountPatch>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    if p.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return Err((StatusCode::BAD_REQUEST, "el nombre no puede estar vacío".into()));
    }
    if p.refresh_hours.is_some_and(|h| h < 0) {
        return Err((StatusCode::BAD_REQUEST, "las horas de refresco no pueden ser negativas".into()));
    }
    let ua = jineterr::db::check_account_opts(p.max_streams, p.user_agent.as_deref()).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if p.user_agent.is_some() {
        p.user_agent = Some(ua.unwrap_or_default());
    }
    if a.db.try_update_account(id, &p).map_err(dbe)? { Ok(StatusCode::NO_CONTENT) } else { Err((StatusCode::NOT_FOUND, "cuenta no encontrada".into())) }
}

/// Vuelve a sincronizar una cuenta de texto pegado con un M3U nuevo (cuerpo = el texto).
async fn resync_text(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, body: String) -> Result<Json<SyncResult>, ApiErr> {
    admin(&u)?;
    let acc = a.db.account(id).ok_or((StatusCode::NOT_FOUND, "cuenta no encontrada".into()))?;
    if acc.url.is_some() {
        return Err((StatusCode::BAD_REQUEST, "la cuenta tiene URL: usa «Refrescar»".into()));
    }
    Ok(Json(sync(&a, id, body).await?))
}

async fn delete_account(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(if a.db.try_delete_account(id).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

async fn patch_channel(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(p): Json<Patch>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    // Logo manual: solo http/https (vacío = quitarlo y volver al de la lista).
    if p.logo.as_deref().map(str::trim).is_some_and(|l| !l.is_empty() && !jineterr::chanmgmt::valid_logo(l)) {
        return Err((StatusCode::BAD_REQUEST, "el logo debe ser una URL http:// o https:// de hasta 2048 caracteres, sin espacios".into()));
    }
    Ok(if a.db.try_update_channel(id, &p).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

async fn reorder(State(a): State<App>, Extension(u): Extension<User>, Json(ids): Json<Vec<i64>>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    a.db.try_reorder(&ids).map_err(dbe)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Compatibilidad: pegar texto crea/actualiza la cuenta «Manual».
async fn import_text(State(a): State<App>, Extension(u): Extension<User>, body: String) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let id = match a.db.accounts().into_iter().find(|x| x.name == "Manual").map(|x| x.id) {
        Some(id) => id,
        None => a.db.try_add_account("Manual", None, 0).map_err(dbe)?,
    };
    let r = sync(&a, id, body).await?;
    Ok(Json(serde_json::json!({ "channels": r.added + r.updated, "result": r })))
}

#[derive(Deserialize, Default)]
struct PlQ {
    group: Option<String>,
    /// `number`: en `/xmltv.xml`, identificar los canales por su número.
    ids: Option<String>,
    /// En `/xmltv.xml`, días de programas ya emitidos que se incluyen (0–7), para el catch-up de Kodi y similares.
    past: Option<i64>,
}

/// ¿La petición original llegó por HTTPS? (lo indica el proxy inverso con X-Forwarded-Proto)
fn is_https(h: &HeaderMap) -> bool {
    h.get("x-forwarded-proto").and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').next().unwrap_or("").trim().eq_ignore_ascii_case("https"))
}

/// Base pública para construir URLs: esquema y host tal y como los ve el cliente.
fn base_url(h: &HeaderMap) -> String {
    format!("{}://{}", if is_https(h) { "https" } else { "http" }, host_of(h))
}

fn host_of(h: &HeaderMap) -> String {
    h.get("x-forwarded-host").or_else(|| h.get(header::HOST)).and_then(|v| v.to_str().ok()).map(|v| v.split(',').next().unwrap_or("").trim().to_string()).filter(|v| !v.is_empty()).unwrap_or_else(|| "localhost".into())
}

/// Canales activos que `u` puede ver (si se indica) y que están en los grupos pedidos (`?group=`).
fn visible(a: &App, u: Option<&User>, group: &Option<String>) -> Vec<Chan> {
    let groups: Vec<String> = group.iter().flat_map(|g| g.split(',')).map(|g| g.trim().to_lowercase()).filter(|g| !g.is_empty()).collect();
    a.db.channels().into_iter().filter(|c| c.enabled && u.is_none_or(|u| chan_ok(u, c)) && (groups.is_empty() || groups.contains(&c.group.to_lowercase()))).collect()
}

/// Texto M3U de una lista de canales; `url_of` da la URL de stream de cada uno (la de `/playlist.m3u` o la de Xtream).
/// `catchup_of` da, para los canales con catch-up, la plantilla que el reproductor rellena con el inicio y el fin
/// (`{utc}` y `{utcend}`, segundos Unix); `None` deja el canal sin esos atributos.
fn m3u_text(chans: &[Chan], url_of: &dyn Fn(&Chan) -> String, catchup_of: &dyn Fn(&Chan) -> Option<String>) -> String {
    let mut out = String::from("#EXTM3U\n");
    for c in chans {
        let num = c.number.map(|n| format!(" tvg-chno=\"{n}\"")).unwrap_or_default();
        // Hacia atrás no se anuncia más de lo que la guía conserva.
        let days = c.catchup_days.unwrap_or(7).clamp(1, jineterr::db::EPG_KEEP_PAST / 86400);
        let cu = catchup_of(c).map(|u| format!(" catchup=\"default\" catchup-source=\"{u}\" catchup-days=\"{days}\"")).unwrap_or_default();
        out += &format!("#EXTINF:-1 tvg-id=\"{}\"{num}{cu} tvg-logo=\"{}\" group-title=\"{}\",{}\n{}\n", dummy_key(c), c.logo, c.group, c.name, url_of(c));
    }
    out
}

async fn playlist(State(a): State<App>, Extension(u): Extension<User>, h: HeaderMap, axum::extract::Query(q): axum::extract::Query<PlQ>) -> impl IntoResponse {
    let base = base_url(&h);
    // El catch-up apunta al de Jineterr (`/catchup/{id}`), no al del operador: la plantilla original no sale de aquí.
    let out = m3u_text(&visible(&a, Some(&u), &q.group), &|c: &Chan| format!("{base}/stream/{}?token={}", c.id, u.api_token), &|c: &Chan| {
        c.catchup_source.is_some().then(|| format!("{base}/catchup/{}?start={{utc}}&end={{utcend}}&token={}", c.id, u.api_token))
    });
    ([(header::CONTENT_TYPE, "audio/x-mpegurl")], out)
}

/// Clave de guía del canal; si no tiene, una ficticia estable para que Plex lo empareje.
fn dummy_key(c: &jineterr::db::Chan) -> String {
    c.epg_key().map(String::from).unwrap_or_else(|| format!("jineterr.{}", c.id))
}

/// Canales de la guía: `(id, clave de guía, nombre, logo)`.
/// Normal: el id es la clave de guía (la misma de `tvg-id` en la lista), sin repetir.
/// Por número: el id es el número del canal, el mismo `GuideNumber` del lineup de HDHomeRun. Plex empareja
/// y ordena la guía por ese id; con nombres como id los canales le salen desordenados.
fn xmltv_channels(chans: &[Chan], by_number: bool) -> Vec<(String, String, String, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (i, c) in chans.iter().enumerate() {
        let k = dummy_key(c);
        let id = if by_number { c.number.unwrap_or(i as i64 + 1).to_string() } else { k.clone() };
        if seen.insert(id.clone()) {
            out.push((id, k, c.name.clone(), c.logo.clone()));
        }
    }
    out
}

/// Guía XMLTV de los canales visibles (de 6 h atrás, o `past` días, a 7 días adelante).
/// Con el token del HDHomeRun abierto, o con `?ids=number`, los canales se identifican por su número.
async fn xmltv(State(a): State<App>, Extension(u): Extension<User>, axum::extract::Query(q): axum::extract::Query<PlQ>) -> impl IntoResponse {
    let by_number = u.id == 0 || q.ids.as_deref() == Some("number");
    let chans = xmltv_channels(&visible(&a, Some(&u), &q.group), by_number);
    // Clave de guía -> ids de salida (por número, dos canales pueden compartir la misma guía).
    let mut ids: HashMap<&str, Vec<&str>> = HashMap::new();
    for (id, k, _, _) in &chans {
        ids.entry(k.as_str()).or_default().push(id.as_str());
    }
    let t = now();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<tv generator-info-name=\"jineterr\">
");
    for (id, _, name, logo) in &chans {
        out += &format!("<channel id=\"{}\"><display-name>{}</display-name>", epg::xml_escape(id), epg::xml_escape(name));
        if by_number {
            // Segundo nombre numérico, como en las guías de zap2xml/mc2xml: Plex lo toma como número de canal.
            out += &format!("<display-name>{}</display-name>", epg::xml_escape(id));
        }
        if !logo.is_empty() {
            out += &format!("<icon src=\"{}\"/>", epg::xml_escape(logo));
        }
        out += "</channel>
";
    }
    let mut has = std::collections::HashSet::new();
    let back = (q.past.unwrap_or(0).clamp(0, jineterr::db::EPG_KEEP_PAST / 86400) * 86400).max(6 * 3600);
    for p in &a.db.programmes_between(t - back, t + 7 * 86400) {
        let Some(to) = ids.get(p.channel.as_str()) else { continue };
        has.insert(p.channel.clone());
        for id in to {
            out += &format!(
                "<programme start=\"{}\" stop=\"{}\" channel=\"{}\"><title>{}</title>{}</programme>
",
                epg::format_time(p.start),
                epg::format_time(p.stop),
                epg::xml_escape(id),
                epg::xml_escape(&p.title),
                if p.desc.is_empty() { String::new() } else { format!("<desc>{}</desc>", epg::xml_escape(&p.desc)) }
            );
        }
    }
    // EPG ficticio: canales sin programación real reciben bloques de 3 h con el nombre del canal.
    let first = (t - 6 * 3600).div_euclid(10800) * 10800;
    for (id, _, name, _) in chans.iter().filter(|(_, k, _, _)| !has.contains(k)) {
        for i in 0..(7 * 8 + 3) {
            let s = first + i * 10800;
            out += &format!(
                "<programme start=\"{}\" stop=\"{}\" channel=\"{}\"><title>{}</title><desc>Sin guía disponible</desc></programme>
",
                epg::format_time(s), epg::format_time(s + 10800), epg::xml_escape(id), epg::xml_escape(name)
            );
        }
    }
    out += "</tv>
";
    ([(header::CONTENT_TYPE, "application/xml; charset=utf-8")], out)
}

/// Respuestas de HDHomeRun compartidas por la ruta con token (`/hdhr/<token>/…`) y la raíz abierta (`/discover.json`…).
fn hdhr_serve(a: &App, base: String, site: String, stream_token: String, file: &str, q: &PlQ, u: Option<&User>) -> Response {
    let cfg = hdhr_cfg(a);
    let tuners = if a.hub.max() > 0 { a.hub.max().clamp(1, 8) } else { 4 };
    let id = format!("{:08X}", cfg.id);
    let uuid = jineterr::ssdp::uuid(cfg.id);
    match file {
        "discover.json" => Json(serde_json::json!({
            "FriendlyName": "Jineterr", "Manufacturer": "Silicondust", "ModelNumber": "HDHR5-4US",
            "FirmwareName": "hdhomerun5_atsc", "FirmwareVersion": "20230101", "DeviceID": id,
            "DeviceAuth": "jineterr", "TunerCount": tuners, "BaseURL": base, "LineupURL": format!("{base}/lineup.json"),
        }))
        .into_response(),
        "lineup_status.json" => Json(serde_json::json!({
            "ScanInProgress": 0, "ScanPossible": 1, "Source": cfg.source, "SourceList": ["Antenna", "Cable"],
        }))
        .into_response(),
        // Plex lanza un «escaneo» con POST; aquí la lista ya está hecha.
        "lineup.post" => StatusCode::OK.into_response(),
        "lineup.json" => {
            let lineup: Vec<_> = visible(a, u, &q.group)
                .iter()
                .enumerate()
                .map(|(i, c)| serde_json::json!({
                    "GuideNumber": c.number.unwrap_or(i as i64 + 1).to_string(),
                    "GuideName": c.name,
                    "HD": 1, "VideoCodec": "H264", "AudioCodec": "AAC",
                    "URL": format!("{site}/stream/{}?token={}", c.id, stream_token),
                }))
                .collect();
            Json(lineup).into_response()
        }
        "device.xml" => (
            [(header::CONTENT_TYPE, "application/xml")],
            format!("<?xml version=\"1.0\"?><root xmlns=\"urn:schemas-upnp-org:device-1-0\"><specVersion><major>1</major><minor>0</minor></specVersion><URLBase>{base}</URLBase><device><deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType><friendlyName>Jineterr</friendlyName><manufacturer>Silicondust</manufacturer><modelName>HDHR5-4US</modelName><modelNumber>HDHR5-4US</modelNumber><serialNumber>{id}</serialNumber><UDN>uuid:{uuid}</UDN></device></root>"),
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Emulación de HDHomeRun con el token de usuario en la ruta (`/hdhr/<token>/…`).
async fn hdhr(State(a): State<App>, h: HeaderMap, Path((token, file)): Path<(String, String)>, axum::extract::Query(q): axum::extract::Query<PlQ>) -> Response {
    let Some(user) = a.db.user_by_api_token(&token).filter(|u| !u.expired(now())) else {
        return (StatusCode::UNAUTHORIZED, "token no válido").into_response();
    };
    let site = base_url(&h);
    hdhr_serve(&a, format!("{site}/hdhr/{token}"), site, user.api_token.clone(), &file, &q, Some(&user))
}

/// HDHomeRun «abierto» en la raíz, sin login, como un sintonizador real (Plex solo acepta `host:puerto`).
/// Solo responde si el administrador lo ha activado; los streams usan un token propio que no vale para la API.
/// Rutas que nadie atiende: se registran (con la IP) cuando HDHomeRun está abierto, para diagnosticar a Plex.
async fn unknown(State(a): State<App>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, req: Request) -> Response {
    if hdhr_cfg(&a).open && !req.uri().path().starts_with("/api/") && req.uri().path() != "/favicon.ico" {
        eprintln!("[hdhr] 404 {} {}{} desde {}", req.method(), req.uri().path(), req.uri().query().map(|q| format!("?{q}")).unwrap_or_default(), peer.ip());
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn hdhr_root(State(a): State<App>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, axum::extract::OriginalUri(uri): axum::extract::OriginalUri, axum::extract::Query(q): axum::extract::Query<PlQ>) -> Response {
    let cfg = hdhr_cfg(&a);
    if cfg.open {
        eprintln!("[hdhr] {} {} desde {}", "GET", uri.path(), peer.ip());
    }
    if !cfg.open {
        return (StatusCode::NOT_FOUND, "HDHomeRun abierto desactivado (actívalo en el panel)").into_response();
    }
    let site = base_url(&h);
    hdhr_serve(&a, site.clone(), site, cfg.token, uri.path().trim_start_matches('/'), &q, None)
}

async fn get_hdhr(State(a): State<App>, Extension(u): Extension<User>, h: HeaderMap) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let cfg = hdhr_cfg(&a);
    Ok(Json(serde_json::json!({
        "open": cfg.open, "source": cfg.source, "device_id": format!("{:08X}", cfg.id), "address": base_url(&h),
        "udp_discovery": a.hdhr_udp.load(std::sync::atomic::Ordering::Relaxed),
    })))
}

#[derive(Deserialize)]
struct HdhrBody {
    open: Option<bool>,
    source: Option<String>,
    #[serde(default)]
    regenerate_token: bool,
}

async fn put_hdhr(State(a): State<App>, Extension(u): Extension<User>, h: HeaderMap, Json(b): Json<HdhrBody>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    if let Some(o) = b.open {
        a.db.set_setting("hdhr_open", if o { "1" } else { "0" });
    }
    if let Some(src) = b.source.filter(|v| v == "Antenna" || v == "Cable") {
        a.db.set_setting("hdhr_source", &src);
    }
    if b.regenerate_token {
        a.db.set_setting("hdhr_token", &auth::random_token());
    }
    get_hdhr(State(a), Extension(u), h).await
}

/// Descubrimiento UDP de HDHomeRun (puerto 65001): responde a las búsquedas de Plex y similares.
async fn hdhr_udp(a: App, http_port: String) {
    use std::sync::atomic::Ordering;
    let sock = match tokio::net::UdpSocket::bind("0.0.0.0:65001").await {
        Ok(s) => s,
        Err(e) => return eprintln!("[hdhr] no se pudo abrir UDP 65001 ({e}); el descubrimiento automático no estará disponible"),
    };
    a.hdhr_udp.store(true, Ordering::Relaxed);
    let mut buf = vec![0u8; 2048];
    loop {
        let Ok((n, src)) = sock.recv_from(&mut buf).await else { continue };
        let cfg = hdhr_cfg(&a);
        if !cfg.open {
            continue;
        }
        let Some(req) = jineterr::hdhr::parse_request(&buf[..n]) else { continue };
        if !jineterr::hdhr::matches(&req, cfg.id) {
            continue;
        }
        // La IP que ve el cliente: la de la interfaz por la que se llega hasta él.
        let local = async {
            let p = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
            p.connect(src).await.ok()?;
            Some(p.local_addr().ok()?.ip())
        }
        .await;
        let Some(ip) = local else { continue };
        let base = format!("http://{ip}:{http_port}");
        let tuners = if a.hub.max() > 0 { a.hub.max().clamp(1, 8) } else { 4 } as u8;
        let reply = jineterr::hdhr::build_reply(cfg.id, tuners, &base, &format!("{base}/lineup.json"));
        let _ = sock.send_to(&reply, src).await;
    }
}

/// Anuncio SSDP: responde a las búsquedas (`M-SEARCH`) y avisa cada 60 s por multicast en cada interfaz de LAN.
async fn hdhr_ssdp(a: App, http_port: String) {
    use socket2::{Domain, Protocol, Socket, Type};
    use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
    let group: Ipv4Addr = jineterr::ssdp::GROUP.parse().unwrap();
    let lan = || -> Vec<Ipv4Addr> {
        if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter(|i| !i.is_loopback() && !["docker", "br-", "veth", "tailscale", "virbr", "lxc", "tun"].iter().any(|p| i.name.starts_with(p)))
            .filter_map(|i| match i.ip() {
                std::net::IpAddr::V4(v) if !v.is_link_local() => Some(v),
                _ => None,
            })
            .collect()
    };
    let sock = (|| -> std::io::Result<tokio::net::UdpSocket> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_reuse_address(true)?;
        let _ = s.set_reuse_port(true);
        s.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, jineterr::ssdp::PORT)).into())?;
        s.set_nonblocking(true)?;
        tokio::net::UdpSocket::from_std(s.into())
    })();
    let sock = match sock {
        Ok(s) => s,
        Err(e) => return eprintln!("[ssdp] no se pudo abrir UDP 1900 ({e}); Plex no lo descubrirá por SSDP"),
    };
    let join = |sock: &tokio::net::UdpSocket| {
        for ip in lan() {
            let _ = sock.join_multicast_v4(group, ip); // si ya estaba unido, da error y se ignora
        }
    };
    join(&sock);
    let mut buf = vec![0u8; 2048];
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tokio::select! {
            r = sock.recv_from(&mut buf) => {
                let Ok((n, src)) = r else { continue };
                let Some(st) = jineterr::ssdp::parse_msearch(&buf[..n]) else { continue };
                let cfg = hdhr_cfg(&a);
                if !cfg.open { continue }
                let uuid = jineterr::ssdp::uuid(cfg.id);
                let targets = jineterr::ssdp::targets_for(&st, &uuid);
                if targets.is_empty() { continue }
                let local = async {
                    let p = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
                    p.connect(src).await.ok()?;
                    Some(p.local_addr().ok()?.ip())
                }.await;
                let Some(ip) = local else { continue };
                let loc = format!("http://{ip}:{http_port}/device.xml");
                eprintln!("[ssdp] búsqueda «{st}» de {} → {loc}", src.ip());
                for t in targets {
                    let _ = sock.send_to(jineterr::ssdp::search_response(&loc, &uuid, &t).as_bytes(), src).await;
                }
            }
            _ = tick.tick() => {
                join(&sock);
                let cfg = hdhr_cfg(&a);
                if !cfg.open { continue }
                let uuid = jineterr::ssdp::uuid(cfg.id);
                for ip in lan() {
                    // Un socket por interfaz para que el aviso salga por ella.
                    let Ok(s) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else { continue };
                    if s.set_multicast_if_v4(&ip).is_err() || s.bind(&SocketAddr::V4(SocketAddrV4::new(ip, 0)).into()).is_err() { continue }
                    let loc = format!("http://{ip}:{http_port}/device.xml");
                    for t in jineterr::ssdp::targets_for("ssdp:all", &uuid) {
                        let _ = s.send_to(jineterr::ssdp::notify_alive(&loc, &uuid, &t).as_bytes(), &SocketAddr::V4(SocketAddrV4::new(group, jineterr::ssdp::PORT)).into());
                    }
                }
            }
        }
    }
}

async fn play_ts(s: State<App>, u: Extension<User>, via: Extension<AuthVia>, peer: axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, id: Path<i64>) -> Response {
    play(s, u, via, peer, h, id, stream::Format::Ts).await
}

async fn play_mp4(s: State<App>, u: Extension<User>, via: Extension<AuthVia>, peer: axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, id: Path<i64>) -> Response {
    play(s, u, via, peer, h, id, stream::Format::Mp4).await
}

async fn play(State(a): State<App>, Extension(u): Extension<User>, Extension(via): Extension<AuthVia>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, Path(id): Path<i64>, fmt: stream::Format) -> Response {
    let Some(ch) = a.db.channel(id).filter(|c| c.enabled && chan_ok(&u, c)) else {
        return (StatusCode::NOT_FOUND, "canal no encontrado").into_response();
    };
    let srcs = a.db.proxy_sources(ch.id);
    // Todo pasa por el proxy salvo que se pida lo contrario: entonces los canales sin ClearKey redirigen al origen
    // (sin conexión compartida, failover, límite de streams ni timeshift).
    if srcs.iter().all(|s| s.key.is_none()) && a.db.direct_play() {
        return Redirect::temporary(&ch.url).into_response();
    }
    // El hueco del usuario se reserva antes de arrancar nada y se libera al soltarse el cuerpo de la respuesta.
    let guard = match a.watch.enter(who_of(&u, via, peer, &h), ch.id, &ch.name, if matches!(fmt, stream::Format::Ts) { "ts" } else { "mp4" }, "live", u.max_streams) {
        Ok(g) => g,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    match a.hub.subscribe(ch.id, &srcs, fmt).await {
        Ok(st) => ([(header::CONTENT_TYPE, if matches!(fmt, stream::Format::Ts) { "video/mp2t" } else { "video/mp4" })], Body::from_stream(Tracked::new(st, guard))).into_response(),
        Err(e) => (if e.starts_with("límite") { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::BAD_GATEWAY }, e).into_response(),
    }
}

/// Una grabación de un canal fuera de los grupos del usuario no se le muestra ni se le sirve.
fn rec_ok(a: &App, u: &User, r: &jineterr::db::Recording) -> bool {
    u.admin || u.groups.is_empty() || a.db.channel(r.channel_id).is_some_and(|c| chan_ok(u, &c))
}

async fn recordings(State(a): State<App>, Extension(u): Extension<User>) -> Json<Vec<jineterr::db::Recording>> {
    Json(a.db.recordings().into_iter().filter(|r| rec_ok(&a, &u, r)).map(|r| with_live_size(&a, r)).collect())
}

/// Mientras graba, `size` todavía no está guardado: se da lo que ocupa el archivo en ese momento.
fn with_live_size(a: &App, mut r: jineterr::db::Recording) -> jineterr::db::Recording {
    if r.status == "recording" {
        if let Some(f) = &r.file {
            r.size = std::fs::metadata(a.rec.dir.join(f)).map(|m| m.len() as i64).unwrap_or(0);
        }
    }
    r
}

#[derive(Deserialize)]
struct NewRec {
    channel_id: i64,
    start: i64,
    stop: i64,
    title: Option<String>,
    /// Programa de la guía: se le aplican los márgenes (los globales, o los indicados aquí).
    #[serde(default)]
    guide: bool,
    pad_before: Option<i64>,
    pad_after: Option<i64>,
}

async fn add_recording(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<NewRec>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let ch = a.db.channel(b.channel_id).ok_or((StatusCode::NOT_FOUND, "canal no encontrado".into()))?;
    let (prog_start, prog_stop) = (b.start.max(0), b.stop);
    if prog_stop <= prog_start || prog_stop <= now() {
        return Err((StatusCode::BAD_REQUEST, "el intervalo no es válido o ya terminó".into()));
    }
    if [b.pad_before, b.pad_after].iter().flatten().any(|p| !(0..=60).contains(p)) {
        return Err((StatusCode::BAD_REQUEST, "los márgenes van de 0 a 60 minutos".into()));
    }
    let (start, stop) = if b.guide || b.pad_before.is_some() || b.pad_after.is_some() {
        let d = a.db.dvr_settings();
        jineterr::dvr::padded(prog_start, prog_stop, b.pad_before.unwrap_or(d.pad_before), b.pad_after.unwrap_or(d.pad_after))
    } else {
        (prog_start, prog_stop)
    };
    if stop - start > 12 * 3600 {
        return Err((StatusCode::BAD_REQUEST, "máximo 12 horas por grabación".into()));
    }
    let title = b.title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| ch.name.clone());
    let meta = jineterr::dvr::RecMeta { prog_start, rule_id: None, pad_before: b.pad_before, pad_after: b.pad_after };
    Ok(Json(serde_json::json!({ "id": a.db.try_add_recording_meta(&ch, &title, start, stop, &meta).map_err(dbe)? })))
}

#[derive(Deserialize)]
struct CatchRec {
    channel_id: i64,
    start: i64,
    stop: i64,
    title: Option<String>,
}

/// Descarga a «Grabaciones» un programa ya emitido, pidiéndoselo al catch-up del operador.
async fn add_catchup_recording(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<CatchRec>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let bad = |e: &str| (StatusCode::BAD_REQUEST, e.to_string());
    let ch = a.db.channel(b.channel_id).ok_or((StatusCode::NOT_FOUND, "canal no encontrado".into()))?;
    let tpl = ch.catchup_source.clone().ok_or(bad("este canal no tiene catch-up"))?;
    if b.stop > now() - 30 {
        return Err(bad("el programa todavía no ha terminado"));
    }
    let (start, end) = jineterr::catchup::check_range(b.start, b.stop, now(), ch.catchup_days).map_err(|e| bad(&e))?;
    if a.db.recordings().iter().any(|r| r.status == "recording" && r.catchup_at.is_some() && r.channel_id == ch.id && r.start == start) {
        return Err((StatusCode::CONFLICT, "ese programa ya se está descargando".into()));
    }
    let slot = a.hub.acquire_extra().await.map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e))?;
    let opts = stream::Opts { user_agent: a.db.account(ch.account_id).and_then(|x| x.user_agent), profile: ch.profile };
    let title = b.title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| ch.name.clone());
    let r = a.db.try_add_catchup_recording(&ch, &title, start, end, now(), &jineterr::recorder::slug(&ch.name)).map_err(dbe)?;
    let id = r.id;
    if !a.rec.fetch(a.db.clone(), r, jineterr::catchup::build_url(&tpl, start, end), ch.key.clone(), opts, slot) {
        let _ = a.db.try_finish_recording(id, "failed", None, 0, Some("interrumpida por el apagado del servidor"));
        return Err((StatusCode::SERVICE_UNAVAILABLE, "el servidor se está apagando".into()));
    }
    Ok(Json(serde_json::json!({ "id": id })))
}

async fn stop_recording(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    if a.rec.stop(id) { Ok(StatusCode::NO_CONTENT) } else { Err((StatusCode::CONFLICT, "la grabación no está en curso".into())) }
}

async fn delete_recording(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    a.rec.stop(id);
    let Some(r) = a.db.try_delete_recording(id).map_err(dbe)? else { return Ok(StatusCode::NOT_FOUND) };
    if let Some(f) = r.file {
        let dir = a.rec.dir.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            // Solo se borra dentro de la carpeta de grabaciones.
            let _ = jineterr::recorder::remove_in(&dir, &f);
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

fn rec_path(a: &App, u: &User, id: i64) -> Result<PathBuf, ApiErr> {
    let r = a.db.recording(id).filter(|r| rec_ok(a, u, r)).ok_or((StatusCode::NOT_FOUND, "grabación no encontrada".into()))?;
    let f = r.file.ok_or((StatusCode::NOT_FOUND, "todavía no hay archivo".into()))?;
    let p = a.rec.dir.join(f);
    p.exists().then_some(p).ok_or((StatusCode::NOT_FOUND, "el archivo ya no existe".into()))
}

async fn rec_file(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, req: Request) -> Response {
    use tower::ServiceExt;
    match rec_path(&a, &u, id) {
        Ok(p) => match tower_http::services::ServeFile::new_with_mime(&p, &(if p.extension().is_some_and(|e| e == "mkv") { "video/x-matroska" } else { "video/mp2t" }).parse().unwrap()).oneshot(req).await {
            Ok(r) => r.into_response(),
            Err(never) => match never {},
        },
        Err(e) => e.into_response(),
    }
}

/// Reproduce una grabación en el navegador: remux a MP4 fragmentado al vuelo.
async fn rec_play(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Response {
    let p = match rec_path(&a, &u, id) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let guard = match a.hub.acquire_extra().await {
        Ok(g) => g,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    let child = tokio::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(&p)
        .args(["-c", "copy", "-bsf:a", "aac_adtstoasc", "-f", "mp4", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    match child {
        Ok(mut c) => {
            let out = c.stdout.take().unwrap();
            let body = Body::from_stream(KeepChild { inner: tokio_util::io::ReaderStream::new(out), _child: c, _g: Some(guard) });
            ([(header::CONTENT_TYPE, "video/mp4")], body).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

struct KeepChild<S> {
    inner: S,
    _child: tokio::process::Child,
    _g: Option<jineterr::hub::ExtraGuard>,
}
impl<S: futures_util::Stream + Unpin> futures_util::Stream for KeepChild<S> {
    type Item = S::Item;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

#[derive(Deserialize)]
struct BackQ {
    back: Option<i64>,
}

async fn timeshift_stream(a: &App, u: &User, who: Who, id: i64, back: Option<i64>) -> Result<(impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + 'static + use<>, WatchGuard), ApiErr> {
    if a.hub.timeshift_window() == 0 {
        return Err((StatusCode::NOT_FOUND, "el timeshift está desactivado (arranca con --timeshift-minutes N)".into()));
    }
    let ch = a.db.channel(id).filter(|c| c.enabled && chan_ok(u, c)).ok_or((StatusCode::NOT_FOUND, "canal no encontrado".into()))?;
    let guard = a.watch.enter(who, ch.id, &ch.name, "ts", "timeshift", u.max_streams).map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e))?;
    let srcs = a.db.proxy_sources(ch.id);
    let st = a.hub.subscribe_back(ch.id, &srcs, stream::Format::Ts, Some(back.unwrap_or(0).clamp(0, a.hub.timeshift_window()))).await.map_err(|e| (if e.starts_with("límite") { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::BAD_GATEWAY }, e))?;
    Ok((st, guard))
}

/// `/timeshift/{id}?back=SEGUNDOS`: MPEG-TS empezando esos segundos atrás y siguiendo en directo.
async fn timeshift_ts(State(a): State<App>, Extension(u): Extension<User>, Extension(via): Extension<AuthVia>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, Path(id): Path<i64>, axum::extract::Query(q): axum::extract::Query<BackQ>) -> Response {
    match timeshift_stream(&a, &u, who_of(&u, via, peer, &h), id, q.back).await {
        Ok((st, g)) => ([(header::CONTENT_TYPE, "video/mp2t")], Body::from_stream(Tracked::new(st, g))).into_response(),
        Err(e) => e.into_response(),
    }
}

/// Igual, pero remuxado a MP4 fragmentado para reproducirlo en el navegador.
async fn timeshift_play(State(a): State<App>, Extension(u): Extension<User>, Extension(via): Extension<AuthVia>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, Path(id): Path<i64>, axum::extract::Query(q): axum::extract::Query<BackQ>) -> Response {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let guard = match a.hub.acquire_extra().await {
        Ok(g) => g,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    let (st, watch_guard) = match timeshift_stream(&a, &u, who_of(&u, via, peer, &h), id, q.back).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    let child = tokio::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i", "pipe:0", "-c", "copy", "-bsf:a", "aac_adtstoasc", "-f", "mp4", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let (mut stdin, out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    tokio::spawn(async move {
        let mut st = Box::pin(st);
        while let Some(Ok(b)) = st.next().await {
            if stdin.write_all(&b).await.is_err() {
                break;
            }
        }
    });
    ([(header::CONTENT_TYPE, "video/mp4")], Body::from_stream(Tracked::new(KeepChild { inner: tokio_util::io::ReaderStream::new(out), _child: child, _g: Some(guard) }, watch_guard))).into_response()
}

async fn timeshift_info(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<serde_json::Value>, ApiErr> {
    a.db.channel(id).filter(|c| chan_ok(&u, c)).ok_or((StatusCode::NOT_FOUND, "canal no encontrado".to_string()))?;
    Ok(Json(serde_json::json!({ "window": a.hub.timeshift_window(), "available": a.hub.timeshift_available(id).await })))
}

// ---- Copias de seguridad ----

fn backups_dir(a: &App) -> PathBuf {
    let d = a.data.join("backups");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn valid_backup_name(n: &str) -> bool {
    n.len() == 26 && (n.starts_with("jineterr-") || n.starts_with("clearkey-")) && n.ends_with(".db") && n[9..23].bytes().all(|b| b.is_ascii_digit())
}

fn make_backup(a: &App) -> Result<String, String> {
    let name = format!("jineterr-{}.db", &epg::format_time(now())[..14]);
    let path = backups_dir(a).join(&name);
    if path.exists() {
        return Ok(name);
    }
    a.db.backup_to(&path).map_err(|e| e.to_string())?;
    // Se conservan las 10 más recientes.
    let mut all = list_backups(a);
    all.sort_by(|x, y| y.0.cmp(&x.0));
    for (old, _) in all.into_iter().skip(10) {
        let _ = std::fs::remove_file(backups_dir(a).join(old));
    }
    Ok(name)
}

fn list_backups(a: &App) -> Vec<(String, u64)> {
    std::fs::read_dir(backups_dir(a))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            valid_backup_name(&n).then(|| (n, e.metadata().map(|m| m.len()).unwrap_or(0)))
        })
        .collect()
}

async fn backups(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let mut v = list_backups(&a);
    v.sort_by(|x, y| y.0.cmp(&x.0));
    Ok(Json(serde_json::json!(v.into_iter().map(|(n, s)| serde_json::json!({ "name": n, "size": s })).collect::<Vec<_>>())))
}

async fn create_backup(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let db = a.clone();
    let name = tokio::task::spawn_blocking(move || make_backup(&db)).await.unwrap().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(serde_json::json!({ "name": name })))
}

async fn download_backup(State(a): State<App>, Extension(u): Extension<User>, Path(name): Path<String>, req: Request) -> Response {
    use tower::ServiceExt;
    if let Err(e) = admin(&u) {
        return e.into_response();
    }
    if !valid_backup_name(&name) || !backups_dir(&a).join(&name).exists() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tower_http::services::ServeFile::new_with_mime(backups_dir(&a).join(&name), &"application/octet-stream".parse().unwrap()).oneshot(req).await {
        Ok(r) => {
            let mut r = r.into_response();
            r.headers_mut().insert(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"").parse().unwrap());
            r
        }
        Err(never) => match never {},
    }
}

async fn restore_backup(State(a): State<App>, Extension(u): Extension<User>, Path(name): Path<String>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    if !valid_backup_name(&name) {
        return Err((StatusCode::BAD_REQUEST, "nombre no válido".into()));
    }
    let path = backups_dir(&a).join(&name);
    let db = a.db.clone();
    tokio::task::spawn_blocking(move || db.restore_from(&path)).await.unwrap().map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_backup(State(a): State<App>, Extension(u): Extension<User>, Path(name): Path<String>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    if !valid_backup_name(&name) {
        return Err((StatusCode::BAD_REQUEST, "nombre no válido".into()));
    }
    Ok(if std::fs::remove_file(backups_dir(&a).join(&name)).is_ok() { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

/// Restaura desde un archivo subido (cuerpo = el `.db` descargado antes).
async fn restore_upload(State(a): State<App>, Extension(u): Extension<User>, body: bytes::Bytes) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    let tmp = a.data.join(format!("restore-{}.tmp", now()));
    std::fs::write(&tmp, &body).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let db = a.db.clone();
    let t2 = tmp.clone();
    let r = tokio::task::spawn_blocking(move || db.restore_from(&t2)).await.unwrap();
    let _ = std::fs::remove_file(&tmp);
    r.map(|_| StatusCode::NO_CONTENT).map_err(|e| (StatusCode::BAD_REQUEST, e))
}

/// Una copia al día (comprueba cada hora).
async fn auto_backup(a: App) {
    loop {
        // Cada pasada va protegida: si falla (pánico incluido) se registra y se reintenta en la siguiente hora.
        jineterr::robust::guard("backup", async {
            let last = list_backups(&a).iter().map(|(n, _)| n.clone()).max();
            let due = match last {
                None => true,
                Some(n) => epg::parse_time(&format!("{} +0000", &n[9..23])).is_none_or(|t| now() - t >= 86400),
            };
            if due {
                let b = a.clone();
                match tokio::task::spawn_blocking(move || make_backup(&b)).await {
                    Ok(Err(e)) => eprintln!("[backup] {e}"),
                    Err(e) => eprintln!("[backup] {e}"),
                    Ok(Ok(_)) => {}
                }
            }
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    }
}

#[derive(Deserialize)]
struct CatchQ {
    start: i64,
    end: i64,
    /// Segundos a saltar desde el inicio del programa.
    offset: Option<i64>,
}

async fn catchup(a: &App, u: &User, who: Who, id: i64, q: CatchQ, fmt: stream::Format) -> Response {
    let Some(ch) = a.db.channel(id).filter(|c| c.enabled && chan_ok(u, c)) else {
        return (StatusCode::NOT_FOUND, "canal no encontrado").into_response();
    };
    let Some(tpl) = ch.catchup_source.clone() else {
        return (StatusCode::BAD_REQUEST, "este canal no tiene catch-up").into_response();
    };
    let start = q.start + q.offset.unwrap_or(0).max(0);
    let (start, end) = match jineterr::catchup::check_range(start, q.end, now(), ch.catchup_days) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    let url = jineterr::catchup::build_url(&tpl, start, end);
    let guard = match a.hub.acquire_extra().await {
        Ok(g) => g,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    let opts = stream::Opts { user_agent: a.db.account(ch.account_id).and_then(|x| x.user_agent), profile: ch.profile };
    let watch_guard = match a.watch.enter(who, ch.id, &ch.name, if matches!(fmt, stream::Format::Ts) { "ts" } else { "mp4" }, "catchup", u.max_streams) {
        Ok(g) => g,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e).into_response(),
    };
    match stream::start_with(&url, ch.key.as_deref(), Stdio::piped(), fmt, &opts).await {
        Ok(mut run) => {
            let out = run.child.stdout.take().unwrap();
            let body = Body::from_stream(Tracked::new(KeepRun { inner: tokio_util::io::ReaderStream::new(out), _run: run, _g: Some(guard) }, watch_guard));
            ([(header::CONTENT_TYPE, if matches!(fmt, stream::Format::Ts) { "video/mp2t" } else { "video/mp4" })], body).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

async fn catchup_ts(State(a): State<App>, Extension(u): Extension<User>, Extension(via): Extension<AuthVia>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, Path(id): Path<i64>, axum::extract::Query(q): axum::extract::Query<CatchQ>) -> Response {
    catchup(&a, &u, who_of(&u, via, peer, &h), id, q, stream::Format::Ts).await
}

async fn catchup_mp4(State(a): State<App>, Extension(u): Extension<User>, Extension(via): Extension<AuthVia>, axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>, h: HeaderMap, Path(id): Path<i64>, axum::extract::Query(q): axum::extract::Query<CatchQ>) -> Response {
    catchup(&a, &u, who_of(&u, via, peer, &h), id, q, stream::Format::Mp4).await
}

/// Mantiene vivo ffmpeg mientras el cliente lee; si se desconecta, se cierra todo.
struct KeepRun<S> {
    inner: S,
    _run: stream::Running,
    _g: Option<jineterr::hub::ExtraGuard>,
}
impl<S: futures_util::Stream + Unpin> futures_util::Stream for KeepRun<S> {
    type Item = S::Item;
    fn poll_next(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

// ---- Fuentes alternativas ----

async fn list_sources(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<Vec<jineterr::db::SourceInfo>>, ApiErr> {
    admin(&u)?;
    Ok(Json(a.db.sources(id)))
}

#[derive(Deserialize)]
struct NewSource {
    url: String,
    key: Option<String>,
    #[serde(default)]
    label: String,
}

async fn add_source(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<NewSource>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    if !b.url.starts_with("http://") && !b.url.starts_with("https://") {
        return Err((StatusCode::BAD_REQUEST, "la URL debe empezar por http:// o https://".into()));
    }
    let key = match b.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => Some(jineterr::clearkey::normalize_key(k).ok_or((StatusCode::BAD_REQUEST, "clave ClearKey no válida (KID:KEY)".into()))?),
        None => None,
    };
    let sid = a.db.try_add_source(id, &b.url, key.as_deref(), &b.label).map_err(dbe)?.ok_or((StatusCode::NOT_FOUND, "canal no encontrado".into()))?;
    Ok(Json(serde_json::json!({ "id": sid })))
}

async fn delete_source(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(if a.db.try_delete_source(id).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

async fn promote_source(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(if a.db.try_promote_source(id).map_err(dbe)? { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND })
}

async fn merge_duplicates(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<jineterr::db::MergeResult>, ApiErr> {
    admin(&u)?;
    Ok(Json(a.db.try_merge_duplicates().map_err(dbe)?))
}

async fn unmerge(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    Ok(Json(serde_json::json!({ "separados": a.db.try_unmerge(id).map_err(dbe)? })))
}

async fn groups(State(a): State<App>, Extension(u): Extension<User>) -> Json<Vec<jineterr::db::GroupInfo>> {
    Json(a.db.groups().into_iter().filter(|g| u.sees_group(&g.name)).collect())
}

#[derive(Deserialize)]
struct GroupSet {
    name: String,
    enabled: bool,
}

async fn set_group(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<GroupSet>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    Ok(Json(serde_json::json!({ "canales": a.db.try_set_group(&b.name, b.enabled).map_err(dbe)? })))
}

async fn get_settings(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    Ok(Json(serde_json::json!({ "max_streams": a.hub.max(), "direct_play": a.db.direct_play(), "active_streams": a.hub.active().await })))
}

/// Cada campo es opcional: la interfaz guarda uno u otro por separado.
#[derive(Deserialize)]
struct SettingsBody {
    max_streams: Option<usize>,
    direct_play: Option<bool>,
}

async fn put_settings(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<SettingsBody>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    if b.max_streams.is_some_and(|m| m > 1000) {
        return Err((StatusCode::BAD_REQUEST, "máximo 1000 (0 = sin límite)".into()));
    }
    if let Some(m) = b.max_streams {
        a.db.try_set_setting("max_streams", &m.to_string()).map_err(dbe)?;
        a.hub.set_max(m);
    }
    if let Some(d) = b.direct_play {
        a.db.try_set_direct_play(d).map_err(dbe)?;
    }
    Ok(Json(serde_json::json!({ "max_streams": a.hub.max(), "direct_play": a.db.direct_play(), "active_streams": a.hub.active().await })))
}

// ---- Actualización ----

/// Última versión publicada; se reutiliza la consulta durante 15 min salvo que se fuerce.
async fn latest_cached(a: &App, force: bool) -> Result<jineterr::update::Latest, String> {
    let cached = a.update.lock().unwrap().clone();
    if let Some((t, l)) = cached {
        if !force && now() - t < 900 {
            return Ok(l);
        }
    }
    let l = jineterr::update::latest().await?;
    *a.update.lock().unwrap() = Some((now(), l.clone()));
    notify_update(a, &l);
    Ok(l)
}

/// Webhook `update.available`, una sola vez por versión nueva.
fn notify_update(a: &App, l: &jineterr::update::Latest) {
    if !jineterr::update::is_newer(&l.version, jineterr::update::CURRENT) || a.db.get_setting("webhook_update_notified").as_deref() == Some(l.version.as_str()) {
        return;
    }
    if a.db.try_set_setting("webhook_update_notified", &l.version).is_ok() {
        jineterr::webhooks::emit("update.available", jineterr::webhooks::update_data(jineterr::update::CURRENT, &l.version, &l.url));
    }
}

#[derive(Deserialize)]
struct UpdQ {
    force: Option<bool>,
}

async fn get_update(State(a): State<App>, Extension(u): Extension<User>, axum::extract::Query(q): axum::extract::Query<UpdQ>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let cur = jineterr::update::CURRENT;
    Ok(Json(match latest_cached(&a, q.force.unwrap_or(false)).await {
        Ok(l) => serde_json::json!({
            "current": cur, "latest": l.version, "available": jineterr::update::is_newer(&l.version, cur),
            "installable": l.installable(), "url": l.url, "notes": l.notes,
        }),
        Err(e) => serde_json::json!({ "current": cur, "error": e }),
    }))
}

static UPDATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Instala la última versión publicada y reinicia el servidor. Antes guarda una copia de seguridad.
async fn do_update(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<serde_json::Value>, ApiErr> {
    use std::sync::atomic::Ordering;
    admin(&u)?;
    let l = latest_cached(&a, true).await.map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
    if !jineterr::update::is_newer(&l.version, jineterr::update::CURRENT) {
        return Err((StatusCode::CONFLICT, "ya tienes la última versión".into()));
    }
    if UPDATING.swap(true, Ordering::SeqCst) {
        return Err((StatusCode::CONFLICT, "ya hay una actualización en curso".into()));
    }
    let b = a.clone();
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || make_backup(&b)).await {
        eprintln!("[update] no se pudo hacer la copia previa: {e}");
    }
    let exe = match jineterr::update::install(&l).await {
        Ok(p) => p,
        Err(e) => {
            UPDATING.store(false, Ordering::SeqCst);
            eprintln!("[update] {e}");
            return Err((StatusCode::INTERNAL_SERVER_ERROR, e));
        }
    };
    eprintln!("[update] instalada la versión {}; reiniciando", l.version);
    tokio::spawn(async move {
        // Margen para que la respuesta llegue al navegador antes de reiniciar.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        jineterr::update::restart(&exe)
    });
    Ok(Json(serde_json::json!({ "version": l.version })))
}

/// Sesiones del hub más los catch-up en curso. Los administradores ven además quién mira cada una
/// (usuario, IP, cliente, bytes y bitrate); el resto, solo los espectadores de los canales que puede ver.
async fn sessions(State(a): State<App>, Extension(u): Extension<User>) -> Json<Vec<serde_json::Value>> {
    let watchers = a.watch.snapshot();
    let mut out = Vec::new();
    let infos: Vec<SessionInfo> = a.hub.stats().await;
    for info in infos {
        if !u.groups.is_empty() && !u.admin && !a.db.channel(info.channel).is_some_and(|c| chan_ok(&u, &c)) {
            continue;
        }
        let mine: Vec<&WatcherInfo> = watchers.iter().filter(|w| w.kind != "catchup" && w.channel == info.channel && w.format == info.format).collect();
        let mut v = serde_json::to_value(&info).unwrap();
        let bps: u64 = if u.admin { mine.iter().map(|w| w.bitrate_bps).sum() } else { 0 };
        v["bitrate_bps"] = serde_json::json!(bps);
        v["watchers"] = if u.admin { serde_json::to_value(&mine).unwrap() } else { serde_json::json!([]) };
        out.push(v);
    }
    if u.admin {
        for w in watchers.iter().filter(|w| w.kind == "catchup") {
            out.push(serde_json::json!({ "channel": w.channel, "format": w.format, "viewers": 1, "bytes": w.bytes, "started": w.since, "kind": "catch-up", "bitrate_bps": w.bitrate_bps, "watchers": [w] }));
        }
    }
    if u.admin {
        let ips = out.iter().flat_map(|v| v["watchers"].as_array().into_iter().flatten()).filter_map(|w| w["ip"].as_str().map(String::from)).collect();
        let names = hosts(&a, ips).await;
        for w in out.iter_mut().filter_map(|v| v["watchers"].as_array_mut()).flatten() {
            w["host"] = serde_json::json!(w["ip"].as_str().and_then(|ip| names.get(ip)));
        }
    }
    Json(out)
}

/// Nombre de cada IP: el que le puso el administrador o, si no, el que dé la red (DNS inverso).
async fn hosts(a: &App, ips: std::collections::HashSet<String>) -> HashMap<String, String> {
    let found = futures_util::future::join_all(ips.into_iter().map(|ip| async move {
        let name = match a.db.get_setting(&format!("device:{ip}")).filter(|n| !n.is_empty()) {
            Some(n) => Some(n),
            None => a.names.resolve(&ip).await,
        };
        (ip, name)
    }))
    .await;
    found.into_iter().filter_map(|(ip, n)| Some((ip, n?))).collect()
}

#[derive(Deserialize)]
struct DeviceBody {
    ip: String,
    #[serde(default)]
    name: String,
}

/// Pone (o quita, con el nombre vacío) el nombre de un equipo por su IP. Solo administradores.
async fn set_device(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<DeviceBody>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    let ip: std::net::IpAddr = b.ip.trim().parse().map_err(|_| (StatusCode::BAD_REQUEST, "dirección IP no válida".to_string()))?;
    let name = b.name.trim();
    if name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "el nombre del equipo admite hasta 60 caracteres".to_string()));
    }
    a.db.try_set_setting(&format!("device:{ip}"), name).map_err(dbe)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct HistQ {
    limit: Option<i64>,
    user: Option<String>,
    channel: Option<String>,
}

/// Historial de visionado, lo más reciente primero (solo administradores).
async fn history(State(a): State<App>, Extension(u): Extension<User>, axum::extract::Query(q): axum::extract::Query<HistQ>) -> Result<Json<Vec<serde_json::Value>>, ApiErr> {
    admin(&u)?;
    let db = a.db.clone();
    let rows = tokio::task::spawn_blocking(move || db.history(q.limit.unwrap_or(100), q.user.as_deref(), q.channel.as_deref()))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let names = hosts(&a, rows.iter().map(|r| r.ip.clone()).collect()).await;
    let rows = rows
        .iter()
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap();
            v["host"] = serde_json::json!(names.get(&r.ip));
            v
        })
        .collect();
    Ok(Json(rows))
}

/// Canales y usuarios más vistos en los últimos 7 días (solo administradores).
async fn history_top(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<jineterr::db::TopStats>, ApiErr> {
    admin(&u)?;
    let db = a.db.clone();
    let top = tokio::task::spawn_blocking(move || db.history_top(now() - 7 * 86400))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(top))
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        return println!("jineterr {}", jineterr::update::CURRENT);
    }
    if args.first().map(String::as_str) == Some("ts") {
        // Modo perfil de Dispatcharr: jineterr ts "<mpd>#clearkey=KID:KEY" > MPEG-TS por stdout.
        let Some(url) = args.get(1) else { return eprintln!("uso: jineterr ts <url[#clearkey=KID:KEY]> [--key KID:KEY]") };
        let (clean, key) = split_key(url, arg(&args, "--key").as_deref());
        let Some(key) = key else { return eprintln!("[clearkey] no hay clave") };
        match stream::start(&clean, Some(&key), Stdio::inherit(), stream::Format::Ts).await {
            Ok(mut run) => {
                use tokio::signal::unix::{SignalKind, signal};
                let mut term = signal(SignalKind::terminate()).unwrap();
                tokio::select! {
                    _ = run.child.wait() => {}
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
                drop(run);
                std::process::exit(0); // no esperar a escrituras bloqueadas
            }
            Err(e) => {
                eprintln!("[clearkey] {e}");
                std::process::exit(1);
            }
        }
    }
    let port = arg(&args, "--port").unwrap_or_else(|| "9192".into());
    let data = PathBuf::from(arg(&args, "--data").unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&data).unwrap();
    // Migración del nombre antiguo de la base de datos (proyecto renombrado): se mueven juntos
    // el archivo principal y los de journal, decidiéndolo una sola vez antes de tocar nada.
    if data.join("clearkey.db").exists() && !data.join("jineterr.db").exists() {
        for ext in ["", "-wal", "-shm"] {
            let old = data.join(format!("clearkey.db{ext}"));
            if old.exists() {
                if let Err(e) = std::fs::rename(&old, data.join(format!("jineterr.db{ext}"))) {
                    eprintln!("[migración] no se pudo mover {}: {e}", old.display());
                }
            }
        }
    }
    // Las señales se escuchan desde el principio: como PID 1 (Docker) un SIGTERM sin manejador se ignoraría.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("no se pudo escuchar SIGTERM");
    let db = Arc::new(Db::open(&data.join("jineterr.db")).expect("no se pudo abrir la base de datos"));
    let app = App { db: db.clone(), attempts: Arc::new(Mutex::new(HashMap::new())), hub: Arc::new(Hub::new(arg(&args, "--timeshift-minutes").and_then(|v| v.parse().ok()).unwrap_or(0), data.join("timeshift"))), rec: Recorder::new(data.join("recordings")), data: data.clone(), hdhr_udp: Default::default(), update: Default::default(), watch: Watchers::new(db.clone()), names: Default::default() };
    app.hub.set_max(app.db.get_setting("max_streams").and_then(|v| v.parse().ok()).unwrap_or(0));
    jineterr::webhooks::start(app.db.clone());
    // Los listeners dejan de aceptar conexiones cuando se cancela este token (apagado ordenado).
    let stop = tokio_util::sync::CancellationToken::new();
    let mut servers = Vec::new();
    tokio::spawn(auto_backup(app.clone()));
    let hdhr_port = arg(&args, "--hdhr-port");
    let hdhr_http = hdhr_port.clone().unwrap_or_else(|| port.clone());
    tokio::spawn(jineterr::robust::supervise("hdhr-udp", {
        let (a, p) = (app.clone(), hdhr_http.clone());
        move || hdhr_udp(a.clone(), p.clone())
    }));
    tokio::spawn(jineterr::robust::supervise("hdhr-ssdp", {
        let (a, p) = (app.clone(), hdhr_http.clone());
        move || hdhr_ssdp(a.clone(), p.clone())
    }));
    if let Some(hp) = hdhr_port {
        // Puerto extra (p. ej. 80, el que Plex prueba tras descubrir el dispositivo) con SOLO lo necesario para HDHomeRun.
        let mini = Router::new()
            .route("/discover.json", get(hdhr_root))
            .route("/lineup.json", get(hdhr_root))
            .route("/lineup_status.json", get(hdhr_root))
            .route("/device.xml", get(hdhr_root))
            .route("/lineup.post", get(hdhr_root).post(hdhr_root))
            .merge(Router::new().route("/stream/{id}", get(play_ts)).layer(middleware::from_fn_with_state(app.clone(), require_auth)))
            .fallback(unknown)
            .with_state(app.clone())
            .layer(middleware::from_fn(jineterr::robust::catch_panic));
        match tokio::net::TcpListener::bind(format!("0.0.0.0:{hp}")).await {
            Ok(l) => {
                eprintln!("HDHomeRun también en http://0.0.0.0:{hp}");
                let st = stop.clone();
                servers.push(tokio::spawn(async move {
                    let _ = axum::serve(l, mini.into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(st.cancelled_owned()).await;
                }));
            }
            Err(e) => eprintln!("[hdhr] no se pudo abrir el puerto {hp}: {e}"),
        }
    }
    tokio::spawn(app.rec.clone().scheduler(app.db.clone(), app.hub.clone()));
    tokio::spawn(auto_refresh(app.clone()));
    tokio::spawn(h78::dvr_loop(app.clone()));
    let protected = Router::new()
        .route("/api/me", get(me))
        .route("/api/me/token", post(regen_token))
        .route("/api/me/password", post(change_password))
        .route("/api/users", get(list_users).post(add_user))
        .route("/api/users/{id}", axum::routing::delete(delete_user).patch(patch_user))
        .route("/api/users/{id}/password", post(reset_password))
        .route("/api/channels", get(list))
        .route("/api/channels/{id}", patch(patch_channel))
        .route("/api/channels/reorder", post(reorder))
        .route("/api/channels/merge-duplicates", post(merge_duplicates))
        .route("/api/channels/{id}/sources", get(list_sources).post(add_source))
        .route("/api/channels/{id}/unmerge", post(unmerge))
        .route("/api/sources/{id}", axum::routing::delete(delete_source))
        .route("/api/sources/{id}/promote", post(promote_source))
        .route("/api/accounts", get(accounts).post(add_account))
        .route("/api/accounts/{id}", axum::routing::delete(delete_account).put(update_account))
        .route("/api/accounts/{id}/refresh", post(refresh_account))
        .route("/api/accounts/{id}/text", post(resync_text).layer(axum::extract::DefaultBodyLimit::max(32 << 20)))
        .route("/api/channels/{id}/guide", get(guide))
        .route("/api/sessions", get(sessions))
        .route("/api/history", get(history))
        .route("/api/devices", post(set_device))
        .route("/api/history/top", get(history_top))
        .route("/api/settings", get(get_settings).post(put_settings))
        .route("/api/update", get(get_update).post(do_update))
        .route("/api/hdhr", get(get_hdhr).post(put_hdhr))
        .route("/api/groups", get(groups).post(set_group))
        .route("/catchup/{id}", get(catchup_ts))
        .route("/catchup/{id}/play", get(catchup_mp4))
        .route("/api/backups", get(backups).post(create_backup))
        .route("/api/backups/{name}", axum::routing::delete(delete_backup))
        .route("/api/backups/{name}/download", get(download_backup))
        .route("/api/backups/{name}/restore", post(restore_backup))
        .route("/api/backup/restore", post(restore_upload).layer(axum::extract::DefaultBodyLimit::max(1 << 30)))
        .route("/api/timeshift/{id}", get(timeshift_info))
        .route("/timeshift/{id}", get(timeshift_ts))
        .route("/timeshift/{id}/play", get(timeshift_play))
        .route("/api/recordings", get(recordings).post(add_recording))
        .route("/api/recordings/catchup", post(add_catchup_recording))
        .route("/api/recordings/{id}", axum::routing::delete(delete_recording))
        .route("/api/recordings/{id}/stop", post(stop_recording))
        .route("/recordings/{id}/file", get(rec_file))
        .route("/recordings/{id}/play", get(rec_play))
        .route("/api/epg/now", get(epg_now))
        .route("/api/guide", get(guide_all))
        .route("/api/epg/automap", post(automap))
        .route("/api/epg/sources", get(epg_sources).post(add_epg_source))
        .route("/api/epg/sources/{id}", axum::routing::delete(delete_epg_source))
        .route("/api/epg/sources/{id}/refresh", post(refresh_epg))
        .route("/api/m3u/text", post(import_text))
        .route("/playlist.m3u", get(playlist))
        .route("/xmltv.xml", get(xmltv))
        .route("/stream/{id}", get(play_ts))
        .route("/play/{id}", get(play_mp4))
        .merge(h78::routes())
        .merge(h3::api_routes())
        .merge(h10::routes())
        .layer(middleware::from_fn_with_state(app.clone(), require_auth));
    let router = Router::new()
        .route("/", get(ui))
        .route("/api/status", get(status))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/hdhr/{token}/{file}", get(hdhr).post(hdhr)) // Plex pide lineup.post con POST
        .route("/discover.json", get(hdhr_root))
        .route("/lineup.json", get(hdhr_root))
        .route("/lineup_status.json", get(hdhr_root))
        .route("/device.xml", get(hdhr_root))
        .route("/lineup.post", get(hdhr_root).post(hdhr_root))
        .merge(h3::routes())
        .merge(protected)
        .fallback(unknown)
        .with_state(app.clone())
        // Un pánico en un manejador (p. ej. un error de base de datos) es un 500, no una conexión rota.
        .layer(middleware::from_fn(jineterr::robust::catch_panic));
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await.unwrap();
    eprintln!("Jineterr en http://0.0.0.0:{port}");
    let st = stop.clone();
    let mut main_srv = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(st.cancelled_owned()).await
    });
    tokio::select! {
        _ = term.recv() => eprintln!("[apagado] recibido SIGTERM"),
        _ = tokio::signal::ctrl_c() => eprintln!("[apagado] recibido SIGINT"),
        r = &mut main_srv => {
            eprintln!("[servidor] terminó inesperadamente: {r:?}");
            std::process::exit(1);
        }
    }
    shutdown(app, stop, servers, main_srv).await;
}

/// Apagado ordenado, acotado a ~8 s (Docker da 10 s antes de matar): deja de aceptar conexiones, detiene las
/// grabaciones (se vacían a disco y sus filas quedan en un estado final), cierra las sesiones del hub (se matan
/// los ffmpeg y se borran FIFO y carpetas de timeshift), entrega los webhooks pendientes, vuelca el WAL de SQLite y sale con 0.
async fn shutdown(app: App, stop: tokio_util::sync::CancellationToken, servers: Vec<tokio::task::JoinHandle<()>>, main_srv: tokio::task::JoinHandle<std::io::Result<()>>) {
    use std::time::Duration;
    // Tope duro: si algo se atasca, se sale igualmente antes de que Docker mate el proceso.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(8));
        eprintln!("[apagado] tiempo agotado: salida forzada");
        std::process::exit(1);
    });
    eprintln!("[apagado] cerrando listeners, grabaciones y sesiones");
    stop.cancel();
    app.rec.shutdown(Duration::from_secs(3)).await;
    app.hub.shutdown(Duration::from_millis(1500)).await;
    // Los streams largos no bloquean: se espera un instante a que las conexiones se vayan y se sigue.
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let _ = main_srv.await;
        for s in servers {
            let _ = s.await;
        }
    })
    .await;
    jineterr::webhooks::drain(Duration::from_secs(1)).await;
    if let Err(e) = app.db.checkpoint() {
        eprintln!("[apagado] no se pudo volcar el WAL: {e}");
    }
    // Carpetas temporales de FIFO que pudieran quedar (catch-up con ClearKey en curso).
    let prefix = format!("jineterr-{}-", std::process::id());
    for e in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    eprintln!("[apagado] listo");
    std::process::exit(0);
}

/// Refresca cada 15 min las cuentas con URL cuyo intervalo ya venció.
async fn auto_refresh(a: App) {
    // Última consulta de versión hecha para avisar a los webhooks (solo si alguno la pide).
    let mut last_upd = 0i64;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(900)).await;
        // Cada pasada va protegida: un pánico en una iteración se registra y el bucle sigue.
        jineterr::robust::guard("auto-refresh", async {
            for acc in a.db.accounts() {
                let due = acc.refresh_hours > 0 && acc.last_refresh + acc.refresh_hours * 3600 <= jineterr::db::now();
                if let (true, Some(url)) = (due, acc.url.as_deref()) {
                    let r = match fetch_text(url, acc.user_agent.as_deref()).await {
                        Ok(t) => sync(&a, acc.id, t).await,
                        Err(e) => Err(e),
                    };
                    account_event(acc.id, &acc.name, &r);
                    if let Err((_, e)) = &r {
                        eprintln!("[auto-refresh] {}: {}", acc.name, jineterr::webhooks::scrub(e));
                    }
                }
            }
            for src in a.db.epg_sources() {
                let due = src.refresh_hours > 0 && src.last_refresh + src.refresh_hours * 3600 <= jineterr::db::now();
                if let (true, Some(url)) = (due, src.url.as_deref()) {
                    let r = match fetch_epg(url).await {
                        Ok(raw) => import_epg(&a, src.id, raw).await,
                        Err(e) => Err(e),
                    };
                    epg_event(src.id, &src.name, &r);
                    if let Err((_, e)) = &r {
                        eprintln!("[auto-refresh EPG] {}: {}", src.name, jineterr::webhooks::scrub(e));
                    }
                }
            }
            // Aviso de versión nueva: una consulta al día, y solo si algún webhook lo pide.
            if now() - last_upd >= 86400 && !a.db.webhooks_for("update.available").is_empty() {
                last_upd = now();
                let _ = latest_cached(&a, false).await;
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::valid_backup_name;
    #[test]
    fn backup_names() {
        assert!(valid_backup_name("jineterr-20261207092610.db"));
        assert!(valid_backup_name("clearkey-20261207092610.db"), "las copias antiguas siguen valiendo");
        for bad in ["", "clearkey.db", "jineterr-2026120709261x.db", "otro-20261207092610.db", "../clearkey-20261207092610.db", "clearkey-2026120709261.db", "clearkey-2026120709261x.db", "clearkey-20261207092610.dbx", "clearkey-20261207092610.sh"] {
            assert!(!valid_backup_name(bad), "{bad}");
        }
    }
}

#[cfg(test)]
mod proxy_tests {
    use super::*;
    fn hm(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }
    #[test]
    fn urls_behind_proxy() {
        assert_eq!(base_url(&hm(&[("host", "192.168.1.20:9192")])), "http://192.168.1.20:9192");
        assert_eq!(base_url(&hm(&[("host", "10.0.0.2:9192"), ("x-forwarded-host", "tv.ejemplo.com"), ("x-forwarded-proto", "https")])), "https://tv.ejemplo.com");
        assert_eq!(base_url(&hm(&[("host", "a"), ("x-forwarded-proto", "https, http")])), "https://a");
        assert!(!is_https(&hm(&[("x-forwarded-proto", "http")])));
        assert_eq!(base_url(&HeaderMap::new()), "http://localhost");
    }
}

#[cfg(test)]
mod user_limit_tests {
    use super::*;
    use jineterr::hub::Hub;

    fn app() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(std::path::Path::new(":memory:")).unwrap());
        let a = App {
            db: db.clone(),
            attempts: Default::default(),
            hub: Arc::new(Hub::new(0, dir.path().join("ts"))),
            rec: Recorder::new(dir.path().join("rec")),
            data: dir.path().to_path_buf(),
            hdhr_udp: Default::default(),
            update: Default::default(),
            watch: Watchers::new(db),
            names: Default::default(),
        };
        (a, dir)
    }

    fn user(admin: bool, groups: &[&str]) -> User {
        User { id: 5, username: "u".into(), admin, hash: String::new(), api_token: String::new(), max_streams: 0, expires_at: None, groups: groups.iter().map(|g| g.to_string()).collect() }
    }

    #[test]
    fn group_filter_in_lists_and_outputs() {
        let (a, _d) = app();
        let acc = a.db.add_account("A", None, 0);
        a.db.sync_account(acc, &parse_m3u("#EXTM3U\n#EXTINF:-1 group-title=\"Cine\",Peli\nhttp://x/1\n#EXTINF:-1 group-title=\"Deportes\",Futbol\nhttp://x/2\n#EXTINF:-1,Suelto\nhttp://x/3\n"));
        let names = |u: Option<&User>, g: Option<&str>| -> Vec<String> { visible(&a, u, &g.map(str::to_string)).into_iter().map(|c| c.name).collect() };
        assert_eq!(names(None, None).len(), 3, "sin usuario (HDHomeRun sin cuenta) se ve todo");
        assert_eq!(names(Some(&user(false, &[])), None).len(), 3);
        assert_eq!(names(Some(&user(false, &["cine"])), None), ["Peli"]);
        assert_eq!(names(Some(&user(false, &["Cine", ""])), None), ["Peli", "Suelto"]);
        assert!(names(Some(&user(false, &["Cine"])), Some("Deportes")).is_empty(), "el filtro ?group= no amplía la lista permitida");
        assert_eq!(names(Some(&user(true, &["Cine"])), None).len(), 3, "el administrador ve todo");
        // el mismo criterio para el canal suelto (play, timeshift, catch-up, guía)
        let futbol = a.db.channels().into_iter().find(|c| c.name == "Futbol").unwrap();
        assert!(!chan_ok(&user(false, &["Cine"]), &futbol));
        assert!(chan_ok(&user(false, &["DEPORTES"]), &futbol));
    }

    #[test]
    fn recordings_follow_the_group_list() {
        let (a, _d) = app();
        let acc = a.db.add_account("A", None, 0);
        a.db.sync_account(acc, &parse_m3u("#EXTM3U\n#EXTINF:-1 group-title=\"Cine\",Peli\nhttp://x/1\n#EXTINF:-1 group-title=\"Deportes\",Futbol\nhttp://x/2\n"));
        let t = now();
        let ch = a.db.channels();
        let r = |c: &Chan| a.db.recording(a.db.add_recording(c, "x", t + 10, t + 100)).unwrap();
        let (r_cine, r_dep) = (r(&ch[0]), r(&ch[1]));
        let u = user(false, &["Cine"]);
        assert!(rec_ok(&a, &u, &r_cine) && !rec_ok(&a, &u, &r_dep));
        assert!(rec_ok(&a, &user(false, &[]), &r_dep) && rec_ok(&a, &user(true, &["Cine"]), &r_dep));
    }

    /// La lista exportada anuncia el catch-up apuntando a Jineterr (Kodi, TiviMate…), sin revelar la plantilla del operador.
    #[test]
    fn playlist_exports_catchup_pointing_at_jineterr() {
        let (a, _d) = app();
        let acc = a.db.add_account("A", None, 0);
        a.db.sync_account(acc, &parse_m3u("#EXTM3U\n#EXTINF:-1 catchup-source=\"http://operador/secreto?s={start_iso}\" catchup-days=\"180\",Con\nhttp://x/1\n#EXTINF:-1,Sin\nhttp://x/2\n"));
        let out = m3u_text(&a.db.channels(), &|c: &Chan| format!("http://h/stream/{}?token=T", c.id), &|c: &Chan| c.catchup_source.is_some().then(|| format!("http://h/catchup/{}?start={{utc}}&end={{utcend}}&token=T", c.id)));
        assert!(out.contains(r#" catchup="default" catchup-source="http://h/catchup/1?start={utc}&end={utcend}&token=T" catchup-days="7" "#), "{out}");
        assert!(!out.contains("operador") && out.matches("catchup-source").count() == 1, "{out}");
        // Lo que escribe se vuelve a leer igual, y la plantilla rellenada es una petición válida a /catchup.
        let back = parse_m3u(&out);
        assert_eq!((back[0].catchup_days, back[1].catchup.clone()), (Some(7), None));
        assert_eq!(jineterr::catchup::build_url(back[0].catchup.as_deref().unwrap(), 100, 200), "http://h/catchup/1?start=100&end=200&token=T");
        // La variante Xtream no los lleva: sus clientes usan `tv_archive`.
        assert!(!m3u_text(&a.db.channels(), &|_| String::new(), &|_| None).contains("catchup"));
    }

    #[test]
    fn recording_in_progress_reports_the_size_on_disk() {
        let (a, _d) = app();
        let acc = a.db.add_account("A", None, 0);
        a.db.sync_account(acc, &parse_m3u("#EXTM3U\n#EXTINF:-1,Uno\nhttp://x/1\n"));
        let t = now();
        let r = a.db.try_add_catchup_recording(&a.db.channels()[0], "x", t - 7200, t - 3600, t, "Uno").unwrap();
        assert_eq!(with_live_size(&a, r.clone()).size, 0, "aún sin archivo");
        std::fs::write(a.rec.dir.join(r.file.as_deref().unwrap()), [0u8; 4096]).unwrap();
        assert_eq!(with_live_size(&a, r.clone()).size, 4096);
        a.db.finish_recording(r.id, "done", None, 77, None);
        assert_eq!(with_live_size(&a, a.db.recording(r.id).unwrap()).size, 77, "terminada: lo guardado");
    }

    #[test]
    fn patch_body_and_limit_validation() {
        let p: UserPatch = serde_json::from_str(r#"{"max_streams":2}"#).unwrap();
        assert_eq!((p.max_streams, p.expires_at, p.groups), (Some(2), None, None), "ausente = no se toca");
        let p: UserPatch = serde_json::from_str(r#"{"expires_at":null,"groups":[]}"#).unwrap();
        assert_eq!((p.expires_at, p.groups), (Some(None), Some(vec![])), "null = quitar la caducidad");
        let p: UserPatch = serde_json::from_str(r#"{"expires_at":1234}"#).unwrap();
        assert_eq!(p.expires_at, Some(Some(1234)));
        assert!(check_limits(Some(-1), None).is_err() && check_limits(Some(1001), None).is_err());
        let (m, g) = check_limits(Some(3), Some(vec![" Cine ".into(), "cine".into(), "Otro".into()])).unwrap();
        assert_eq!((m, g), (Some(3), Some(vec!["Cine".to_string(), "Otro".to_string()])), "sin repetidos ni espacios");
        assert!(check_limits(None, Some(vec!["x".repeat(201)])).is_err());
    }

    #[test]
    fn expired_user_is_not_found_by_token() {
        let (a, _d) = app();
        let id = a.db.create_user("ana", "h", false, "tok-ana").unwrap();
        a.db.create_session(&auth::token_hash("ses-ana"), id, 3600);
        assert_eq!(lookup(&a, "tok-ana").map(|(u, v)| (u.username, v)), Some(("ana".to_string(), "token API")));
        assert_eq!(lookup(&a, "ses-ana").map(|(_, v)| v), Some("sesión web"));
        a.db.set_user_limits(id, None, Some(Some(now() - 1)), None);
        assert!(lookup(&a, "tok-ana").is_none() && lookup(&a, "ses-ana").is_none(), "caducada: ni sesión ni token");
        a.db.set_user_limits(id, None, Some(Some(now() + 3600)), None);
        assert!(lookup(&a, "tok-ana").is_some(), "con la caducidad en el futuro vuelve a entrar");
    }
}
