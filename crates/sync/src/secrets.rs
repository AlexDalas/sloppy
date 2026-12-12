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
    /// [`OrForNow`]: the keychain refused it, so it is kept in memory for
    /// this run only.
    #[error("kept until the app closes; the system keychain could not be used: {0}")]
    KeptForNow(String),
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

/// The keychain, or memory for this run when the keychain cannot be used
/// (say a locked keyring on a PC that logs in by itself). `set` then keeps
/// the password in memory and answers [`SecretError::KeptForNow`], so the
/// caller can say it will be asked for again.
#[derive(Debug, Default)]
pub struct OrForNow<K> {
    keychain: K,
    for_now: MemorySecrets,
}

impl<K: Secrets> OrForNow<K> {
    pub fn new(keychain: K) -> Self {
        Self {
            keychain,
            for_now: MemorySecrets::default(),
        }
    }
}

impl<K: Secrets> Secrets for OrForNow<K> {
    fn get(&self, key: &str) -> Result<Option<Secret>, SecretError> {
        match self.for_now.get(key)? {
            Some(p) => Ok(Some(p)),
            None => self.keychain.get(key),
        }
    }

    fn set(&self, key: &str, secret: &Secret) -> Result<(), SecretError> {
        match self.keychain.set(key, secret) {
            Ok(()) => {
                // The keychain has it now; the copy for this run goes.
                self.for_now.delete(key)?;
                Ok(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "keychain refused the password; kept for this run");
                self.for_now.set(key, secret)?;
                Err(SecretError::KeptForNow(e.to_string()))
            }
        }
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.for_now.delete(key)?;
        self.keychain.delete(key)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A keychain that is locked: every call fails.
    struct Locked;

    impl Secrets for Locked {
        fn get(&self, _: &str) -> Result<Option<Secret>, SecretError> {
            Err(SecretError::Unavailable("locked".into()))
        }
        fn set(&self, _: &str, _: &Secret) -> Result<(), SecretError> {
            Err(SecretError::Unavailable("locked".into()))
        }
        fn delete(&self, _: &str) -> Result<(), SecretError> {
            Err(SecretError::Unavailable("locked".into()))
        }
    }

    #[test]
    fn a_locked_keychain_keeps_the_password_for_this_run() {
        let s = OrForNow::new(Locked);
        let r = s.set("k", &Secret::new("pw"));
        assert!(matches!(r, Err(SecretError::KeptForNow(_))));
        let got = s.get("k").ok().flatten().map(|p| p.expose().to_string());
        assert_eq!(got.as_deref(), Some("pw"));
        // Other keys still go to the keychain (and its error).
        assert!(s.get("other").is_err());
    }

    #[test]
    fn a_working_keychain_is_used() {
        let s = OrForNow::new(MemorySecrets::default());
        assert!(s.set("k", &Secret::new("pw")).is_ok());
        let got = s
            .keychain
            .get("k")
            .ok()
            .flatten()
            .map(|p| p.expose().to_string());
        assert_eq!(got.as_deref(), Some("pw"));
        assert!(s.delete("k").is_ok());
        assert!(matches!(s.get("k"), Ok(None)));
    }
}
