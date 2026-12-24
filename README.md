# meld

Records that merge field by field, synced directly between a person's own devices. No account and no server.

Each field carries its own merge rule, so two devices that were both used offline end up with the same record, whichever order they sync in. It was written for save files, where "last write wins" loses progress: the highest score, every item either device collected, and the story from whichever copy is further along.

```rust
use meld::{Doc, Stamp, Store};

let (mut phone, mut laptop) = (Store::<Doc>::new(), Store::<Doc>::new());

let mut save = Doc::new();
save.max("bolts", 1_200);
save.insert("weapons", "wrench");
save.set("name", "Slot 1", Stamp::now("phone"));
phone.put("slot1", &save);

let mut save = Doc::new();
save.max("bolts", 950);
save.insert("weapons", "blaster");
laptop.put("slot1", &save);

Store::sync(&mut phone, &mut laptop);

// Both now have 1,200 bolts, both weapons and the name.
assert_eq!(phone.summary(), laptop.summary());
assert_eq!(phone.get("slot1").unwrap().value("bolts"), Some(1_200.into()));
```

## Merge rules

`max`, `min`, a set that grows (`insert`), bit flags, last writer wins (`set`), a counter per device, "furthest progress wins" for a whole group of fields, and conflicts kept side by side until your code decides. You can add your own in Rust with `rules::Lattice` for a field or `Replicated` for a whole item.

## Between devices

With the `iroh` feature (on by default), `device::Device` keeps the store, the device's key and its paired devices in a folder. Pair two devices once with a one-time ticket, and they sync directly over [iroh](https://github.com/n0-computer/iroh), encrypted end to end. When a direct connection isn't possible, iroh's public relays pass the encrypted traffic on. `meld-peer` is an optional always-on device for people whose devices are rarely on at the same time.

[docs/DESIGN.md](docs/DESIGN.md) explains the model and the protocol, and [docs/VS_LORO.md](docs/VS_LORO.md) compares it with Loro.

## Status

Young. The API can change, and it isn't on crates.io yet. [Aphelion](https://github.com/petralithic/aphelion) uses it for save sync. Syncing between different networks through the relays hasn't been tested much.

It isn't for collaborative text editing or for keeping history. Use [Loro](https://loro.dev) or [Automerge](https://automerge.org) for that.

## License

MIT or Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
