//! Sync between devices over iroh QUIC.
//!
//! A [`Node`] is one device: an iroh endpoint whose id is the public half of its secret key,
//! the [`Store`] it serves, and the ids of devices it trusts. Devices need no account and no
//! server of their own. With [`Relays::Default`] iroh finds a peer by its id (n0's public
//! address lookup) and connects directly, through NATs where it can and through a public relay
//! where it can't; the connection is end-to-end encrypted to the peer's key either way.
//!
//! **Pairing.** A device trusts nobody at first. [`Node::ticket`] makes a one-time ticket (its id,
//! a fresh secret, its local addresses), shown as text or a QR code on one device and entered on
//! the other: [`Node::pair`] connects, proves the secret, and from then on each trusts the
//! other's id. A ticket works once. Connections from ids that aren't trusted and bring no valid
//! secret are closed before anything is read. The app keeps [`Node::trusted`] and the secret key
//! between runs.
//!
//! An app with a pairing of its own (say, two devices that see each other on the local network)
//! runs it on the same endpoint with [`Node::accept_app`], then calls [`Node::trust`].
//!
//! **Wire** (ALPN [`ALPN`], one bidirectional stream, frames of `u32be length || postcard`):
//! the dialer sends `Hello { secret, summary }`; the listener answers `Reply { items, summary }`
//! with its items the dialer lacks or holds differently; the dialer merges them and sends
//! `Final { items }` with what the listener still lacks; the listener merges and answers one
//! byte. Both then hold the same items ([`Store::sync`] is the same steps in one process).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

use crate::store::{Replicated, Store, Summary};

/// The sync protocol's ALPN.
pub const ALPN: &[u8] = b"meld/sync/1";
/// The largest frame read: a whole store's worth of saves fits.
const MAX_FRAME: usize = 256 << 20;
/// How long one sync may take.
const TIMEOUT: Duration = Duration::from_secs(60);
/// Close code: not trusted.
const NOT_TRUSTED: u32 = 1;

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Where a node can be reached from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relays {
    /// iroh's defaults: n0's public relays and address lookup, so peers find each other by id
    /// across networks.
    Default,
    /// Direct addresses only (one network, or tests).
    Disabled,
}

/// A new secret key for a device's first run.
#[must_use]
pub fn new_secret_key() -> [u8; 32] {
    SecretKey::generate().to_bytes()
}

/// What a device needs to pair with another: its id, a one-time secret, and where it was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub id: [u8; 32],
    pub secret: [u8; 32],
    pub addrs: Vec<SocketAddr>,
}

impl Ticket {
    /// The ticket as text (`meld1` and hex), to show or put in a QR code.
    #[must_use]
    pub fn to_text(&self) -> String {
        let bytes = postcard::to_allocvec(self).unwrap_or_default();
        let mut s = String::from("meld1");
        for b in bytes {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    /// A ticket from [`Ticket::to_text`].
    pub fn from_text(text: &str) -> io::Result<Self> {
        let hex = text
            .trim()
            .strip_prefix("meld1")
            .ok_or_else(|| other("not a meld ticket"))?;
        let bytes = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2).unwrap_or("zz"), 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(other)?;
        postcard::from_bytes(&bytes).map_err(other)
    }
}

#[derive(Serialize, Deserialize)]
struct Hello {
    secret: Option<[u8; 32]>,
    summary: Summary,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "T: Replicated")]
struct Reply<T> {
    items: Vec<(String, T)>,
    summary: Summary,
}

#[derive(Serialize, Deserialize)]
#[serde(bound = "T: Replicated")]
struct Final<T> {
    items: Vec<(String, T)>,
}

async fn send<M: Serialize + Sync>(s: &mut SendStream, m: &M) -> io::Result<()> {
    let bytes = postcard::to_allocvec(m).map_err(other)?;
    let len = u32::try_from(bytes.len()).map_err(other)?;
    s.write_all(&len.to_be_bytes()).await.map_err(other)?;
    s.write_all(&bytes).await.map_err(other)
}

async fn recv<M: for<'de> Deserialize<'de>>(r: &mut RecvStream) -> io::Result<M> {
    let mut len = [0; 4];
    r.read_exact(&mut len).await.map_err(other)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(other("frame too large"));
    }
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await.map_err(other)?;
    postcard::from_bytes(&buf).map_err(other)
}

struct Shared<T: Replicated> {
    store: Arc<Mutex<Store<T>>>,
    trusted: Mutex<BTreeSet<[u8; 32]>>,
    /// The secret of the ticket handed out last, until it is used.
    pairing: Mutex<Option<[u8; 32]>>,
    /// Keys changed here by syncs other devices started.
    changes: broadcast::Sender<Vec<String>>,
    /// The app's own protocol and who takes its connections ([`Node::accept_app`]).
    app: Mutex<Option<(Vec<u8>, mpsc::Sender<Connection>)>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One device's end of sync.
pub struct Node<T: Replicated> {
    endpoint: Endpoint,
    shared: Arc<Shared<T>>,
    accept: tokio::task::JoinHandle<()>,
}

impl<T: Replicated> Node<T> {
    /// Starts a node with this device's secret key (keep it: it is the device's identity),
    /// serving `store`, trusting `trusted`.
    pub async fn bind(
        secret_key: [u8; 32],
        relays: Relays,
        store: Arc<Mutex<Store<T>>>,
        trusted: BTreeSet<[u8; 32]>,
    ) -> io::Result<Self> {
        let secret = SecretKey::from_bytes(&secret_key);
        let builder = match relays {
            Relays::Default => Endpoint::builder(presets::N0),
            Relays::Disabled => Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled),
        };
        let endpoint = builder
            .secret_key(secret)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(other)?;
        let shared = Arc::new(Shared {
            store,
            trusted: Mutex::new(trusted),
            pairing: Mutex::new(None),
            changes: broadcast::channel(16).0,
            app: Mutex::new(None),
        });
        let accept = tokio::spawn(accept_loop(endpoint.clone(), shared.clone()));
        Ok(Self {
            endpoint,
            shared,
            accept,
        })
    }

    /// This device's id.
    #[must_use]
    pub fn id(&self) -> [u8; 32] {
        *self.endpoint.id().as_bytes()
    }

    /// The store this node serves.
    #[must_use]
    pub fn store(&self) -> Arc<Mutex<Store<T>>> {
        self.shared.store.clone()
    }

    /// The ids of the devices this one trusts, to keep between runs.
    #[must_use]
    pub fn trusted(&self) -> BTreeSet<[u8; 32]> {
        lock(&self.shared.trusted).clone()
    }

    /// The node's endpoint, for an address lookup of the app's (mDNS on the local network) or a
    /// connection of its own protocol. Its ALPNs are the node's: use [`Node::accept_app`].
    #[must_use]
    pub const fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Trusts a device the app has paired with by a protocol of its own.
    pub fn trust(&self, id: [u8; 32]) {
        lock(&self.shared.trusted).insert(id);
    }

    /// Takes connections that speak `alpn` too, on the same endpoint, from any device: trusted or
    /// not is for the app to say, and none of them can reach the store. A new call replaces the
    /// last. Connections the app is too slow to take are closed.
    #[must_use]
    pub fn accept_app(&self, alpn: &[u8]) -> mpsc::Receiver<Connection> {
        let (tx, rx) = mpsc::channel(4);
        *lock(&self.shared.app) = Some((alpn.to_vec(), tx));
        self.endpoint.set_alpns(vec![ALPN.to_vec(), alpn.to_vec()]);
        rx
    }

    /// Stops trusting a device.
    pub fn forget(&self, id: &[u8; 32]) {
        lock(&self.shared.trusted).remove(id);
    }

    /// Each sync another device started, with the keys it changed here (empty for a pairing
    /// or a sync with nothing new).
    #[must_use]
    pub fn changes(&self) -> broadcast::Receiver<Vec<String>> {
        self.shared.changes.subscribe()
    }

    /// A one-time pairing ticket. A new one replaces the last.
    #[must_use]
    pub fn ticket(&self) -> Ticket {
        let secret = SecretKey::generate().to_bytes();
        *lock(&self.shared.pairing) = Some(secret);
        Ticket {
            id: self.id(),
            secret,
            addrs: self.endpoint.addr().ip_addrs().copied().collect(),
        }
    }

    /// Pairs with the device that made `ticket` and syncs with it. Returns the keys that
    /// changed here.
    pub async fn pair(&self, ticket: &Ticket) -> io::Result<Vec<String>> {
        let changed = self
            .exchange(ticket.id, &ticket.addrs, Some(ticket.secret))
            .await?;
        lock(&self.shared.trusted).insert(ticket.id);
        Ok(changed)
    }

    /// Syncs with a trusted device. `addrs` are hints (from its ticket); with
    /// [`Relays::Default`] its id alone is enough. Returns the keys that changed here.
    pub async fn sync_with(&self, id: [u8; 32], addrs: &[SocketAddr]) -> io::Result<Vec<String>> {
        if !lock(&self.shared.trusted).contains(&id) {
            return Err(other("not paired with that device"));
        }
        self.exchange(id, addrs, None).await
    }

    /// Syncs with each of `peers` (ids with address hints, [`crate::home::Home::peers`]) that
    /// it trusts, giving each `wait` to answer. Returns the keys that changed here and the
    /// devices it couldn't reach.
    pub async fn sync_peers(
        &self,
        peers: &crate::home::Peers,
        wait: Duration,
    ) -> (Vec<String>, Vec<([u8; 32], io::Error)>) {
        let mut changed = Vec::new();
        let mut failed = Vec::new();
        for (id, addrs) in peers {
            if !lock(&self.shared.trusted).contains(id) {
                continue;
            }
            match tokio::time::timeout(wait, self.exchange(*id, addrs, None)).await {
                Ok(Ok(c)) => changed.extend(c),
                Ok(Err(e)) => failed.push((*id, e)),
                Err(_) => failed.push((*id, other("not reachable"))),
            }
        }
        changed.sort();
        changed.dedup();
        (changed, failed)
    }

    /// This device's addresses now, to save with its id on the other side.
    #[must_use]
    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.endpoint.addr().ip_addrs().copied().collect()
    }

    /// Syncs with every trusted device it can reach. Returns the keys that changed here and
    /// the devices it couldn't reach.
    pub async fn sync_all(&self) -> (Vec<String>, Vec<([u8; 32], io::Error)>) {
        let mut changed = Vec::new();
        let mut failed = Vec::new();
        for id in self.trusted() {
            match self.exchange(id, &[], None).await {
                Ok(c) => changed.extend(c),
                Err(e) => failed.push((id, e)),
            }
        }
        changed.sort();
        changed.dedup();
        (changed, failed)
    }

    async fn exchange(
        &self,
        id: [u8; 32],
        addrs: &[SocketAddr],
        secret: Option<[u8; 32]>,
    ) -> io::Result<Vec<String>> {
        let peer = EndpointId::from_bytes(&id).map_err(other)?;
        let mut addr = EndpointAddr::new(peer);
        for a in addrs {
            addr = addr.with_ip_addr(*a);
        }
        tokio::time::timeout(TIMEOUT, async {
            let conn = self.endpoint.connect(addr, ALPN).await.map_err(other)?;
            let (mut tx, mut rx) = conn.open_bi().await.map_err(other)?;
            let summary = lock(&self.shared.store).summary();
            send(&mut tx, &Hello { secret, summary }).await?;
            let reply: Reply<T> = recv(&mut rx).await?;
            let (changed, items) = {
                let mut store = lock(&self.shared.store);
                let changed = store.absorb(&reply.items);
                (changed, store.missing_from(&reply.summary))
            };
            send(&mut tx, &Final { items }).await?;
            tx.finish().map_err(other)?;
            let mut done = [0; 1];
            rx.read_exact(&mut done).await.map_err(other)?;
            conn.close(VarInt::from_u32(0), b"done");
            Ok(changed)
        })
        .await
        .map_err(|_| other("sync timed out"))?
    }

    /// Closes the endpoint.
    pub async fn close(self) {
        self.accept.abort();
        self.endpoint.close().await;
    }
}

async fn accept_loop<T: Replicated>(endpoint: Endpoint, shared: Arc<Shared<T>>) {
    while let Some(incoming) = endpoint.accept().await {
        let shared = shared.clone();
        tokio::spawn(async move {
            let Ok(Ok(conn)) = tokio::time::timeout(TIMEOUT, incoming).await else {
                return;
            };
            if conn.alpn() != ALPN {
                let app = lock(&shared.app)
                    .as_ref()
                    .filter(|(alpn, _)| conn.alpn() == alpn.as_slice())
                    .map(|(_, tx)| tx.clone());
                if let Some(app) = app {
                    // Dropping a connection that isn't taken closes it.
                    let _ = app.try_send(conn);
                }
                return;
            }
            // Every finished sync is announced, even one that changed nothing (a pairing).
            if let Ok(Ok(changed)) = tokio::time::timeout(TIMEOUT, serve(&conn, &shared)).await {
                let _ = shared.changes.send(changed);
            }
        });
    }
}

async fn serve<T: Replicated>(conn: &Connection, shared: &Shared<T>) -> io::Result<Vec<String>> {
    let (mut tx, mut rx) = conn.accept_bi().await.map_err(other)?;
    let hello: Hello = recv(&mut rx).await?;
    let remote = *conn.remote_id().as_bytes();
    let trusted = lock(&shared.trusted).contains(&remote);
    if !trusted {
        let paired = {
            let mut pairing = lock(&shared.pairing);
            let ok = hello.secret.is_some() && hello.secret == *pairing;
            if ok {
                *pairing = None; // one use
            }
            ok
        };
        if paired {
            lock(&shared.trusted).insert(remote);
        } else {
            conn.close(VarInt::from_u32(NOT_TRUSTED), b"not trusted");
            return Err(other("not trusted"));
        }
    }
    let reply = {
        let store = lock(&shared.store);
        Reply {
            items: store.missing_from(&hello.summary),
            summary: store.summary(),
        }
    };
    send(&mut tx, &reply).await?;
    let fin: Final<T> = recv(&mut rx).await?;
    let changed = lock(&shared.store).absorb(&fin.items);
    tx.write_all(&[1]).await.map_err(other)?;
    tx.finish().map_err(other)?;
    conn.closed().await;
    Ok(changed)
}
