use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rand::distributions::Alphanumeric;
use rand::Rng;

#[derive(Clone)]
pub struct AuthState {
    pub token: String,
    pub cookie_name: String,
    pub cookie_value: String,
}

impl AuthState {
    pub fn new() -> Self {
        let token: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(48)
            .map(char::from)
            .collect();
        let cookie_value: String = rand::thread_rng()
            .sample_iter(&Alphanumeric)
            .take(48)
            .map(char::from)
            .collect();
        Self {
            token,
            cookie_name: "dsh-auth".into(),
            cookie_value,
        }
    }

    pub fn cookie_header(&self) -> String {
        format!(
            "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=2592000",
            self.cookie_name, self.cookie_value
        )
    }

    pub fn has_valid_cookie(&self, headers: &HeaderMap) -> bool {
        let Some(cookies) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        cookies.split(';').any(|part| {
            let part = part.trim();
            part.strip_prefix(&format!("{}=", self.cookie_name))
                .map(|value| value == self.cookie_value)
                .unwrap_or(false)
        })
    }

    pub fn has_valid_bearer(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|v| v == self.token)
            .unwrap_or(false)
            || headers
                .get("x-dsh-token")
                .and_then(|v| v.to_str().ok())
                .map(|v| v == self.token)
                .unwrap_or(false)
    }

    pub fn is_authorized(&self, headers: &HeaderMap) -> bool {
        self.has_valid_cookie(headers) || self.has_valid_bearer(headers)
    }
}

impl Default for AuthState {
    fn default() -> Self {
        Self::new()
    }
}

/// Gate `/api` and the rendered index. Static assets remain anonymous, matching upstream.
pub async fn auth_middleware(
    State(auth): State<AuthState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let query = request.uri().query().unwrap_or_default().to_owned();

    if path == "/api" || path.starts_with("/api/") || path.starts_with("/open-in-app/") {
        if auth.is_authorized(request.headers()) {
            return next.run(request).await;
        }
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    if path == "/" || path == "/index.html" {
        let token_ok = query.split('&').any(|pair| {
            let mut it = pair.splitn(2, '=');
            it.next() == Some("token") && it.next().map(|v| v == auth.token).unwrap_or(false)
        });
        if token_ok {
            let mut response = Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(header::LOCATION, "./")
                .header(header::SET_COOKIE, auth.cookie_header())
                .header(header::CACHE_CONTROL, "no-store")
                .body(Body::empty())
                .expect("valid redirect");
            let _ = &mut response;
            return response;
        }
        if auth.is_authorized(request.headers()) {
            return next.run(request).await;
        }
        return (
            StatusCode::UNAUTHORIZED,
            [(header::CACHE_CONTROL, "no-store")],
            "unauthorized",
        )
            .into_response();
    }

    if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
        return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
    }
    next.run(request).await
}
