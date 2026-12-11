//! `keyring:NAME` secrets: entries of service `agent-smith` in the OS credential store. macOS: the login
//! Keychain (generic password, service `agent-smith`, account NAME). Windows: Credential Manager. Linux: the
//! Secret Service (GNOME Keyring, KWallet), attributes `service=agent-smith username=NAME`, so
//! `secret-tool store --label='agent-smith NAME' service agent-smith username NAME` adds one too.
//! `smith secret set NAME` works everywhere.
//!
//! Each operation runs on a thread of its own: the Linux client drives D-Bus with a runtime of its own, which
//! must not start inside the agent's.

use std::sync::{Arc, OnceLock};

use keyring_core::{CredentialStore, Entry, Error};

/// The service the entries are stored under; NAME is the account.
pub const SERVICE: &str = "agent-smith";

/// Where entries live: a keyring-core store (macOS, Windows, and tests), or the Secret Service.
#[derive(Clone)]
enum Store {
    #[cfg_attr(
        all(target_os = "linux", not(test)),
        allow(
            dead_code,
            reason = "Linux uses the Secret Service; tests use the mock store"
        )
    )]
    Core(Arc<CredentialStore>),
    #[cfg(target_os = "linux")]
    SecretService,
}

static STORE: OnceLock<Result<Store, String>> = OnceLock::new();

fn store() -> Result<Store, String> {
    STORE.get_or_init(native_store).clone()
}

fn native_store() -> Result<Store, String> {
    #[cfg(target_os = "macos")]
    let store = apple_native_keyring_store::keychain::Store::new()
        .map(|s| Store::Core(s as Arc<CredentialStore>));
    #[cfg(windows)]
    let store =
        windows_native_keyring_store::Store::new().map(|s| Store::Core(s as Arc<CredentialStore>));
    #[cfg(target_os = "linux")]
    let store: keyring_core::Result<Store> = Ok(Store::SecretService);
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let store: keyring_core::Result<Store> = Err(Error::NotSupportedByStore(
        "no OS keyring on this platform".into(),
    ));
    store.map_err(|e| format!("the OS keyring isn't available ({e})"))
}

/// Runs `op` on a thread of its own.
fn off_thread<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    std::thread::spawn(op)
        .join()
        .map_err(|_| "the keyring client panicked".to_owned())?
}

/// The secret stored as `name`; `Ok(None)` when there is no such entry.
pub fn get(name: &str) -> Result<Option<String>, String> {
    let name = name.to_owned();
    match store()? {
        Store::Core(store) => off_thread(move || {
            match Entry::new_in_store(&store, SERVICE, &name).and_then(|e| e.get_password()) {
                Ok(value) => Ok(Some(value)),
                Err(Error::NoEntry) => Ok(None),
                Err(e) => Err(describe(&e)),
            }
        }),
        #[cfg(target_os = "linux")]
        Store::SecretService => off_thread(move || linux::get(&name)),
    }
}

/// Stores `value` as `name`, replacing what was there.
pub fn set(name: &str, value: &str) -> Result<(), String> {
    let (name, value) = (name.to_owned(), value.to_owned());
    match store()? {
        Store::Core(store) => off_thread(move || {
            Entry::new_in_store(&store, SERVICE, &name)
                .and_then(|e| e.set_password(&value))
                .map_err(|e| describe(&e))
        }),
        #[cfg(target_os = "linux")]
        Store::SecretService => off_thread(move || linux::set(&name, &value)),
    }
}

/// Removes `name`; `Ok(false)` if there was nothing to remove.
pub fn delete(name: &str) -> Result<bool, String> {
    let name = name.to_owned();
    match store()? {
        Store::Core(store) => off_thread(move || {
            match Entry::new_in_store(&store, SERVICE, &name).and_then(|e| e.delete_credential()) {
                Ok(()) => Ok(true),
                Err(Error::NoEntry) => Ok(false),
                Err(e) => Err(describe(&e)),
            }
        }),
        #[cfg(target_os = "linux")]
        Store::SecretService => off_thread(move || linux::delete(&name)),
    }
}

fn describe(e: &Error) -> String {
    match e {
        Error::NoStorageAccess(_) => {
            format!("access to the keyring was refused or it is locked ({e})")
        }
        _ => e.to_string(),
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;

    use secret_service::blocking::SecretService;
    use secret_service::{EncryptionType, Error};

    use super::SERVICE;

    fn attributes(name: &str) -> HashMap<&str, &str> {
        HashMap::from([("service", SERVICE), ("username", name)])
    }

    fn connect() -> Result<SecretService<'static>, String> {
        SecretService::connect(EncryptionType::Dh).map_err(|e| match e {
            Error::Zbus(_) | Error::Unavailable => format!(
                "the OS keyring isn't available: no Secret Service (GNOME Keyring, KWallet) on the session bus ({e})"
            ),
            e => describe(&e),
        })
    }

    fn describe(e: &Error) -> String {
        match e {
            Error::Locked | Error::Prompt | Error::PromptDisconnected => {
                format!("the keyring is locked or the unlock prompt was dismissed ({e})")
            }
            e => e.to_string(),
        }
    }

    pub(super) fn get(name: &str) -> Result<Option<String>, String> {
        let ss = connect()?;
        let found = ss
            .search_items(attributes(name))
            .map_err(|e| describe(&e))?;
        let Some(item) = found.unlocked.first().or(found.locked.first()) else {
            return Ok(None);
        };
        item.ensure_unlocked().map_err(|e| describe(&e))?;
        let secret = item.get_secret().map_err(|e| describe(&e))?;
        String::from_utf8(secret)
            .map(Some)
            .map_err(|_| "the stored value isn't text".to_owned())
    }

    pub(super) fn set(name: &str, value: &str) -> Result<(), String> {
        let ss = connect()?;
        let collection = ss.get_default_collection().map_err(|e| describe(&e))?;
        collection.ensure_unlocked().map_err(|e| describe(&e))?;
        collection
            .create_item(
                &format!("{SERVICE} {name}"),
                attributes(name),
                value.as_bytes(),
                true,
                "text/plain",
            )
            .map(|_| ())
            .map_err(|e| describe(&e))
    }

    pub(super) fn delete(name: &str) -> Result<bool, String> {
        let ss = connect()?;
        let found = ss
            .search_items(attributes(name))
            .map_err(|e| describe(&e))?;
        let items: Vec<_> = found.unlocked.iter().chain(&found.locked).collect();
        for item in &items {
            item.ensure_unlocked().map_err(|e| describe(&e))?;
            item.delete().map_err(|e| describe(&e))?;
        }
        Ok(!items.is_empty())
    }
}

/// Tests use keyring-core's in-memory store instead of the real one.
#[cfg(test)]
pub(crate) fn use_mock_store() {
    let _ = STORE.set(
        keyring_core::mock::Store::new()
            .map(|s| Store::Core(s as Arc<CredentialStore>))
            .map_err(|e| e.to_string()),
    );
}
