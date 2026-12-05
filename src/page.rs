//! Version 1 page encoding. All multibyte fields are little-endian.

use std::io;

use crate::pager::{Page, PageId, PAGE_SIZE};

const MAGIC: &[u8; 8] = b"BTREEENG";
const VERSION: u32 = 1;
const LEAF_TYPE: u8 = 1;
const LEAF_HEADER_SIZE: usize = 16;
const ENTRY_SIZE: usize = 16;
pub(crate) const LEAF_CAPACITY: usize = (PAGE_SIZE - LEAF_HEADER_SIZE) / ENTRY_SIZE;

pub(crate) fn encode_metadata(root: PageId) -> Page {
    let mut page = [0; PAGE_SIZE];
    page[..8].copy_from_slice(MAGIC);
    page[8..12].copy_from_slice(&VERSION.to_le_bytes());
    page[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
    page[16..24].copy_from_slice(&root.0.to_le_bytes());
    page
}

pub(crate) fn decode_metadata(page: &Page) -> io::Result<PageId> {
    if &page[..8] != MAGIC {
        return Err(invalid_data("invalid database magic"));
    }
    if u32::from_le_bytes(page[8..12].try_into().unwrap()) != VERSION {
        return Err(invalid_data("unsupported database version"));
    }
    if u32::from_le_bytes(page[12..16].try_into().unwrap()) as usize != PAGE_SIZE {
        return Err(invalid_data("unsupported database page size"));
    }
    let root = PageId(u64::from_le_bytes(page[16..24].try_into().unwrap()));
    if root.0 == 0 {
        return Err(invalid_data("root points to the metadata page"));
    }
    Ok(root)
}

pub(crate) fn encode_leaf(entries: &[(u64, u64)]) -> Page {
    assert!(entries.len() <= LEAF_CAPACITY);
    let mut page = [0; PAGE_SIZE];
    page[0] = LEAF_TYPE;
    page[2..4].copy_from_slice(&(entries.len() as u16).to_le_bytes());
    // Bytes 8..16 hold the next leaf ID. Zero marks the end of the chain.
    for (entry, &(key, value)) in page[LEAF_HEADER_SIZE..]
        .chunks_exact_mut(ENTRY_SIZE)
        .zip(entries)
    {
        entry[..8].copy_from_slice(&key.to_le_bytes());
        entry[8..].copy_from_slice(&value.to_le_bytes());
    }
    page
}

pub(crate) fn decode_leaf(page: &Page) -> io::Result<Vec<(u64, u64)>> {
    if page[0] != LEAF_TYPE {
        return Err(invalid_data("expected a leaf page"));
    }
    let count = u16::from_le_bytes(page[2..4].try_into().unwrap()) as usize;
    if count > LEAF_CAPACITY {
        return Err(invalid_data("leaf entry count exceeds capacity"));
    }

    let end = LEAF_HEADER_SIZE + count * ENTRY_SIZE;
    let entries: Vec<_> = page[LEAF_HEADER_SIZE..end]
        .chunks_exact(ENTRY_SIZE)
        .map(|entry| {
            let key = u64::from_le_bytes(entry[..8].try_into().unwrap());
            let value = u64::from_le_bytes(entry[8..].try_into().unwrap());
            (key, value)
        })
        .collect();

    if entries.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err(invalid_data("leaf keys must be strictly increasing"));
    }
    Ok(entries)
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
