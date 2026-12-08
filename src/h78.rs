//! Rutas de H7 (gestión de canales a escala) y H8 (DVR). Todas son solo para administradores.
use super::{ApiErr, App, admin};
use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post, put},
};
use jineterr::{
    chanmgmt::{BulkBody, GroupRange, ImportRule, PreviewResult, RuleBody},
    db::{User, now},
    dvr::{DvrSettings, RecRule, RecRuleBody},
};
use serde::Deserialize;
use serde_json::{Value, json};

fn bad(e: String) -> ApiErr {
    (StatusCode::BAD_REQUEST, e)
}

fn gone(ok: bool) -> StatusCode {
    if ok { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND }
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/accounts/{id}/rules", get(list_rules).post(add_rule))
        .route("/api/accounts/{id}/rules/preview", get(preview_rules))
        .route("/api/accounts/{id}/rules/reorder", post(reorder_rules))
        .route("/api/import-rules/{id}", put(update_rule).delete(delete_rule))
        .route("/api/channels/bulk", post(bulk))
        .route("/api/groups/ranges", get(ranges).post(set_range))
        .route("/api/groups/renumber", post(renumber))
        .route("/api/dvr/settings", get(get_dvr).post(put_dvr))
        .route("/api/rec-rules", get(list_rec_rules).post(add_rec_rule))
        .route("/api/rec-rules/{id}", put(update_rec_rule).delete(delete_rec_rule))
}

// ---- H7: reglas de importación ----

async fn list_rules(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<Vec<ImportRule>>, ApiErr> {
    admin(&u)?;
    Ok(Json(a.db.import_rules(id)))
}

async fn add_rule(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<RuleBody>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    Ok(Json(json!({ "id": a.db.add_import_rule(id, &b).map_err(bad)? })))
}

async fn update_rule(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<RuleBody>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(gone(a.db.update_import_rule(id, &b).map_err(bad)?))
}

async fn delete_rule(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(gone(a.db.delete_import_rule(id)))
}

async fn reorder_rules(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(ids): Json<Vec<i64>>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    a.db.reorder_import_rules(id, &ids);
    Ok(StatusCode::NO_CONTENT)
}

async fn preview_rules(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<Json<PreviewResult>, ApiErr> {
    admin(&u)?;
    let db = a.db.clone();
    Ok(Json(tokio::task::spawn_blocking(move || db.preview_import_rules(id)).await.unwrap()))
}

// ---- H7: edición en bloque y numeración ----

async fn bulk(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<BulkBody>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    let db = a.db.clone();
    let n = tokio::task::spawn_blocking(move || db.bulk_edit(&b)).await.unwrap().map_err(|e| (if e.starts_with("No se renumera") { StatusCode::CONFLICT } else { StatusCode::BAD_REQUEST }, e))?;
    Ok(Json(json!({ "changed": n })))
}

async fn ranges(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<Vec<GroupRange>>, ApiErr> {
    admin(&u)?;
    Ok(Json(a.db.group_ranges()))
}

#[derive(Deserialize)]
struct RangeBody {
    group: String,
    /// `null` o ausente = quitar el rango.
    start: Option<i64>,
}

async fn set_range(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<RangeBody>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    a.db.set_group_range(&b.group, b.start.filter(|s| *s > 0)).map_err(bad)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct RenumberBody {
    /// Solo ese grupo; sin él, todos los que tienen número inicial.
    group: Option<String>,
}

async fn renumber(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<RenumberBody>) -> Result<Json<jineterr::chanmgmt::Renumbered>, ApiErr> {
    admin(&u)?;
    let db = a.db.clone();
    let r = tokio::task::spawn_blocking(move || db.renumber_groups(b.group.as_deref())).await.unwrap();
    r.map(Json).map_err(|e| (StatusCode::CONFLICT, e))
}

// ---- H8: DVR ----

/// Ajustes del DVR más el formato de las grabaciones (`format`: `mkv` o `ts`).
fn dvr_json(a: &App) -> Json<serde_json::Value> {
    let s = a.db.dvr_settings();
    Json(serde_json::json!({ "pad_before": s.pad_before, "pad_after": s.pad_after, "retention_days": s.retention_days, "format": a.db.rec_format() }))
}

async fn get_dvr(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    Ok(dvr_json(&a))
}

/// Cada campo es opcional: solo se cambian los que llegan.
#[derive(Deserialize)]
struct DvrBody {
    pad_before: Option<i64>,
    pad_after: Option<i64>,
    retention_days: Option<i64>,
    format: Option<String>,
}

async fn put_dvr(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<DvrBody>) -> Result<Json<serde_json::Value>, ApiErr> {
    admin(&u)?;
    let cur = a.db.dvr_settings();
    let s = DvrSettings { pad_before: b.pad_before.unwrap_or(cur.pad_before), pad_after: b.pad_after.unwrap_or(cur.pad_after), retention_days: b.retention_days.unwrap_or(cur.retention_days) };
    s.checked().map_err(bad)?;
    if let Some(f) = &b.format {
        a.db.set_rec_format(f).map_err(bad)?;
    }
    a.db.set_dvr_settings(&s).map_err(bad)?;
    Ok(dvr_json(&a))
}

async fn list_rec_rules(State(a): State<App>, Extension(u): Extension<User>) -> Result<Json<Vec<RecRule>>, ApiErr> {
    admin(&u)?;
    Ok(Json(a.db.rec_rules()))
}

/// Tras crear o cambiar una regla se busca ya en la guía, sin esperar a la siguiente pasada.
async fn scan_now(a: &App) -> usize {
    let db = a.db.clone();
    tokio::task::spawn_blocking(move || db.scan_rec_rules(now())).await.unwrap_or(0)
}

async fn add_rec_rule(State(a): State<App>, Extension(u): Extension<User>, Json(b): Json<RecRuleBody>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    let id = a.db.add_rec_rule(&b).map_err(bad)?;
    Ok(Json(json!({ "id": id, "created": scan_now(&a).await })))
}

async fn update_rec_rule(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>, Json(b): Json<RecRuleBody>) -> Result<Json<Value>, ApiErr> {
    admin(&u)?;
    if !a.db.update_rec_rule(id, &b).map_err(bad)? {
        return Err((StatusCode::NOT_FOUND, "regla no encontrada".into()));
    }
    Ok(Json(json!({ "created": scan_now(&a).await })))
}

async fn delete_rec_rule(State(a): State<App>, Extension(u): Extension<User>, Path(id): Path<i64>) -> Result<StatusCode, ApiErr> {
    admin(&u)?;
    Ok(gone(a.db.delete_rec_rule(id)))
}

/// Cada ~10 min: las reglas de grabación miran la guía de las próximas 48 h y la retención borra lo que caducó.
pub async fn dvr_loop(a: App) {
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    loop {
        let (db, rec) = (a.db.clone(), a.rec.clone());
        if let Err(e) = tokio::task::spawn_blocking(move || {
            let t = now();
            let created = db.scan_rec_rules(t);
            let deleted = jineterr::dvr::run_retention(&db, &rec, t);
            if created > 0 || deleted > 0 {
                eprintln!("[dvr] {created} grabaciones programadas por reglas, {deleted} borradas por retención");
            }
        })
        .await
        {
            // Un fallo (pánico incluido) en una pasada no mata el bucle.
            eprintln!("[dvr] pasada fallida, se sigue con la siguiente: {e}");
        }
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
    }
}
