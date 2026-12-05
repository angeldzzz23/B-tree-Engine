mod btree;
mod buffer;
mod page;
pub mod pager;
mod wal;

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io;
use std::num::NonZeroUsize;
use std::ops::{Bound, RangeBounds};
use std::path::Path;

use btree::{find_leaf, insert, read_database_page};
use buffer::BufferPool;
use page::{decode_metadata, encode_leaf, encode_metadata, Node};
use pager::{PageId, Pager};
use wal::Wal;

const METADATA_PAGE: PageId = PageId(0);
const DEFAULT_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();

#[derive(Debug)]
pub enum DbError {
    Io(io::Error),
}

impl From<io::Error> for DbError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for DbError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
        }
    }
}

pub struct Database {
    // Reads update the cache even through a shared database reference.
    pool: RefCell<BufferPool>,
    root: PageId,
    wal: Wal,
    needs_recovery: bool,
}

impl Database {
    pub fn create(path: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::create_with_cache_capacity(path, DEFAULT_CACHE_CAPACITY)
    }

    pub fn create_with_cache_capacity(
        path: impl AsRef<Path>,
        capacity: NonZeroUsize,
    ) -> Result<Self, DbError> {
        let path = path.as_ref();
        if Wal::path(path).try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "database WAL already exists",
            )
            .into());
        }
        let mut pool = BufferPool::new(Pager::create(path)?, capacity);
        let mut wal = Wal::open(path)?;
        let metadata = pool.allocate_page()?;
        let root = pool.allocate_page()?;
        pool.write_page(root, &encode_leaf(&[], METADATA_PAGE))?;
        pool.write_page(metadata, &encode_metadata(root))?;
        pool.commit(&mut wal)?;
        Ok(Self {
            pool: RefCell::new(pool),
            root,
            wal,
            needs_recovery: false,
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        Self::open_with_cache_capacity(path, DEFAULT_CACHE_CAPACITY)
    }

    pub fn open_with_cache_capacity(
        path: impl AsRef<Path>,
        capacity: NonZeroUsize,
    ) -> Result<Self, DbError> {
        let path = path.as_ref();
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let mut wal = Wal::open(path)?;
        wal.recover(&mut file)?;
        let mut pool = BufferPool::new(Pager::from_file(file)?, capacity);
        let root = decode_metadata(&read_database_page(&mut pool, METADATA_PAGE)?)?;
        Node::decode(&read_database_page(&mut pool, root)?)?;
        Ok(Self {
            pool: RefCell::new(pool),
            root,
            wal,
            needs_recovery: false,
        })
    }

    /// Syncs the database file. Successful mutations already sync before returning.
    pub fn flush(&mut self) -> Result<(), DbError> {
        self.check_ready()?;
        Ok(self.pool.get_mut().flush()?)
    }

    pub fn get(&self, key: u64) -> Result<Option<u64>, DbError> {
        self.check_ready()?;
        let leaf = find_leaf(&mut self.pool.borrow_mut(), self.root, key)?.leaf;
        Ok(leaf
            .entries
            .binary_search_by_key(&key, |entry| entry.0)
            .ok()
            .map(|index| leaf.entries[index].1))
    }

    pub fn scan(&self, range: impl RangeBounds<u64>) -> Result<Scan<'_>, DbError> {
        self.check_ready()?;
        let start = range.start_bound().map(|&key| key);
        let key = match start {
            Bound::Included(key) | Bound::Excluded(key) => key,
            Bound::Unbounded => u64::MIN,
        };
        let position = find_leaf(&mut self.pool.borrow_mut(), self.root, key)?;
        let index = position.leaf.entries.partition_point(|entry| match start {
            Bound::Included(key) => entry.0 < key,
            Bound::Excluded(key) => entry.0 <= key,
            Bound::Unbounded => false,
        });
        let mut entries = position.leaf.entries.into_iter();
        for _ in 0..index {
            entries.next();
        }
        Ok(Scan {
            db: self,
            entries,
            next: position.leaf.next,
            end: range.end_bound().map(|&key| key),
            visited: HashSet::from([position.id]),
            finished: false,
        })
    }

    pub fn put(&mut self, key: u64, value: u64) -> Result<(), DbError> {
        let root = self.mutate(|pool, root| insert(pool, root, key, value))?;
        self.root = root;
        Ok(())
    }

    /// Removes a key and returns whether it was present.
    pub fn delete(&mut self, key: u64) -> Result<bool, DbError> {
        self.mutate(|pool, root| btree::delete(pool, root, key))
    }

    fn mutate<T>(
        &mut self,
        operation: impl FnOnce(&mut BufferPool, PageId) -> io::Result<T>,
    ) -> Result<T, DbError> {
        self.check_ready()?;
        let pool = self.pool.get_mut();
        let result = match operation(pool, self.root) {
            Ok(result) => result,
            Err(error) => {
                pool.discard();
                return Err(error.into());
            }
        };
        if let Err(error) = pool.commit(&mut self.wal) {
            // A failed sync or page write can leave a committed WAL to replay.
            self.needs_recovery = true;
            return Err(error.into());
        }
        Ok(result)
    }

    fn check_ready(&self) -> io::Result<()> {
        if self.needs_recovery {
            return Err(io::Error::other(
                "reopen the database to recover after a failed commit",
            ));
        }
        Ok(())
    }
}

/// Iterates over a key range in ascending order.
pub struct Scan<'a> {
    db: &'a Database,
    entries: std::vec::IntoIter<(u64, u64)>,
    next: PageId,
    end: Bound<u64>,
    visited: HashSet<PageId>,
    finished: bool,
}

impl Scan<'_> {
    fn read_next_leaf(&mut self) -> io::Result<()> {
        if !self.visited.insert(self.next) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cyclic leaf chain",
            ));
        }
        let page = read_database_page(&mut self.db.pool.borrow_mut(), self.next)?;
        let Node::Leaf(leaf) = Node::decode(&page)? else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a leaf in scan",
            ));
        };
        self.next = leaf.next;
        self.entries = leaf.entries.into_iter();
        Ok(())
    }
}

impl Iterator for Scan<'_> {
    type Item = Result<(u64, u64), DbError>;

    fn next(&mut self) -> Option<Self::Item> {
        while !self.finished {
            if let Some(entry) = self.entries.next() {
                if (Bound::Unbounded, self.end).contains(&entry.0) {
                    return Some(Ok(entry));
                }
                self.finished = true;
            } else if self.next == METADATA_PAGE {
                self.finished = true;
            } else if let Err(error) = self.read_next_leaf() {
                self.finished = true;
                return Some(Err(error.into()));
            }
        }
        None
    }
}
