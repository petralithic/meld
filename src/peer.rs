//! The always-on relay loop behind `meld-peer`, for apps that ship their own relay binary.

use std::sync::{Arc, Mutex};

use crate::Replicated;
use crate::home::Home;
use crate::net::{Node, Relays};

/// Serves the store in `home` until the process ends.
///
/// It prints and writes a one-time pairing ticket (`home/ticket`), saves the store after every sync, remembers devices that pair and hands
/// out a fresh ticket each time one is used.
pub async fn serve<T: Replicated>(home: &Home, relays: Relays) -> std::io::Result<()> {
    let store = Arc::new(Mutex::new(home.store::<T>()?));
    let node = Node::bind(home.key()?, relays, store.clone(), home.trusted()).await?;
    let mut changes = node.changes();
    let write_ticket = |node: &Node<T>| -> std::io::Result<()> {
        let t = node.ticket().to_text();
        // Whoever can read the ticket can pair, so only the owner may read it.
        let path = home.dir.join("ticket");
        std::fs::write(&path, &t)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        println!("ticket {t}");
        Ok(())
    };
    write_ticket(&node)?;
    let mut known = node.trusted();
    loop {
        let keys = match changes.recv().await {
            Ok(k) => k,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => Vec::new(),
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        home.save_store(
            &store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )?;
        let trusted = node.trusted();
        if trusted != known {
            // Someone paired: keep them, and hand out a fresh ticket.
            let mut peers = home.peers();
            for id in &trusted {
                peers.entry(*id).or_default();
            }
            home.save_peers(&peers)?;
            known = trusted;
            write_ticket(&node)?;
        }
        if !keys.is_empty() {
            println!("synced {} item(s)", keys.len());
        }
    }
    Ok(())
}
