//! Fixed-size page I/O for a database file.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::wal::PageWrites;

pub const PAGE_SIZE: usize = 4096;
pub type Page = [u8; PAGE_SIZE];

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PageId(pub u64);

pub struct Pager {
    file: File,
    page_count: u64,
}

impl Pager {
    pub fn create(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok(Self {
            file,
            page_count: 0,
        })
    }

    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Self::from_file(file)
    }

    pub(crate) fn from_file(file: File) -> io::Result<Self> {
        let length = file.metadata()?.len();
        let page_size = PAGE_SIZE as u64;
        if length % page_size != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "database file ends with a partial page",
            ));
        }

        Ok(Self {
            file,
            page_count: length / page_size,
        })
    }

    pub fn allocate_page(&mut self) -> io::Result<PageId> {
        let id = PageId(self.page_count);
        let new_count = self.page_count + 1;
        let new_length = new_count.checked_mul(PAGE_SIZE as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "database file is too large")
        })?;

        // Extending the file makes the bytes of the new page read as zero.
        self.file.set_len(new_length)?;
        self.page_count = new_count;
        Ok(id)
    }

    pub fn read_page(&mut self, id: PageId) -> io::Result<Page> {
        self.seek_to_page(id)?;
        let mut page = [0; PAGE_SIZE];
        self.file.read_exact(&mut page)?;
        Ok(page)
    }

    pub fn write_page(&mut self, id: PageId, page: &Page) -> io::Result<()> {
        self.seek_to_page(id)?;
        self.file.write_all(page)
    }

    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_all()
    }

    pub(crate) fn page_count(&self) -> u64 {
        self.page_count
    }

    pub(crate) fn apply(&mut self, pages: &PageWrites) -> io::Result<()> {
        self.page_count = apply_pages(&mut self.file, pages)?;
        self.sync()
    }

    fn seek_to_page(&mut self, id: PageId) -> io::Result<()> {
        if id.0 >= self.page_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("page {} has not been allocated", id.0),
            ));
        }

        // A valid page ID is below the page count derived from the file length.
        self.file.seek(SeekFrom::Start(id.0 * PAGE_SIZE as u64))?;
        Ok(())
    }
}

pub(crate) fn apply_pages(file: &mut File, pages: &PageWrites) -> io::Result<u64> {
    let page_size = PAGE_SIZE as u64;
    let length = file.metadata()?.len();
    let mut page_count = length / page_size;
    // Validate that any partial last page gets repaired and any growth is contiguous.
    if length % page_size != 0 && !pages.contains_key(&PageId(page_count)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WAL cannot repair partial page",
        ));
    }
    for id in pages.keys() {
        if id.0 > page_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WAL would leave a page gap",
            ));
        }
        if id.0 == page_count {
            page_count += 1;
        }
    }
    for (id, page) in pages {
        let offset = id.0.checked_mul(page_size).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "WAL page offset overflows")
        })?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(page)?;
    }
    Ok(page_count)
}
