//! meld against Loro on an app workload: records
//! of five fields, written one at a time, synced to a fresh device, synced again after one
//! more write, and read back. Sizes print once before timing.
#![allow(
    clippy::missing_const_for_fn,
    clippy::semicolon_if_nothing_returned,
    clippy::cast_possible_wrap,
    reason = "bench harness"
)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use loro::{ExportMode, LoroDoc, LoroMap};
use meld::{Doc, Stamp, Store};

const SIZES: [usize; 3] = [100, 1_000, 10_000];

fn meld_record(i: usize) -> Doc {
    let stamp = Stamp {
        ms: 1_700_000_000_000 + i as u64,
        device: "a1b2c3".into(),
    };
    let mut d = Doc::new();
    d.set("name", format!("item {i}"), stamp.clone());
    d.set("amount", (i as i64 * 37) % 10_000, stamp.clone());
    d.set("currency", "USD", stamp.clone());
    d.set("note", format!("note {}", i % 7), stamp);
    d.max("created_at_ms", 1_700_000_000_000 + i as i64);
    d
}

fn meld_write(n: usize) -> Store<Doc> {
    let mut s = Store::new();
    for i in 0..n {
        s.put(&format!("{i:08}"), &meld_record(i));
    }
    s
}

fn loro_record(root: &LoroMap, i: usize) {
    let m = root
        .insert_container(&format!("{i:08}"), LoroMap::new())
        .unwrap();
    m.insert("name", format!("item {i}")).unwrap();
    m.insert("amount", (i as i64 * 37) % 10_000).unwrap();
    m.insert("currency", "USD").unwrap();
    m.insert("note", format!("note {}", i % 7)).unwrap();
    m.insert("created_at_ms", 1_700_000_000_000 + i as i64)
        .unwrap();
}

fn loro_write(n: usize) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    let root = doc.get_map("transactions");
    for i in 0..n {
        loro_record(&root, i);
        doc.commit();
    }
    doc
}

fn sizes() {
    for n in SIZES {
        let m = meld_write(n).encode().len();
        let l = loro_write(n).export(ExportMode::Snapshot).unwrap().len();
        println!("size n={n}: meld store {m} B, loro snapshot {l} B");
    }
}

fn write(c: &mut Criterion) {
    sizes();
    let mut g = c.benchmark_group("write");
    for n in SIZES {
        g.bench_with_input(BenchmarkId::new("meld", n), &n, |b, &n| {
            b.iter(|| black_box(meld_write(n)))
        });
        g.bench_with_input(BenchmarkId::new("loro", n), &n, |b, &n| {
            b.iter(|| black_box(loro_write(n)))
        });
    }
}

/// Everything to a device that has nothing: meld's summary exchange against Loro's snapshot.
fn full_sync(c: &mut Criterion) {
    let mut g = c.benchmark_group("full_sync");
    for n in SIZES {
        let ms = meld_write(n);
        g.bench_with_input(BenchmarkId::new("meld", n), &n, |b, _| {
            b.iter(|| {
                let mut a = ms.clone();
                let mut fresh = Store::new();
                Store::sync(&mut a, &mut fresh);
                black_box(fresh)
            })
        });
        let ld = loro_write(n);
        g.bench_with_input(BenchmarkId::new("loro", n), &n, |b, _| {
            b.iter(|| {
                let bytes = ld.export(ExportMode::Snapshot).unwrap();
                let fresh = LoroDoc::new();
                fresh.import(&bytes).unwrap();
                black_box(fresh)
            })
        });
    }
}

/// One new record on a device whose peer already has the rest.
fn one_change(c: &mut Criterion) {
    let mut g = c.benchmark_group("one_change");
    for n in SIZES {
        let ms = meld_write(n);
        g.bench_with_input(BenchmarkId::new("meld", n), &n, |b, &n| {
            b.iter_batched(
                || {
                    let mut a = ms.clone();
                    a.put("new", &meld_record(n));
                    (a, ms.clone())
                },
                |(mut a, mut peer)| {
                    Store::sync(&mut a, &mut peer);
                    black_box(peer)
                },
                criterion::BatchSize::LargeInput,
            )
        });
        let ld = loro_write(n);
        let snapshot = ld.export(ExportMode::Snapshot).unwrap();
        g.bench_with_input(BenchmarkId::new("loro", n), &n, |b, &n| {
            b.iter_batched(
                || {
                    let a = LoroDoc::new();
                    a.import(&snapshot).unwrap();
                    a.set_peer_id(1).unwrap();
                    let peer = LoroDoc::new();
                    peer.import(&snapshot).unwrap();
                    loro_record(&a.get_map("transactions"), n);
                    a.commit();
                    (a, peer)
                },
                |(a, peer)| {
                    // What a sync does: each side's version, then the ops the other lacks.
                    let theirs = peer.oplog_vv();
                    let update = a.export(ExportMode::updates(&theirs)).unwrap();
                    peer.import(&update).unwrap();
                    black_box(peer)
                },
                criterion::BatchSize::LargeInput,
            )
        });
    }
}

/// Reading every record back, as an app list does.
fn read_all(c: &mut Criterion) {
    let mut g = c.benchmark_group("read_all");
    for n in SIZES {
        let ms = meld_write(n);
        g.bench_with_input(BenchmarkId::new("meld", n), &n, |b, _| {
            b.iter(|| black_box(ms.items.values().filter_map(|d| d.value("name")).count()))
        });
        let ld = loro_write(n);
        g.bench_with_input(BenchmarkId::new("loro", n), &n, |b, _| {
            b.iter(|| black_box(ld.get_map("transactions").get_deep_value()))
        });
    }
}

/// Opening a device: decoding what is on disk.
fn load(c: &mut Criterion) {
    let mut g = c.benchmark_group("load");
    for n in SIZES {
        let bytes = meld_write(n).encode();
        g.bench_with_input(BenchmarkId::new("meld", n), &n, |b, _| {
            b.iter(|| black_box(Store::<Doc>::decode(&bytes).unwrap()))
        });
        let snap = loro_write(n).export(ExportMode::Snapshot).unwrap();
        g.bench_with_input(BenchmarkId::new("loro", n), &n, |b, _| {
            b.iter(|| {
                let d = LoroDoc::new();
                d.import(&snap).unwrap();
                black_box(d)
            })
        });
    }
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20).measurement_time(std::time::Duration::from_secs(3));
    targets = write, full_sync, one_change, read_all, load
}
criterion_main!(benches);
