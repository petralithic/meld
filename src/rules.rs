//! Merge rules written in Rust and compiled into the app.
//!
//! A field the built-in rules don't fit gets its own: implement [`Lattice`] on a serde type
//! (its `join` must be order-free and idempotent) and write it with [`crate::Doc::custom`].
//! The field stores the rule's [`Lattice::NAME`] beside the encoded state, and every device
//! merges it with the compiled-in `join`. A game's save layout or an app's domain type are
//! the usual cases.
//!
//! A device whose build lacks a rule (an older app version) still converges: it keeps the
//! greater of the two encoded states, and the first device with the rule merges properly
//! again. Register rules at startup with [`register`] or [`register_lattice`] so a device
//! merges them before its own code first writes one.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// A rule over encoded states, for rules that don't want serde ([`Lattice`] is easier).
pub trait Rule: Send + Sync + 'static {
    /// The stable name stored with each field.
    fn name(&self) -> &str;
    /// The join of two encoded states.
    fn merge(&self, a: &[u8], b: &[u8]) -> Vec<u8>;
}

/// A typed state with a join: `a.join(b)` order-free and idempotent.
pub trait Lattice: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// The stable name stored with each field. Change it when the encoding changes.
    const NAME: &'static str;
    fn join(&mut self, other: &Self);
}

struct Typed<L>(std::marker::PhantomData<fn() -> L>);

impl<L: Lattice> Rule for Typed<L> {
    fn name(&self) -> &str {
        L::NAME
    }

    fn merge(&self, a: &[u8], b: &[u8]) -> Vec<u8> {
        match (postcard::from_bytes::<L>(a), postcard::from_bytes::<L>(b)) {
            (Ok(mut x), Ok(y)) => {
                x.join(&y);
                encode(&x)
            }
            // One side unreadable: keep the greater, as a device without the rule would.
            _ => a.max(b).to_vec(),
        }
    }
}

type Registry = RwLock<HashMap<String, &'static dyn Rule>>;

fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Adds a rule. A later rule with the same name replaces it.
pub fn register(rule: &'static dyn Rule) {
    registry()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(rule.name().to_owned(), rule);
}

/// Adds the rule of a [`Lattice`] type (once per type).
pub fn register_lattice<L: Lattice>() {
    let known = registry()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(L::NAME);
    if !known {
        register(Box::leak(Box::new(Typed::<L>(std::marker::PhantomData))));
    }
}

/// Merges two states of rule `name`; the greater bytes when this build lacks the rule.
#[must_use]
pub fn merge(name: &str, a: &[u8], b: &[u8]) -> Vec<u8> {
    let rule = registry()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(name)
        .copied();
    rule.map_or_else(|| a.max(b).to_vec(), |r| r.merge(a, b))
}

/// A state's encoding.
#[must_use]
pub fn encode<L: Serialize>(state: &L) -> Vec<u8> {
    postcard::to_allocvec(state).unwrap_or_default()
}
