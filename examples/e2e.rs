//! End to end: two iroh nodes on localhost (relays off) pair, then sync 2,048 docs of 64
//! fields where half differ. Prints the wall time of the pairing sync and of a second sync
//! with nothing to send.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use meld::net::{Node, Relays};
use meld::{Doc, Store};

fn store(seed: u64) -> Store<Doc> {
    let mut s = Store::new();
    for i in 0..2048u64 {
        let mut d = Doc::new();
        let x = if i % 2 == 0 { i } else { i ^ seed };
        for f in 0..64 {
            d.max(
                &format!("f{f}"),
                i64::try_from((x * 31 + f) % 100_000).unwrap(),
            );
            d.insert(&format!("s{}", f % 8), format!("v{}", (x + f) % 50));
        }
        s.put(&format!("item{i:05}"), &d);
    }
    s
}

#[tokio::main]
async fn main() {
    let a = Node::bind(
        meld::net::new_secret_key(),
        Relays::Disabled,
        Arc::new(Mutex::new(store(7))),
        BTreeSet::new(),
    )
    .await
    .unwrap();
    let b = Node::bind(
        meld::net::new_secret_key(),
        Relays::Disabled,
        Arc::new(Mutex::new(store(9))),
        BTreeSet::new(),
    )
    .await
    .unwrap();
    let ticket = a.ticket();
    let t = Instant::now();
    let changed = b.pair(&ticket).await.unwrap();
    let first = t.elapsed();
    let t = Instant::now();
    b.sync_with(a.id(), &ticket.addrs).await.unwrap();
    let second = t.elapsed();
    assert_eq!(
        a.store().lock().unwrap().summary(),
        b.store().lock().unwrap().summary()
    );
    println!(
        "e2e: pair+sync {} changed in {:.1} ms; idle sync {:.1} ms",
        changed.len(),
        first.as_secs_f64() * 1e3,
        second.as_secs_f64() * 1e3
    );
    a.close().await;
    b.close().await;
}
