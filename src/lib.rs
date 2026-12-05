mod page;
pub mod pager;

use std::cell::RefCell;
use std::io;
use std::path::Path;

use page::{decode_leaf, decode_metadata, encode_leaf, encode_metadata, LEAF_CAPACITY};
use pager::{PageId, Pager};

const METADATA_PAGE: PageId = PageId(0);

#[derive(Debug)]
pub enum DbError {
    Io(io::Error),
    PageFull,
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
            Self::PageFull => formatter.write_str("root leaf is full"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::PageFull => None,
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
        pager.write_page(root, &encode_leaf(&[]))?;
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
        decode_leaf(&read_database_page(&mut pager, root)?)?;
        Ok(Self {
            pager: RefCell::new(pager),
            root,
        })
    }

    pub fn get(&self, key: u64) -> Result<Option<u64>, DbError> {
        let page = self.pager.borrow_mut().read_page(self.root)?;
        let entries = decode_leaf(&page)?;
        Ok(entries
            .binary_search_by_key(&key, |entry| entry.0)
            .ok()
            .map(|index| entries[index].1))
    }

    pub fn put(&mut self, key: u64, value: u64) -> Result<(), DbError> {
        let pager = self.pager.get_mut();
        let mut entries = decode_leaf(&pager.read_page(self.root)?)?;
        match entries.binary_search_by_key(&key, |entry| entry.0) {
            Ok(index) => entries[index].1 = value,
            Err(_) if entries.len() == LEAF_CAPACITY => return Err(DbError::PageFull),
            Err(index) => entries.insert(index, (key, value)),
        }
        pager.write_page(self.root, &encode_leaf(&entries))?;
        Ok(())
    }
}

fn read_database_page(pager: &mut Pager, id: PageId) -> io::Result<pager::Page> {
    pager.read_page(id).map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidInput {
            io::Error::new(io::ErrorKind::InvalidData, error)
        } else {
            error
        }
    })
}
