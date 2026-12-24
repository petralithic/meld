//! The hot paths: merging docs, digesting them, and syncing stores, at three sizes.
//! Inputs are deterministic (a fixed LCG), built outside the timed part, and every iteration
//! starts from a fresh clone.
#![allow(
    clippy::many_single_char_names,
    clippy::missing_const_for_fn,
    clippy::significant_drop_tightening,
    clippy::semicolon_if_nothing_returned,
    reason = "bench harness"
)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use meld::{Doc, Stamp, Store};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// A doc like a mapped save or an app record: `fields` fields over every rule.
fn doc(seed: u64, fields: usize, device: &str) -> Doc {
    let mut r = Lcg(seed);
    let mut d = Doc::new();
    for i in 0..fields {
        let k = format!("f{i:05}");
        let v = i64::try_from(r.next() % 100_000).unwrap();
        match i % 8 {
            0 => d.max(&k, v),
            1 => d.min(&k, v),
            2 => {
                for j in 0..8 {
                    d.insert(&k, format!("item{}", (r.next() % 64) + j));
                }
            }
            3 => d.bits(&k, &r.next().to_le_bytes().repeat(16)),
            4 => d.set(
                &k,
                format!("text{v}"),
                Stamp {
                    ms: r.next(),
                    device: device.into(),
                },
            ),
            5 => d.count(&k, device, v),
            6 => {
                let mut g = Doc::new();
                for j in 0..16 {
                    g.max(&format!("g{j}"), i64::try_from(r.next() % 1000).unwrap());
                }
                d.furthest(&k, v, g);
            }
            _ => d.decide(
                &k,
                v,
                Stamp {
                    ms: r.next(),
                    device: device.into(),
                },
            ),
        }
    }
    d
}

fn store(seed: u64, items: usize, device: &str) -> Store<Doc> {
    let mut s = Store::new();
    for i in 0..items {
        // Half the items equal on both sides, half different.
        let seed = if i % 2 == 0 {
            i as u64
        } else {
            seed ^ (i as u64 * 7919)
        };
        s.put(&format!("item{i:05}"), &doc(seed, 64, device));
    }
    s
}

fn benches(c: &mut Criterion) {
    let mut g = c.benchmark_group("doc_merge");
    for n in [64, 1024, 16_384] {
        let (a, b) = (doc(1, n, "mac"), doc(2, n, "phone"));
        g.bench_with_input(BenchmarkId::from_parameter(n), &n, |bch, _| {
            bch.iter_batched(
                || a.clone(),
                |mut x| {
                    x.merge(black_box(&b));
                    x
                },
                criterion::BatchSize::LargeInput,
            );
        });
    }
    g.finish();

    let mut g = c.benchmark_group("doc_digest");
    for n in [64, 1024, 16_384] {
        let a = doc(1, n, "mac");
        g.bench_with_input(BenchmarkId::from_parameter(n), &n, |bch, _| {
            bch.iter(|| black_box(&a).digest())
        });
    }
    g.finish();

    let mut g = c.benchmark_group("store_sync");
    g.sample_size(20);
    for n in [16, 256, 2048] {
        let (a, b) = (store(1, n, "mac"), store(2, n, "phone"));
        g.bench_with_input(BenchmarkId::from_parameter(n), &n, |bch, _| {
            bch.iter_batched(
                || (a.clone(), b.clone()),
                |(mut x, mut y)| {
                    Store::sync(&mut x, &mut y);
                    (x, y)
                },
                criterion::BatchSize::LargeInput,
            );
        });
    }
    g.finish();
}

criterion_group!(meld_benches, benches);
criterion_main!(meld_benches);
