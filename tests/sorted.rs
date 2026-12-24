//! `SortedMap`/`SortedSet` against `BTreeMap`/`BTreeSet`: same contents after every merge,
//! and byte-identical encodings.

use std::collections::{BTreeMap, BTreeSet};

use meld::{SortedMap, SortedSet};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

#[test]
fn merges_match_btree() {
    let mut r = Lcg(7);
    for round in 0..400 {
        // Sizes from empty to large, so every merge path runs (empty, few into many, walk).
        let (na, nb) = (r.next(if round % 2 == 0 { 40 } else { 400 }), r.next(40));
        let range = 1 + r.next(500);
        let a: Vec<(u64, u64)> = (0..na).map(|_| (r.next(range), r.next(9))).collect();
        let b: Vec<(u64, u64)> = (0..nb).map(|_| (r.next(range), r.next(9))).collect();

        let (mut sa, sb): (SortedMap<u64, u64>, SortedMap<u64, u64>) =
            (a.iter().copied().collect(), b.iter().copied().collect());
        let (mut ba, bb): (BTreeMap<u64, u64>, BTreeMap<u64, u64>) =
            (a.iter().copied().collect(), b.iter().copied().collect());
        sa.merge_with(&sb, |x, y| *x = (*x).max(*y));
        for (k, v) in bb {
            let e = ba.entry(k).or_insert(v);
            *e = (*e).max(v);
        }
        assert_eq!(
            sa.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>(),
            ba.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>()
        );
        assert_eq!(
            postcard::to_allocvec(&sa).unwrap(),
            postcard::to_allocvec(&ba).unwrap()
        );

        let (mut ta, tb): (SortedSet<u64>, SortedSet<u64>) = (
            a.iter().map(|e| e.0).collect(),
            b.iter().map(|e| e.0).collect(),
        );
        let mut ua: BTreeSet<u64> = a.iter().map(|e| e.0).collect();
        ta.union_with(&tb);
        ua.extend(b.iter().map(|e| e.0));
        assert_eq!(
            ta.iter().copied().collect::<Vec<_>>(),
            ua.iter().copied().collect::<Vec<_>>()
        );
        assert_eq!(
            postcard::to_allocvec(&ta).unwrap(),
            postcard::to_allocvec(&ua).unwrap()
        );
    }
}

#[test]
fn decoding_restores_canonical_order() {
    // A map written out of order with a repeated key: the later entry wins, as in BTreeMap.
    let pairs: Vec<(u8, u8)> = vec![(3, 1), (1, 2), (3, 9), (2, 0)];
    let mut bytes = vec![4_u8]; // the length, as a varint
    for p in &pairs {
        bytes.extend(postcard::to_allocvec(p).unwrap());
    }
    let m: SortedMap<u8, u8> = postcard::from_bytes(&bytes).unwrap();
    let b: BTreeMap<u8, u8> = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(
        m.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>(),
        b.into_iter().collect::<Vec<_>>()
    );

    let s: SortedSet<u8> = postcard::from_bytes(&[4, 5, 1, 5, 0]).unwrap();
    assert_eq!(s.iter().copied().collect::<Vec<_>>(), vec![0, 1, 5]);
}
