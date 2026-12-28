use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub hint: String,
}

impl ApiError {
    pub fn new(status: u16, code: &str, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        Self {
            status,
            code: code.to_string(),
            hint: if hint.is_empty() {
                default_hint(status).to_string()
            } else {
                hint
            },
        }
    }

    pub fn bad_request(hint: impl Into<String>) -> Self {
        Self::new(400, "bad_request", hint)
    }

    pub fn not_found(hint: impl Into<String>) -> Self {
        Self::new(404, "not_found", hint)
    }

    pub fn unauthorized(hint: impl Into<String>) -> Self {
        Self::new(401, "unauthorized", hint)
    }

    pub fn disabled(code: &str, hint: impl Into<String>) -> Self {
        Self::new(501, code, hint)
    }

    pub fn internal(hint: impl Into<String>) -> Self {
        Self::new(500, "internal_error", hint)
    }

    pub fn envelope(&self) -> Value {
        json!({"error": {"code": self.code, "hint": self.hint}})
    }
}

pub fn default_hint(status: u16) -> &'static str {
    match status {
        400 => "check the parameters — the hint names the problem when known",
        401 => "pass 'Authorization: Bearer <key>' (or ?api_key= for clients that cannot send headers)",
        404 => "no such resource or route",
        429 => "slow down — retry after the delay stated in Retry-After",
        500 => "something broke server-side — check the server log",
        501 => "this surface is disabled — the detail names the env flag to set",
        502 => "the renderer (your Chrome tab) is busy or stalled — it usually recovers on its own within ~60s; retry shortly",
        503 => "the renderer is degraded — /health carries the watchdog detail",
        _ => "",
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.hint)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut resp = (status, Json(self.envelope())).into_response();
        if self.status == 429 {
            resp.headers_mut()
                .insert("Retry-After", "60".parse().unwrap());
        }
        resp
    }
}

pub fn browser_error(err: &str) -> ApiError {
    if err.contains("HTTP 429") {
        return ApiError::new(429, "rate_limited", err);
    }
    if err.contains("Invalid authentication") {
        return ApiError::new(
            502,
            "session_expired",
            "your Apple session died — run `tonearm login`, then restart",
        );
    }
    ApiError::new(502, "renderer_unavailable", err)
}

pub fn error_from_status(status: u16, hint: &str) -> ApiError {
    let code = match status {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        429 => "rate_limited",
        500 => "internal_error",
        501 => "disabled",
        502 => "renderer_unavailable",
        503 => "degraded",
        _ => "error",
    };
    ApiError::new(status, code, hint)
}
