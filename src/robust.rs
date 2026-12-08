//! Robustez (H12): un pánico en un manejador es una respuesta 500, y un bucle de fondo sobrevive a un fallo en una pasada.
use axum::{
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use std::{future::Future, panic::AssertUnwindSafe, time::Duration};

/// Texto de un pánico capturado.
fn panic_msg(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "pánico sin mensaje".to_string()
    }
}

/// Capa para axum (`middleware::from_fn`): si un manejador entra en pánico, responde 500 «error interno» y lo
/// registra una vez con el método y la ruta (sin la query, que puede llevar el token). El cerrojo de la base de
/// datos se recupera solo si quedó envenenado (`Db::conn`), así que la siguiente petición sigue funcionando.
pub async fn catch_panic(req: Request, next: Next) -> Response {
    let route = format!("{} {}", req.method(), req.uri().path());
    match AssertUnwindSafe(next.run(req)).catch_unwind().await {
        Ok(r) => r,
        Err(p) => {
            eprintln!("[pánico] {route}: {}", panic_msg(&*p));
            (StatusCode::INTERNAL_SERVER_ERROR, "error interno").into_response()
        }
    }
}

/// Ejecuta una pasada de un bucle de fondo; si entra en pánico lo registra y devuelve `false` para que el bucle siga.
pub async fn guard<F: Future<Output = ()>>(name: &str, f: F) -> bool {
    match AssertUnwindSafe(f).catch_unwind().await {
        Ok(()) => true,
        Err(p) => {
            eprintln!("[{name}] pánico en una pasada, se sigue con la siguiente: {}", panic_msg(&*p));
            false
        }
    }
}

/// Para tareas que son un bucle entero (descubrimiento UDP/SSDP): si entran en pánico se reinician a los 5 s;
/// si terminan con normalidad (p. ej. no se pudo abrir el puerto) no se repiten.
pub async fn supervise<F, Fut>(name: &'static str, make: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    supervise_after(name, Duration::from_secs(5), make).await
}

async fn supervise_after<F, Fut>(name: &'static str, delay: Duration, mut make: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    while !guard(name, make()).await {
        tokio::time::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use axum::{Router, extract::State, middleware, routing::get};
    use std::sync::Arc;

    async fn boom() -> &'static str {
        panic!("fallo simulado")
    }

    /// Un pánico con el cerrojo de la base de datos tomado, como un `.unwrap()` de rusqlite a mitad de consulta.
    async fn poison(State(db): State<Arc<Db>>) -> &'static str {
        let _g = db.0.lock().unwrap();
        panic!("fallo simulado con la base de datos tomada")
    }

    async fn count(State(db): State<Arc<Db>>) -> String {
        db.user_count().to_string()
    }

    async fn ok() -> &'static str {
        "bien"
    }

    async fn get_text(c: &reqwest::Client, url: String) -> (u16, String) {
        let r = c.get(url).send().await.unwrap();
        let status = r.status().as_u16();
        (status, String::from_utf8_lossy(&r.bytes().await.unwrap()).into_owned())
    }

    #[tokio::test]
    async fn panicking_handler_gives_500_and_server_keeps_serving() {
        let db = Arc::new(Db::open(std::path::Path::new(":memory:")).unwrap());
        let app = Router::new()
            .route("/boom", get(boom))
            .route("/poison", get(poison))
            .route("/count", get(count))
            .route("/ok", get(ok))
            .with_state(db.clone())
            .layer(middleware::from_fn(catch_panic));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let c = reqwest::Client::new();
        let u = |p: &str| format!("http://{addr}{p}");

        assert_eq!(get_text(&c, u("/ok")).await, (200, "bien".to_string()));
        assert_eq!(get_text(&c, u("/boom")).await, (500, "error interno".to_string()));
        assert_eq!(get_text(&c, u("/ok")).await, (200, "bien".to_string()), "el servidor sigue atendiendo");
        // Varios pánicos seguidos tampoco lo tumban.
        for _ in 0..3 {
            assert_eq!(get_text(&c, u("/boom")).await.0, 500);
        }
        // Un pánico con la base de datos tomada: 500 y la siguiente petición vuelve a poder usarla.
        assert_eq!(get_text(&c, u("/poison")).await, (500, "error interno".to_string()));
        assert!(db.0.is_poisoned());
        assert_eq!(get_text(&c, u("/count")).await, (200, "0".to_string()));
    }

    #[tokio::test]
    async fn guard_reports_panics_and_supervise_restarts() {
        assert!(guard("prueba", async {}).await);
        assert!(!guard("prueba", async { panic!("fallo simulado") }).await);
        // La primera vuelta entra en pánico y la segunda termina bien: se reinicia una sola vez.
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n2 = n.clone();
        supervise_after("prueba", Duration::from_millis(10), move || {
            let n = n2.clone();
            async move {
                if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    panic!("fallo simulado");
                }
            }
        })
        .await;
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
