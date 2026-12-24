//! A device's sync state on disk: its secret key, the devices it trusts (with the addresses
//! they were last seen at), and its store. Files are written whole and renamed into place.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::store::{Replicated, Store};

/// A folder holding one device's sync state.
pub struct Home {
    pub dir: PathBuf,
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    let mut out = [0; 32];
    if s.len() != 64 {
        return None;
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Trusted devices: id, then where it was last reached (hints).
pub type Peers = BTreeMap<[u8; 32], Vec<SocketAddr>>;

impl Home {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// This device's secret key, made on first use (`key`, 32 bytes).
    pub fn key(&self) -> io::Result<[u8; 32]> {
        let path = self.dir.join("key");
        match fs::read(&path) {
            Ok(b) if b.len() == 32 => {
                let mut k = [0; 32];
                k.copy_from_slice(&b);
                Ok(k)
            }
            Ok(_) => Err(io::Error::other(format!("{}: not a key", path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let k: [u8; 32] = rand_key();
                write_atomic(&path, &k)?;
                Ok(k)
            }
            Err(e) => Err(e),
        }
    }

    /// The devices this one trusts (`peers`: one line each, id hex then addresses).
    #[must_use]
    pub fn peers(&self) -> Peers {
        let text = fs::read_to_string(self.dir.join("peers")).unwrap_or_default();
        text.lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                let id = unhex32(parts.next()?)?;
                Some((id, parts.filter_map(|a| a.parse().ok()).collect()))
            })
            .collect()
    }

    pub fn save_peers(&self, peers: &Peers) -> io::Result<()> {
        let mut text = String::new();
        for (id, addrs) in peers {
            text.push_str(&hex(id));
            for a in addrs {
                text.push(' ');
                text.push_str(&a.to_string());
            }
            text.push('\n');
        }
        write_atomic(&self.dir.join("peers"), text.as_bytes())
    }

    /// The trusted ids alone.
    #[must_use]
    pub fn trusted(&self) -> BTreeSet<[u8; 32]> {
        self.peers().into_keys().collect()
    }

    /// The store (`store`), empty when there is none yet.
    pub fn store<T: Replicated>(&self) -> io::Result<Store<T>> {
        match fs::read(self.dir.join("store")) {
            Ok(b) => Store::decode(&b),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Store::new()),
            Err(e) => Err(e),
        }
    }

    pub fn save_store<T: Replicated>(&self, store: &Store<T>) -> io::Result<()> {
        write_atomic(&self.dir.join("store"), &store.encode())
    }
}

/// 32 random bytes from the OS (through the hasher's random state and the clock, mixed by
/// BLAKE3: no extra dependency for a one-time key when iroh isn't built in).
fn rand_key() -> [u8; 32] {
    #[cfg(feature = "iroh")]
    {
        crate::net::new_secret_key()
    }
    #[cfg(not(feature = "iroh"))]
    {
        use std::hash::{BuildHasher, RandomState};
        let mut h = blake3::Hasher::new();
        for _ in 0..8 {
            h.update(&RandomState::new().hash_one(0u64).to_le_bytes());
        }
        h.update(&format!("{:?}", std::time::SystemTime::now()).into_bytes());
        *h.finalize().as_bytes()
    }
}
