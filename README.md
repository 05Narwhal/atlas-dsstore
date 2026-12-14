# atlas-dsstore

**Read and write the Finder's `.DS_Store` file.**

A `.DS_Store` holds what the Finder remembers about one folder: how it is viewed, where its icons sit, Finder comments, and, in a Trash folder, where each item came from so that "Put Back" works. The file is a buddy allocator that holds a B-tree of records. This crate reads it without losing anything and writes it back as a fresh file, never patching in place.

## What it provides

- **`Store::parse`**: reads a file. Every length, offset and count is checked, the tree is bounded in depth and size, and a damaged file is an error, never a panic. Every record is kept, including records of a type that does not fit their code, so a rewrite does not drop notes it does not understand. Not byte for byte: a `shor` keeps only its last two bytes, a `bool` is written as 0 or 1, and text that is not valid UTF-16 comes back with U+FFFD (which also changes its place in the order).
- **`Store::to_bytes`**: writes a new file with a valid allocator (free lists that tile the address space exactly), as many B-tree levels as the records need, and nodes sized for the largest record.
- **Records**: `Store::get`, `set`, `remove`, `remove_name`; names compare without regard to case, as the file's order does.
- **Put-back**: `set_put_back(name, folder, original_name)` and `remove_put_back(name)` write and drop the `ptbL` and `ptbN` records Finder keeps for an item in the Trash.

## Quick start

```rust
use atlas_dsstore::Store;

let mut store = Store::default();
store.set_put_back("report 2.txt", "Users/ann/Docs", "report.txt").unwrap();
let bytes = store.to_bytes().unwrap();
let again = Store::parse(&bytes).unwrap();
assert_eq!(again.put_back("report 2.txt"), Some(("Users/ann/Docs", "report.txt")));
```

## Format

The layout follows Wim Lewis's published format notes (`Mac::Finder::DSStore`). A file written here has not been checked against a Mac's Finder: that is the one thing the tests cannot say.

## Install

```toml
[dependencies]
atlas-dsstore = "26.1.0-a"
```

Versions follow `26.MAJOR.MINOR-STAGE`: the year, the major and minor version, and a stage letter (`a` alpha, `b` beta, `s` stable). Cargo treats a stage suffix as a pre-release, so name the version exactly as above.

## Licence

MIT or Apache-2.0, at your option.
