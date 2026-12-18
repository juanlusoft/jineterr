//! Rutas de H3: compatibilidad con Xtream Codes (solo TV en directo), para que TiviMate, IPTV Smarters y
//! similares entren con la dirección del servidor, el usuario y la contraseña de Jineterr.
//! La lógica pura (JSON, categorías, caché de credenciales) está en `jineterr::xtream`.
use super::{ApiErr, App, AuthVia, CatchQ, PlQ, admin, base_url, catchup, chan_ok, fetch_limited, host_of, is_https, m3u_text, play, visible, who_of, xmltv};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Extension, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use jineterr::{
    db::{Chan, User, now},
    stream,
    xtream::{self, AuthErr, Categories, CredCache},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::LazyLock};

/// Credenciales ya verificadas (ver `xtream::CredCache`).
static CACHE: LazyLock<CredCache> = LazyLock::new(CredCache::default);

/// Etiqueta con la que aparecen estas sesiones en las estadísticas.
const VIA: AuthVia = AuthVia("Xtream");

/// Todo el protocolo está apagado salvo que el administrador lo active (lleva la contraseña en las URL).
fn enabled(a: &App) -> bool {
    a.db.get_setting("xtream_enabled").as_deref() == Some("1")
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

const R_LIVE: &str = "/live/{user}/{pass}/{file}";
// El primer parámetro se llama `id` como en `/timeshift/{id}` para no mezclar nombres en el mismo nivel.
const R_TIMESHIFT: &str = "/timeshift/{id}/{pass}/{dur}/{start}/{file}";

/// Rutas públicas del protocolo (sin la sesión de la interfaz: la autenticación va en la propia URL).
pub fn routes() -> Router<App> {
    Router::new()
        .route("/player_api.php", get(player_api))
        .route("/get.php", get(get_php))
        .route("/xmltv.php", get(xmltv_php))
        .route(R_LIVE, get(live))
        .route(R_TIMESHIFT, get(timeshift))
}

/// Rutas de la interfaz (detrás del login normal).
pub fn api_routes() -> Router<App> {
    Router::new().route("/api/xtream", get(get_xtream).post(put_xtream)).route("/api/xtream/probe", post(probe))
}

/// Verifica usuario y contraseña de la URL. El argon2 de un fallo de caché va en un hilo aparte.
async fn gate(a: &App, peer: SocketAddr, user: &str, pass: &str) -> Result<User, AuthErr> {
    let (db, attempts, ip, u, p) = (a.db.clone(), a.attempts.clone(), peer.ip().to_string(), user.to_string(), pass.to_string());
    let r = tokio::task::spawn_blocking(move || xtream::authenticate(&db, &CACHE, &attempts, &ip, &u, &p, now())).await.unwrap_or(Err(AuthErr::Invalid));
    // Caducada se trata como credenciales incorrectas (misma respuesta y misma espera).
    let r = match r {
        Err(AuthErr::Expired(_)) => Err(AuthErr::Invalid),
        r => r,
    };
    // Como en el login: los fallos se frenan un poco.
    if matches!(r, Err(AuthErr::Invalid)) {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    }
    r
}

/// Respuesta de rechazo de las rutas que no son JSON (listas, guía, streams).
fn refuse(e: AuthErr) -> Response {
    let r = match e {
        // Caducada = misma respuesta que una contraseña equivocada: no se confirma que la contraseña era buena.
        AuthErr::Invalid | AuthErr::Expired(_) => (StatusCode::UNAUTHORIZED, "usuario o contraseña incorrectos"),
        AuthErr::Blocked => (StatusCode::TOO_MANY_REQUESTS, "demasiados intentos, espera unos minutos"),
    };
    r.into_response()
}

#[derive(Deserialize, Default)]
struct XQ {
    username: Option<String>,
    password: Option<String>,
    action: Option<String>,
    category_id: Option<String>,
    stream_id: Option<String>,
    limit: Option<String>,
}

// ---- player_api.php ----

async fn player_api(State(a): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Query(q): Query<XQ>) -> Response {
    if !enabled(&a) {
        return not_found();
    }
    let pass = q.password.clone().unwrap_or_default();
    let u = match gate(&a, peer, q.username.as_deref().unwrap_or(""), &pass).await {
        Ok(u) => u,
        Err(AuthErr::Invalid | AuthErr::Expired(_)) => return Json(xtream::auth_fail_json()).into_response(),
        Err(e @ AuthErr::Blocked) => return refuse(e),
    };
    let at = now();
    let v: Value = match q.action.as_deref().unwrap_or("") {
        "" => xtream::user_info_json(&u, &pass, a.watch.open_for(u.id), &host_of(&h), is_https(&h), at),
        "get_live_categories" => {
            let all = a.db.channels();
            let cats = Categories::build(all.iter().map(|c| c.group.as_str()));
            xtream::live_categories(&cats, &all, &u)
        }
        "get_live_streams" => {
            let all = a.db.channels();
            let cats = Categories::build(all.iter().map(|c| c.group.as_str()));
            let cat = q.category_id.as_deref().filter(|c| !c.trim().is_empty());
            xtream::live_streams(&all, &u, &cats, cat)
        }
        "get_short_epg" => epg_action(&a, &u, &q, at, true),
        "get_simple_data_table" => epg_action(&a, &u, &q, at, false),
        // Sin VOD ni series: listas vacías (y para cualquier otra acción, lo mismo).
        _ => json!([]),
    };
    Json(v).into_response()
}

/// `get_short_epg` (los próximos, con `limit`) y `get_simple_data_table` (de 6 h atrás a 48 h adelante).
fn epg_action(a: &App, u: &User, q: &XQ, at: i64, short: bool) -> Value {
    let empty = || json!({ "epg_listings": [] });
    let Some(ch) = q.stream_id.as_deref().and_then(|s| s.trim().parse::<i64>().ok()).and_then(|id| a.db.channel(id)).filter(|c| c.enabled && chan_ok(u, c)) else {
        return empty();
    };
    let Some(key) = ch.epg_key().map(str::to_string) else {
        return empty();
    };
    let (from, to, limit) = if short {
        (at, at + 86400, q.limit.as_deref().and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(4).clamp(1, 100))
    } else {
        (at - 6 * 3600, at + 48 * 3600, 400)
    };
    let progs = a.db.programmes_for(&key, from, to);
    xtream::epg_listings(&progs, &xtream::epg_channel_id(&ch), at, ch.has_catchup, limit)
}

// ---- get.php y xmltv.php ----

async fn get_php(State(a): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Query(q): Query<XQ>) -> Response {
    if !enabled(&a) {
        return not_found();
    }
    let pass = q.password.clone().unwrap_or_default();
    let u = match gate(&a, peer, q.username.as_deref().unwrap_or(""), &pass).await {
        Ok(u) => u,
        Err(e) => return refuse(e),
    };
    // La misma lista que `/playlist.m3u`, con las URL de stream en forma Xtream (siempre `.ts`, sea cual sea `output`).
    let base = base_url(&h);
    let text = m3u_text(&visible(&a, Some(&u), &None), &|c: &Chan| xtream::stream_url(&base, &u.username, &pass, c.id), &|_| None);
    ([(header::CONTENT_TYPE, "audio/x-mpegurl")], text).into_response()
}

async fn xmltv_php(State(a): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, Query(q): Query<XQ>) -> Response {
    if !enabled(&a) {
        return not_found();
    }
    let u = match gate(&a, peer, q.username.as_deref().unwrap_or(""), q.password.as_deref().unwrap_or("")).await {
        Ok(u) => u,
        Err(e) => return refuse(e),
    };
    xmltv(State(a), Extension(u), Query(PlQ { group: None, ids: None, past: None })).await.into_response()
}

// ---- streams ----

/// `/live/{usuario}/{contraseña}/{id}.ts` (o `{id}` sin extensión): como `/stream/{id}` con el usuario de la URL.
async fn live(State(a): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Path((user, pass, file)): Path<(String, String, String)>) -> Response {
    if !enabled(&a) {
        return not_found();
    }
    let Some(id) = xtream::parse_stream_file(&file) else {
        return not_found();
    };
    let u = match gate(&a, peer, &user, &pass).await {
        Ok(u) => u,
        Err(e) => return refuse(e),
    };
    play(State(a), Extension(u), Extension(VIA), ConnectInfo(peer), h, Path(id), stream::Format::Ts).await
}

/// `/timeshift/{usuario}/{contraseña}/{minutos}/{YYYY-MM-DD:HH-MM}/{id}.ts`: catch-up de `minutos` desde esa hora (UTC).
async fn timeshift(State(a): State<App>, ConnectInfo(peer): ConnectInfo<SocketAddr>, h: HeaderMap, Path((user, pass, dur, start, file)): Path<(String, String, String, String, String)>) -> Response {
    if !enabled(&a) {
        return not_found();
    }
    let Some(id) = xtream::parse_stream_file(&file) else {
        return not_found();
    };
    let (Some(start), Some(mins)) = (xtream::parse_start(&start), dur.trim().parse::<i64>().ok().filter(|m| (1..=360).contains(m))) else {
        return (StatusCode::BAD_REQUEST, "inicio o duración no válidos").into_response();
    };
    let u = match gate(&a, peer, &user, &pass).await {
        Ok(u) => u,
        Err(e) => return refuse(e),
    };
    let who = who_of(&u, VIA, peer, &h);
    catchup(&a, &u, who, id, CatchQ { start, end: start + mins * 60, offset: None }, stream::Format::Ts).await
}

// ---- ajustes y entrada (interfaz) ----

/// Estado para la interfaz: cualquier usuario ve los datos de conexión; solo el administrador los cambia.
async fn get_xtream(State(a): State<App>, Extension(u): Extension<User>, h: HeaderMap) -> Json<Value> {
    Json(json!({ "enabled": enabled(&a), "server": base_url(&h), "username": u.username, "formats": ["ts"] }))
}

#[derive(Deserialize)]
struct XBody {
    enabled: bool,
}

async fn put_xtream(State(a): State<App>, Extension(u): Extension<User>, h: HeaderMap, Json(b): Json<XBody>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    a.db.set_setting("xtream_enabled", if b.enabled { "1" } else { "0" });
    CACHE.clear();
    Ok(get_xtream(State(a), Extension(u), h).await)
}

#[derive(Deserialize)]
struct ProbeBody {
    server: String,
    username: String,
    password: String,
}

/// Prepara una cuenta de entrada Xtream: construye las direcciones del proveedor y, si su `player_api.php`
/// responde, devuelve las conexiones que concede. Si no responde, las direcciones valen igual.
async fn probe(Extension(u): Extension<User>, Json(b): Json<ProbeBody>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    let urls = xtream::provider_urls(&b.server, &b.username, &b.password).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let info = match fetch_limited(stream::client_ua(None), &urls.api, 1 << 20).await {
        Ok(raw) => xtream::parse_provider_info(&raw),
        Err(_) => None,
    };
    if info.as_ref().is_some_and(|i| i.auth == Some(false)) {
        return Err((StatusCode::BAD_REQUEST, "el proveedor rechaza ese usuario o esa contraseña".into()));
    }
    Ok(Json(json!({
        "m3u_url": urls.m3u,
        "xmltv_url": urls.xmltv,
        "reachable": info.is_some(),
        "max_connections": info.as_ref().and_then(|i| i.max_connections),
        "status": info.as_ref().and_then(|i| i.status.clone()),
        "exp_date": info.as_ref().and_then(|i| i.exp_date),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    /// Las rutas reales conviven con las que ya existían (si chocaran, `route` o `merge` entran en pánico).
    fn existing() -> Router<App> {
        Router::new()
            .route("/timeshift/{id}", get(|| async { "ts" }))
            .route("/timeshift/{id}/play", get(|| async { "ts-play" }))
            .route("/catchup/{id}", get(|| async { "cu" }))
            .route("/catchup/{id}/play", get(|| async { "cu-play" }))
            .route("/hdhr/{token}/{file}", get(|| async { "hd" }))
            .route("/xmltv.xml", get(|| async { "xml" }))
            .route("/stream/{id}", get(|| async { "st" }))
    }

    #[test]
    fn real_routes_coexist_with_existing_ones() {
        let _ = routes().merge(existing().route("/api/xtream/otra", get(|| async { "x" })));
        let _ = Router::<App>::new().merge(api_routes()).merge(routes()).merge(Router::new().route("/timeshift/{id}", get(|| async { "ts" })).route("/timeshift/{id}/play", get(|| async { "ts-play" })));
    }

    async fn get_body(r: &Router, uri: &str) -> (StatusCode, String) {
        let resp = r.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap()).await.unwrap();
        let st = resp.status();
        let b = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        (st, String::from_utf8_lossy(&b).into_owned())
    }

    #[tokio::test]
    async fn route_patterns_dispatch_without_colliding() {
        let r: Router = Router::new()
            .route("/timeshift/{id}", get(|| async { "ts" }))
            .route("/timeshift/{id}/play", get(|| async { "ts-play" }))
            .route(R_TIMESHIFT, get(|Path((u, p, d, s, f)): Path<(String, String, String, String, String)>| async move { format!("xt-timeshift {u} {p} {d} {s} {f}") }))
            .route(R_LIVE, get(|Path((u, p, f)): Path<(String, String, String)>| async move { format!("xt-live {u}|{p}|{f}") }));
        assert_eq!(get_body(&r, "/timeshift/5").await.1, "ts");
        assert_eq!(get_body(&r, "/timeshift/5/play").await.1, "ts-play");
        assert_eq!(get_body(&r, "/timeshift/ana/clave/60/2026-12-07:09-30/12.ts").await.1, "xt-timeshift ana clave 60 2026-12-07:09-30 12.ts");
        assert_eq!(get_body(&r, "/live/ana/clave/12.ts").await.1, "xt-live ana|clave|12.ts");
        assert_eq!(get_body(&r, "/live/ana/12.ts").await.0, StatusCode::NOT_FOUND);
        // la URL que genera la lista M3U se descompone en lo mismo que se codificó, sea cual sea la contraseña
        for pass in ["p@ss/w d", "a%20b", "ñ?#&=+:", "100%"] {
            let url = xtream::stream_url("", "ana", pass, 12);
            let (st, body) = get_body(&r, &url).await;
            assert_eq!((st, body), (StatusCode::OK, format!("xt-live ana|{pass}|12.ts")), "{url}");
        }
        let id = xtream::parse_stream_file("12.ts");
        assert_eq!(id, Some(12));
    }
}
