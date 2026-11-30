//! Saved passwords, without the OS keychain.
//!
//! The macOS keychain asks for the login password again whenever the binary's signature changes (every
//! unsigned build), so DiBi does what DBeaver does: an encrypted file next to the connections.
//!
//! - `vault.bin`: nonce (12 bytes) followed by AES-256-GCM of every `name -> password` pair.
//! - `vault.key`: 32 random bytes made on first use, mode 0600.
//!
//! DBeaver encrypts with one key written into its binary, so every installation shares it. Here each
//! installation has its own key, in a different file from the data: the vault alone (a synced config folder,
//! a backup, a file pasted in a bug report) is useless. Anyone who can read both files as the same user can
//! still decrypt, the same as with DBeaver; this stops casual reading, not an attacker on the account.
//! A vault that cannot be read (lost key, damaged file) is treated as empty: the password is asked again.
//!
//! Uses `ring`, which is already linked for TLS, so it costs no new dependency.

use crate::config;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const KEY_LEN: usize = 32;
/// Binds the ciphertext to this format, so a file of another format never decrypts by accident.
// Bound into every encrypted vault: changing it makes every existing vault unreadable.
const AAD: &[u8] = b"dibi-vault-v1";

type Entries = BTreeMap<String, String>;

pub struct Vault {
    dir: PathBuf,
}

impl Vault {
    /// The vault that lives in the folder of the connections file.
    pub fn beside(connections_file: &Path) -> Self {
        Self {
            dir: connections_file
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
        }
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join("vault.key")
    }

    fn data_path(&self) -> PathBuf {
        self.dir.join("vault.bin")
    }

    fn read(&self) -> Entries {
        let (Ok(key), Ok(data)) = (
            std::fs::read(self.key_path()),
            std::fs::read(self.data_path()),
        ) else {
            return Entries::new();
        };
        open(&data, &key).unwrap_or_default()
    }

    fn write(&self, entries: &Entries) -> Result<(), String> {
        if entries.is_empty() {
            return match std::fs::remove_file(self.data_path()) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let key = self.key_or_create()?;
        let sealed = seal(entries, &key)?;
        config::write_bytes(&self.data_path(), &sealed).map_err(|e| e.to_string())
    }

    fn key_or_create(&self) -> Result<Vec<u8>, String> {
        if let Ok(key) = std::fs::read(self.key_path())
            && key.len() == KEY_LEN
        {
            return Ok(key);
        }
        let mut key = vec![0u8; KEY_LEN];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| "the system has no random numbers".to_string())?;
        config::write_bytes(&self.key_path(), &key).map_err(|e| e.to_string())?;
        Ok(key)
    }
}

/// Where saved passwords live. The launcher and the rules below only know this trait, so the file vault can
/// be replaced (the OS keychain, a team vault) or faked in a test without touching the UI.
pub trait PasswordStore {
    /// The saved password of this connection.
    fn get(&self, name: &str) -> Option<String>;
    fn contains(&self, name: &str) -> bool;
    fn set(&self, name: &str, password: &str) -> Result<(), String>;
    /// Forgets the password of this connection; nothing happens if there is none.
    fn remove(&self, name: &str) -> Result<(), String>;
    /// Keeps the password when a connection is renamed.
    fn rename(&self, old: &str, new: &str) -> Result<(), String>;
}

/// What saving a connection does to its saved password (business rule, no UI):
/// - a rename carries the password along;
/// - "remember" with a typed password stores it, replacing the old one;
/// - "remember" with nothing typed keeps what is stored (the user only edited other fields);
/// - not "remember" forgets it.
pub fn apply_remember(
    store: &dyn PasswordStore,
    original: Option<&str>,
    name: &str,
    typed: Option<&str>,
    remember: bool,
) -> Result<(), String> {
    if let Some(old) = original {
        store.rename(old, name)?;
    }
    match (remember, typed) {
        (true, Some(password)) => store.set(name, password),
        (true, None) => Ok(()),
        (false, _) => store.remove(name),
    }
}

impl PasswordStore for Vault {
    fn get(&self, name: &str) -> Option<String> {
        self.read().remove(name)
    }

    fn contains(&self, name: &str) -> bool {
        self.read().contains_key(name)
    }

    fn set(&self, name: &str, password: &str) -> Result<(), String> {
        let mut entries = self.read();
        entries.insert(name.to_string(), password.to_string());
        self.write(&entries)
    }

    fn remove(&self, name: &str) -> Result<(), String> {
        let mut entries = self.read();
        if entries.remove(name).is_none() {
            return Ok(());
        }
        self.write(&entries)
    }

    fn rename(&self, old: &str, new: &str) -> Result<(), String> {
        let mut entries = self.read();
        match entries.remove(old) {
            Some(password) if old != new => {
                entries.insert(new.to_string(), password);
                self.write(&entries)
            }
            _ => Ok(()),
        }
    }
}

fn cipher(key: &[u8]) -> Result<LessSafeKey, String> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| "the vault key has the wrong length".to_string())
}

/// Plaintext layout: for each entry, a little-endian `u32` length and the name, then the same for the password.
fn encode(entries: &Entries) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, password) in entries {
        for field in [name, password] {
            out.extend_from_slice(&(field.len() as u32).to_le_bytes());
            out.extend_from_slice(field.as_bytes());
        }
    }
    out
}

fn decode(mut bytes: &[u8]) -> Option<Entries> {
    fn field<'a>(bytes: &mut &'a [u8]) -> Option<&'a str> {
        let (len, rest) = bytes.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        let text = rest.get(..len)?;
        *bytes = &rest[len..];
        std::str::from_utf8(text).ok()
    }
    let mut entries = Entries::new();
    while !bytes.is_empty() {
        let name = field(&mut bytes)?;
        let password = field(&mut bytes)?;
        entries.insert(name.to_string(), password.to_string());
    }
    Some(entries)
}

fn seal(entries: &Entries, key: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = cipher(key)?;
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| "the system has no random numbers".to_string())?;
    let mut data = encode(entries);
    cipher
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(AAD),
            &mut data,
        )
        .map_err(|_| "could not encrypt the passwords".to_string())?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&data);
    Ok(out)
}

fn open(sealed: &[u8], key: &[u8]) -> Option<Entries> {
    let (nonce, data) = sealed.split_first_chunk::<NONCE_LEN>()?;
    let mut data = data.to_vec();
    let plain = cipher(key)
        .ok()?
        .open_in_place(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(AAD),
            &mut data,
        )
        .ok()?;
    decode(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dibi-vault-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn vault(tag: &str) -> Vault {
        Vault::beside(&temp_dir(tag).join("connections.conf"))
    }

    #[test]
    fn a_password_survives_a_new_vault_object_and_is_not_in_the_file() {
        let v = vault("roundtrip");
        v.set("prod", "s3cret ünï\n\"quoted\"").unwrap();
        v.set("empty", "").unwrap();
        let again = Vault::beside(&v.dir.join("connections.conf"));
        assert_eq!(again.get("prod").as_deref(), Some("s3cret ünï\n\"quoted\""));
        assert_eq!(again.get("empty").as_deref(), Some(""));
        assert_eq!(again.get("other"), None);
        let raw = std::fs::read(again.data_path()).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("s3cret"));
        assert!(!String::from_utf8_lossy(&raw).contains("prod"));
    }

    /// A store that lives in memory: the rules need no file and no UI.
    #[derive(Default)]
    struct Fake(std::cell::RefCell<Entries>);

    impl PasswordStore for Fake {
        fn get(&self, name: &str) -> Option<String> {
            self.0.borrow().get(name).cloned()
        }
        fn contains(&self, name: &str) -> bool {
            self.0.borrow().contains_key(name)
        }
        fn set(&self, name: &str, password: &str) -> Result<(), String> {
            self.0.borrow_mut().insert(name.into(), password.into());
            Ok(())
        }
        fn remove(&self, name: &str) -> Result<(), String> {
            self.0.borrow_mut().remove(name);
            Ok(())
        }
        fn rename(&self, old: &str, new: &str) -> Result<(), String> {
            let mut m = self.0.borrow_mut();
            if let Some(p) = m.remove(old) {
                m.insert(new.into(), p);
            }
            Ok(())
        }
    }

    #[test]
    fn saving_follows_the_remember_rules() {
        let s = Fake::default();
        // New connection, remember: stored.
        apply_remember(&s, None, "a", Some("pw"), true).unwrap();
        assert_eq!(s.get("a").as_deref(), Some("pw"));
        // Edited without typing a password: kept. Typing a new one replaces it.
        apply_remember(&s, Some("a"), "a", None, true).unwrap();
        assert_eq!(s.get("a").as_deref(), Some("pw"));
        apply_remember(&s, Some("a"), "a", Some("pw2"), true).unwrap();
        assert_eq!(s.get("a").as_deref(), Some("pw2"));
        // Renamed: the password follows the name.
        apply_remember(&s, Some("a"), "b", None, true).unwrap();
        assert_eq!((s.get("a"), s.get("b").as_deref()), (None, Some("pw2")));
        // Remember off: forgotten, even if one was typed.
        apply_remember(&s, Some("b"), "b", Some("typed"), false).unwrap();
        assert!(!s.contains("b"));
        // Never remembered and nothing stored: nothing happens.
        apply_remember(&s, None, "c", Some("typed"), false).unwrap();
        assert!(!s.contains("c"));
    }

    #[test]
    fn rename_keeps_and_remove_forgets() {
        let v = vault("rename");
        v.set("a", "1").unwrap();
        v.rename("a", "b").unwrap();
        assert_eq!((v.get("a"), v.get("b").as_deref()), (None, Some("1")));
        v.remove("b").unwrap();
        assert!(!v.contains("b"));
        assert!(!v.data_path().exists(), "an empty vault leaves no file");
        v.remove("never there").unwrap();
    }

    #[test]
    fn a_damaged_file_or_a_lost_key_reads_as_empty_and_can_be_replaced() {
        let v = vault("damaged");
        v.set("a", "1").unwrap();
        let mut raw = std::fs::read(v.data_path()).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        std::fs::write(v.data_path(), raw).unwrap();
        assert_eq!(v.get("a"), None, "a changed byte fails authentication");
        std::fs::remove_file(v.key_path()).unwrap();
        v.set("b", "2").unwrap();
        assert_eq!(v.get("b").as_deref(), Some("2"));
    }

    #[test]
    fn each_installation_has_its_own_key_and_seals_differently() {
        let (a, b) = (vault("key-a"), vault("key-b"));
        a.set("x", "1").unwrap();
        b.set("x", "1").unwrap();
        assert_ne!(
            std::fs::read(a.key_path()).unwrap(),
            std::fs::read(b.key_path()).unwrap()
        );
        let foreign = std::fs::read(b.data_path()).unwrap();
        assert!(open(&foreign, &std::fs::read(a.key_path()).unwrap()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn the_key_and_the_vault_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let v = vault("mode");
        v.set("a", "1").unwrap();
        for path in [v.key_path(), v.data_path()] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
