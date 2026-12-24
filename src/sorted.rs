//! Sorted maps and sets kept in one Vec each, for the small collections inside a [`Doc`].
//!
//! A `BTreeMap` node always holds room for 11 entries, so a field set of 1 to 16 entries costs
//! one to three nodes of about a kilobyte; these hold exactly their entries in one allocation.
//! Lookups scan small maps and binary-search larger ones; merges walk both sides once. They
//! encode exactly as `BTreeMap`/`BTreeSet` do (a length, then the entries in order), and
//! decoding sorts and removes duplicates if the input isn't canonical.
//!
//! [`Doc`]: crate::Doc

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{Deserializer, MapAccess, Visitor};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};

/// A map sorted by key, in one Vec.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SortedMap<K, V>(Vec<(K, V)>);

/// A set sorted by value, in one Vec.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct SortedSet<T>(Vec<T>);

const fn key<K, V>(e: &(K, V)) -> &K {
    &e.0
}

const fn itself<T>(t: &T) -> &T {
    t
}

/// Sorts `v` by `key` and keeps the last of each run of equal keys, unless already canonical.
#[inline]
fn canonical<E, K: Ord>(v: &mut Vec<E>, key: impl Fn(&E) -> &K) {
    if !v.is_sorted_by(|a, b| key(a) < key(b)) {
        v.sort_by(|a, b| key(a).cmp(key(b))); // stable: equal keys stay in written order
        v.dedup_by(|later, kept| key(later) == key(kept) && (std::mem::swap(later, kept), true).1);
    }
}

/// Merges sorted `theirs` into sorted `mine`: `both` on equal keys, a copy of each entry only
/// `theirs` has. A few entries into many go by binary search; otherwise one walk over both,
/// rebuilding the Vec only when entries are added.
fn merge_sorted<E: Clone, K: Ord>(
    mine: &mut Vec<E>,
    theirs: &[E],
    key: impl Fn(&E) -> &K,
    mut both: impl FnMut(&mut E, &E),
) {
    if mine.is_empty() {
        mine.extend_from_slice(theirs);
        return;
    }
    if theirs.len() * 8 <= mine.len() {
        for t in theirs {
            match mine.binary_search_by(|m| key(m).cmp(key(t))) {
                Ok(i) => both(&mut mine[i], t),
                Err(i) => mine.insert(i, t.clone()),
            }
        }
        return;
    }
    let (mut added, mut i) = (0, 0);
    for t in theirs {
        while i < mine.len() && key(&mine[i]) < key(t) {
            i += 1;
        }
        if i < mine.len() && key(&mine[i]) == key(t) {
            both(&mut mine[i], t);
            i += 1;
        } else {
            added += 1;
        }
    }
    if added == 0 {
        return;
    }
    let old = std::mem::take(mine);
    mine.reserve_exact(old.len() + added);
    let mut rest = theirs.iter().peekable();
    for m in old {
        while let Some(t) = rest.next_if(|t| key(t) < key(&m)) {
            mine.push(t.clone());
        }
        rest.next_if(|t| key(t) == key(&m));
        mine.push(m);
    }
    mine.extend(rest.cloned());
}

impl<K, V> Default for SortedMap<K, V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T> Default for SortedSet<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: Clone + Ord, V: Clone> Clone for SortedMap<K, V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    /// With the same keys on both sides, each value takes the other's in place (keeping its
    /// buffers); otherwise a plain copy.
    fn clone_from(&mut self, src: &Self) {
        if self.0.len() == src.0.len() && self.keys().eq(src.keys()) {
            for (mine, theirs) in self.0.iter_mut().zip(&src.0) {
                mine.1.clone_from(&theirs.1);
            }
        } else {
            self.0.clone_from(&src.0);
        }
    }
}

impl<K: Ord, V> SortedMap<K, V> {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn find<Q: Ord + ?Sized>(&self, q: &Q) -> Result<usize, usize>
    where
        K: Borrow<Q>,
    {
        // A record's few fields: a forward scan beats binary search's unpredictable branches.
        if self.0.len() > 8 {
            return self.0.binary_search_by(|(k, _)| k.borrow().cmp(q));
        }
        for (i, (k, _)) in self.0.iter().enumerate() {
            match k.borrow().cmp(q) {
                Ordering::Less => {}
                Ordering::Equal => return Ok(i),
                Ordering::Greater => return Err(i),
            }
        }
        Err(self.0.len())
    }

    #[must_use]
    pub fn get<Q: Ord + ?Sized>(&self, q: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.find(q).ok().map(|i| &self.0[i].1)
    }

    pub fn get_mut<Q: Ord + ?Sized>(&mut self, q: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.find(q).ok().map(|i| &mut self.0[i].1)
    }

    /// Sets `key` to `value`; returns the value it replaced.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.find(&key) {
            Ok(i) => Some(std::mem::replace(&mut self.0[i].1, value)),
            Err(i) => {
                self.0.insert(i, (key, value));
                None
            }
        }
    }

    pub fn remove<Q: Ord + ?Sized>(&mut self, q: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.find(q).ok().map(|i| self.0.remove(i).1)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&K, &V)> + ExactSizeIterator {
        self.0.iter().map(|(k, v)| (k, v))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator {
        self.0.iter().map(key)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator {
        self.0.iter().map(|(_, v)| v)
    }

    /// Merges `other` in: `both` for keys on both sides, a copy of `other`'s entry for keys
    /// only it has.
    pub fn merge_with(&mut self, other: &Self, mut both: impl FnMut(&mut V, &V))
    where
        K: Clone,
        V: Clone,
    {
        merge_sorted(&mut self.0, &other.0, key, |m, t| both(&mut m.1, &t.1));
    }
}

impl<T: Ord> SortedSet<T> {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn contains<Q: Ord + ?Sized>(&self, v: &Q) -> bool
    where
        T: Borrow<Q>,
    {
        self.0.binary_search_by(|x| x.borrow().cmp(v)).is_ok()
    }

    /// Adds `v`; returns whether it was new.
    pub fn insert(&mut self, v: T) -> bool {
        self.0
            .binary_search(&v)
            .map_err(|i| self.0.insert(i, v))
            .is_err()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }

    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.0.retain(keep);
    }

    /// Adds every value of `other` this set lacks.
    pub fn union_with(&mut self, other: &Self)
    where
        T: Clone,
    {
        merge_sorted(&mut self.0, &other.0, itself, |_, _| {});
    }
}

impl<K: Ord, V> FromIterator<(K, V)> for SortedMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut v = iter.into_iter().collect();
        canonical(&mut v, key);
        Self(v)
    }
}

impl<T: Ord> FromIterator<T> for SortedSet<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut v = iter.into_iter().collect();
        canonical(&mut v, itself);
        Self(v)
    }
}

impl<K: Ord, V, const N: usize> From<[(K, V); N]> for SortedMap<K, V> {
    fn from(a: [(K, V); N]) -> Self {
        a.into_iter().collect()
    }
}

impl<T: Ord, const N: usize> From<[T; N]> for SortedSet<T> {
    fn from(a: [T; N]) -> Self {
        a.into_iter().collect()
    }
}

impl<'a, K, V> IntoIterator for &'a SortedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (K, V)>, fn(&'a (K, V)) -> (&'a K, &'a V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(k, v)| (k, v))
    }
}

impl<'a, T> IntoIterator for &'a SortedSet<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<K: Serialize, V: Serialize> Serialize for SortedMap<K, V> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_map(self.0.iter().map(|(k, v)| (k, v)))
    }
}

impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> Deserialize<'de> for SortedMap<K, V> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Entries<K, V>(PhantomData<(K, V)>);
        impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> Visitor<'de> for Entries<K, V> {
            type Value = SortedMap<K, V>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Self::Value, A::Error> {
                let mut v = Vec::with_capacity(m.size_hint().unwrap_or(0).min(4096));
                while let Some(e) = m.next_entry()? {
                    v.push(e);
                }
                canonical(&mut v, key);
                Ok(SortedMap(v))
            }
        }
        d.deserialize_map(Entries(PhantomData))
    }
}

impl<'de, T: Deserialize<'de> + Ord> Deserialize<'de> for SortedSet<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut v = Vec::deserialize(d)?;
        canonical(&mut v, itself);
        Ok(Self(v))
    }
}
