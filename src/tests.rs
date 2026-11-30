// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

use super::*;

fn text(name: &str, code: &[u8; 4], value: &str) -> Record {
    Record {
        name: name.to_owned(),
        code: *code,
        value: Value::Text(value.to_owned()),
    }
}

fn many(count: usize) -> Store {
    let mut store = Store::default();
    for i in 0..count {
        store
            .set_put_back(
                &format!("item number {i:05}.txt"),
                &format!("Users/ann/Documents/project {}", i % 17),
                &format!("original {i}.txt"),
            )
            .unwrap();
    }
    store
}

/// Reads the allocator of a written file: every allocated block, the free lists, and the DSDB info.
struct Layout {
    allocated: Vec<(usize, usize)>,
    free: Vec<(usize, usize)>,
    info: [u32; 5],
}

fn layout(bytes: &[u8]) -> Layout {
    let root_off = be32(bytes, 8).unwrap() as usize;
    let root_size = be32(bytes, 12).unwrap() as usize;
    let root = &bytes[root_off + 4..root_off + 4 + root_size];
    let count = be32(root, 0).unwrap() as usize;
    let mut allocated = vec![(0usize, 32usize)];
    let mut addresses = Vec::new();
    for i in 0..count {
        let a = be32(root, 8 + 4 * i).unwrap();
        addresses.push(a);
        allocated.push(((a & !0x1F) as usize, 1usize << (a & 0x1F)));
    }
    let padded = count.div_ceil(256) * 256;
    let mut at = 8 + padded * 4;
    let trees = be32(root, at).unwrap() as usize;
    at += 4;
    let mut dsdb = 0;
    for _ in 0..trees {
        let len = root[at] as usize;
        dsdb = be32(root, at + 1 + len).unwrap() as usize;
        at += 5 + len;
    }
    let mut free = Vec::new();
    for width in 0..32usize {
        let n = be32(root, at).unwrap() as usize;
        at += 4;
        for _ in 0..n {
            free.push((be32(root, at).unwrap() as usize, 1usize << width));
            at += 4;
        }
    }
    assert!(at <= root_size, "the allocator block overflows");
    let info_at = (addresses[dsdb] & !0x1F) as usize + 4;
    let mut info = [0u32; 5];
    for (i, slot) in info.iter_mut().enumerate() {
        *slot = be32(bytes, info_at + 4 * i).unwrap();
    }
    Layout {
        allocated,
        free,
        info,
    }
}

/// Allocated blocks and free blocks cover `[0, region)` exactly once, every block aligned.
fn assert_tiles(bytes: &[u8]) {
    let l = layout(bytes);
    let mut all: Vec<(usize, usize)> = l.allocated.iter().chain(&l.free).copied().collect();
    all.sort_unstable();
    let mut next = 0usize;
    for (offset, size) in &all {
        assert!(size.is_power_of_two(), "size {size}");
        assert_eq!(
            offset % size,
            0,
            "block {offset:#x}+{size:#x} is not aligned"
        );
        assert_eq!(*offset, next, "gap or overlap at {next:#x}");
        next = offset + size;
    }
    assert!(next.is_power_of_two(), "the region ends at {next:#x}");
    assert!(next + 4 >= bytes.len());
}

#[test]
fn an_empty_store_round_trips() {
    let bytes = Store::default().to_bytes().unwrap();
    assert_tiles(&bytes);
    let again = Store::parse(&bytes).unwrap();
    assert!(again.is_empty());
    assert_eq!(again.to_bytes().unwrap(), bytes);
}

#[test]
fn every_value_type_round_trips_and_names_ignore_case() {
    let mut store = Store::default();
    let records = [
        ("Zeta", *b"bool", Value::Bool(true)),
        ("alpha", *b"long", Value::Long(0xDEAD_BEEF)),
        ("alpha", *b"shor", Value::Short(513)),
        (".", *b"vstl", Value::Type(*b"icnv")),
        ("Beta", *b"comp", Value::Comp(u64::MAX - 5)),
        ("Beta", *b"dutc", Value::Dutc(7)),
        ("gamma", *b"Iloc", Value::Blob(vec![1, 2, 3, 4, 5])),
        (
            "\u{e9}t\u{e9}",
            *b"cmmt",
            Value::Text("caf\u{e9} \u{1F600}".into()),
        ),
    ];
    for (name, code, value) in records {
        store
            .set(Record {
                name: name.into(),
                code,
                value,
            })
            .unwrap();
    }
    let bytes = store.to_bytes().unwrap();
    assert_tiles(&bytes);
    let again = Store::parse(&bytes).unwrap();
    assert_eq!(again.len(), 8);
    assert_eq!(again.get("ALPHA", b"long"), Some(&Value::Long(0xDEAD_BEEF)));
    assert_eq!(again.get("alpha", b"shor"), Some(&Value::Short(513)));
    assert_eq!(again.get("zeta", b"bool"), Some(&Value::Bool(true)));
    assert_eq!(
        again.text("\u{c9}T\u{c9}", b"cmmt"),
        Some("caf\u{e9} \u{1F600}")
    );
    assert_eq!(again.get("alpha", b"bool"), None);
    assert!(again.records().eq(store.records()));
}

#[test]
fn many_records_make_a_tree_with_levels_and_a_tiling_allocator() {
    for count in [1, 40, 300, 3000, 20_000] {
        let store = many(count);
        let bytes = store.to_bytes().unwrap();
        assert_tiles(&bytes);
        let l = layout(&bytes);
        assert_eq!(l.info[2] as usize, count * 2, "records");
        let again = Store::parse(&bytes).unwrap();
        assert_eq!(again.len(), count * 2);
        assert!(again.records().eq(store.records()), "{count}");
        // The same store always gives the same bytes.
        assert_eq!(store.to_bytes().unwrap(), bytes);
        if count >= 300 {
            assert!(l.info[1] >= 1, "{count} records need an interior level");
        }
        if count >= 20_000 {
            assert!(l.info[1] >= 2 || l.info[3] > 100, "levels {}", l.info[1]);
        }
    }
}

#[test]
fn a_big_record_makes_bigger_nodes_and_still_round_trips() {
    let mut store = many(50);
    store
        .set(Record {
            name: "window".into(),
            code: *b"bwsp",
            value: Value::Blob(vec![7; 30_000]),
        })
        .unwrap();
    store
        .set(Record {
            name: "other".into(),
            code: *b"icvp",
            value: Value::Blob(vec![9; 9_000]),
        })
        .unwrap();
    let bytes = store.to_bytes().unwrap();
    assert_tiles(&bytes);
    assert!(layout(&bytes).info[4] >= 0x10000);
    assert!(Store::parse(&bytes).unwrap().records().eq(store.records()));
}

#[test]
fn a_rewrite_keeps_what_it_does_not_understand() {
    let mut store = Store::default();
    // A put-back code with the wrong type, a code nobody knows, and the header's unknown bytes.
    store
        .set(Record {
            name: "a".into(),
            code: *b"ptbL",
            value: Value::Long(5),
        })
        .unwrap();
    store
        .set(Record {
            name: "a".into(),
            code: *b"zzzz",
            value: Value::Blob(vec![1, 2]),
        })
        .unwrap();
    let mut bytes = store.to_bytes().unwrap();
    bytes[20..36].copy_from_slice(&[9; 16]);
    let first = Store::parse(&bytes).unwrap();
    assert_eq!(first.len(), 2);
    assert!(first.records().eq(store.records()));
    let rewritten = first.to_bytes().unwrap();
    assert_eq!(&rewritten[20..36], &[9; 16]);
    assert!(
        Store::parse(&rewritten)
            .unwrap()
            .records()
            .eq(store.records())
    );
}

#[test]
fn put_back_records_are_set_replaced_and_removed() {
    let mut store = Store::default();
    store
        .set_put_back("report 2.txt", "Users/ann/Docs", "report.txt")
        .unwrap();
    store.set(text("report 2.txt", b"cmmt", "keep me")).unwrap();
    assert_eq!(
        store.put_back("REPORT 2.txt"),
        Some(("Users/ann/Docs", "report.txt"))
    );
    store
        .set_put_back("report 2.txt", "Users/bob", "other.txt")
        .unwrap();
    assert_eq!(store.len(), 3);
    assert_eq!(
        store.put_back("report 2.txt"),
        Some(("Users/bob", "other.txt"))
    );
    assert!(store.remove_put_back("report 2.txt"));
    assert!(!store.remove_put_back("report 2.txt"));
    assert_eq!(store.put_back("report 2.txt"), None);
    assert_eq!(store.text("report 2.txt", b"cmmt"), Some("keep me"));
    assert_eq!(store.remove_name("REPORT 2.TXT"), 1);
    assert!(store.is_empty());
}

#[test]
fn limits_are_errors_not_panics() {
    let mut store = Store::default();
    let long = "x".repeat(MAX_NAME_UNITS + 1);
    assert!(matches!(
        store.set(text(&long, b"cmmt", "a")),
        Err(Error::Limit { .. })
    ));
    assert!(
        store
            .set(text(&"x".repeat(MAX_NAME_UNITS), b"cmmt", "a"))
            .is_ok()
    );
    let blob = Record {
        name: "b".into(),
        code: *b"bwsp",
        value: Value::Blob(vec![0; MAX_BLOB + 1]),
    };
    assert!(matches!(store.set(blob), Err(Error::Limit { .. })));
    assert!(store.to_bytes().is_ok());
}

#[test]
fn damaged_files_are_errors() {
    let bytes = many(120).to_bytes().unwrap();
    // Every 7th truncation: an error or a (shorter) store, never a panic.
    for len in (0..bytes.len()).step_by(7) {
        let _ = Store::parse(&bytes[..len]);
    }
    assert!(Store::parse(&[]).is_err());
    assert!(Store::parse(b"not a store at all, nothing of the sort").is_err());
    // Every byte of the header, the allocator block and the first node, set to four values.
    let small = many(6).to_bytes().unwrap();
    for at in 0..small.len().min(0x1100) {
        for value in [0u8, 1, 0x7F, 0xFF] {
            let mut copy = small.clone();
            copy[at] = value;
            // What still parses is written and read back unchanged (or is over a limit).
            if let Ok(store) = Store::parse(&copy) {
                match store.to_bytes() {
                    Ok(out) => {
                        assert!(Store::parse(&out).unwrap().records().eq(store.records()));
                    }
                    Err(error) => assert!(matches!(error, Error::Limit { .. }), "{error}"),
                }
            }
        }
    }
    // The root offset repeated wrongly.
    let mut copy = small.clone();
    copy[19] ^= 0x20;
    assert!(Store::parse(&copy).is_err());
}

#[test]
fn a_tree_that_loops_or_lies_is_refused() {
    let mut store = Store::default();
    store.set(text("a", b"cmmt", "x")).unwrap();
    let bytes = store.to_bytes().unwrap();
    // The one leaf says it has a child: itself.
    let l = layout(&bytes);
    let root_node = l.info[0] as usize;
    let root = be32(&bytes, 8).unwrap() as usize + 4;
    let address = be32(&bytes, root + 8 + 4 * root_node).unwrap();
    let node = (address & !0x1F) as usize + 4;
    let mut copy = bytes.clone();
    copy[node..node + 4].copy_from_slice(&(root_node as u32).to_be_bytes());
    // The entry now carries a child number first, so the record is read from the wrong place:
    // whatever happens is an error or a different store, never a hang or a panic.
    let _ = Store::parse(&copy);
    // A count that promises a million records in a block that has room for none.
    let mut copy = bytes.clone();
    copy[node + 4..node + 8].copy_from_slice(&1_000_000u32.to_be_bytes());
    assert!(Store::parse(&copy).is_err());
    // An address table of 70,000 blocks.
    let mut copy = bytes;
    copy[root..root + 4].copy_from_slice(&70_000u32.to_be_bytes());
    assert!(matches!(Store::parse(&copy), Err(Error::Limit { .. })));
}
