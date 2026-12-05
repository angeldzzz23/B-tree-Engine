//! Redo log containing one transaction at a time.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::pager::{apply_pages, Page, PageId, PAGE_SIZE};

pub(crate) type PageWrites = BTreeMap<PageId, Page>;

const MAGIC: &[u8; 8] = b"BTWAL001";
const COMMIT: &[u8; 8] = b"COMMIT01";
const HEADER_SIZE: usize = 16;
const RECORD_SIZE: usize = 8 + PAGE_SIZE;
const FOOTER_SIZE: usize = 16;

pub(crate) struct Wal(File);

impl Wal {
    pub fn path(database: &Path) -> PathBuf {
        let mut name = database.as_os_str().to_os_string();
        name.push(".wal");
        PathBuf::from(name)
    }

    pub fn open(database: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(Self::path(database))?;
        // Ensure the sidecar's directory entry survives before relying on it.
        let parent = database
            .parent()
            .filter(|path| !path.as_os_str().is_empty());
        File::open(parent.unwrap_or_else(|| Path::new(".")))?.sync_all()?;
        Ok(Self(file))
    }

    pub fn commit(&mut self, pages: &PageWrites) -> io::Result<()> {
        debug_assert!(!pages.is_empty());
        let mut record = Vec::new();
        record.extend_from_slice(MAGIC);
        record.extend_from_slice(&(pages.len() as u64).to_le_bytes());
        for (id, page) in pages {
            record.extend_from_slice(&id.0.to_le_bytes());
            record.extend_from_slice(page);
        }
        let checksum = checksum(&record);
        record.extend_from_slice(COMMIT);
        record.extend_from_slice(&checksum.to_le_bytes());

        self.0.rewind()?;
        self.0.write_all(&record)?;
        self.0.sync_all()
    }

    pub fn recover(&mut self, database: &mut File) -> io::Result<()> {
        self.0.rewind()?;
        let mut record = Vec::new();
        self.0.read_to_end(&mut record)?;
        if record.is_empty() {
            return Ok(());
        }
        if let Some(pages) = decode(&record)? {
            apply_pages(database, &pages)?;
            database.sync_all()?;
        }
        self.clear()
    }

    pub fn clear(&mut self) -> io::Result<()> {
        self.0.set_len(0)?;
        self.0.sync_all()
    }
}

fn decode(record: &[u8]) -> io::Result<Option<PageWrites>> {
    if record.len() < MAGIC.len() && MAGIC.starts_with(record) {
        return Ok(None);
    }
    if !record.starts_with(MAGIC) {
        return Err(invalid_log("unrecognized WAL format"));
    }
    if record.len() < HEADER_SIZE {
        return Ok(None);
    }
    let count = u64::from_le_bytes(record[8..16].try_into().unwrap());
    let Some(expected) = count
        .checked_mul(RECORD_SIZE as u64)
        .and_then(|size| size.checked_add((HEADER_SIZE + FOOTER_SIZE) as u64))
    else {
        return Ok(None);
    };
    if (record.len() as u64) < expected {
        return Ok(None);
    }
    if record.len() as u64 != expected || count == 0 {
        return Err(invalid_log("invalid WAL record length"));
    }

    let body_end = record.len() - FOOTER_SIZE;
    if &record[body_end..body_end + 8] != COMMIT {
        return Ok(None);
    }
    let stored = u64::from_le_bytes(record[body_end + 8..].try_into().unwrap());
    if checksum(&record[..body_end]) != stored {
        return Err(invalid_log("WAL commit checksum mismatch"));
    }

    let mut pages = PageWrites::new();
    for entry in record[HEADER_SIZE..body_end].chunks_exact(RECORD_SIZE) {
        let id = PageId(u64::from_le_bytes(entry[..8].try_into().unwrap()));
        if pages.insert(id, entry[8..].try_into().unwrap()).is_some() {
            return Err(invalid_log("duplicate page in WAL record"));
        }
    }
    Ok(Some(pages))
}

fn checksum(bytes: &[u8]) -> u64 {
    // FNV-1a detects accidental corruption of the complete transaction.
    bytes.iter().fold(0xcbf29ce484222325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn invalid_log(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
