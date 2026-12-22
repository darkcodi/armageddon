use super::*;
use axum::{
    Router,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use sha2::{Digest, Sha256};
use std::sync::Weak;
use tokio::{
    net::TcpListener,
    time::{Instant, timeout},
};
pub(super) mod error {
    use super::*;
    #[derive(Debug)]
    pub struct ApiError(pub p::ErrorCode);
    impl ApiError {
        pub fn unavailable(_: impl Into<String>) -> Self {
            Self(p::ErrorCode::Unavailable)
        }
        pub fn invalid_json(_: impl Into<String>) -> Self {
            Self(p::ErrorCode::InvalidJson)
        }
        pub fn too_large(_: impl Into<String>) -> Self {
            Self(p::ErrorCode::TooLarge)
        }
    }
    impl IntoResponse for ApiError {
        fn into_response(self) -> Response {
            let status = self
                .0
                .http_status()
                .and_then(|s| StatusCode::from_u16(s).ok())
                .unwrap_or(StatusCode::BAD_REQUEST);
            response(
                status,
                json!({"error":{"code":self.0.as_str(),"message":status.canonical_reason().unwrap_or("Bridge error")}}),
            )
        }
    }
}
fn response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (
                header::HeaderName::from_static("armageddon-protocol"),
                "1.0",
            ),
        ],
        value.to_string(),
    )
        .into_response()
}
pub(super) struct Session {
    pub id: Id,
    pub token: Zeroizing<String>,
    pub active: AtomicBool,
    digest: [u8; 32],
    tx: Sender<Update>,
}
impl Session {
    pub async fn submit(self: &Arc<Self>, push: Push) -> Result<Value, ApiError> {
        // Inspect decoded strings, including JSON escape sequences, before
        // they can reach the workspace, the activity log or a model prompt.
        let content = Zeroizing::new(
            serde_json::to_string(&push).map_err(|_| ApiError(p::ErrorCode::InvalidJson))?,
        );
        if content.contains(self.token.as_str()) {
            return Err(ApiError(p::ErrorCode::InvalidField));
        }
        drop(content);
        let (reply, rx) = tokio::sync::oneshot::channel();
        let message = Message {
            session: self.clone(),
            push,
            reply,
        };
        self.tx
            .try_send(Update::Wire(Box::new(message)))
            .map_err(|_| ApiError(p::ErrorCode::Unavailable))?;
        rx.await.map_err(|_| ApiError(p::ErrorCode::Unavailable))?
    }
}
type Registry = Arc<Mutex<Vec<Weak<Session>>>>;
pub(super) struct Server {
    pub rt: Runtime,
    pub port: u16,
    registry: Registry,
    tx: Sender<Update>,
}
impl Server {
    pub fn register(&self, id: Id, token: Zeroizing<String>) -> Result<Arc<Session>, String> {
        let session = Arc::new(Session {
            id,
            digest: Sha256::digest(token.as_bytes()).into(),
            token,
            tx: self.tx.clone(),
            active: AtomicBool::new(true),
        });
        let mut entries = self.registry.lock().map_err(|_| "Registry unavailable")?;
        entries.retain(|e| {
            e.upgrade()
                .is_some_and(|s| s.active.load(Ordering::Acquire))
        });
        if entries
            .iter()
            .filter_map(Weak::upgrade)
            .any(|s| s.token == session.token)
        {
            return Err("Duplicate bridge credential".into());
        }
        entries.push(Arc::downgrade(&session));
        Ok(session)
    }
    pub fn start(tx: Sender<Update>) -> Result<Self, String> {
        Self::bind(
            tx,
            if cfg!(test) {
                0
            } else {
                p::limits::DEFAULT_DAEMON_PORT
            },
        )
    }
    pub fn bind(tx: Sender<Update>, port: u16) -> Result<Self, String> {
        let rt = runtime().map_err(|e| e.to_string())?;
        let listener = rt
            .block_on(TcpListener::bind(("127.0.0.1", port)))
            .map_err(|_| {
                format!("Cannot listen on 127.0.0.1:{port}. Check for another running daemon.")
            })?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let registry = Registry::default();
        let entries = registry.clone();
        let handle = move |request: Request| serve(entries.clone(), request, port);
        let router = Router::new()
            .route("/v1/coverage", get(handle.clone()))
            .route("/v1/{method}", post(handle));
        rt.spawn(async move {
            let permits = Arc::new(tokio::sync::Semaphore::new(32));
            while let Ok(guard) = permits.clone().acquire_owned().await {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let service = TowerToHyperService::new(router.clone());
                tokio::spawn(async move {
                    let _guard = guard;
                    let _ = hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(Duration::from_secs(10))
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Ok(Self {
            rt,
            port,
            registry,
            tx,
        })
    }
}
async fn serve(entries: Registry, request: Request<Body>, port: u16) -> Result<Response, ApiError> {
    let (parts, b) = request.into_parts();
    let token = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(ApiError(p::ErrorCode::Unauthorized))?;
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let session = entries
        .lock()
        .map_err(|_| ApiError(p::ErrorCode::Unavailable))?
        .iter()
        .filter_map(Weak::upgrade)
        .find(|s| s.active.load(Ordering::Acquire) && s.digest == digest)
        .ok_or(ApiError(p::ErrorCode::Unauthorized))?;
    timeout(Duration::from_secs(30), async {
        let path = parts.uri.path();
        let push = if path == "/v1/coverage" {
            Push::Coverage
        } else {
            let data = body::read(&parts.headers, b, Instant::now() + Duration::from_secs(20))
                .await
                .map_err(|r| {
                    let _ = r.inflated;
                    r.error
                })?;
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || ingest::decode(&path, &data.bytes, port))
                .await
                .map_err(|_| ApiError(p::ErrorCode::Internal))??
        };
        let value = session.submit(push).await?;
        Ok(if value.is_null() {
            StatusCode::NO_CONTENT.into_response()
        } else {
            response(StatusCode::OK, value)
        })
    })
    .await
    .map_err(|_| ApiError(p::ErrorCode::Unavailable))?
}
