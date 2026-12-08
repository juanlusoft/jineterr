//! Rutas de H10b: webhooks de eventos. Todas son solo para administradores (las URL pueden llevar un token).
use super::{ApiErr, App, admin, dbe};
use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use jineterr::{db::User, webhooks};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/webhooks", get(list).post(add))
        .route("/api/webhooks/{id}", put(update).delete(remove))
        .route("/api/webhooks/{id}/test", post(test))
}

fn bad(e: String) -> ApiErr {
    (StatusCode::BAD_REQUEST, e)
}

fn not_found() -> ApiErr {
    (StatusCode::NOT_FOUND, "webhook no encontrado".to_string())
}

/// Webhooks (sin secretos), los eventos disponibles y cuántos eventos se han descartado por cola llena.
async fn list(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    let hooks: Vec<_> = a.db.list_webhooks().map_err(dbe)?.iter().map(|h| h.out()).collect();
    Ok(Json(json!({ "webhooks": hooks, "events": webhooks::EVENTS, "dropped": webhooks::dropped() })))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct NewHook {
    name: String,
    url: String,
    /// Vacío o ausente = sin firma.
    #[serde(default)]
    secret: String,
    events: Vec<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

async fn add(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<NewHook>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    let name = webhooks::check_name(&b.name).map_err(bad)?;
    let url = webhooks::validate_url(&b.url).map_err(bad)?;
    let secret = webhooks::check_secret(&b.secret).map_err(bad)?;
    let events = webhooks::parse_events(&b.events).map_err(bad)?;
    if a.db.list_webhooks().map_err(dbe)?.len() >= webhooks::MAX_HOOKS {
        return Err((StatusCode::CONFLICT, format!("máximo {} webhooks", webhooks::MAX_HOOKS)));
    }
    let id = a.db.add_webhook(&name, &url, secret.as_deref(), &events, b.enabled).map_err(dbe)?;
    Ok(Json(json!({ "id": id })))
}

/// Cada campo es opcional. `secret` ausente = se conserva; vacío = se quita la firma.
#[derive(Deserialize)]
struct HookPatch {
    name: Option<String>,
    url: Option<String>,
    secret: Option<String>,
    events: Option<Vec<String>>,
    enabled: Option<bool>,
}

async fn update(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<HookPatch>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    let name = b.name.as_deref().map(webhooks::check_name).transpose().map_err(bad)?;
    let url = b.url.as_deref().map(webhooks::validate_url).transpose().map_err(bad)?;
    let secret = b.secret.as_deref().map(webhooks::check_secret).transpose().map_err(bad)?;
    let events = b.events.as_deref().map(webhooks::parse_events).transpose().map_err(bad)?;
    let found = a.db.update_webhook(id, name.as_deref(), url.as_deref(), secret.as_ref().map(|s| s.as_deref()), events.as_deref(), b.enabled).map_err(dbe)?;
    if found { Ok(StatusCode::NO_CONTENT) } else { Err(not_found()) }
}

async fn remove(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    if a.db.delete_webhook(id).map_err(dbe)? { Ok(StatusCode::NO_CONTENT) } else { Err(not_found()) }
}

/// Envía un evento `test` a este webhook (un solo intento) y devuelve cómo ha ido.
async fn test(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    let h = a.db.webhook(id).map_err(dbe)?.ok_or_else(not_found)?;
    let r = webhooks::send_test(&a.db, &h).await;
    Ok(Json(json!({ "ok": r.ok(), "status": r.status, "error": r.error })))
}
