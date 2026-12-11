//! Passwords in the OS keychain (Windows Credential Manager, the Secret
//! Service on Linux, the Keychain on macOS). Never in a file of ours.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::target::Secret;

/// The service name entries are stored under.
pub const SERVICE: &str = "SloppyCDOrganiser";

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("the system keychain could not be used: {0}")]
    Unavailable(String),
}

/// Where passwords are kept. The OS keychain in the app, memory in tests.
pub trait Secrets: Send + Sync + 'static {
    fn get(&self, key: &str) -> Result<Option<Secret>, SecretError>;
    fn set(&self, key: &str, secret: &Secret) -> Result<(), SecretError>;
    fn delete(&self, key: &str) -> Result<(), SecretError>;
}

/// The OS keychain.
#[cfg(feature = "keychain")]
#[derive(Debug, Default, Clone, Copy)]
pub struct Keychain;

#[cfg(feature = "keychain")]
impl Keychain {
    fn entry(key: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, key).map_err(|e| SecretError::Unavailable(e.to_string()))
    }
}

#[cfg(feature = "keychain")]
impl Secrets for Keychain {
    fn get(&self, key: &str) -> Result<Option<Secret>, SecretError> {
        match Self::entry(key)?.get_password() {
            Ok(p) => Ok(Some(Secret::new(p))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }

    fn set(&self, key: &str, secret: &Secret) -> Result<(), SecretError> {
        Self::entry(key)?
            .set_password(secret.expose())
            .map_err(|e| SecretError::Unavailable(e.to_string()))
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }
}

/// Passwords in memory (tests, and a keychain-less fallback for one run).
#[derive(Debug, Default)]
pub struct MemorySecrets(Mutex<HashMap<String, Secret>>);

impl Secrets for MemorySecrets {
    fn get(&self, key: &str) -> Result<Option<Secret>, SecretError> {
        Ok(self.0.lock().ok().and_then(|m| m.get(key).cloned()))
    }

    fn set(&self, key: &str, secret: &Secret) -> Result<(), SecretError> {
        if let Ok(mut m) = self.0.lock() {
            m.insert(key.to_string(), secret.clone());
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        if let Ok(mut m) = self.0.lock() {
            m.remove(key);
        }
        Ok(())
    }
}

impl<T: Secrets> Secrets for std::sync::Arc<T> {
    fn get(&self, key: &str) -> Result<Option<Secret>, SecretError> {
        (**self).get(key)
    }

    fn set(&self, key: &str, secret: &Secret) -> Result<(), SecretError> {
        (**self).set(key, secret)
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        (**self).delete(key)
    }
}
