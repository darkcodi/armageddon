//! The daemon's HTTP server for bridges (SPEC §3, §8): hello, events, scans, outcomes, status
//! and coverage, on loopback only. Each push is authenticated by its token before its body is
//! read, bodies may be gzip and are at most 8 MiB after decompression (SPEC §18), every refusal
//! carries SPEC §16.1's body, and a push is answered within 30 s (SPEC §17.3).
//!
//! Everything a bridge sends is data: nothing in it may crash, hang or fill the daemon.

mod auth;
mod body;
mod error;
pub mod hello;
mod push;
pub mod status;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use armageddon_core::clock::Clock;
use armageddon_proto::limits::{DAEMON_ANSWER_TIMEOUT, DEFAULT_DAEMON_PORT};
use axum::Router;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{get, post};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinHandle, JoinSet};
use tower_http::catch_panic::CatchPanicLayer;

pub use error::DISABLED_RETRY_AFTER;
pub use status::{BridgeStatus, StatusBoard};

use crate::executor::Executor;
use crate::links::Links;
use crate::registry::Registry;
use crate::store::StoreHandle;

#[derive(Clone, Debug)]
pub struct IngestConfig {
    /// Where to listen: a loopback address only. Port 0 takes a free one.
    pub listen: SocketAddr,
    /// How long a push may take, from its first byte to its answer (SPEC §17.3).
    pub push_timeout: Duration,
    /// How long its body may take to arrive, inside `push_timeout`.
    pub body_timeout: Duration,
    /// How long a connection may take to send a request's headers. An idle keep-alive
    /// connection waits for its next request's headers, so it is closed after this too.
    pub header_timeout: Duration,
    /// How many connections are served at once; past it, new ones wait to be accepted.
    pub max_connections: usize,
    /// How long open connections get to finish when the server stops.
    pub shutdown_grace: Duration,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], DEFAULT_DAEMON_PORT)),
            push_timeout: DAEMON_ANSWER_TIMEOUT,
            body_timeout: Duration::from_secs(20),
            header_timeout: Duration::from_secs(10),
            max_connections: 256,
            shutdown_grace: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("{0} isn't a loopback address: the daemon listens on loopback only (SPEC §3)")]
    NotLoopback(SocketAddr),
    #[error("couldn't listen on {0}: {1}")]
    Io(SocketAddr, io::Error),
}

/// What the handlers share.
#[derive(Clone)]
struct Ingest {
    registry: Arc<Registry>,
    links: Arc<Links>,
    executor: Arc<Executor>,
    store: StoreHandle,
    status: Arc<StatusBoard>,
    clock: Arc<dyn Clock>,
    port: u16,
    push_timeout: Duration,
    body_timeout: Duration,
}

/// The server, running. [`IngestServer::shutdown`] stops it and waits; dropping it stops it
/// without waiting.
pub struct IngestServer {
    addr: SocketAddr,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

/// The port bound, not served yet: the daemon learns its URL for bridges from it before the
/// registry, which the server needs, starts them.
pub struct IngestListener {
    listener: TcpListener,
    addr: SocketAddr,
    config: IngestConfig,
}

impl IngestListener {
    /// Listens on `config.listen`, which must be loopback.
    pub async fn bind(config: IngestConfig) -> Result<Self, BindError> {
        if !config.listen.ip().is_loopback() {
            return Err(BindError::NotLoopback(config.listen));
        }
        let listener = TcpListener::bind(config.listen)
            .await
            .map_err(|e| BindError::Io(config.listen, e))?;
        let addr = listener
            .local_addr()
            .map_err(|e| BindError::Io(config.listen, e))?;
        Ok(Self {
            listener,
            addr,
            config,
        })
    }

    /// Where it listens: the daemon's URL for bridges is `http://` and this.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Serves until shut down.
    pub fn serve(
        self,
        registry: Arc<Registry>,
        store: StoreHandle,
        status: Arc<StatusBoard>,
        clock: Arc<dyn Clock>,
        executor: Arc<Executor>,
    ) -> IngestServer {
        let Self {
            listener,
            addr,
            config,
        } = self;
        let ingest = Ingest {
            links: registry.links().clone(),
            executor,
            registry,
            store,
            status,
            clock,
            port: addr.port(),
            push_timeout: config.push_timeout,
            body_timeout: config.body_timeout,
        };
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(serve(listener, router(ingest), config, stopped));
        IngestServer { addr, stop, task }
    }
}

impl IngestServer {
    /// Listens on `config.listen`, which must be loopback, and serves until shut down.
    pub async fn bind(
        config: IngestConfig,
        registry: Arc<Registry>,
        store: StoreHandle,
        status: Arc<StatusBoard>,
        clock: Arc<dyn Clock>,
        executor: Arc<Executor>,
    ) -> Result<Self, BindError> {
        Ok(IngestListener::bind(config)
            .await?
            .serve(registry, store, status, clock, executor))
    }

    /// Where it listens: the daemon's URL for bridges is `http://` and this.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops accepting, lets open connections finish what they are doing, within the
    /// configured grace, and returns once all are closed.
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

fn router(ingest: Ingest) -> Router {
    Router::new()
        .route("/v1/hello", post(push::hello))
        .route("/v1/events", post(push::events))
        .route("/v1/scans", post(push::scans))
        .route("/v1/outcomes", post(push::outcomes))
        .route("/v1/status", post(push::status))
        .route("/v1/coverage", get(push::coverage))
        .fallback(not_found)
        .layer(from_fn_with_state(ingest.clone(), auth::authenticate))
        .layer(from_fn(error::error_bodies))
        .layer(CatchPanicLayer::custom(panicked))
        .layer(from_fn(auth::log_request))
        .with_state(ingest)
}

async fn not_found(request: axum::extract::Request) -> axum::response::Response {
    use axum::response::IntoResponse;
    error::ApiError::not_found(format!(
        "no such endpoint: {} {}",
        request.method(),
        auth::echoed_path(request.uri().path())
    ))
    .into_response()
}

fn panicked(_: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
    use axum::response::IntoResponse;
    tracing::error!("a push's handler panicked");
    error::ApiError::internal("the daemon failed on this request").into_response()
}

async fn serve(
    listener: TcpListener,
    router: Router,
    config: IngestConfig,
    mut stopped: watch::Receiver<bool>,
) {
    let permits = Arc::new(Semaphore::new(config.max_connections.max(1)));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let permit = tokio::select! {
            permit = permits.clone().acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => break,
            },
            () = until_stopped(&mut stopped) => break,
        };
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(e) => {
                    // Out of file descriptors, say: wait a little rather than spin.
                    tracing::warn!(error = %e, "couldn't accept a connection");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            () = until_stopped(&mut stopped) => break,
        };
        let service = TowerToHyperService::new(router.clone());
        let mut stop = stopped.clone();
        let header_timeout = config.header_timeout;
        let grace = config.shutdown_grace;
        connections.spawn(async move {
            let _permit = permit;
            let mut builder = hyper::server::conn::http1::Builder::new();
            builder
                .timer(TokioTimer::new())
                .header_read_timeout(header_timeout)
                .keep_alive(true);
            let connection = builder.serve_connection(TokioIo::new(stream), service);
            tokio::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => return,
                () = until_stopped(&mut stop) => {}
            }
            connection.as_mut().graceful_shutdown();
            let _ = tokio::time::timeout(grace, connection).await;
        });
    }
    drop(listener);
    while connections.join_next().await.is_some() {}
}

/// Returns once the server is told to stop, or once nothing can tell it any more.
async fn until_stopped(stopped: &mut watch::Receiver<bool>) {
    loop {
        if *stopped.borrow_and_update() {
            return;
        }
        if stopped.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::*;

    #[tokio::test]
    async fn coverage_queued_behind_disable_cannot_read_even_before_registry_publication() {
        use crate::daemon::{Config, Daemon, Tuning};
        use crate::registry::{NewBridge, NewMode};
        use crate::timer::SystemTimer;
        use armageddon_core::{clock::SystemClock, secrets::MemorySecrets};

        let dir = tempfile::tempdir().unwrap();
        let d = Daemon::start(Config {
            data_dir: dir.path().join("data"),
            socket: dir.path().join("run/api.sock"),
            listen: ([127, 0, 0, 1], 0).into(),
            secrets: Arc::new(MemorySecrets::new()),
            timer: Arc::new(SystemTimer),
            app_path: None,
            tuning: Tuning::default(),
        })
        .await
        .unwrap();
        let registry = d.registry();
        let bridge = registry
            .register(NewBridge {
                id: Some("test".into()),
                name: "Test".into(),
                enabled: true,
                mode: NewMode::Url {
                    url: "http://127.0.0.1:1".into(),
                },
            })
            .await
            .unwrap()
            .registration
            .id;
        let token = registry.token(&bridge).await.unwrap();
        let request = Request::get("/v1/coverage")
            .header("authorization", format!("Bearer {}", token.expose()))
            .body(Body::empty())
            .unwrap();
        let routes = router(Ingest {
            registry: registry.clone(),
            links: registry.links().clone(),
            store: d.store().clone(),
            executor: d.executor().clone(),
            status: Arc::new(StatusBoard::new()),
            clock: Arc::new(SystemClock),
            port: d.local_addr().port(),
            body_timeout: Duration::from_secs(10),
            push_timeout: Duration::from_secs(10),
        });
        {
            let (release, wait) = std::sync::mpsc::channel();
            let held = d.store().call(move |_| {
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
                Ok(())
            });
            let off = registry.set_enabled(&bridge, false);
            let coverage = routes.oneshot(request);
            tokio::pin!(held, off, coverage);
            // Poll each through its enqueue, in order. No writer job can
            // finish until the authenticated GET is waiting behind disable.
            tokio::select! {
                biased;
                _ = &mut held => panic!("writer was not held"),
                _ = &mut off => panic!("disable did not wait for writer"),
                _ = &mut coverage => panic!("coverage did not wait for writer"),
                () = std::future::ready(()) => {}
            }
            release.send(()).unwrap();
            held.await.unwrap();
            let response = coverage.await.unwrap();
            assert!(registry.get(&bridge).unwrap().registration.enabled);
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()["retry-after"], "60");
            off.await.unwrap();
        }
        d.stop().await;
    }

    /// What a router answers to `GET path`: its status and its §16.1 body.
    async fn answer(router: Router, path: &str) -> (StatusCode, armageddon_proto::ErrorBody) {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "application/json"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// Routes that answer as axum and its layers do, with plain bodies, behind the server's
    /// own layers.
    fn plain() -> Router {
        Router::new()
            .route("/panic", get(|| async { panic!("a bridge found a bug") }))
            .route(
                "/413",
                get(|| async { (StatusCode::PAYLOAD_TOO_LARGE, "length limit exceeded") }),
            )
            .route("/401", get(|| async { StatusCode::UNAUTHORIZED }))
            .route("/429", get(|| async { StatusCode::TOO_MANY_REQUESTS }))
            .route("/503", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .route(
                "/502",
                get(|| async { (StatusCode::BAD_GATEWAY, "upstream") }),
            )
            .route("/415", get(|| async { StatusCode::UNSUPPORTED_MEDIA_TYPE }))
            .route(
                "/token",
                get(|| async { (StatusCode::BAD_REQUEST, "bad armb_c2VjcmV0") }),
            )
            .route("/ok", get(|| async { "fine" }))
            .route(
                "/json",
                get(|| async { error::ApiError::hello_required().into_response() }),
            )
            .route("/v1/hello", axum::routing::post(|| async { "" }))
            .layer(from_fn(error::error_bodies))
            .layer(CatchPanicLayer::custom(panicked))
    }

    #[tokio::test]
    async fn every_refusal_gets_section_16_s_body() {
        for (path, status, code, message) in [
            (
                "/panic",
                500,
                "internal",
                "the daemon failed on this request",
            ),
            ("/413", 413, "too_large", "length limit exceeded"),
            ("/401", 401, "unauthorized", "Unauthorized"),
            ("/429", 429, "rate_limited", "Too Many Requests"),
            ("/503", 503, "unavailable", "Service Unavailable"),
            ("/502", 500, "internal", "upstream"),
            ("/415", 400, "invalid_json", "Unsupported Media Type"),
            ("/token", 400, "invalid_json", "bad armb_[redacted]"),
            (
                "/nothing",
                404,
                "not_found",
                "no such endpoint: GET /nothing",
            ),
            (
                "/v1/hello",
                404,
                "not_found",
                "no such endpoint: GET /v1/hello",
            ),
            ("/json", 409, "hello_required", ""),
        ] {
            let (got, body) = answer(plain(), path).await;
            assert_eq!(
                (got.as_u16(), body.error.code.as_str()),
                (status, code),
                "{path}"
            );
            if !message.is_empty() {
                assert_eq!(body.error.message, message, "{path}");
            }
        }
        let response = plain()
            .oneshot(Request::get("/ok").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}
