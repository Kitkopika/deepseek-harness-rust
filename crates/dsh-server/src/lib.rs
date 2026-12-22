//! Rust HTTP/WebSocket compatibility server for the preserved DeepSeek Harness web client.

pub mod auth;
pub mod backend;
pub mod boot;
pub mod rpc;
pub mod streams;

pub use backend::{Backend, TurnRunner};
pub use dsh_core::{PromptImage, PromptInput};

use std::net::SocketAddr;
use std::sync::Arc;

use auth::AuthState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use dsh_core::{DshError, DshPaths, Result};
use tokio::sync::oneshot;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

#[derive(Clone)]
pub struct AppState {
    pub backend: Arc<Backend>,
    pub auth: AuthState,
    pub base_url: String,
    pub host_id: String,
}

pub struct ServerOptions {
    pub host: String,
    pub port: u16,
    pub home: DshPaths,
    pub profile: String,
    pub open_browser: bool,
    pub init_default_workspace: bool,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 3080,
            home: DshPaths::from_env(),
            profile: "desktop".into(),
            open_browser: false,
            init_default_workspace: true,
        }
    }
}

pub struct RunningServer {
    pub base_url: String,
    pub token: String,
    pub login_url: String,
    pub addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    pub fn login_url_with_token(&self) -> String {
        self.login_url.clone()
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}

pub fn build_router(state: AppState) -> Router {
    let auth_state = state.auth.clone();
    Router::new()
        .route("/api/remote.mux", get(streams::ws_handler))
        .route("/api/{*endpoint}", post(rpc::rpc_post))
        .route("/open-in-app/apps", get(open_in_app_apps))
        .fallback(static_fallback)
        .layer(middleware::from_fn_with_state(
            auth_state,
            auth::auth_middleware,
        ))
        .layer(CompressionLayer::new().gzip(true))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn open_in_app_apps() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({"apps": []}))
}

async fn static_fallback(State(state): State<AppState>, method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if method == Method::POST
        || method == Method::PUT
        || method == Method::DELETE
        || method == Method::PATCH
    {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    if path == "/" || path == "/index.html" {
        let html = boot::render_index();
        return html_response(
            &method,
            html.into_bytes(),
            "text/html; charset=utf-8",
            false,
        );
    }
    if path.starts_with("/plugins/") {
        let decoded_path = boot::percent_decode(path);
        let resource = if path == "/plugins/" {
            let query = uri.query().unwrap_or_default();
            format!("plugins/?{query}")
        } else {
            decoded_path.clone()
        };
        if let Some(bytes) = boot::plugin_resource(&resource) {
            let mime = if path == "/plugins/" {
                "text/javascript; charset=utf-8"
            } else {
                boot::mime_for(path)
            };
            return html_response(&method, bytes, mime, true);
        }
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let decoded_path = boot::percent_decode(path);
    let rel = decoded_path.trim_start_matches('/');
    if let Some(bytes) = boot::embedded_file(&format!("shell/{rel}")) {
        let mime = boot::mime_for(rel);
        return html_response(&method, bytes.to_vec(), mime, false);
    }
    let _ = &state;
    (StatusCode::NOT_FOUND, "not found").into_response()
}

fn html_response(method: &Method, bytes: Vec<u8>, mime: &'static str, immutable: bool) -> Response {
    let cache = if immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, cache)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    builder
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn run_server(options: ServerOptions) -> Result<RunningServer> {
    let backend = Arc::new(Backend::new(options.home, options.profile)?);
    if options.init_default_workspace {
        let _ = backend.ensure_default_workspace();
    }
    serve_backend(backend, &options.host, options.port).await
}

pub async fn serve_backend(backend: Arc<Backend>, host: &str, port: u16) -> Result<RunningServer> {
    let auth = AuthState::new();
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .map_err(|e| DshError::Config(format!("bind {host}:{port}: {e}")))?;
    let addr = listener.local_addr()?;
    let display_host = if addr.ip().is_loopback() {
        "127.0.0.1"
    } else {
        host
    };
    let base_url = format!("http://{display_host}:{}", addr.port());
    let login_url = format!("{base_url}/?token={}", auth.token);
    let state = AppState {
        backend,
        auth,
        base_url: base_url.clone(),
        host_id: uuid::Uuid::new_v4().to_string(),
    };
    let router = build_router(state);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let server = axum::serve(listener, router).with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        });
        if let Err(err) = server.await {
            tracing::error!(error = %err, "HTTP server stopped with an error");
        }
    });
    Ok(RunningServer {
        base_url,
        token: String::new(),
        login_url,
        addr,
        shutdown: Some(shutdown_tx),
        task,
    })
    .map(|mut running| {
        // Preserve the token separately without exposing it through logs.
        if let Some(token) = running.login_url.split("token=").nth(1) {
            running.token = token.to_owned();
        }
        running
    })
}

pub fn open_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

pub fn header_cookie_present(headers: &HeaderMap) -> bool {
    headers.contains_key(header::COOKIE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_state() -> (AppState, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let backend =
            Arc::new(Backend::new(DshPaths::new(dir.path().join("home")), "desktop").unwrap());
        let auth = AuthState::new();
        let state = AppState {
            backend,
            auth,
            base_url: "http://127.0.0.1:3080".into(),
            host_id: "host-test".into(),
        };
        (state, dir)
    }

    async fn body_string(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).to_string()
    }

    #[tokio::test]
    async fn auth_index_and_boot_injection() {
        let (state, _dir) = test_state();
        let auth = state.auth.clone();
        let app = build_router(state);
        let unauth = app
            .clone()
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let exchange = app
            .clone()
            .oneshot(
                Request::get(format!("/?token={}", auth.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(exchange.status(), StatusCode::SEE_OTHER);
        assert!(exchange.headers().get(header::SET_COOKIE).is_some());
        let index = app
            .clone()
            .oneshot(
                Request::get("/")
                    .header(
                        header::COOKIE,
                        format!("{}={}", auth.cookie_name, auth.cookie_value),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(index.status(), StatusCode::OK);
        let html = body_string(index).await;
        assert!(html.contains("__DSH_BOOT__"));
        assert!(html.contains("<base href=\"./\">"));
    }

    #[tokio::test]
    async fn rpc_envelope_and_plugin_combo() {
        let (state, _dir) = test_state();
        let auth = state.auth.clone();
        let app = build_router(state);
        let cookie = format!("{}={}", auth.cookie_name, auth.cookie_value);
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/session/list")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie)
                    .body(Body::from(
                        r#"{"type":"client-request","rpcId":"r1","method":"session/list","payload":{"args":{"_request":{}}}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_string(response).await;
        assert!(body.contains(r#""ok":true"#), "{body}");
        assert!(body.contains(r#""items":[]"#), "{body}");

        let bootstrap = boot::graph()
            .batches
            .iter()
            .find(|b| b.phase == "bootstrap")
            .unwrap();
        let url = format!("/{}", bootstrap.url);
        let plugin = app
            .oneshot(Request::get(&url).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(plugin.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(plugin.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(bytes.len() > 1000);
    }
}
