//! Where bridges' secrets live: the OS keyring in the daemon, memory in tests (plan §3.2:
//! secrets in the keyring only).
//!
//! Each registration names one active item via [`crate::store::KeyringBasis::user`]. Older
//! registrations use `bridge/<id>` until their first switch. A new item gets a fresh name and
//! becomes active only when its registration commits. Never fall back to an old item.
//! Each item holds JSON:
//! `{"token": "armb_…", "env": {"NAME": "value", …}}`, its token and its secret variables'
//! values. One item means one keychain prompt per bridge on macOS, and one write for a register
//! or a regenerate, so a token never exists without its variables.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Mutex, PoisonError};

use armageddon_proto::BridgeId;
use armageddon_proto::local_api::KeyringFailure;
use serde_json::{Map, Value};
use zeroize::Zeroize as _;

use crate::token::Token;

/// A secret store. Calls may block (a keyring waiting on an unlock dialog), so the daemon makes
/// them from a blocking thread, under a timeout.
pub trait Secrets: Send + Sync + 'static {
    /// The item's secret, or `None` when there is no such item.
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError>;
    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError>;
    /// Deleting an item that isn't there is not an error.
    fn delete(&self, user: &str) -> Result<(), SecretsError>;
}

/// Why a secret store failed. Never carries a secret. [`SecretsError::failure`] says which of
/// the local API's [`KeyringFailure`]s it is.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SecretsError {
    /// It answered no: locked, an unlock prompt dismissed, access denied, or an item it won't
    /// take.
    #[error("the keyring is locked or refused access: {0}")]
    NoAccess(String),
    /// Not reachable at all (no session bus yet). No unlock dialog can be showing, so trying
    /// again later is safe.
    #[error("the keyring isn't reachable: {0}")]
    Unavailable(String),
    /// There is no keyring: a session bus with no Secret Service on it, or no default store.
    #[error("there is no keyring: {0}")]
    Absent(String),
    /// It answered, but the item's content doesn't read back.
    #[error("the keyring item doesn't read back: {0}")]
    Unreadable(String),
    #[error("the keyring failed: {0}")]
    Failed(String),
}

impl SecretsError {
    /// What the keyring did, as the local API says it.
    pub fn failure(&self) -> KeyringFailure {
        match self {
            Self::NoAccess(_) => KeyringFailure::Refused,
            Self::Unavailable(_) | Self::Absent(_) => KeyringFailure::Absent,
            Self::Unreadable(_) => KeyringFailure::Unreadable,
            Self::Failed(_) => KeyringFailure::Failed,
        }
    }
}

/// The legacy keyring user, only for registrations without a generation.
pub fn user(bridge: &BridgeId) -> String {
    format!("bridge/{bridge}")
}

/// A secret variable's value. Never prints.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for SecretValue {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

/// One bridge's keyring item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeSecrets {
    pub token: Token,
    /// The secret variables' values, by name.
    pub env: BTreeMap<String, SecretValue>,
}

/// A keyring item that isn't a bridge's. Never carries its content.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the keyring item isn't a bridge's: {0}")]
pub struct BadItem(&'static str);

impl BridgeSecrets {
    pub fn to_json(&self) -> String {
        let env: Map<String, Value> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.expose().to_owned())))
            .collect();
        let mut item = Map::new();
        item.insert(
            "token".into(),
            Value::String(self.token.expose().to_owned()),
        );
        item.insert("env".into(), Value::Object(env));
        Value::Object(item).to_string()
    }

    pub fn from_json(text: &str) -> Result<Self, BadItem> {
        let value: Value = serde_json::from_str(text).map_err(|_| BadItem("not JSON"))?;
        let token = value
            .get("token")
            .and_then(Value::as_str)
            .ok_or(BadItem("no token"))?;
        let token = Token::parse(token).map_err(|_| BadItem("its token is malformed"))?;
        let mut env = BTreeMap::new();
        if let Some(vars) = value.get("env").and_then(Value::as_object) {
            for (name, value) in vars {
                let value = value.as_str().ok_or(BadItem("a variable isn't a string"))?;
                env.insert(name.clone(), SecretValue::new(value));
            }
        }
        Ok(Self { token, env })
    }
}

/// Secrets in memory, for tests.
#[derive(Default)]
pub struct MemorySecrets {
    items: Mutex<HashMap<String, String>>,
}

impl MemorySecrets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every item's user, sorted.
    pub fn users(&self) -> Vec<String> {
        let mut users: Vec<String> = self.lock().keys().cloned().collect();
        users.sort();
        users
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Secrets for MemorySecrets {
    fn get(&self, user: &str) -> Result<Option<String>, SecretsError> {
        Ok(self.lock().get(user).cloned())
    }

    fn set(&self, user: &str, secret: &str) -> Result<(), SecretsError> {
        self.lock().insert(user.to_owned(), secret.to_owned());
        Ok(())
    }

    fn delete(&self, user: &str) -> Result<(), SecretsError> {
        self.lock().remove(user);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_error_says_what_the_keyring_did() {
        let said = |e: SecretsError| e.failure();
        assert_eq!(
            said(SecretsError::NoAccess("locked".into())),
            KeyringFailure::Refused
        );
        assert_eq!(
            said(SecretsError::Unavailable("no bus".into())),
            KeyringFailure::Absent
        );
        assert_eq!(
            said(SecretsError::Absent("no service".into())),
            KeyringFailure::Absent
        );
        assert_eq!(
            said(SecretsError::Unreadable("bytes".into())),
            KeyringFailure::Unreadable
        );
        assert_eq!(
            said(SecretsError::Failed("other".into())),
            KeyringFailure::Failed
        );
    }

    #[test]
    fn an_item_round_trips_and_never_prints_its_values() {
        let item = BridgeSecrets {
            token: Token::generate().unwrap(),
            env: [("CONFLUENCE_TOKEN".to_owned(), SecretValue::new("hunter2"))].into(),
        };
        assert_eq!(BridgeSecrets::from_json(&item.to_json()).unwrap(), item);
        let debug = format!("{item:?}");
        assert!(!debug.contains("hunter2") && !debug.contains(item.token.expose()));
    }

    #[test]
    fn a_foreign_item_is_refused_without_echoing_it() {
        for text in ["", "hunter2", "{}", r#"{"token": "armb_short"}"#] {
            let error = BridgeSecrets::from_json(text).unwrap_err();
            assert!(!error.to_string().contains("hunter2"));
        }
    }

    #[test]
    fn secret_value_zeroizes_on_drop() {
        let mut s = SecretValue::new("hunter2");
        assert_eq!(s.expose(), "hunter2");
        s.0.zeroize();
        assert!(s.expose().is_empty());
        assert!(std::mem::needs_drop::<SecretValue>());
    }
}
