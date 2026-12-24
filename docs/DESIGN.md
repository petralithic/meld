# meld design

meld is for apps whose records merge field by field, such as game saves, and syncs devices directly over iroh, with no server.

## Why not Loro

Loro solves collaborative editing: character-level text, movable lists, trees, history. Many apps use none of that, only maps where the last writer wins, and storing a whole record as one value loses an edit when two devices change different fields. Aphelion's game saves need rules Loro doesn't have: the highest bolts, the union of weapons, the whole story block from the copy that is furthest along. What such apps need is a record whose fields each merge by their own rule.

## The model

- **State-based CRDT.** Each device holds whole states and merges them. Every rule is a join (order-free, and merging twice changes nothing), so devices that have seen the same states hold the same record however the syncs ran. No operation log, no history to keep.
- **Built-in rules** (`Field`): max, min, union, bits (OR), last writer by stamp, a per-device counter (spent on one device and earned on another both count), furthest progress (a group taken whole from the copy with the greater progress key), and decide.
- **Rules written in Rust** (`rules::Lattice`, or `Replicated` for a whole item), compiled into the app: a game's save layout, an app's domain type. A field records its rule's name. A device without that rule (an older build) keeps the greater encoded state, so it still converges, and the first device with the rule merges properly again.
- **Decide.** Concurrent writes stay side by side, a multi-value register: each write lists the writes it replaces. A `Resolver` picks one: a fixed rule, an LLM, or a decision model. The pick is itself a write that replaces the candidates, so every device takes it. Two devices deciding at once differently is a new conflict, settled the same way. Deterministic resolvers end in the same value.

## Sync

`Store::sync` is the whole protocol: one side sends digests by key, the other sends the items that differ plus its digests, the first merges and sends back what still differs. One and a half round trips, and both ends hold the same items.

Over the network, `net::Node` runs it on iroh QUIC (ALPN `meld/sync/1`):

- **Identity:** a device is its ed25519 key. The app keeps the secret key and the list of trusted ids.
- **Pairing:** `Node::ticket()` gives a one-time ticket (id, a fresh secret, local addresses), shown as text or a QR code. `Node::pair(ticket)` on the other device proves the secret, and from then on each trusts the other's id. A ticket works once. Connections from untrusted ids without a valid secret are closed before anything is read.
- **Reachability:** with `Relays::Default`, iroh finds a peer by its id through n0's public address lookup and connects directly, through NATs where it can and through n0's public relays where it can't. It needs no account and no server of your own. Traffic is end-to-end encrypted to the peer's key, and relays see only ciphertext. `Relays::Disabled` uses direct addresses only (one network, or tests).
- **When both devices are off at different times,** they sync the next time both are on. An always-on peer (a desktop, a home server running the same `Node`) gives everyone a meeting point; it is just another trusted device.

## Using it in an app

`device::Device<T>` is the whole app side: it keeps the store, the device key and the paired devices in one folder, hands out tickets (`ticket()`), pairs and then syncs with every paired device every two seconds in the background (`connect(ticket)`, or `connect("")` once paired), and saves what other devices send as it arrives. An app writes to `store()`, calls `save()`, and reads `is_connected()` and `paired()` for its sync indicator.

`peer::serve::<T>(home, relays)` is the always-on relay loop, used by `meld-peer --kind heads|doc` and by app backends.

## Status

- [x] Doc with eight built-in rules and compiled-in custom rules (component check: unit tests, every merge order converges).
- [x] Store sync, in process (component check).
- [x] iroh Node: pairing, one-time tickets, trust, sync both ways (component check: two nodes on localhost with relays off).
- [ ] Across networks with n0's relays (not run yet).
- [x] `Heads` (concurrent versions of content only the app can merge) and `meld-peer`, an always-on relay that holds items without reading them (component check: phone and Mac that are never on together sync through it).
- [x] Aphelion save sync on meld (2026-12-08): Mac and the Android emulator paired with a ticket and merged a save over iroh.
- [ ] Browser path: iroh in the browser reaches peers only through relays.
- [x] `device::Device` and `peer::serve` for apps (component check: two devices pair, the background loop carries a later write, both keep it on disk).
