// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Read and write the Finder's `.DS_Store`.
//!
//! Source: Wim Lewis's format notes (`DSStoreFormat.pod` of `Mac::Finder::DSStore`). Every
//! integer is big-endian and every offset counts from byte 4 of the file:
//!
//! ```text
//! 0   u32 1, "Bud1", root block offset, size, offset again (must match), 16 unknown
//! root block: block count u32, 4 unknown, the address table (count u32, padded to a
//!   multiple of 256 entries), then trees: count u32 and per tree name length u8,
//!   name, block number u32 ("DSDB"), then 32 free lists (count u32 and offsets)
//! address: offset = address with the low 5 bits cleared, size = 1 << (address & 31)
//! DSDB block: root node u32, levels u32, records u32, nodes u32, page size u32
//! node: rightmost child u32 (0: a leaf), count u32, then records, each preceded
//!   by a child block u32 when the node is not a leaf
//! record: name length u32 (UTF-16 units), name UTF-16BE, code[4], type[4], value
//! ```
//!
//! Value types: `bool` 1 byte, `long` and `shor` 4, `type` 4, `comp` and `dutc` 8, `blob` u32
//! length and bytes, `ustr` u32 units and UTF-16BE.
//!
//! The reader keeps every record of the types above, so a rewrite keeps them all; a value of
//! any other type is an error, because its length is unknown. The writer
//! builds a fresh file: the free lists tile the address space exactly (what the Finder
//! allocates from next), the tree has as many levels as the records need and the nodes are
//! sized so that at least two of the largest records fit.
//!
//! ```
//! use atlas_dsstore::Store;
//!
//! let mut store = Store::default();
//! store.set_put_back("report 2.txt", "Users/ann/Docs", "report.txt").unwrap();
//! let again = Store::parse(&store.to_bytes().unwrap()).unwrap();
//! assert_eq!(again.put_back("report 2.txt"), Some(("Users/ann/Docs", "report.txt")));
//! ```
#![doc = include_str!("../docs/guide.md")]

use std::collections::HashSet;

/// Largest file read or written.
pub const MAX_FILE: usize = 16 << 20;
/// Most blocks in the address table.
pub const MAX_BLOCKS: usize = 65_536;
/// Most records kept.
pub const MAX_RECORDS: usize = 100_000;
/// Deepest tree read.
pub const MAX_DEPTH: usize = 16;
/// Longest blob kept.
pub const MAX_BLOB: usize = 1 << 20;
/// Longest record name, in UTF-16 units.
pub const MAX_NAME_UNITS: usize = 255;
/// Most trees named in the allocator directory.
const MAX_TREES: usize = 1024;
/// The node size the writer starts from.
const BASE_PAGE: usize = 0x1000;
/// Largest node the writer makes.
const MAX_PAGE: usize = 1 << 22;

/// What went wrong.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// The bytes are not a valid `.DS_Store`.
    #[error(".DS_Store is damaged at byte {at}: {what}")]
    Corrupt {
        /// Where, as a file offset or block number.
        at: u64,
        /// What is wrong.
        what: &'static str,
    },
    /// A limit of the format or of this crate.
    #[error(".DS_Store is over a limit: {what} (at most {limit})")]
    Limit {
        /// What went over.
        what: &'static str,
        /// The limit.
        limit: u64,
    },
}

/// A result of this crate.
pub type Result<T> = std::result::Result<T, Error>;

fn corrupt<T>(at: usize, what: &'static str) -> Result<T> {
    Err(Error::Corrupt {
        at: at as u64,
        what,
    })
}

fn limit<T>(what: &'static str, limit: usize) -> Result<T> {
    Err(Error::Limit {
        what,
        limit: limit as u64,
    })
}

/// The value of one record.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `bool`.
    Bool(bool),
    /// `long`.
    Long(u32),
    /// `shor`: the last two of four bytes.
    Short(u16),
    /// `type`: a four-character code.
    Type([u8; 4]),
    /// `comp`.
    Comp(u64),
    /// `dutc`: 1/65536 s since 1904-01-01.
    Dutc(u64),
    /// `blob`.
    Blob(Vec<u8>),
    /// `ustr`.
    Text(String),
}

impl Value {
    /// The four-character type name the file stores.
    #[must_use]
    pub fn kind(&self) -> [u8; 4] {
        *match self {
            Self::Bool(_) => b"bool",
            Self::Long(_) => b"long",
            Self::Short(_) => b"shor",
            Self::Type(_) => b"type",
            Self::Comp(_) => b"comp",
            Self::Dutc(_) => b"dutc",
            Self::Blob(_) => b"blob",
            Self::Text(_) => b"ustr",
        }
    }
}

/// One record: a name, a code, a value.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// The item the record is about; `.` for the folder.
    pub name: String,
    /// The four-character code.
    pub code: [u8; 4],
    /// The value.
    pub value: Value,
}

/// The sort key of a record: its name without regard to case, then its code.
fn key_of(name: &str) -> String {
    name.to_lowercase()
}

/// The records of one `.DS_Store`, sorted by (name without regard to case, code).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Store {
    records: Vec<(String, Record)>,
    /// The 16 header bytes and the 4 root block bytes nobody has explained, kept so a store
    /// read from a file is written back with the values it had.
    unknown: Option<([u8; 16], u32)>,
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*bytes.get(at..)?.first_chunk::<4>()?))
}

/// `len` bytes at offset `offset` (counted from byte 4) of `bytes`.
fn slice_at(bytes: &[u8], offset: u32, len: usize) -> Result<&[u8]> {
    let start = (offset as usize).saturating_add(4);
    start
        .checked_add(len)
        .and_then(|end| bytes.get(start..end))
        .ok_or(Error::Corrupt {
            at: u64::from(offset),
            what: "a block lies outside the file",
        })
}

/// The (position, size) of the block at `address`, checked against the file. `None` for 0.
fn block_of(bytes: &[u8], address: u32) -> Result<Option<(usize, usize)>> {
    if address == 0 {
        return Ok(None);
    }
    let offset = address & !0x1F;
    let bits = address & 0x1F;
    let size = 1usize.checked_shl(bits).unwrap_or(usize::MAX);
    slice_at(bytes, offset, size)?;
    Ok(Some(((offset as usize).saturating_add(4), size)))
}

struct Walk<'a> {
    bytes: &'a [u8],
    blocks: Vec<Option<(usize, usize)>>,
    visited: HashSet<u32>,
    records: Vec<(String, Record)>,
}

impl Store {
    /// Parses the bytes of a `.DS_Store`. A damaged structure is an error; every record is kept.
    ///
    /// # Errors
    /// [`Error`] for a file that is not a valid `.DS_Store` or is over a limit.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FILE {
            return limit("file size", MAX_FILE);
        }
        if be32(bytes, 0) != Some(1) || bytes.get(4..8) != Some(b"Bud1") {
            return corrupt(0, "not a .DS_Store (no Bud1 header)");
        }
        let (Some(root_off), Some(root_size), Some(again)) =
            (be32(bytes, 8), be32(bytes, 12), be32(bytes, 16))
        else {
            return corrupt(8, "the header is cut short");
        };
        if again != root_off {
            return corrupt(16, "the root block offset does not repeat");
        }
        let unknown_head = bytes
            .get(20..36)
            .and_then(|b| b.first_chunk::<16>())
            .copied();
        let root = slice_at(bytes, root_off, root_size as usize)?;
        let count = be32(root, 0).unwrap_or(0) as usize;
        if count > MAX_BLOCKS {
            return limit("blocks", MAX_BLOCKS);
        }
        let root_unknown = be32(root, 4).unwrap_or(0);
        let mut blocks = Vec::with_capacity(count);
        for index in 0..count {
            let address =
                be32(root, index.saturating_mul(4).saturating_add(8)).ok_or(Error::Corrupt {
                    at: u64::from(root_off),
                    what: "the address table is cut short",
                })?;
            blocks.push(block_of(bytes, address)?);
        }
        // The table is padded to a multiple of 256 entries.
        let padded = count.div_ceil(256).saturating_mul(256);
        let mut at = padded.saturating_mul(4).saturating_add(8);
        let trees = be32(root, at).unwrap_or(0) as usize;
        if trees > MAX_TREES {
            return limit("trees", MAX_TREES);
        }
        at = at.saturating_add(4);
        let mut dsdb = None;
        for _ in 0..trees {
            let len = usize::from(root.get(at).copied().unwrap_or(0));
            let name = root
                .get(at.saturating_add(1)..)
                .and_then(|rest| rest.get(..len));
            let number = be32(root, at.saturating_add(1).saturating_add(len));
            let (Some(name), Some(number)) = (name, number) else {
                return corrupt(root_off as usize, "the tree directory is cut short");
            };
            if name == b"DSDB" {
                dsdb = Some(number);
            }
            at = at.saturating_add(len).saturating_add(5);
        }
        let Some(dsdb) = dsdb else {
            return corrupt(root_off as usize, "no DSDB tree");
        };
        let mut walk = Walk {
            bytes,
            blocks,
            visited: HashSet::new(),
            records: Vec::new(),
        };
        let info = walk.block(dsdb)?;
        let root_node = be32(info, 0).ok_or(Error::Corrupt {
            at: u64::from(dsdb),
            what: "the DSDB block is cut short",
        })?;
        walk.node(root_node, 1)?;
        let mut records = walk.records;
        records.sort_by(|a, b| (&a.0, a.1.code).cmp(&(&b.0, b.1.code)));
        Ok(Self {
            records,
            unknown: unknown_head.map(|head| (head, root_unknown)),
        })
    }

    /// Every record, in file order.
    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.records.iter().map(|(_, record)| record)
    }

    /// How many records there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether there are no records.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    fn position(&self, key: &str, code: &[u8; 4]) -> usize {
        self.records
            .partition_point(|(k, record)| (k.as_str(), record.code) < (key, *code))
    }

    /// The record `code` of `name`, compared without regard to case.
    #[must_use]
    pub fn get(&self, name: &str, code: &[u8; 4]) -> Option<&Value> {
        let key = key_of(name);
        self.records
            .get(self.position(&key, code))
            .filter(|(k, record)| *k == key && record.code == *code)
            .map(|(_, record)| &record.value)
    }

    /// The text of the record `code` of `name`.
    #[must_use]
    pub fn text(&self, name: &str, code: &[u8; 4]) -> Option<&str> {
        match self.get(name, code)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    /// Adds `record`, or replaces the record with the same name (without regard to case) and
    /// code.
    ///
    /// # Errors
    /// [`Error::Limit`] for a name or value over the format's limits, or too many records.
    pub fn set(&mut self, record: Record) -> Result<()> {
        encode_record(&record)?;
        let key = key_of(&record.name);
        let at = self.position(&key, &record.code);
        let same = self
            .records
            .get(at)
            .is_some_and(|(k, r)| *k == key && r.code == record.code);
        if same {
            if let Some(slot) = self.records.get_mut(at) {
                *slot = (key, record);
            }
        } else {
            if self.records.len() >= MAX_RECORDS {
                return limit("records", MAX_RECORDS);
            }
            self.records.insert(at, (key, record));
        }
        Ok(())
    }

    /// Drops the record `code` of `name`. Whether there was one.
    pub fn remove(&mut self, name: &str, code: &[u8; 4]) -> bool {
        let key = key_of(name);
        let at = self.position(&key, code);
        let same = self
            .records
            .get(at)
            .is_some_and(|(k, r)| *k == key && r.code == *code);
        if same {
            self.records.remove(at);
        }
        same
    }

    /// Drops every record of `name`. How many there were.
    pub fn remove_name(&mut self, name: &str) -> usize {
        let key = key_of(name);
        let before = self.records.len();
        self.records.retain(|(k, _)| *k != key);
        before.saturating_sub(self.records.len())
    }

    /// Where `name` was before it was put in the Trash: its folder (`ptbL`, the path from the
    /// volume's top folder) and its name (`ptbN`).
    #[must_use]
    pub fn put_back(&self, name: &str) -> Option<(&str, &str)> {
        Some((self.text(name, b"ptbL")?, self.text(name, b"ptbN")?))
    }

    /// Records where the item `name` of a Trash folder came from, as the Finder does.
    ///
    /// # Errors
    /// [`Error::Limit`] as [`Store::set`].
    pub fn set_put_back(&mut self, name: &str, folder: &str, original_name: &str) -> Result<()> {
        for (code, text) in [(*b"ptbL", folder), (*b"ptbN", original_name)] {
            self.set(Record {
                name: name.to_owned(),
                code,
                value: Value::Text(text.to_owned()),
            })?;
        }
        Ok(())
    }

    /// Drops the put-back records of `name`. Whether there were any.
    pub fn remove_put_back(&mut self, name: &str) -> bool {
        let first = self.remove(name, b"ptbL");
        let second = self.remove(name, b"ptbN");
        first || second
    }
}

impl Walk<'_> {
    fn block(&self, number: u32) -> Result<&[u8]> {
        let (at, size) =
            self.blocks
                .get(number as usize)
                .copied()
                .flatten()
                .ok_or(Error::Corrupt {
                    at: u64::from(number),
                    what: "a block number the address table does not have",
                })?;
        self.bytes
            .get(at..at.saturating_add(size))
            .ok_or(Error::Corrupt {
                at: at as u64,
                what: "a block lies outside the file",
            })
    }

    fn node(&mut self, number: u32, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return limit("tree depth", MAX_DEPTH);
        }
        if !self.visited.insert(number) {
            return corrupt(number as usize, "the tree loops back on itself");
        }
        let block = self.block(number)?.to_vec();
        let (Some(right), Some(count)) = (be32(&block, 0), be32(&block, 4)) else {
            return corrupt(number as usize, "a tree node is cut short");
        };
        let mut at = 8usize;
        for _ in 0..count {
            let mut child = None;
            if right != 0 {
                child = be32(&block, at);
                at = at.saturating_add(4);
                if child.is_none() {
                    return corrupt(number as usize, "a tree node is cut short");
                }
            }
            let (record, used) = read_record(&block, at)?;
            at = at.saturating_add(used);
            if let Some(child) = child {
                self.node(child, depth.saturating_add(1))?;
            }
            if self.records.len() >= MAX_RECORDS {
                return limit("records", MAX_RECORDS);
            }
            self.records.push((key_of(&record.name), record));
        }
        if right != 0 {
            self.node(right, depth.saturating_add(1))?;
        }
        Ok(())
    }
}

/// UTF-16BE text of `units` units at `at`.
fn utf16(block: &[u8], at: usize, units: usize) -> Result<String> {
    let len = units.saturating_mul(2);
    let raw = at
        .checked_add(len)
        .and_then(|end| block.get(at..end))
        .ok_or(Error::Corrupt {
            at: at as u64,
            what: "text runs past its node",
        })?;
    Ok(char::decode_utf16(
        raw.as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes),
    )
    .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
    .collect())
}

/// Reads the record at `at`; returns it and the bytes it takes.
fn read_record(block: &[u8], at: usize) -> Result<(Record, usize)> {
    let start = at;
    let name_units = be32(block, at).ok_or(Error::Corrupt {
        at: at as u64,
        what: "a record is cut short",
    })? as usize;
    if name_units > MAX_NAME_UNITS {
        return limit("record name length", MAX_NAME_UNITS);
    }
    let name = utf16(block, at.saturating_add(4), name_units)?;
    let mut at = at
        .saturating_add(4)
        .saturating_add(name_units.saturating_mul(2));
    let (Some(code), Some(kind)) = (
        block.get(at..).and_then(<[u8]>::first_chunk::<4>).copied(),
        block
            .get(at.saturating_add(4)..)
            .and_then(<[u8]>::first_chunk::<4>)
            .copied(),
    ) else {
        return corrupt(at, "a record is cut short");
    };
    at = at.saturating_add(8);
    let fixed = |len: usize| {
        at.checked_add(len)
            .and_then(|end| block.get(at..end))
            .ok_or(Error::Corrupt {
                at: at as u64,
                what: "a value runs past its node",
            })
    };
    let (value, used) = match &kind {
        b"bool" => (Value::Bool(fixed(1)?.first() != Some(&0)), 1),
        b"long" => (Value::Long(be32(fixed(4)?, 0).unwrap_or(0)), 4),
        b"shor" => (
            Value::Short(u16::from_be_bytes(
                *fixed(4)?
                    .get(2..)
                    .and_then(<[u8]>::first_chunk::<2>)
                    .unwrap_or(&[0; 2]),
            )),
            4,
        ),
        b"type" => (
            Value::Type(*fixed(4)?.first_chunk::<4>().unwrap_or(&[0; 4])),
            4,
        ),
        b"comp" | b"dutc" => {
            let raw = u64::from_be_bytes(*fixed(8)?.first_chunk::<8>().unwrap_or(&[0; 8]));
            (
                if &kind == b"comp" {
                    Value::Comp(raw)
                } else {
                    Value::Dutc(raw)
                },
                8,
            )
        }
        b"blob" => {
            let len = be32(fixed(4)?, 0).unwrap_or(0) as usize;
            if len > MAX_BLOB {
                return limit("blob length", MAX_BLOB);
            }
            let body = at
                .checked_add(4)
                .and_then(|from| block.get(from..from.checked_add(len)?))
                .ok_or(Error::Corrupt {
                    at: at as u64,
                    what: "a blob runs past its node",
                })?;
            (Value::Blob(body.to_vec()), len.saturating_add(4))
        }
        b"ustr" => {
            let units = be32(fixed(4)?, 0).unwrap_or(0) as usize;
            if units > MAX_BLOB / 2 {
                return limit("text length", MAX_BLOB / 2);
            }
            (
                Value::Text(utf16(block, at.saturating_add(4), units)?),
                units.saturating_mul(2).saturating_add(4),
            )
        }
        // An unknown type has no known length: the node cannot be read past it.
        _ => return corrupt(at, "unknown value type"),
    };
    let total = at.saturating_add(used).saturating_sub(start);
    Ok((Record { name, code, value }, total))
}

/// The bytes of one record.
fn encode_record(record: &Record) -> Result<Vec<u8>> {
    let units = record.name.encode_utf16().count();
    if units > MAX_NAME_UNITS {
        return limit("record name length", MAX_NAME_UNITS);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&(units as u32).to_be_bytes());
    out.extend(record.name.encode_utf16().flat_map(u16::to_be_bytes));
    out.extend_from_slice(&record.code);
    out.extend_from_slice(&record.value.kind());
    match &record.value {
        Value::Bool(flag) => out.push(u8::from(*flag)),
        Value::Long(n) => out.extend_from_slice(&n.to_be_bytes()),
        Value::Short(n) => {
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&n.to_be_bytes());
        }
        Value::Type(code) => out.extend_from_slice(code),
        Value::Comp(n) | Value::Dutc(n) => out.extend_from_slice(&n.to_be_bytes()),
        Value::Blob(bytes) => {
            if bytes.len() > MAX_BLOB {
                return limit("blob length", MAX_BLOB);
            }
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        Value::Text(text) => {
            let units = text.encode_utf16().count();
            if units > MAX_BLOB / 2 {
                return limit("text length", MAX_BLOB / 2);
            }
            out.extend_from_slice(&(units as u32).to_be_bytes());
            out.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        }
    }
    Ok(out)
}

/// One node of the tree being written.
struct NodeOut {
    /// Entries: the child block (0 in a leaf) and the record's bytes.
    entries: Vec<(u32, usize)>,
    right: u32,
}

/// A block the writer places: offset and size, counted from byte 4.
#[derive(Clone, Copy)]
struct Placed {
    offset: usize,
    size: usize,
}

fn address(block: Placed) -> u32 {
    (block.offset as u32) | block.size.trailing_zeros()
}

impl Store {
    /// Writes a fresh `.DS_Store`: the allocator, its free lists and the B-tree.
    ///
    /// # Errors
    /// [`Error::Limit`] when a record or the whole file is over a limit.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let encoded = self
            .records
            .iter()
            .map(|(_, record)| encode_record(record))
            .collect::<Result<Vec<_>>>()?;
        // The node size: at least two of the largest record (and its child number) fit.
        let widest = encoded.iter().map(Vec::len).max().unwrap_or(0);
        let mut page = BASE_PAGE;
        while page < widest.saturating_add(4).saturating_mul(2).saturating_add(8) {
            page = page.saturating_mul(2);
            if page > MAX_PAGE {
                return limit("record size", MAX_PAGE / 2);
            }
        }
        // Leaves first, then each level above, the root last. Block numbers: 0 the allocator,
        // 1 the DSDB block, 2 and up the nodes in the order made.
        let mut nodes: Vec<NodeOut> = Vec::new();
        let sizes: Vec<usize> = encoded.iter().map(Vec::len).collect();
        // Each level is a list of (child block, record index); the first has no children.
        let mut level: Vec<(u32, usize)> = (0..encoded.len()).map(|i| (0, i)).collect();
        let mut last_child = 0u32;
        let mut levels = 0u32;
        let root_number = loop {
            // Entries of an interior node carry a child block number.
            let extra = if last_child == 0 { 0 } else { 4 };
            let n = level.len();
            let mut next: Vec<(u32, usize)> = Vec::new();
            let mut i = 0usize;
            loop {
                let mut j = i;
                let mut used = 8usize;
                while let Some(&(_, rec)) = level.get(j) {
                    let size = sizes.get(rec).copied().unwrap_or(0).saturating_add(extra);
                    if used.saturating_add(size) > page {
                        break;
                    }
                    used = used.saturating_add(size);
                    j = j.saturating_add(1);
                }
                let number = (nodes.len() as u32).saturating_add(2);
                if j >= n {
                    nodes.push(NodeOut {
                        entries: level.get(i..n).unwrap_or(&[]).to_vec(),
                        right: last_child,
                    });
                    next.push((number, usize::MAX));
                    break;
                }
                // Entry j does not fit: it goes up as the separator, unless it is the last
                // one (the next node would be empty), then the one before it does.
                let sep = if j.saturating_add(1) >= n {
                    j.saturating_sub(1)
                } else {
                    j
                };
                if sep <= i {
                    return limit("record size", page);
                }
                let (child_of_sep, sep_rec) = level.get(sep).copied().unwrap_or((0, 0));
                nodes.push(NodeOut {
                    entries: level.get(i..sep).unwrap_or(&[]).to_vec(),
                    right: child_of_sep,
                });
                next.push((number, sep_rec));
                i = sep.saturating_add(1);
            }
            // `next` holds one (node, separator) per node; the last has no separator.
            let Some(&(final_node, _)) = next.last() else {
                return corrupt(0, "no tree node was made");
            };
            if next.len() == 1 {
                break final_node;
            }
            next.pop();
            // The separators are the records of the next level, each with the node left of
            // it as its child; the final node is the rightmost child there.
            last_child = final_node;
            level = next;
            levels = levels.saturating_add(1);
        };
        let node_count = nodes.len();
        let blocks = node_count.saturating_add(2);
        if blocks > MAX_BLOCKS {
            return limit("blocks", MAX_BLOCKS);
        }
        // The allocator block: sized for the worst case of its free lists.
        let padded = blocks.div_ceil(256).saturating_mul(256);
        let worst = padded
            .saturating_mul(4)
            .saturating_add(8 + 13 + 32 * 4 + 4 * 160);
        let root_size = worst.next_power_of_two().max(0x800);
        let dsdb = Placed {
            offset: 0x20,
            size: 0x20,
        };
        let root = Placed {
            offset: root_size,
            size: root_size,
        };
        let first_node = root_size
            .saturating_mul(2)
            .div_ceil(page)
            .saturating_mul(page);
        let mut placed = vec![
            Placed {
                offset: 0,
                size: 0x20,
            },
            dsdb,
            root,
        ];
        let mut node_blocks = Vec::with_capacity(node_count);
        for index in 0..node_count {
            let block = Placed {
                offset: first_node.saturating_add(index.saturating_mul(page)),
                size: page,
            };
            node_blocks.push(block);
            placed.push(block);
        }
        let end = node_blocks
            .last()
            .map_or(root.offset + root.size, |b| b.offset + b.size);
        if end.saturating_add(4) > MAX_FILE {
            return limit("file size", MAX_FILE);
        }
        let mut out = vec![0u8; end + 4];
        // Free lists: the unused space under the buddy region, in the biggest aligned blocks.
        let region = end.next_power_of_two();
        let mut used = placed.clone();
        used.sort_by_key(|b| b.offset);
        let mut lists: Vec<Vec<u32>> = vec![Vec::new(); 32];
        tile(&used, 0, region, &mut lists);

        // The allocator block.
        let mut table = vec![0u32; padded];
        if let Some(slot) = table.get_mut(0) {
            *slot = address(root);
        }
        if let Some(slot) = table.get_mut(1) {
            *slot = address(dsdb);
        }
        for (index, block) in node_blocks.iter().enumerate() {
            if let Some(slot) = table.get_mut(index.saturating_add(2)) {
                *slot = address(*block);
            }
        }
        let (head_unknown, root_unknown) = self.unknown.unwrap_or(([0; 16], 0));
        let mut body = Vec::new();
        body.extend_from_slice(&(blocks as u32).to_be_bytes());
        body.extend_from_slice(&root_unknown.to_be_bytes());
        for entry in &table {
            body.extend_from_slice(&entry.to_be_bytes());
        }
        body.extend_from_slice(&1u32.to_be_bytes());
        body.push(4);
        body.extend_from_slice(b"DSDB");
        body.extend_from_slice(&1u32.to_be_bytes());
        for list in &lists {
            body.extend_from_slice(&(list.len() as u32).to_be_bytes());
            for offset in list {
                body.extend_from_slice(&offset.to_be_bytes());
            }
        }
        if body.len() > root_size {
            return limit("allocator block", root_size);
        }
        put(&mut out, root.offset, &body);
        // The header.
        put_file(&mut out, 0, &1u32.to_be_bytes());
        put_file(&mut out, 4, b"Bud1");
        put_file(&mut out, 8, &(root.offset as u32).to_be_bytes());
        put_file(&mut out, 12, &(root.size as u32).to_be_bytes());
        put_file(&mut out, 16, &(root.offset as u32).to_be_bytes());
        put_file(&mut out, 20, &head_unknown);
        // The DSDB block.
        let mut info = Vec::new();
        for n in [
            root_number,
            levels,
            self.records.len() as u32,
            node_count as u32,
            page as u32,
        ] {
            info.extend_from_slice(&n.to_be_bytes());
        }
        put(&mut out, dsdb.offset, &info);
        // The nodes.
        for (node, block) in nodes.iter().zip(&node_blocks) {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&node.right.to_be_bytes());
            bytes.extend_from_slice(&(node.entries.len() as u32).to_be_bytes());
            for &(child, rec) in &node.entries {
                if node.right != 0 {
                    bytes.extend_from_slice(&child.to_be_bytes());
                }
                if let Some(record) = encoded.get(rec) {
                    bytes.extend_from_slice(record);
                }
            }
            if bytes.len() > block.size {
                return limit("node size", block.size);
            }
            put(&mut out, block.offset, &bytes);
        }
        Ok(out)
    }
}

/// Writes `bytes` at buddy offset `offset` (file byte `offset + 4`).
fn put(out: &mut [u8], offset: usize, bytes: &[u8]) {
    put_file(out, offset.saturating_add(4), bytes);
}

/// Writes `bytes` at file byte `at`.
fn put_file(out: &mut [u8], at: usize, bytes: &[u8]) {
    if let Some(dest) = out.get_mut(at..at.saturating_add(bytes.len())) {
        dest.copy_from_slice(bytes);
    }
}

/// Fills `lists` (by log2 of the size) with the aligned blocks of `[offset, offset + size)`
/// that no block of `used` (sorted, disjoint) touches.
fn tile(used: &[Placed], offset: usize, size: usize, lists: &mut [Vec<u32>]) {
    let end = offset.saturating_add(size);
    let upto = used.partition_point(|b| b.offset < end);
    let touched = upto
        .checked_sub(1)
        .and_then(|i| used.get(i))
        .is_some_and(|b| b.offset.saturating_add(b.size) > offset);
    if !touched {
        if let Some(list) = lists.get_mut(size.trailing_zeros() as usize) {
            list.push(offset as u32);
        }
        return;
    }
    if size <= 1 {
        return;
    }
    let half = size / 2;
    tile(used, offset, half, lists);
    tile(used, offset.saturating_add(half), half, lists);
}

#[cfg(test)]
mod tests;
