use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use meld::{Doc, Field, Stamp, Store, Value};

fn st(ms: u64, d: &str) -> Stamp {
    Stamp {
        ms,
        device: d.into(),
    }
}

/// Three devices' edits, one of each rule.
fn edits() -> [Doc; 3] {
    let mut mac = Doc::new();
    mac.max("bolts", 500);
    mac.insert("weapons", "lancer");
    mac.bits("skills", &[0b01]);
    mac.set("name", "Ratchet", st(10, "mac"));
    mac.count("balance", "mac", 30);
    let mut story = Doc::new();
    story.set("checkpoint", "zolar-3", st(1, "mac"));
    mac.furthest("story", 12, story);
    mac.decide("difficulty", "hard", st(5, "mac"));

    let mut phone = Doc::new();
    phone.max("bolts", 9_000);
    phone.insert("weapons", "buzz-blades");
    phone.bits("skills", &[0b10, 0b1]);
    phone.set("name", "Clank", st(20, "phone"));
    phone.count("balance", "phone", -7);
    let mut story = Doc::new();
    story.set("checkpoint", "zolar-1", st(2, "phone"));
    phone.furthest("story", 11, story);
    phone.decide("difficulty", "easy", st(6, "phone"));

    let mut deck = Doc::new();
    deck.min("best_ms", 61_000);
    deck.count("balance", "deck", 5);
    [mac, phone, deck]
}

#[test]
fn every_order_converges_on_the_same_doc() {
    let [a, b, c] = edits();
    let merge = |x: &Doc, y: &Doc, z: &Doc| {
        let mut d = x.clone();
        d.merge(y);
        d.merge(z);
        d.merge(x); // twice changes nothing
        d
    };
    let all = [
        merge(&a, &b, &c),
        merge(&a, &c, &b),
        merge(&b, &a, &c),
        merge(&b, &c, &a),
        merge(&c, &a, &b),
        merge(&c, &b, &a),
    ];
    assert!(all.iter().all(|d| d == &all[0]));
    let d = &all[0];
    assert_eq!(d.value("bolts"), Some(Value::Int(9_000)));
    assert_eq!(d.value("balance"), Some(Value::Int(28)));
    assert_eq!(d.value("name"), Some("Clank".into()));
    assert_eq!(d.value("skills"), Some(Value::Bytes(vec![0b11, 0b1])));
    assert_eq!(
        d.value("story"),
        Some(Value::Int(12)),
        "the Mac's story, whole"
    );
    let Some(Field::Furthest(_, story)) = d.get("story") else {
        panic!()
    };
    assert_eq!(story.value("checkpoint"), Some("zolar-3".into()));
    assert_eq!(
        d.value("difficulty"),
        None,
        "two concurrent writes: a conflict"
    );
}

#[test]
fn a_resolver_settles_a_conflict_and_every_device_takes_it() {
    let [mut mac, phone, _] = edits();
    mac.merge(&phone);
    assert_eq!(
        mac.conflicts(),
        vec![("difficulty".into(), vec!["easy".into(), "hard".into()])]
    );
    // A stand-in for an LLM or a typed decision model: the harder setting wins.
    let pick_hard =
        |_: &str, c: &[Value], _: &Doc| c.iter().find(|v| **v == "hard".into()).cloned();
    assert_eq!(
        mac.resolve(&pick_hard, "mac"),
        vec!["difficulty".to_owned()]
    );
    assert_eq!(mac.value("difficulty"), Some("hard".into()));
    let mut phone = phone;
    phone.merge(&mac);
    assert_eq!(
        phone.value("difficulty"),
        Some("hard".into()),
        "the decision synced"
    );
    assert_eq!(phone.conflicts(), vec![]);
}

#[test]
fn stores_sync_both_ways() {
    let [mac, phone, _] = edits();
    let (mut a, mut b) = (Store::new(), Store::new());
    a.put("slot1", &mac);
    a.put("only-mac", &Doc::new());
    b.put("slot1", &phone);
    b.put("only-phone", &Doc::new());
    Store::sync(&mut a, &mut b);
    assert_eq!(a.summary(), b.summary());
    assert_eq!(a.items.len(), 3);
    let again = Store::<Doc>::decode(&a.encode()).unwrap();
    assert_eq!(again.summary(), a.summary());
}

/// Kept digests follow every change, and a sync after a digest was kept still sees the change.
#[test]
fn kept_digests_follow_changes() {
    let [mac, phone, pc] = edits();
    let (mut a, mut b) = (Store::new(), Store::new());
    a.put("slot1", &mac);
    b.put("slot1", &mac);
    Store::sync(&mut a, &mut b);
    let kept = a.summary(); // digests now kept on both sides
    assert_eq!(kept, b.summary());

    a.items.get_mut("slot1").unwrap().max("bolts", 99_999);
    assert_ne!(a.summary(), kept, "get_mut drops the kept digest");
    assert_eq!(a.summary()["slot1"], a.get("slot1").unwrap().digest());

    b.put("slot1", &phone);
    assert_eq!(b.summary()["slot1"], b.get("slot1").unwrap().digest());
    Store::sync(&mut a, &mut b);
    let mut want = mac;
    want.max("bolts", 99_999);
    want.merge(&phone);
    assert_eq!(a.get("slot1"), Some(&want));
    assert_eq!(b.get("slot1"), Some(&want));
    assert_eq!(a.summary(), b.summary());

    // What the network runs: summaries, missing_from, absorb, on stores with kept digests.
    let mut c = Store::new();
    c.put("slot1", &pc);
    let _ = (c.summary(), a.summary());
    let to_c = a.missing_from(&c.summary());
    assert_eq!(c.absorb(&to_c), vec!["slot1".to_owned()]);
    let back = c.missing_from(&a.summary());
    assert_eq!(a.absorb(&back), vec!["slot1".to_owned()]);
    assert_eq!(a.summary(), c.summary());
    assert!(a.absorb(&back).is_empty(), "merging again changes nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_pair_then_sync_over_iroh() {
    use meld::net::{Node, Relays};
    let [mac, phone, _] = edits();
    let store = |k: &str, d: &Doc| {
        let mut s = Store::new();
        s.put(k, d);
        Arc::new(Mutex::new(s))
    };
    let a = Node::bind(
        meld::net::new_secret_key(),
        Relays::Disabled,
        store("slot1", &mac),
        BTreeSet::new(),
    )
    .await
    .unwrap();
    let b = Node::bind(
        meld::net::new_secret_key(),
        Relays::Disabled,
        store("slot1", &phone),
        BTreeSet::new(),
    )
    .await
    .unwrap();
    let ticket = meld::net::Ticket::from_text(&a.ticket().to_text()).unwrap();
    let mut a_changes = a.changes();

    let changed = b.pair(&ticket).await.unwrap();
    assert_eq!(changed, vec!["slot1".to_owned()]);
    assert_eq!(a_changes.recv().await.unwrap(), vec!["slot1".to_owned()]);
    assert_eq!(
        a.store().lock().unwrap().summary(),
        b.store().lock().unwrap().summary(),
        "both hold the merge"
    );
    assert!(a.trusted().contains(&b.id()) && b.trusted().contains(&a.id()));

    // The ticket was one use: a third device with it is turned away.
    let c = Node::bind(
        meld::net::new_secret_key(),
        Relays::Disabled,
        store("x", &Doc::new()),
        BTreeSet::new(),
    )
    .await
    .unwrap();
    assert!(c.pair(&ticket).await.is_err());
    assert!(a.store().lock().unwrap().get("x").is_none());

    // Paired: later changes sync with the id alone (plus an address hint here, no relays).
    b.store()
        .lock()
        .unwrap()
        .items
        .get_mut("slot1")
        .unwrap()
        .max("bolts", 12_345);
    b.sync_with(a.id(), &ticket.addrs).await.unwrap();
    assert_eq!(
        a.store()
            .lock()
            .unwrap()
            .get("slot1")
            .unwrap()
            .value("bolts"),
        Some(Value::Int(12_345))
    );
    for n in [a, b, c] {
        n.close().await;
    }
}

/// A rule written in Rust: per-area collectible counts, highest per area, with the area's
/// picked-up object bits unioned (a cut-down A Crack in Time level record).
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
struct Level {
    counts: Vec<u8>,
    objects: Vec<u8>,
}

impl meld::rules::Lattice for Level {
    const NAME: &'static str = "test.level/1";
    fn join(&mut self, o: &Self) {
        for (i, &c) in o.counts.iter().enumerate() {
            if i < self.counts.len() {
                self.counts[i] = self.counts[i].max(c);
            } else {
                self.counts.push(c);
            }
        }
        for (i, &b) in o.objects.iter().enumerate() {
            if i < self.objects.len() {
                self.objects[i] |= b;
            } else {
                self.objects.push(b);
            }
        }
    }
}

#[test]
fn a_compiled_in_rule_merges_its_field() {
    let mut a = Doc::new();
    a.custom(
        "zolar",
        &Level {
            counts: vec![3, 0],
            objects: vec![0b0011],
        },
    );
    let mut b = Doc::new();
    b.custom(
        "zolar",
        &Level {
            counts: vec![1, 2],
            objects: vec![0b0100],
        },
    );
    let mut ab = a.clone();
    ab.merge(&b);
    let mut ba = b;
    ba.merge(&a);
    assert_eq!(ab, ba);
    assert_eq!(
        ab.get_custom::<Level>("zolar"),
        Some(Level {
            counts: vec![3, 2],
            objects: vec![0b0111]
        })
    );
}

#[test]
fn heads_keep_concurrent_versions_until_one_replaces_them() {
    use meld::Heads;
    let base = {
        let mut h = Heads::new();
        h.write(b"v0".to_vec(), st(1, "mac"));
        h
    };
    let (mut mac, mut phone) = (base.clone(), base);
    mac.write(b"mac".to_vec(), st(5, "mac"));
    phone.write(b"phone".to_vec(), st(6, "phone"));
    let mut relay = Heads::new();
    relay.merge(&phone);
    relay.merge(&mac);
    let mut other = mac.clone();
    other.merge(&phone);
    assert_eq!(relay, other, "order-free");
    assert_eq!(relay.settled(), None);
    assert_eq!(relay.contents(), vec![&b"mac"[..], &b"phone"[..]]);
    // The app merges the two and writes the result, which replaces both.
    other.write(b"merged".to_vec(), st(7, "mac"));
    relay.merge(&other);
    assert_eq!(relay.settled(), Some(&b"merged"[..]));
    phone.merge(&relay);
    assert_eq!(phone.settled(), Some(&b"merged"[..]));
}

/// The Mac and the phone are never on together: each syncs with an always-on peer.
#[tokio::test(flavor = "multi_thread")]
async fn a_peer_relays_between_devices_that_are_never_on_together() {
    use meld::Heads;
    use meld::net::{Node, Relays, new_secret_key};
    let empty = || Arc::new(Mutex::new(Store::<Heads>::new()));
    let peer = Node::bind(new_secret_key(), Relays::Disabled, empty(), BTreeSet::new())
        .await
        .unwrap();
    let mut slot = Heads::new();
    slot.write(b"phone save".to_vec(), st(1, "phone"));
    let phone_store = empty();
    phone_store.lock().unwrap().put("BCUS98124_SAVE_1", &slot);
    let phone = Node::bind(
        new_secret_key(),
        Relays::Disabled,
        phone_store,
        BTreeSet::new(),
    )
    .await
    .unwrap();
    phone.pair(&peer.ticket()).await.unwrap();
    let addrs = peer.addrs();
    phone.close().await;

    let mac = Node::bind(new_secret_key(), Relays::Disabled, empty(), BTreeSet::new())
        .await
        .unwrap();
    let changed = mac.pair(&peer.ticket()).await.unwrap();
    assert_eq!(changed, vec!["BCUS98124_SAVE_1".to_owned()]);
    let peers = std::collections::BTreeMap::from([(peer.id(), addrs)]);
    let (again, failed) = mac
        .sync_peers(&peers, std::time::Duration::from_secs(5))
        .await;
    assert!(again.is_empty() && failed.is_empty());
    assert_eq!(
        mac.store()
            .lock()
            .unwrap()
            .get("BCUS98124_SAVE_1")
            .unwrap()
            .settled(),
        Some(&b"phone save"[..])
    );
    mac.close().await;
    peer.close().await;
}

/// `Doc::digest` encodes by hand: it must hash the same bytes as the serde encoding.
#[test]
fn doc_digest_matches_serde_encoding() {
    let [mac, phone, pc] = edits();
    let mut all = mac.clone();
    all.merge(&phone);
    all.merge(&pc);
    let mut odd = Doc::new();
    for (i, v) in [
        Value::Null,
        Value::Bool(true),
        Value::Bool(false),
        Value::Int(0),
        Value::Int(-1),
        Value::Int(i64::MIN),
        Value::Int(i64::MAX),
        Value::Int(300),
        Value::Text(meld::CompactString::default()),
        Value::Text("é".repeat(200).into()),
        Value::Bytes(vec![0xff; 130]),
        Value::List(vec![Value::Int(-64), Value::List(vec![Value::Null])]),
    ]
    .into_iter()
    .enumerate()
    {
        odd.max(&format!("max{i}"), v.clone());
        odd.min(&format!("min{i}"), v.clone());
        odd.insert("set", v.clone());
        odd.set(
            &format!("lww{i}"),
            v.clone(),
            st(u64::MAX - i as u64, "device-x"),
        );
        odd.decide("pick", v, st(i as u64 * 1000, "d"));
    }
    odd.count("c", "a", -5);
    odd.count("c", "b", i64::MAX);
    odd.bits("bits", &[]);
    odd.furthest("group", Value::Null, all.clone());
    odd.0.insert(
        "custom".into(),
        Field::Custom("rule/2".into(), vec![1, 2, 3]),
    );
    // Big enough to be hashed in several runs (over 64 KiB).
    let mut big = Doc::new();
    for i in 0..3000_u32 {
        big.bits(&format!("b{i:05}"), &i.to_le_bytes().repeat(25));
    }
    for d in [Doc::new(), mac, phone, pc, all, odd, big] {
        assert_eq!(d.digest(), meld::digest(&d));
    }
}

/// Two app devices on this machine pair with a ticket; the second's background loop carries
/// later writes over, and both keep what they got on disk.
#[tokio::test(flavor = "multi_thread")]
async fn devices_pair_and_keep_syncing() {
    use meld::device::Device;
    use meld::net::Relays;
    let root = std::env::temp_dir().join(format!("meld-device-{}", std::process::id()));
    let (da, db) = (root.join("a"), root.join("b"));
    let a = Device::<Doc>::open(Some(da.clone()), Relays::Disabled).unwrap();
    let b = Device::<Doc>::open(Some(db.clone()), Relays::Disabled).unwrap();
    let mut doc = Doc::new();
    doc.max("x", 1);
    a.store().lock().unwrap().put("one", &doc);
    let ticket = a.ticket().await.unwrap();
    b.connect(&ticket).await.unwrap();
    assert!(b.is_connected());
    assert!(b.store().lock().unwrap().get("one").is_some());
    assert_eq!((a.paired(), b.paired()), (1, 1));

    a.store().lock().unwrap().put("two", &doc);
    let mut arrived = false;
    for _ in 0..50 {
        if b.store().lock().unwrap().get("two").is_some() {
            arrived = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(arrived, "b's loop never picked up a's later write");
    assert!(
        b.remote_changes() >= 2,
        "pairing and the later write both count"
    );
    b.disconnect().await;
    a.disconnect().await;
    drop(b);
    let reopened = Device::<Doc>::open(Some(db), Relays::Disabled).unwrap();
    assert!(reopened.store().lock().unwrap().get("two").is_some());
    assert_eq!(reopened.paired(), 1);
    let _ = std::fs::remove_dir_all(root);
}

/// Two decisions in a millisecond, or after the clock was set back: the last one stays.
#[test]
fn a_decision_stays_whatever_the_clock_says() {
    for times in [[5, 5, 5], [5, 9, 5]] {
        let mut d = Doc::new();
        for (i, &ms) in (0i64..).zip(&times) {
            d.decide("weapon", i, st(ms, "mac"));
            assert!(d.conflicts().is_empty(), "{times:?}");
            assert_eq!(d.value("weapon"), Some(i.into()), "{times:?}");
        }
    }
}

/// An app pairs two devices by its own protocol on the node's endpoint; until it says so, that
/// protocol opens nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_pairs_devices_by_its_own_protocol() {
    use iroh::endpoint::VarInt;
    use meld::net::{Node, Relays, new_secret_key};
    const APP: &[u8] = b"test/pair/1";
    let node = || async {
        let store = Arc::new(Mutex::new(Store::<Doc>::new()));
        Node::bind(new_secret_key(), Relays::Disabled, store, BTreeSet::new())
            .await
            .unwrap()
    };
    let (mac, phone) = (node().await, node().await);
    let mut item = Doc::new();
    item.max("bolts", 7);
    let store = mac.store();
    store.lock().unwrap().items.insert("slot".into(), item);
    let mut calls = mac.accept_app(APP);

    let addr = mac.endpoint().addr();
    let conn = phone.endpoint().connect(addr, APP).await.unwrap();
    let taken = calls.recv().await.unwrap();
    assert_eq!(*taken.remote_id().as_bytes(), phone.id());
    phone.trust(mac.id());
    let synced = phone.sync_with(mac.id(), &mac.addrs()).await;
    assert!(synced.is_err(), "the Mac hasn't trusted the phone yet");

    mac.trust(phone.id());
    conn.close(VarInt::from_u32(0), b"");
    let synced = phone.sync_with(mac.id(), &mac.addrs()).await.unwrap();
    assert_eq!(synced, ["slot"]);
}
