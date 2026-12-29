use crate::config::SURFACE;
use crate::error::ApiError;
use crate::state::{AppState, AuthContext};
use crate::util::now_secs;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::sync::Arc;

const CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; media-src 'self' blob:; font-src 'self' data:; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";

fn cookie_value(req: &Request<Body>, name: &str) -> Option<String> {
    let cookie = req.headers().get(header::COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        let mut kv = part.trim().splitn(2, '=');
        let k = kv.next()?.trim();
        let v = kv.next().unwrap_or("").trim();
        if k == name {
            return Some(v.to_string());
        }
    }
    None
}

fn query_api_key(req: &Request<Body>) -> String {
    if let Some(q) = req.uri().query() {
        for pair in q.split('&') {
            let mut kv = pair.splitn(2, '=');
            if kv.next() == Some("api_key") {
                let v = kv.next().unwrap_or("");
                return urlencoding::decode(v)
                    .map(|s| s.into_owned())
                    .unwrap_or_else(|_| v.to_string());
            }
        }
    }
    String::new()
}

pub async fn guard(
    State(state): State<Arc<AppState>>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let guarded = path.starts_with("/api/") || path == "/metrics";
    let mut identity = None;

    if guarded {
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        let has_party_header = req
            .headers()
            .get("X-Party-Key")
            .and_then(|v| v.to_str().ok())
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        let guest_party_read = method == Method::GET
            && parts.len() >= 3
            && parts[0] == "api"
            && parts[1] == "party"
            && parts[2] != "active"
            && parts[2] != "join"
            && (parts.len() == 3
                || (parts.len() == 4 && (parts[3] == "search" || parts[3] == "events")))
            && has_party_header;
        let guest_party_write = method == Method::POST
            && path.starts_with("/api/party/")
            && (path.ends_with("/suggest") || path.ends_with("/vote"))
            && has_party_header;
        let guest_party_audio = method == Method::GET
            && parts.len() == 4
            && parts[0] == "api"
            && parts[1] == "party"
            && parts[3] == "audio"
            && cookie_value(&req, &format!("party_audio_{}", parts[2])).is_some();
        let party_join = method == Method::POST && path == "/api/party/join";
        let bypass = guest_party_read || guest_party_write || guest_party_audio || party_join;

        if !bypass && (!state.config.api_key.is_empty() || state.keys.has_keys()) {
            let auth = req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let presented = if let Some(rest) = auth.strip_prefix("Bearer ") {
                rest.to_string()
            } else {
                query_api_key(&req)
            };
            match state.keys.resolve(&presented, &state.config.api_key) {
                None => {
                    let err = ApiError::new(
                        401,
                        "unauthorized",
                        "pass 'Authorization: Bearer <key>' (or ?api_key= for clients that cannot send headers)",
                    );
                    return stamp_security(err.into_response(), &path);
                }
                Some(id) => {
                    let (ok, retry) = state.limiter.check(&id);
                    if !ok {
                        let err = ApiError::new(
                            429,
                            "rate_limited",
                            format!(
                                "key {} hit its ceiling — retry after {retry}s",
                                id.describe()
                            ),
                        );
                        let mut resp = err.into_response();
                        resp.headers_mut().insert(
                            "Retry-After",
                            HeaderValue::from_str(&retry.to_string()).unwrap(),
                        );
                        return stamp_security(resp, &path);
                    }
                    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS)
                        && !id.can_write()
                    {
                        let err = ApiError::new(
                            403,
                            "insufficient_scope",
                            format!(
                                "key {} is read-only — mutations need a write key",
                                id.describe()
                            ),
                        );
                        return stamp_security(err.into_response(), &path);
                    }
                    identity = Some(id);
                }
            }
        }
    }

    req.extensions_mut().insert(AuthContext(identity.clone()));
    let response = next.run(req).await;

    if let (true, Some(id)) = (guarded, identity.as_ref()) {
        state.metrics.inc(
            "tonearm_api_requests_total",
            &[
                ("key", id.describe()),
                ("code", format!("{}xx", response.status().as_u16() / 100)),
            ],
            "API requests by key and status class",
        );
        if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
            let entry = json!({
                "ts": now_secs(), "key_id": id.key_id,
                "method": method.as_str(), "path": path,
                "status": response.status().as_u16()
            });
            {
                let mut ring = state.audit_ring.lock().unwrap();
                if ring.len() >= 1000 {
                    ring.pop_front();
                }
                ring.push_back(entry.clone());
            }
            if state.store.enabled {
                let _ = state.store.audit_append(
                    now_secs(),
                    &id.key_id,
                    method.as_str(),
                    &path,
                    response.status().as_u16() as i64,
                );
            }
        }
    }

    stamp_security(response, &path)
}

fn stamp_security(mut response: Response, path: &str) -> Response {
    let h = response.headers_mut();
    h.entry("X-Content-Type-Options")
        .or_insert(HeaderValue::from_static("nosniff"));
    h.entry("Referrer-Policy")
        .or_insert(HeaderValue::from_static("no-referrer"));
    h.entry("X-Frame-Options")
        .or_insert(HeaderValue::from_static("DENY"));
    if h.get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("text/html"))
        .unwrap_or(false)
    {
        h.entry(header::CONTENT_SECURITY_POLICY)
            .or_insert(HeaderValue::from_static(CSP));
    }
    if matches!(path, "/" | "/index.html" | "/sw.js" | "/build.json") {
        h.entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-cache"));
    }
    if path.starts_with("/api/") || path == "/health" {
        h.entry("X-Tonearm-Surface")
            .or_insert(HeaderValue::from_static(SURFACE));
    }
    response
}

pub async fn method_not_allowed() -> Response {
    ApiError::new(
        405,
        "method_not_allowed",
        "method not allowed for this route",
    )
    .into_response()
}

pub async fn not_found(uri: axum::http::Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") || path == "/metrics" {
        ApiError::new(404, "not_found", "no such resource or route").into_response()
    } else {
        (StatusCode::NOT_FOUND, "Not Found").into_response()
    }
}
