//! Concurrent versions of opaque content: an item for content only the app can merge.
//!
//! [`Heads`] keeps the versions no later version replaced: one when settled, several when
//! devices wrote concurrently. Each version carries its content, a stamp and the stamps of the
//! versions it replaces (all those its writer had seen). Merging is a pure join (union, minus
//! what is replaced) and needs no knowledge of the content, so a relay ([`crate::net`]'s
//! `meld-peer`) can hold and pass on items it can't read. The app settles concurrent versions
//! with its own merge (a game's save merge) by writing the result with [`Heads::write`], which
//! replaces them all.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::Stamp;

/// One version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Version {
    pub stamp: Stamp,
    /// The digest of `content`, so equal contents are found without comparing bytes.
    pub hash: [u8; 32],
    pub replaces: BTreeSet<Stamp>,
    pub content: Vec<u8>,
}

/// The live versions of one item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heads(pub BTreeSet<Version>);

impl Heads {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes `content` as a new version replacing every version here.
    pub fn write(&mut self, content: Vec<u8>, stamp: Stamp) {
        let replaces = self.0.iter().map(|v| v.stamp.clone()).collect();
        let hash = *blake3::hash(&content).as_bytes();
        self.merge(&Self(BTreeSet::from([Version {
            stamp,
            hash,
            replaces,
            content,
        }])));
    }

    /// Merges another device's versions in.
    pub fn merge(&mut self, other: &Self) {
        self.0.extend(other.0.iter().cloned());
        let replaced: BTreeSet<Stamp> = self
            .0
            .iter()
            .flat_map(|v| v.replaces.iter().cloned())
            .collect();
        self.0.retain(|v| !replaced.contains(&v.stamp));
    }

    /// The content when every live version holds the same; `None` when empty or in conflict.
    #[must_use]
    pub fn settled(&self) -> Option<&[u8]> {
        let mut it = self.0.iter();
        let first = it.next()?;
        it.all(|v| v.hash == first.hash)
            .then_some(first.content.as_slice())
    }

    /// The distinct contents of the live versions, oldest stamp first.
    #[must_use]
    pub fn contents(&self) -> Vec<&[u8]> {
        let mut seen = BTreeSet::new();
        self.0
            .iter()
            .filter(|v| seen.insert(v.hash))
            .map(|v| v.content.as_slice())
            .collect()
    }
}

impl crate::Replicated for Heads {
    fn merge(&mut self, other: &Self) {
        Self::merge(self, other);
    }

    fn same(&self, other: &Self) -> bool {
        self == other
    }
}
