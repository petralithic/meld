//! A device's items and the sync between two stores.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// An item two devices can each change and then merge.
///
/// `merge` must be a join: `a ⊔ b = b ⊔ a`, `(a ⊔ b) ⊔ c = a ⊔ (b ⊔ c)` and `a ⊔ a = a`. Then
/// devices converge whatever order they sync in. Its encoding must be canonical (sorted maps),
/// since equal items are found by digest.
pub trait Replicated: Clone + Serialize + DeserializeOwned + Send + Sync + 'static {
    fn merge(&mut self, other: &Self);

    fn digest(&self) -> [u8; 32] {
        crate::digest(self)
    }

    /// Whether two items are equal, as equal digests would say. Types with `Eq` compare
    /// directly, which stops at the first difference and hashes nothing.
    fn same(&self, other: &Self) -> bool {
        self.digest() == other.digest()
    }
}

impl Replicated for crate::Doc {
    fn merge(&mut self, other: &Self) {
        Self::merge(self, other);
    }

    fn digest(&self) -> [u8; 32] {
        Self::digest(self)
    }

    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// Item digests by key: what one side tells the other first.
pub type Summary = BTreeMap<String, [u8; 32]>;

/// An item and its digest, worked out the first time it is needed and kept until the item
/// changes. Encoded as the item alone.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
struct Slot<T> {
    item: T,
    #[serde(skip)]
    digest: OnceLock<[u8; 32]>,
}

impl<T: Replicated> Slot<T> {
    const fn new(item: T) -> Self {
        Self {
            item,
            digest: OnceLock::new(),
        }
    }

    fn digest(&self) -> [u8; 32] {
        *self.digest.get_or_init(|| self.item.digest())
    }

    /// Whether the two items are equal: by kept digests when both have one, else directly.
    fn same(&self, other: &Self) -> bool {
        match (self.digest.get(), other.digest.get()) {
            (Some(a), Some(b)) => a == b,
            _ => self.item.same(&other.item),
        }
    }

    /// The item to change: its kept digest is dropped.
    fn item_mut(&mut self) -> &mut T {
        self.digest = OnceLock::new();
        &mut self.item
    }
}

/// A store's items by key, read like a map. Changing an item goes through [`Items::get_mut`]
/// or [`Items::insert`], so each item's kept digest is always its own.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent, bound = "T: Replicated")]
pub struct Items<T> {
    map: BTreeMap<String, Slot<T>>,
}

impl<T> Default for Items<T> {
    fn default() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }
}

impl<T: Replicated> Items<T> {
    #[must_use]
    pub const fn len(&self) -> usize {
        self.map.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&T> {
        self.map.get(key).map(|s| &s.item)
    }

    /// The item to change in place.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut T> {
        self.map.get_mut(key).map(Slot::item_mut)
    }

    /// Replaces the item under `key` (no merge; [`Store::put`] merges).
    pub fn insert(&mut self, key: String, item: T) -> Option<T> {
        self.map.insert(key, Slot::new(item)).map(|s| s.item)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &T)> + ExactSizeIterator {
        self.map.iter().map(|(k, s)| (k, &s.item))
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &T> + ExactSizeIterator {
        self.map.values().map(|s| &s.item)
    }
}

/// Items by key.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(bound = "T: Replicated")]
pub struct Store<T> {
    pub items: Items<T>,
}

impl<T> Default for Store<T> {
    fn default() -> Self {
        Self {
            items: Items::default(),
        }
    }
}

impl<T: Replicated> Store<T> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Merges `item` in under `key`. Returns whether the stored item changed.
    pub fn put(&mut self, key: &str, item: &T) -> bool {
        if let Some(mine) = self.items.map.get_mut(key) {
            let before = mine.digest();
            mine.item.merge(item);
            let after = mine.item.digest();
            mine.digest = OnceLock::from(after);
            after != before
        } else {
            self.items
                .map
                .insert(key.to_owned(), Slot::new(item.clone()));
            true
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&T> {
        self.items.get(key)
    }

    /// Every item's digest. An item unchanged since its last digest isn't hashed again.
    #[must_use]
    pub fn summary(&self) -> Summary {
        self.items
            .map
            .iter()
            .map(|(k, s)| (k.clone(), s.digest()))
            .collect()
    }

    /// Our items the other side lacks or holds differently.
    #[must_use]
    pub fn missing_from(&self, theirs: &Summary) -> Vec<(String, T)> {
        self.items
            .map
            .iter()
            .filter(|(k, s)| theirs.get(*k) != Some(&s.digest()))
            .map(|(k, s)| (k.clone(), s.item.clone()))
            .collect()
    }

    /// Merges the other side's items in. Returns the keys that changed here.
    pub fn absorb(&mut self, items: &[(String, T)]) -> Vec<String> {
        items
            .iter()
            .filter(|(k, v)| self.put(k, v))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// The whole protocol between two stores in one process (the network runs the same steps):
    /// `a` sends its summary, `b` sends what differs, `a` merges and sends back what still
    /// differs, `b` merges. Both end equal.
    ///
    /// In one process no summary is needed: items both sides hold are compared by kept
    /// digests, or directly ([`Replicated::same`]) when a side has none. Where the two differ,
    /// `a` merges `b`'s item and `b` takes a copy of the result: `b ⊔ (a ⊔ b) = a ⊔ b` for any
    /// join, so merging it again on `b` would give the same item.
    pub fn sync(a: &mut Self, b: &mut Self) {
        let (am, bm) = (&mut a.items.map, &mut b.items.map);
        // Both maps are sorted: one walk finds the keys only `a` has.
        let mut only_a = Vec::new();
        let mut theirs = bm.keys().peekable();
        for (k, s) in &*am {
            while theirs.next_if(|t| t.as_str() < k.as_str()).is_some() {}
            if theirs.next_if(|t| *t == k).is_none() {
                only_a.push((k.clone(), s.clone()));
            }
        }
        for (k, theirs) in bm.iter_mut() {
            match am.get_mut(k) {
                None => drop(am.insert(k.clone(), theirs.clone())),
                Some(mine) if !mine.same(theirs) => {
                    mine.item_mut().merge(&theirs.item);
                    theirs.item_mut().clone_from(&mine.item);
                }
                Some(_) => {}
            }
        }
        bm.extend(only_a);
    }

    /// The store's bytes, for an app to keep on disk.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        postcard::to_allocvec(self).unwrap_or_default()
    }

    /// A store from [`Store::encode`]'s bytes.
    pub fn decode(bytes: &[u8]) -> std::io::Result<Self> {
        postcard::from_bytes(bytes).map_err(std::io::Error::other)
    }
}
