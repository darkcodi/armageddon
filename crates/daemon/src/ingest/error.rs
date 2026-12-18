//! Every refusal carries SPEC §16.1's body: ours, and the ones axum and hyper make, which
//! [`error_bodies`] rewrites.

use armageddon_core::token::mask_all;
use armageddon_proto::{ErrorBody, ErrorCode, ErrorDetail, ItemError, Problem};
use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// How long a disabled bridge is told to wait (SPEC §7.1).
pub const DISABLED_RETRY_AFTER: u32 = 60;

/// A refusal: SPEC §16.1's body and its status.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub detail: Box<ErrorDetail>,
    pub status: StatusCode,
    pub retry_after: Option<u32>,
}

impl ApiError {
    /// A refusal with `code`'s own status (SPEC §16.2).
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let status = code
            .http_status()
            .and_then(|s| StatusCode::from_u16(s).ok())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        Self {
            detail: Box::new(ErrorDetail::new(code, message)),
            status,
            retry_after: None,
        }
    }

    pub fn field(mut self, field: impl Into<String>) -> Self {
        self.detail = Box::new((*self.detail).with_field(field));
        self
    }

    pub fn unauthorized() -> Self {
        Self::new(
            ErrorCode::Unauthorized,
            "a bridge token is needed: Authorization: Bearer armb_…",
        )
    }

    pub fn disabled() -> Self {
        let mut error = Self::new(
            ErrorCode::Unavailable,
            "this bridge is disabled; keep its pushes and send them again later",
        );
        error.retry_after = Some(DISABLED_RETRY_AFTER);
        error
    }

    pub fn not_found(what: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, what)
    }

    pub fn hello_required() -> Self {
        Self::new(
            ErrorCode::HelloRequired,
            "send POST /v1/hello first (SPEC §7.4)",
        )
    }

    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::TooLarge, message)
    }

    pub fn invalid_json(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidJson, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unavailable, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn invalid_hello(problems: Vec<Problem>) -> Self {
        let message = match problems.len() {
            1 => "1 problem".to_owned(),
            n => format!("{n} problems"),
        };
        let mut error = Self::new(ErrorCode::InvalidHello, message);
        error.detail = Box::new((*error.detail).with_problems(problems));
        error
    }

    /// A body that proto couldn't read: not JSON, or not the expected shape, is 400
    /// `invalid_json` with the field at fault; a §18 limit is 413 `too_large`. `invalid_field`
    /// is kept for an item's own rejection inside a batch (SPEC §16.2).
    pub fn body(error: &ItemError) -> Self {
        let code = match error.code {
            ErrorCode::TooLarge => ErrorCode::TooLarge,
            _ => ErrorCode::InvalidJson,
        };
        let mut api = Self::new(code, error.message.clone());
        if let Some(field) = &error.field {
            api = api.field(field.clone());
        }
        api
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody::from(*self.detail);
        let json = serde_json::to_vec(&body).unwrap_or_else(|_| {
            br#"{"error":{"code":"internal","message":"the error couldn't be written"}}"#.to_vec()
        });
        let mut response = Response::new(Body::from(json));
        *response.status_mut() = self.status;
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if let Some(seconds) = self.retry_after {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        if self.status == StatusCode::UNAUTHORIZED {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        response
    }
}

/// The longest text kept from a refusal axum or hyper wrote, as the message.
const MAX_MESSAGE: usize = 512;

/// Gives SPEC §16.1's body to every 4xx and 5xx that has none: axum's own refusals (a body it
/// couldn't read, a method a path doesn't take) and anything else that answered in plain text.
/// A wrong method is 404 `not_found`: SPEC §2 lists endpoints as a method and a path.
pub async fn error_bodies(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let status = response.status();
    let original = status;
    if !(status.is_client_error() || status.is_server_error()) || is_json(&response) {
        return response;
    }
    let (code, status) = match status {
        StatusCode::UNAUTHORIZED => (ErrorCode::Unauthorized, status),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => {
            return ApiError::not_found(format!(
                "no such endpoint: {method} {}",
                super::auth::echoed_path(&path)
            ))
            .into_response();
        }
        StatusCode::PAYLOAD_TOO_LARGE => (ErrorCode::TooLarge, status),
        StatusCode::SERVICE_UNAVAILABLE => (ErrorCode::Unavailable, status),
        StatusCode::TOO_MANY_REQUESTS => (ErrorCode::RateLimited, status),
        s if s.is_server_error() => (ErrorCode::Internal, StatusCode::INTERNAL_SERVER_ERROR),
        _ => (ErrorCode::InvalidJson, StatusCode::BAD_REQUEST),
    };
    let message = match axum::body::to_bytes(response.into_body(), MAX_MESSAGE).await {
        Ok(text) if !text.is_empty() => mask_all(&String::from_utf8_lossy(&text)).into_owned(),
        // The original status's reason: "Unsupported Media Type" says more than "Bad Request".
        _ => original
            .canonical_reason()
            .unwrap_or("the request was refused")
            .to_owned(),
    };
    let mut error = ApiError::new(code, message);
    error.status = status;
    error.into_response()
}

fn is_json(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"))
}
