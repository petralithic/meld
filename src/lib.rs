//! meld: records that merge field by field, synced directly between devices.
//!
//! Each device keeps a [`Store`] of items. An item is anything [`Replicated`]: a merge that is
//! a join (order-free, and merging twice changes nothing), so two devices that exchange their
//! states end with the same item whichever way the exchange runs. [`Doc`] is a ready-made item
//! whose fields each carry their own rule (max, union, last writer, counters, furthest
//! progress, or a conflict left for a [`Resolver`]: a rule, an LLM, a typed decision model).
//! A merge the built-in rules don't cover is written in Rust and compiled in: a
//! [`rules::Lattice`] type for one field, or [`Replicated`] for a whole item.
//! An app with its own format (a game's save file) implements [`Replicated`] itself.
//!
//! [`Store::sync`] is the whole protocol between two stores: summaries of digests, then the
//! states that differ, both ways. With the `iroh` feature, [`net::Node`] runs it between
//! devices over iroh QUIC: paired once with a ticket, then direct, through NATs, with no
//! account and no server of one's own (docs/DESIGN.md).

mod canon;
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
#[cfg(feature = "iroh")]
pub mod device;
pub mod doc;
pub mod heads;
pub mod home;
#[cfg(feature = "iroh")]
pub mod net;
#[cfg(feature = "iroh")]
pub mod peer;
pub mod rules;
pub mod sorted;
pub mod store;

pub use compact_str::CompactString;
pub use doc::{Doc, Field, Resolver, Stamp, Value};
pub use heads::Heads;
pub use sorted::{SortedMap, SortedSet};
pub use store::{Items, Replicated, Store};

/// BLAKE3 of an item's canonical encoding.
#[must_use]
pub fn digest<T: serde::Serialize + ?Sized>(item: &T) -> [u8; 32] {
    let bytes = postcard::to_allocvec(item).unwrap_or_default();
    *blake3::hash(&bytes).as_bytes()
}
