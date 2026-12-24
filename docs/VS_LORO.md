# meld against Loro

Bench: `benches/vs_loro.rs` (`cargo bench --bench vs_loro`). App-shaped records (five fields each) at 100, 1,000 and 10,000 records: written one at a time, synced to a device that has nothing, synced after one more write, read back, loaded from bytes. Loro 1.x as of 2026-12-08, one map container per record, a commit per record. Medians, M-series Mac, one quiet run on `4ff9211`.

| | n | meld | Loro | meld vs Loro |
| --- | --- | --- | --- | --- |
| write | 100 / 1k / 10k | 0.16 / 1.64 / 17.2 ms | 0.38 / 3.78 / 39.2 ms | 2.3× faster |
| read all | 100 / 1k / 10k | 3.8 / 40 / 554 µs | 53 / 531 / 7,129 µs | 13× faster |
| full sync to a new device | 100 / 1k / 10k | 0.24 / 2.5 / 26.6 ms | 0.02 / 0.10 / 0.80 ms | 12–33× slower |
| one change, peer has the rest | 100 / 1k / 10k | 0.26 / 2.6 / 26.8 ms | 0.12 / 0.52 / 5.4 ms | 2–5× slower |
| load from bytes | 100 / 1k / 10k | 0.06 / 0.65 / 6.7 ms | 0.02 / 0.07 / 0.44 ms | 4–15× slower |
| stored size | 100 / 1k / 10k | 13.9 / 140 / 1,411 KB | 9.3 / 93 / 972 KB | 1.45× bigger |

Why, and what to change (the optimisation targets):

- **Sync digests every item every time.** `Store::summary` hashes each item's postcard encoding on every sync, so one change among 10,000 costs a full pass. Keep each item's digest beside it, updated on put/absorb, and the summary becomes a copy of stored digests; a Merkle-style range summary would make it logarithmic.
- **Full sync clones and re-digests.** It sends every item through `missing_from` then `absorb`, which digests before and after merging. A device with nothing can take the items as they are.
- **The encoding repeats itself.** Every field stores its key as a `String`, and every LWW stamp carries the writer's device name. Interning device names per store (or a 6-byte id) and shorter field tags would cut size and decode time.
- **Load builds every map eagerly.** Loro loads lazily; meld decodes every Doc into `BTreeMap<String, Field>`. Decoding with fewer allocations (borrowed keys, small-vec maps) is the obvious first step.

Writes and reads win because a meld record is plain data with no operation log; the losses are all in sync and encoding, which are fixable without changing the model.

After an optimisation pass (`5930107`, 2026-12-09, same bench, one run): stores keep each item's digest, and the in-process sync compares items directly and copies merged results instead of merging twice. One change with the rest already synced is now 0.029 / 0.31 / 3.7 ms against Loro's 0.13 / 0.55 / 6.0 ms (meld 1.6–4.6× faster). Full sync to a new device is 0.085 / 0.88 / 10.2 ms against 0.02 / 0.11 / 0.86 ms (still 4–12× slower: it is now one clone per record, against Loro importing one snapshot). Writes, reads, load and size are unchanged. The end-to-end iroh run's idle sync went from 41.8 to 9.3 ms. What is left: full sync and load both pay for building every `BTreeMap<String, Field>`; the encoding ideas above still apply.
