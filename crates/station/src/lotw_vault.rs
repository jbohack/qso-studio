//! LoTW credentials live in the user's native credential store.
//! Calls may require an OS unlock prompt and belong outside the station lock.

const UNAVAILABLE: &str = "Saved LoTW credentials are unavailable on this station.";

pub(crate) fn available() -> bool {
    cfg!(any(windows, target_os = "macos", target_os = "linux")) && !crate::files::simulate()
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) use native::{forget, load, save};

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) fn save(_key: &str, _login: &str, _password: &str) -> Result<(), &'static str> {
    Err(UNAVAILABLE)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) fn load(_key: &str) -> Result<(String, String), &'static str> {
    Err(UNAVAILABLE)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) fn forget(_key: &str) -> Result<(), &'static str> {
    Err(UNAVAILABLE)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod native {
    use super::{available, UNAVAILABLE};
    use keyring::{Entry, Error};
    use zeroize::Zeroizing;

    const SERVICE: &str = "QSO Studio LoTW v1";
    const MISSING: &str = "No LoTW credentials are saved for this station.";
    const INVALID: &str =
        "Saved LoTW credentials are invalid. Save your LoTW login and password again.";
    const LOCKED: &str = "Unlock the OS credential store and try again.";
    const STORE_ERROR: &str =
        "Could not access the OS credential store. Check that it is available and try again.";

    fn entry(key: &str) -> Result<Entry, &'static str> {
        if !available() {
            return Err(UNAVAILABLE);
        }
        if key.is_empty() || key.len() > 255 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("Invalid LoTW station identifier.");
        }

        // Select the native builder explicitly. Keyring can otherwise choose an in-memory
        // backend when built with an unsupported configuration.
        #[cfg(windows)]
        let builder = keyring::windows::default_credential_builder();
        #[cfg(target_os = "macos")]
        let builder = keyring::macos::default_credential_builder();
        #[cfg(target_os = "linux")]
        let builder = keyring::secret_service::default_credential_builder();

        builder
            .build(None, SERVICE, key)
            .map(Entry::new_with_credential)
            .map_err(|_| STORE_ERROR)
    }

    fn credential_error(error: Error) -> &'static str {
        // Provider diagnostics can contain store metadata or the secret itself.
        match error {
            Error::NoEntry => MISSING,
            Error::NoStorageAccess(_) => LOCKED,
            Error::BadEncoding(_) => INVALID,
            _ => STORE_ERROR,
        }
    }

    fn valid(login: &str, password: &str) -> bool {
        !login.trim().is_empty()
            && login.len() <= 128
            && !password.is_empty()
            && password.len() <= 512
            && !login.chars().chain(password.chars()).any(char::is_control)
    }

    fn write(entry: &Entry, login: &str, password: &str) -> Result<(), &'static str> {
        let login = login.trim();
        if !valid(login, password) {
            return Err("Enter a valid LoTW login and password.");
        }
        // Keep both fields in one versioned credential so replacing either is atomic.
        let mut secret = Zeroizing::new(Vec::with_capacity(login.len() + password.len() + 1));
        secret.extend_from_slice(login.as_bytes());
        secret.push(0);
        secret.extend_from_slice(password.as_bytes());
        entry.set_secret(&secret).map_err(credential_error)
    }

    fn read(entry: &Entry) -> Result<(String, String), &'static str> {
        let secret = Zeroizing::new(entry.get_secret().map_err(credential_error)?);
        let value = std::str::from_utf8(&secret).map_err(|_| INVALID)?;
        let (login, password) = value.split_once('\0').ok_or(INVALID)?;
        if !valid(login, password) {
            return Err(INVALID);
        }
        Ok((login.to_owned(), password.to_owned()))
    }

    fn delete(entry: &Entry) -> Result<(), &'static str> {
        match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(credential_error(error)),
        }
    }

    pub(crate) fn save(key: &str, login: &str, password: &str) -> Result<(), &'static str> {
        write(&entry(key)?, login, password)
    }

    pub(crate) fn load(key: &str) -> Result<(String, String), &'static str> {
        read(&entry(key)?)
    }

    pub(crate) fn forget(key: &str) -> Result<(), &'static str> {
        delete(&entry(key)?)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn mock() -> Entry {
            let credential = keyring::mock::MockCredential::default();
            Entry::new_with_credential(Box::new(credential))
        }

        #[test]
        fn stores_replaces_and_forgets_credentials_as_one_entry() {
            let entry = mock();
            assert_eq!(read(&entry), Err(MISSING));
            write(&entry, " K1ABC ", "café & +").unwrap();
            assert_eq!(read(&entry), Ok(("K1ABC".into(), "café & +".into())));

            assert!(write(&entry, "K2ABC", "test\nvalue").is_err());
            assert_eq!(read(&entry), Ok(("K1ABC".into(), "café & +".into())));
            write(&entry, "K2ABC", "new test password").unwrap();
            assert_eq!(
                read(&entry),
                Ok(("K2ABC".into(), "new test password".into()))
            );

            delete(&entry).unwrap();
            delete(&entry).unwrap();
            assert_eq!(read(&entry), Err(MISSING));
        }

        #[test]
        fn malformed_secrets_and_provider_errors_are_sanitized() {
            let entry = mock();
            for bad in [
                b"test payload".as_slice(),
                b"N0CALL\0test\0payload",
                b"N0CALL\0",
                b"N0CALL\0\xff",
            ] {
                entry.set_secret(bad).unwrap();
                assert_eq!(read(&entry), Err(INVALID));
            }
            let cred = entry
                .get_credential()
                .downcast_ref::<keyring::mock::MockCredential>()
                .unwrap();
            cred.set_error(Error::NoStorageAccess(Box::new(std::io::Error::other(
                "provider details",
            ))));
            assert_eq!(read(&entry), Err(LOCKED));
        }
    }
}
