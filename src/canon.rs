//! [`Doc`]'s postcard encoding written by hand, for digests.
//!
//! It writes the same bytes as `postcard::to_allocvec(doc)` (the tests check that), so
//! digests stay equal to those of devices that encode through serde, but without serde's
//! per-value dispatch.

use crate::doc::{Doc, Field, Stamp, Value, Write};

/// BLAKE3 of the doc's encoding, written into one buffer per thread kept between calls (up
/// to 64 KiB), so a digest doesn't allocate and regrow a fresh Vec each time.
pub fn digest(doc: &Doc) -> [u8; 32] {
    thread_local! {
        static BUF: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
    }
    BUF.with(|cell| {
        let mut buf = cell.take();
        Enc(&mut buf).doc(doc);
        let out = *blake3::hash(&buf).as_bytes();
        buf.clear();
        buf.shrink_to(64 << 10);
        cell.set(buf);
        out
    })
}

struct Enc<'a>(&'a mut Vec<u8>);

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "varint bytes and zigzag are bit casts, as in postcard"
)]
impl Enc<'_> {
    /// postcard's unsigned varint (LEB128).
    #[inline]
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    #[inline]
    fn len(&mut self, n: usize) {
        self.varint(n as u64);
    }

    #[inline]
    fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.0.extend_from_slice(b);
    }

    fn value(&mut self, v: &Value) {
        match v {
            Value::Null => self.0.push(0),
            Value::Bool(b) => self.0.extend_from_slice(&[1, u8::from(*b)]),
            Value::Int(i) => {
                self.0.push(2);
                // postcard's signed varint: zigzag first.
                self.varint(((*i << 1) ^ (*i >> 63)) as u64);
            }
            Value::Text(s) => {
                self.0.push(3);
                self.bytes(s.as_bytes());
            }
            Value::Bytes(b) => {
                self.0.push(4);
                self.bytes(b);
            }
            Value::List(l) => {
                self.0.push(5);
                self.len(l.len());
                for x in l {
                    self.value(x);
                }
            }
        }
    }

    fn stamp(&mut self, s: &Stamp) {
        self.varint(s.ms);
        self.bytes(s.device.as_bytes());
    }

    fn write(&mut self, w: &Write) {
        self.value(&w.value);
        self.stamp(&w.stamp);
        self.len(w.replaces.len());
        for s in &w.replaces {
            self.stamp(s);
        }
    }

    fn doc(&mut self, d: &Doc) {
        self.len(d.0.len());
        for (k, f) in &d.0 {
            self.bytes(k.as_bytes());
            self.field(f);
        }
    }

    fn field(&mut self, f: &Field) {
        // The rule's rank is its variant index, one varint byte.
        self.0.push(f.rank());
        match f {
            Field::Max(v) | Field::Min(v) => self.value(v),
            Field::Union(s) => {
                self.len(s.len());
                s.iter().for_each(|v| self.value(v));
            }
            Field::Bits(b) => self.bytes(b),
            Field::Lww(v, s) => {
                self.value(v);
                self.stamp(s);
            }
            Field::Counter(c) => {
                self.len(c.len());
                for (dev, &(add, sub)) in c {
                    self.bytes(dev.as_bytes());
                    self.varint(add);
                    self.varint(sub);
                }
            }
            Field::Furthest(v, d) => {
                self.value(v);
                self.doc(d);
            }
            Field::Decide(ws) => {
                self.len(ws.len());
                ws.iter().for_each(|w| self.write(w));
            }
            Field::Custom(name, b) => {
                self.bytes(name.as_bytes());
                self.bytes(b);
            }
        }
    }
}
