//! A single operation has a shared deadline across identification, paging, and dispatch.
//! Don't include URLs, response bodies or reqwest errors in persisted diagnostics.
use reqwest::{
    blocking::{Client, RequestBuilder},
    header::HeaderMap,
};
use serde_json::Value;
use std::{
    io::Read,
    time::{Duration, Instant},
};

#[cfg(test)]
type MockTransport = Box<dyn Fn(reqwest::blocking::Request) -> Result<Reply, Failure>>;

pub(super) struct Http<'a> {
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
    pub client: Client,
    deadline: Instant,
    #[cfg(test)]
    pub mock: Option<MockTransport>,
}

pub(super) const TIMEOUT: &str = "Provider timed out";
pub(super) const DEADLINE: &str = "Operation deadline reached before request";
pub(super) const TOO_LARGE: &str = "Response exceeds 4 MiB";

pub(super) enum Failure {
    Refused(String),
    Unconfirmed(String),
}

impl From<Failure> for String {
    fn from(e: Failure) -> Self {
        match e {
            Failure::Refused(s) | Failure::Unconfirmed(s) => s,
        }
    }
}

pub(super) struct Reply {
    pub headers: HeaderMap,
    pub data: Value,
}

impl<'a> Http<'a> {
    pub fn new(cancel: Option<&'a std::sync::atomic::AtomicBool>) -> Result<Self, String> {
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(6))
            .user_agent(concat!("Armageddon/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| "Could not start HTTPS client")?;
        Ok(Self {
            cancel,
            client,
            deadline: Instant::now() + Duration::from_secs(45),
            #[cfg(test)]
            mock: None,
        })
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub fn send(&self, request: RequestBuilder) -> Result<Reply, Failure> {
        use Failure::*;
        if self
            .cancel
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
        {
            return Err(Refused("Operation cancelled".into()));
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Refused(DEADLINE.into()));
        }
        let request = request
            .timeout(remaining.min(Duration::from_secs(25)))
            .build()
            .map_err(|_| Refused("Invalid provider request or credential".into()))?;
        #[cfg(test)]
        if let Some(send) = &self.mock {
            return send(request);
        }
        let response = self.client.execute(request).map_err(|e| {
            if e.is_timeout() {
                Unconfirmed(TIMEOUT.into())
            } else {
                Unconfirmed("HTTPS exchange failed. Check the server and connection".into())
            }
        })?;
        let status = response.status();
        if !status.is_success() {
            let reason = match status.as_u16() {
                401 | 403 => "Check the token and its permissions",
                404 => "Check the endpoint, target and access",
                429 => "Rate limited. Try again later",
                _ => "Check the provider",
            };
            let message = format!("HTTP {status}. {reason}");
            return Err(if status.is_client_error() && status.as_u16() != 408 {
                Refused(message)
            } else {
                Unconfirmed(message)
            });
        }
        let headers = response.headers().clone();
        const LIMIT: u64 = 4 * 1024 * 1024;
        let mut buf = Vec::new();
        response
            .take(LIMIT + 1)
            .read_to_end(&mut buf)
            .map_err(|_| Unconfirmed("Incomplete response".into()))?;
        if buf.len() as u64 > LIMIT {
            return Err(Unconfirmed(TOO_LARGE.into()));
        }
        let data = if status.as_u16() == 204 {
            Value::Null
        } else {
            serde_json::from_slice(&buf)
                .map_err(|_| Unconfirmed("Invalid provider response".into()))?
        };
        Ok(Reply { headers, data })
    }
}
