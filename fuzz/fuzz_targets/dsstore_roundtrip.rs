// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

#![no_main]

use atlas_dsstore::{Error, Store};
use libfuzzer_sys::fuzz_target;

// Any bytes: parse never panics, and what parses is written and read back unchanged.
fuzz_target!(|data: &[u8]| {
    let Ok(store) = Store::parse(data) else {
        return;
    };
    match store.to_bytes() {
        Ok(bytes) => {
            let again = Store::parse(&bytes).expect("what we wrote must parse");
            assert!(again.records().eq(store.records()));
        }
        Err(Error::Limit { .. }) => {}
        Err(other) => panic!("writing a parsed store failed: {other}"),
    }
});
