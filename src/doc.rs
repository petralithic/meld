//! A record whose fields each merge by their own rule.
//!
//! A [`Doc`] is a map from field name to [`Field`]. Each field carries its rule in its state:
//! merging two docs merges each field by that rule, and every rule is a join (the same result
//! whatever the order, merging twice changes nothing), so devices that have seen the same
//! changes hold the same doc. The rules:
//!
//! | Field | Merge | For |
//! | --- | --- | --- |
//! | [`Field::Max`] / [`Field::Min`] | the larger / smaller value | bolts, best times, levels |
//! | [`Field::Union`] | union of sets | weapons owned, tags, collected items |
//! | [`Field::Bits`] | bitwise OR | per-object flags packed in bytes |
//! | [`Field::Lww`] | the write with the later stamp | settings, names |
//! | [`Field::Counter`] | per device adds and subtracts, summed | balances spent and earned on both |
//! | [`Field::Furthest`] | the whole group from the copy with the greater progress key | story state that must stay together |
//! | [`Field::Custom`] | a rule written in Rust and compiled in ([`crate::rules`]) | anything the built-in rules don't cover |
//! | [`Field::Decide`] | concurrent writes kept side by side until a [`Resolver`] (a rule, an LLM, a typed decision model) picks one; the pick is itself a write, so every device converges on it | conflicts no fixed rule should settle |

use compact_str::CompactString;
use std::collections::BTreeSet;

use crate::sorted::{SortedMap, SortedSet};

use serde::{Deserialize, Serialize};

/// A field value. No floats: they have no total order (store fixed-point or text).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Text(CompactString),
    Bytes(Vec<u8>),
    List(Vec<Self>),
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::Text(v.into())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::Text(v.into())
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

/// When and where a write happened: later wall time wins, the device breaks ties.
///
/// The device name is kept inline when short (up to 24 bytes), so copying or decoding a stamp
/// allocates nothing. It encodes as a plain string.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Stamp {
    pub ms: u64,
    pub device: CompactString,
}

impl Stamp {
    /// Now, on `device`.
    #[must_use]
    pub fn now(device: &str) -> Self {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        Self {
            ms,
            device: device.into(),
        }
    }

    /// This, or as much later as it takes to come after everything in `seen`. A device's clock can say
    /// the same twice, or go back, and a write named like one it replaces would be dropped with it.
    #[must_use]
    pub(crate) fn after<'a>(mut self, seen: impl Iterator<Item = &'a Self>) -> Self {
        if let Some(last) = seen.map(|s| s.ms).max() {
            self.ms = self.ms.max(last.saturating_add(1));
        }
        self
    }
}

/// One write to a [`Field::Decide`] field: the value, its stamp, and the writes it replaces
/// (everything the writer had seen).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Write {
    pub value: Value,
    pub stamp: Stamp,
    pub replaces: SortedSet<Stamp>,
}

/// A field's state, which names its merge rule (see the module docs).
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Field {
    Max(Value),
    Min(Value),
    Union(SortedSet<Value>),
    Bits(Vec<u8>),
    Lww(Value, Stamp),
    /// Per device: (added, subtracted).
    Counter(SortedMap<CompactString, (u64, u64)>),
    /// The progress key, then the group taken whole.
    Furthest(Value, Doc),
    /// The writes no later write replaced: one when settled, several in conflict.
    Decide(SortedSet<Write>),
    /// A compiled-in rule's name and its encoded state ([`crate::rules`]).
    Custom(String, Vec<u8>),
}

impl Clone for Field {
    fn clone(&self) -> Self {
        match self {
            Self::Max(v) => Self::Max(v.clone()),
            Self::Min(v) => Self::Min(v.clone()),
            Self::Union(s) => Self::Union(s.clone()),
            Self::Bits(b) => Self::Bits(b.clone()),
            Self::Lww(v, s) => Self::Lww(v.clone(), s.clone()),
            Self::Counter(c) => Self::Counter(c.clone()),
            Self::Furthest(v, d) => Self::Furthest(v.clone(), d.clone()),
            Self::Decide(w) => Self::Decide(w.clone()),
            Self::Custom(n, b) => Self::Custom(n.clone(), b.clone()),
        }
    }

    /// Same rule on both sides: reuses the buffers and groups already there.
    fn clone_from(&mut self, src: &Self) {
        match (self, src) {
            (Self::Max(a), Self::Max(b)) | (Self::Min(a), Self::Min(b)) => a.clone_from(b),
            (Self::Bits(a), Self::Bits(b)) => a.clone_from(b),
            (Self::Lww(av, at), Self::Lww(bv, bt)) => {
                av.clone_from(bv);
                at.clone_from(bt);
            }
            (Self::Furthest(ak, ad), Self::Furthest(bk, bd)) => {
                ak.clone_from(bk);
                ad.clone_from(bd);
            }
            (Self::Custom(an, ab), Self::Custom(bn, bb)) => {
                an.clone_from(bn);
                ab.clone_from(bb);
            }
            (a, b) => *a = b.clone(),
        }
    }
}

impl Field {
    /// The rule's position, for docs written with different rules for one field (a schema
    /// change): the later rule wins, so the result is still the same on every device.
    pub(crate) const fn rank(&self) -> u8 {
        match self {
            Self::Max(_) => 0,
            Self::Min(_) => 1,
            Self::Union(_) => 2,
            Self::Bits(_) => 3,
            Self::Lww(..) => 4,
            Self::Counter(_) => 5,
            Self::Furthest(..) => 6,
            Self::Decide(_) => 7,
            Self::Custom(..) => 8,
        }
    }

    /// Merges `other` into this field.
    pub fn merge(&mut self, other: &Self) {
        match (&mut *self, other) {
            (Self::Max(a), Self::Max(b)) => {
                if b > a {
                    a.clone_from(b);
                }
            }
            (Self::Min(a), Self::Min(b)) => {
                if b < a {
                    a.clone_from(b);
                }
            }
            (Self::Union(a), Self::Union(b)) => a.union_with(b),
            (Self::Bits(a), Self::Bits(b)) => {
                if b.len() > a.len() {
                    a.resize(b.len(), 0);
                }
                for (x, y) in a.iter_mut().zip(b) {
                    *x |= y;
                }
            }
            (Self::Lww(av, at), Self::Lww(bv, bt)) => {
                if (bt, bv) > (&*at, &*av) {
                    av.clone_from(bv);
                    at.clone_from(bt);
                }
            }
            (Self::Counter(a), Self::Counter(b)) => a.merge_with(b, |e, &(add, sub)| {
                e.0 = e.0.max(add);
                e.1 = e.1.max(sub);
            }),
            (Self::Furthest(ak, ad), Self::Furthest(bk, bd)) => {
                // Greater progress wins; on a tie the greater digest, so the pick is the same
                // on every device.
                // Digests only on a key tie: comparing keys first is the same order.
                let further = match bk.cmp(ak) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Less => false,
                    std::cmp::Ordering::Equal => bd.digest() > ad.digest(),
                };
                if further {
                    ak.clone_from(bk);
                    ad.clone_from(bd);
                }
            }
            (Self::Decide(a), Self::Decide(b)) => {
                a.union_with(b);
                // Drop the writes another write replaces. Most fields have none, so look
                // first with borrowed stamps and copy only the ones to drop.
                let replaced: BTreeSet<&Stamp> = a.iter().flat_map(|w| &w.replaces).collect();
                let dead: BTreeSet<Stamp> = a
                    .iter()
                    .filter(|w| replaced.contains(&w.stamp))
                    .map(|w| w.stamp.clone())
                    .collect();
                if !dead.is_empty() {
                    a.retain(|w| !dead.contains(&w.stamp));
                }
            }
            (Self::Custom(an, ab), Self::Custom(bn, bb)) => {
                if an == bn {
                    *ab = crate::rules::merge(an, ab, bb);
                } else if bn > an {
                    // Two rules for one field (a schema change): the later name, everywhere.
                    an.clone_from(bn);
                    ab.clone_from(bb);
                }
            }
            (a, b) => {
                if b.rank() > a.rank() {
                    a.clone_from(b);
                }
            }
        }
    }

    /// The value to show: for a counter the sum, for a group its key, for a decided field the
    /// settled value (or `None` while writes conflict).
    #[must_use]
    pub fn value(&self) -> Option<Value> {
        match self {
            Self::Max(v) | Self::Min(v) | Self::Lww(v, _) | Self::Furthest(v, _) => Some(v.clone()),
            Self::Union(s) => Some(Value::List(s.iter().cloned().collect())),
            Self::Bits(b) | Self::Custom(_, b) => Some(Value::Bytes(b.clone())),
            Self::Counter(c) => {
                let (add, sub) = c.values().fold((0i128, 0i128), |(a, s), &(x, y)| {
                    (a + i128::from(x), s + i128::from(y))
                });
                Some(Value::Int(i64::try_from(add - sub).unwrap_or(i64::MAX)))
            }
            Self::Decide(w) => {
                let mut values = w.iter().map(|w| &w.value);
                let first = values.next()?;
                values.all(|v| v == first).then(|| first.clone())
            }
        }
    }
}

/// Picks one value when writes to a [`Field::Decide`] field conflict: a fixed rule, an LLM, or
/// a typed decision model. `None` leaves the conflict open for later (or a person).
pub trait Resolver {
    fn resolve(&self, field: &str, candidates: &[Value], doc: &Doc) -> Option<Value>;
}

impl<F: Fn(&str, &[Value], &Doc) -> Option<Value>> Resolver for F {
    fn resolve(&self, field: &str, candidates: &[Value], doc: &Doc) -> Option<Value> {
        self(field, candidates, doc)
    }
}

/// A record: fields by name, each merged by its own rule.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doc(pub SortedMap<CompactString, Field>);

impl Clone for Doc {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }

    /// When both docs have the same fields (a group replaced by a further copy, a synced
    /// item), each field takes the other's state in place, keeping the keys and buffers.
    fn clone_from(&mut self, src: &Self) {
        self.0.clone_from(&src.0);
    }
}

impl Doc {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Merges `other` into this doc, field by field: one walk over both field lists.
    pub fn merge(&mut self, other: &Self) {
        self.0.merge_with(&other.0, Field::merge);
    }

    /// A hash of the whole state: equal docs have equal digests.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        crate::canon::digest(self)
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Field> {
        self.0.get(key)
    }

    /// The field's shown value ([`Field::value`]).
    #[must_use]
    pub fn value(&self, key: &str) -> Option<Value> {
        self.0.get(key)?.value()
    }

    /// Merges `field` in as a local change: the field's own rule decides what happens.
    pub fn apply(&mut self, key: &str, field: Field) {
        Self::merge(self, &Self(SortedMap::from([(key.into(), field)])));
    }

    /// Raises a [`Field::Max`] field to at least `v`.
    pub fn max(&mut self, key: &str, v: impl Into<Value>) {
        self.apply(key, Field::Max(v.into()));
    }

    /// Lowers a [`Field::Min`] field to at most `v`.
    pub fn min(&mut self, key: &str, v: impl Into<Value>) {
        self.apply(key, Field::Min(v.into()));
    }

    /// Adds `v` to a [`Field::Union`] set.
    pub fn insert(&mut self, key: &str, v: impl Into<Value>) {
        self.apply(key, Field::Union(SortedSet::from([v.into()])));
    }

    /// Sets bits in a [`Field::Bits`] field.
    pub fn bits(&mut self, key: &str, bits: &[u8]) {
        self.apply(key, Field::Bits(bits.to_vec()));
    }

    /// Writes a [`Field::Lww`] field.
    pub fn set(&mut self, key: &str, v: impl Into<Value>, stamp: Stamp) {
        self.apply(key, Field::Lww(v.into(), stamp));
    }

    /// Adds `delta` (negative to subtract) to a [`Field::Counter`] on `device`.
    pub fn count(&mut self, key: &str, device: &str, delta: i64) {
        let (mut add, mut sub) = match self.0.get(key) {
            Some(Field::Counter(c)) => c.get(device).copied().unwrap_or_default(),
            _ => (0, 0),
        };
        if delta >= 0 {
            add += delta.unsigned_abs();
        } else {
            sub += delta.unsigned_abs();
        }
        self.apply(
            key,
            Field::Counter(SortedMap::from([(device.into(), (add, sub))])),
        );
    }

    /// Offers a group with its progress key; it replaces the group only if it is further.
    pub fn furthest(&mut self, key: &str, progress: impl Into<Value>, group: Self) {
        self.apply(key, Field::Furthest(progress.into(), group));
    }

    /// Merges `state` into a field kept by the compiled-in rule `L` ([`crate::rules::Lattice`]).
    pub fn custom<L: crate::rules::Lattice>(&mut self, key: &str, state: &L) {
        crate::rules::register_lattice::<L>();
        self.apply(
            key,
            Field::Custom(L::NAME.to_owned(), crate::rules::encode(state)),
        );
    }

    /// A [`Field::Custom`] field's state as `L`.
    #[must_use]
    pub fn get_custom<L: crate::rules::Lattice>(&self, key: &str) -> Option<L> {
        match self.0.get(key)? {
            Field::Custom(name, bytes) if name == L::NAME => postcard::from_bytes(bytes).ok(),
            _ => None,
        }
    }

    /// Writes a [`Field::Decide`] field, replacing every write this device has seen there. It is stamped
    /// later than those, whatever `stamp` says.
    pub fn decide(&mut self, key: &str, v: impl Into<Value>, stamp: Stamp) {
        let (replaces, stamp) = match self.0.get(key) {
            Some(Field::Decide(w)) => (
                w.iter().map(|w| w.stamp.clone()).collect(),
                stamp.after(w.iter().flat_map(|w| w.replaces.iter().chain([&w.stamp]))),
            ),
            _ => (SortedSet::new(), stamp),
        };
        self.apply(
            key,
            Field::Decide(SortedSet::from([Write {
                value: v.into(),
                stamp,
                replaces,
            }])),
        );
    }

    /// The [`Field::Decide`] fields whose writes conflict, with their candidate values.
    #[must_use]
    pub fn conflicts(&self) -> Vec<(String, Vec<Value>)> {
        self.0
            .iter()
            .filter_map(|(k, f)| match f {
                Field::Decide(w) if f.value().is_none() && !w.is_empty() => Some((
                    k.to_string(),
                    w.iter()
                        .map(|w| w.value.clone())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// Asks `resolver` about every conflict and writes its picks as `device`. Returns the
    /// fields it settled.
    pub fn resolve(&mut self, resolver: &dyn Resolver, device: &str) -> Vec<String> {
        let mut settled = Vec::new();
        for (key, candidates) in self.conflicts() {
            if let Some(v) = resolver.resolve(&key, &candidates, self) {
                self.decide(&key, v, Stamp::now(device));
                settled.push(key);
            }
        }
        settled
    }
}
