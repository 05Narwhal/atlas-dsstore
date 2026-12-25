## Reading a store

A [`Store`] holds the records of one `.DS_Store`. [`Store::parse`] takes the bytes of the file. The crate does no file access of its own.

```rust,no_run
use atlas_dsstore::{Store, Value};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let store = Store::parse(&std::fs::read(".DS_Store")?)?;
for record in store.records() {
    let code = String::from_utf8_lossy(&record.code);
    println!("{} {code}: {:?}", record.name, record.value);
}
if let Some(comment) = store.text("report.txt", b"cmmt") {
    println!("comment: {comment}");
}
if let Some(Value::Blob(position)) = store.get("report.txt", b"Iloc") {
    println!("icon position: {} bytes", position.len());
}
# Ok(())
# }
```

A [`Record`] has a name, a four-character code and a [`Value`]. The name is the item the record is about, and `.` is the folder itself. The code says what is recorded, for example `cmmt` for a Finder comment and `Iloc` for an icon's position. The crate does not interpret codes, apart from the two put-back codes.

| Stored type | Value |
|---|---|
| `bool` | [`Value::Bool`] |
| `long` | [`Value::Long`] |
| `shor` | [`Value::Short`] |
| `type` | [`Value::Type`], a four-character code |
| `comp` | [`Value::Comp`] |
| `dutc` | [`Value::Dutc`], in 1/65536 of a second since 1904 |
| `blob` | [`Value::Blob`] |
| `ustr` | [`Value::Text`] |

Records come out sorted by name without regard to case, then by code. A value of a type that is not in this table is an error for the whole file: its length is unknown, so nothing after it can be read.

## Changing and writing

[`Store::set`] adds a record, or replaces the one with the same name and code. [`Store::remove`] drops one record and [`Store::remove_name`] drops every record of an item. [`Store::to_bytes`] writes the whole file.

```rust,no_run
use atlas_dsstore::{Record, Store, Value};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let mut store = Store::parse(&std::fs::read(".DS_Store")?)?;
store.set(Record {
    name: "report.txt".into(),
    code: *b"cmmt",
    value: Value::Text("Final version".into()),
})?;
store.remove_name("old draft.txt");
std::fs::write(".DS_Store", store.to_bytes()?)?;
# Ok(())
# }
```

A new store starts as `Store::default()`.

The writer never patches a file in place. It builds a new one: a fresh allocator with free lists that cover all the unused space, and a tree with as many levels as the records need. The same store always gives the same bytes.

### What a rewrite keeps

Every record is kept, including records with a type that does not fit their code. The unexplained header bytes are kept too.

A rewrite is not byte for byte:

- the layout of blocks and tree nodes is new;
- only the record tree (`DSDB`) is written; any other tree named in the file is dropped;
- a `shor` keeps only its last two bytes;
- a `bool` is written as 0 or 1;
- text that is not valid UTF-16 comes back with `U+FFFD`, which can also change its place in the order.

### Names

Two names are the same when their lowercase forms are equal. There is no Unicode normalization: a composed `é` does not match a decomposed one. Pass names in the form the volume stores them.

## Trash put-back

The Finder's "Put Back" needs to know where an item in the Trash came from. It keeps that in the Trash folder's `.DS_Store`, in two records under the item's name in the Trash:

- `ptbL`, the folder it was in, as a path from the volume's top folder;
- `ptbN`, the name it had.

```rust
use atlas_dsstore::Store;

let mut trash = Store::default();
// "report.txt" was renamed to "report 2.txt" because the Trash already had one.
trash.set_put_back("report 2.txt", "Users/ann/Docs", "report.txt")?;
assert_eq!(
    trash.put_back("report 2.txt"),
    Some(("Users/ann/Docs", "report.txt"))
);
assert!(trash.remove_put_back("report 2.txt"));
# Ok::<(), atlas_dsstore::Error>(())
```

This crate only writes the records. Moving the file into the Trash, and back, is the job of the program and its file system.

## Safety and limits

- A file is hostile input. Every length, offset and count is checked. A damaged file is [`Error::Corrupt`], never a panic.
- A tree that loops back on itself is refused.
- No `unsafe`. The parser and writer have a fuzz target.

| Limit | Value |
|---|---|
| File size, read or written | [`MAX_FILE`], 16 MiB |
| Blocks in the allocator | [`MAX_BLOCKS`], 65,536 |
| Records | [`MAX_RECORDS`], 100,000 |
| Tree depth | [`MAX_DEPTH`], 16 |
| One blob | [`MAX_BLOB`], 1 MiB |
| One text value | 524,288 UTF-16 units |
| Record name | [`MAX_NAME_UNITS`], 255 UTF-16 units |

Going over a limit is [`Error::Limit`]. [`Store::set`] checks the name and value. The size of the whole file is checked by [`Store::to_bytes`].

The layout follows Wim Lewis's published notes on the format. **A file written by this crate has not been checked with a Mac's Finder.**
