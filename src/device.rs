//! One app's end of sync, ready to use: its store on disk, pairing by ticket and a background
//! loop that syncs with every paired device.
//!
//! Apps hold a [`Device`], read and write its [`Store`] (then [`Device::save`]), hand out
//! [`Device::ticket`] to pair another device, and call [`Device::connect`] to pair with a ticket
//! and keep syncing. What other devices send is saved as it arrives.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::home::Home;
use crate::net::{Node, Relays, Ticket, new_secret_key};
use crate::store::{Replicated, Store};

/// How often a connected device syncs with its paired devices.
pub const SYNC_EVERY: Duration = Duration::from_secs(2);
/// How long one paired device gets to answer a sync.
pub const SYNC_WAIT: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn other(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

/// A device: a store, its key and the devices it is paired with.
pub struct Device<T: Replicated> {
    home: Option<Arc<Home>>,
    key: [u8; 32],
    name: String,
    relays: Relays,
    store: Arc<Mutex<Store<T>>>,
    node: tokio::sync::Mutex<Option<Arc<Node<T>>>>,
    sync_loop: Mutex<Option<JoinHandle<()>>>,
    connected: Arc<AtomicBool>,
    remote: Arc<AtomicU64>,
}

impl<T: Replicated> Device<T> {
    /// Opens the device kept in `dir` (created on first save), or an in-memory one.
    pub fn open(dir: Option<PathBuf>, relays: Relays) -> std::io::Result<Self> {
        let home = dir.map(|d| Arc::new(Home::new(d)));
        let (store, key) = match &home {
            Some(h) => (h.store()?, h.key()?),
            None => (Store::new(), new_secret_key()),
        };
        let name = crate::digest(&key)[..6]
            .iter()
            .fold(String::new(), |mut s, b| {
                use std::fmt::Write;
                let _ = write!(s, "{b:02x}");
                s
            });
        Ok(Self {
            home,
            key,
            name,
            relays,
            store: Arc::new(Mutex::new(store)),
            node: tokio::sync::Mutex::new(None),
            sync_loop: Mutex::new(None),
            connected: Arc::new(AtomicBool::new(false)),
            remote: Arc::new(AtomicU64::new(0)),
        })
    }

    /// A short stable name for this device, for [`crate::Stamp`]s and per-device counters.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The store. Call [`Device::save`] after writing to it.
    #[must_use]
    pub const fn store(&self) -> &Arc<Mutex<Store<T>>> {
        &self.store
    }

    /// Whether this device keeps its store in a folder ([`Device::save`] writes it).
    #[must_use]
    pub const fn has_home(&self) -> bool {
        self.home.is_some()
    }

    /// Writes the store to disk (nothing for an in-memory device).
    pub fn save(&self) -> std::io::Result<()> {
        self.home
            .as_ref()
            .map_or(Ok(()), |h| h.save_store(&lock(&self.store)))
    }

    /// Whether the last sync reached at least one paired device.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Counts syncs that changed this store (from either side), so an app can tell when to
    /// re-read after another device's writes arrive.
    #[must_use]
    pub fn remote_changes(&self) -> u64 {
        self.remote.load(Ordering::Relaxed)
    }

    /// How many devices this one is paired with.
    #[must_use]
    pub fn paired(&self) -> usize {
        // The running node knows a pairing before it reaches the disk.
        if let Ok(slot) = self.node.try_lock()
            && let Some(node) = slot.as_ref()
        {
            return node.trusted().len();
        }
        self.home.as_ref().map_or(0, |h| h.trusted().len())
    }

    /// A one-time ticket another device passes to [`Device::connect`] to pair with this one.
    /// This device listens for it until [`Device::disconnect`].
    pub async fn ticket(&self) -> std::io::Result<String> {
        Ok(self.node().await?.ticket().to_text())
    }

    /// Pairs with the device that made `ticket` (when not empty), then syncs with every paired
    /// device every [`SYNC_EVERY`] until [`Device::disconnect`]. Must run inside a tokio runtime.
    #[allow(
        clippy::significant_drop_tightening,
        reason = "the slot stays locked while the loop starts"
    )]
    pub async fn connect(&self, ticket: &str) -> std::io::Result<()> {
        let node = self.node().await?;
        let ticket = ticket.trim();
        if ticket.is_empty() {
            if node.trusted().is_empty() {
                return Err(other("pair with a device first: enter its ticket"));
            }
        } else {
            let parsed = Ticket::from_text(ticket)?;
            if !node.pair(&parsed).await?.is_empty() {
                self.remote.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(home) = &self.home {
                let mut peers = home.peers();
                peers.insert(parsed.id, parsed.addrs.clone());
                home.save_peers(&peers)?;
            }
            self.save()?;
            self.connected.store(true, Ordering::Relaxed);
        }
        let mut slot = lock(&self.sync_loop);
        if slot.as_ref().is_none_or(JoinHandle::is_finished) {
            *slot = Some(tokio::spawn(sync_loop(
                Arc::downgrade(&node),
                self.home.clone(),
                self.store.clone(),
                self.connected.clone(),
                self.remote.clone(),
            )));
        }
        Ok(())
    }

    /// Syncs with every paired device once now. Returns the keys that changed here.
    pub async fn sync_now(&self) -> std::io::Result<Vec<String>> {
        let node = self.node().await?;
        let (changed, failed) = node.sync_peers(&self.peers(&node), SYNC_WAIT).await;
        self.connected
            .store(node.trusted().len() > failed.len(), Ordering::Relaxed);
        if !changed.is_empty() {
            self.remote.fetch_add(1, Ordering::Relaxed);
            self.save()?;
        }
        Ok(changed)
    }

    /// Stops syncing and listening.
    pub async fn disconnect(&self) {
        let task = lock(&self.sync_loop).take();
        if let Some(task) = task {
            task.abort();
        }
        self.connected.store(false, Ordering::Relaxed);
        let node = self.node.lock().await.take();
        if let Some(node) = node.and_then(|n| Arc::try_unwrap(n).ok()) {
            node.close().await;
        }
    }

    fn peers(&self, node: &Node<T>) -> crate::home::Peers {
        self.home.as_ref().map_or_else(
            || {
                node.trusted()
                    .into_iter()
                    .map(|id| (id, Vec::new()))
                    .collect()
            },
            |h| h.peers(),
        )
    }

    /// Binds this device's node on first use; it saves what other devices send it.
    #[allow(clippy::significant_drop_tightening, reason = "one bind at a time")]
    async fn node(&self) -> std::io::Result<Arc<Node<T>>> {
        let mut slot = self.node.lock().await;
        if let Some(node) = slot.as_ref() {
            return Ok(node.clone());
        }
        let trusted = self
            .home
            .as_ref()
            .map_or_else(Default::default, |h| h.trusted());
        let node = Arc::new(Node::bind(self.key, self.relays, self.store.clone(), trusted).await?);
        let mut changes = node.changes();
        let watcher = Arc::downgrade(&node);
        let home = self.home.clone();
        let store = self.store.clone();
        let remote = self.remote.clone();
        tokio::spawn(async move {
            // Another device synced or paired: keep its items and remember it.
            loop {
                match changes.recv().await {
                    Ok(keys) if keys.is_empty() => {}
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        remote.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
                let (Some(node), Some(home)) = (watcher.upgrade(), &home) else {
                    continue;
                };
                let mut peers = home.peers();
                for id in node.trusted() {
                    peers.entry(id).or_default();
                }
                let _ = home.save_peers(&peers);
                let _ = home.save_store(&lock(&store));
            }
        });
        *slot = Some(node.clone());
        Ok(node)
    }
}

impl<T: Replicated> Drop for Device<T> {
    fn drop(&mut self) {
        let task = lock(&self.sync_loop).take();
        if let Some(task) = task {
            task.abort();
        }
    }
}

async fn sync_loop<T: Replicated>(
    node: Weak<Node<T>>,
    home: Option<Arc<Home>>,
    store: Arc<Mutex<Store<T>>>,
    connected: Arc<AtomicBool>,
    remote: Arc<AtomicU64>,
) {
    while let Some(n) = node.upgrade() {
        let peers = home.as_ref().map_or_else(
            || n.trusted().into_iter().map(|id| (id, Vec::new())).collect(),
            |h| h.peers(),
        );
        let (changed, failed) = n.sync_peers(&peers, SYNC_WAIT).await;
        connected.store(n.trusted().len() > failed.len(), Ordering::Relaxed);
        if !changed.is_empty() {
            remote.fetch_add(1, Ordering::Relaxed);
            if let Some(home) = &home {
                let _ = home.save_store(&lock(&store));
            }
        }
        drop(n);
        tokio::time::sleep(SYNC_EVERY).await;
    }
}
