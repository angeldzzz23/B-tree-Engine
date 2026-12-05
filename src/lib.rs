mod btree;
mod page;
pub mod pager;

use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::ops::{Bound, RangeBounds};
use std::path::Path;

use btree::{find_leaf, insert, read_database_page};
use page::{decode_metadata, encode_leaf, encode_metadata, Node};
use pager::{PageId, Pager};

const METADATA_PAGE: PageId = PageId(0);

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
    // The pager moves its file cursor even during reads.
    pager: RefCell<Pager>,
    root: PageId,
}

impl Database {
    pub fn create(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let mut pager = Pager::create(path)?;
        let metadata = pager.allocate_page()?;
        let root = pager.allocate_page()?;
        pager.write_page(root, &encode_leaf(&[], METADATA_PAGE))?;
        pager.write_page(metadata, &encode_metadata(root))?;
        pager.sync()?;
        Ok(Self {
            pager: RefCell::new(pager),
            root,
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let mut pager = Pager::open(path)?;
        let root = decode_metadata(&read_database_page(&mut pager, METADATA_PAGE)?)?;
        Node::decode(&read_database_page(&mut pager, root)?)?;
        Ok(Self {
            pager: RefCell::new(pager),
            root,
        })
    }

    pub fn get(&self, key: u64) -> Result<Option<u64>, DbError> {
        let leaf = find_leaf(&mut self.pager.borrow_mut(), self.root, key)?.leaf;
        Ok(leaf
            .entries
            .binary_search_by_key(&key, |entry| entry.0)
            .ok()
            .map(|index| leaf.entries[index].1))
    }

    pub fn scan(&self, range: impl RangeBounds<u64>) -> Result<Scan<'_>, DbError> {
        let start = range.start_bound().map(|&key| key);
        let key = match start {
            Bound::Included(key) | Bound::Excluded(key) => key,
            Bound::Unbounded => u64::MIN,
        };
        let position = find_leaf(&mut self.pager.borrow_mut(), self.root, key)?;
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
        self.root = insert(self.pager.get_mut(), self.root, key, value)?;
        Ok(())
    }

    /// Removes a key and returns whether it was present.
    pub fn delete(&mut self, key: u64) -> Result<bool, DbError> {
        Ok(btree::delete(self.pager.get_mut(), self.root, key)?)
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
        let page = read_database_page(&mut self.db.pager.borrow_mut(), self.next)?;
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
