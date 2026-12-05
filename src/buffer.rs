//! Bounded cache of committed pages, with a private staging area for mutations.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::num::NonZeroUsize;

use crate::pager::{Page, PageId, Pager};
use crate::wal::{PageWrites, Wal};

pub(crate) struct BufferPool {
    pager: Pager,
    capacity: usize,
    frames: HashMap<PageId, Page>,
    // Least recently used page at the front.
    order: VecDeque<PageId>,
    staged: PageWrites,
    next_page: u64,
}

impl BufferPool {
    pub fn new(pager: Pager, capacity: NonZeroUsize) -> Self {
        let next_page = pager.page_count();
        Self {
            pager,
            capacity: capacity.get(),
            frames: HashMap::new(),
            order: VecDeque::new(),
            staged: PageWrites::new(),
            next_page,
        }
    }

    pub fn allocate_page(&mut self) -> io::Result<PageId> {
        let id = PageId(self.next_page);
        self.next_page = self.next_page.checked_add(1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "database file is too large")
        })?;
        Ok(id)
    }

    pub fn read_page(&mut self, id: PageId) -> io::Result<Page> {
        if let Some(page) = self.staged.get(&id) {
            return Ok(*page);
        }
        if let Some(&page) = self.frames.get(&id) {
            self.touch(id);
            return Ok(page);
        }
        let page = self.pager.read_page(id)?;
        if self.frames.len() == self.capacity {
            let victim = self
                .order
                .pop_front()
                .expect("full cache has an eviction candidate");
            self.frames.remove(&victim);
        }
        self.frames.insert(id, page);
        self.touch(id);
        Ok(page)
    }

    pub fn write_page(&mut self, id: PageId, page: &Page) -> io::Result<()> {
        if id.0 >= self.next_page {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "page has not been allocated",
            ));
        }
        self.staged.insert(id, *page);
        Ok(())
    }

    pub fn commit(&mut self, wal: &mut Wal) -> io::Result<()> {
        if self.staged.is_empty() {
            return Ok(());
        }
        wal.commit(&self.staged)?;
        self.pager.apply(&self.staged)?;
        wal.clear()?;
        for (id, page) in std::mem::take(&mut self.staged) {
            if let Some(frame) = self.frames.get_mut(&id) {
                *frame = page;
            }
        }
        Ok(())
    }

    pub fn discard(&mut self) {
        self.staged.clear();
        self.next_page = self.pager.page_count();
    }

    pub fn flush(&self) -> io::Result<()> {
        self.pager.sync()
    }

    fn touch(&mut self, id: PageId) {
        if let Some(index) = self.order.iter().position(|&page| page == id) {
            self.order.remove(index);
        }
        self.order.push_back(id);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::btree::insert;
    use crate::pager::{PageId, Pager, PAGE_SIZE};
    use crate::wal::Wal;
    use crate::{Database, DbError};

    fn with_temp_dir(test: impl FnOnce(&Path) -> Result<(), DbError>) -> Result<(), DbError> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "btree-recovery-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        fs::create_dir(&dir)?;
        let result = test(&dir);
        fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn root_split_recovers_at_each_commit_boundary() -> Result<(), DbError> {
        with_temp_dir(|dir| {
            let baseline = dir.join("baseline.db");
            let mut db = Database::create(&baseline)?;
            for key in 0..255 {
                db.root = insert(db.pool.get_mut(), db.root, key, key)?;
            }
            db.pool.get_mut().commit(&mut db.wal)?;
            let before = fs::read(&baseline)?;
            let new_root = insert(db.pool.get_mut(), db.root, 255, 255)?;
            assert_ne!(new_root, db.root);
            assert_eq!(fs::read(&baseline)?, before);
            let changes = std::mem::take(&mut db.pool.get_mut().staged);
            drop(db);

            for (name, committed) in [
                ("torn-log", false),
                ("partial-page", true),
                ("before-clear", true),
            ] {
                let path = dir.join(name);
                fs::write(&path, &before)?;
                let mut wal = Wal::open(&path)?;
                wal.commit(&changes)?;
                let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
                match name {
                    "torn-log" => {
                        let wal_file = OpenOptions::new().write(true).open(Wal::path(&path))?;
                        wal_file.set_len(wal_file.metadata()?.len() - 5)?;
                        wal_file.sync_all()?;
                    }
                    "partial-page" => {
                        for id in [PageId(0), PageId(1)] {
                            file.seek(SeekFrom::Start(id.0 * PAGE_SIZE as u64))?;
                            file.write_all(&changes[&id])?;
                        }
                        file.write_all(&changes[&PageId(2)][..97])?;
                        file.sync_all()?;
                    }
                    "before-clear" => {
                        crate::pager::apply_pages(&mut file, &changes)?;
                        file.sync_all()?;
                    }
                    _ => unreachable!(),
                }
                drop(file);
                drop(wal);

                let recovered = Database::open(&path)?;
                let end = if committed { 256 } else { 255 };
                let expected: Vec<_> = (0..end).map(|key| (key, key)).collect();
                assert_eq!(
                    recovered.scan(..)?.collect::<Result<Vec<_>, _>>()?,
                    expected,
                    "{name}"
                );
                assert_eq!(fs::metadata(Wal::path(&path))?.len(), 0);
                drop(recovered);
                assert_eq!(Database::open(&path)?.get(255)?, committed.then_some(255));
            }
            Ok(())
        })
    }

    #[test]
    fn insert_splits_leaves_and_internal_pages() -> Result<(), DbError> {
        with_temp_dir(|dir| {
            let path = dir.join("storage.db");
            let mut db = Database::create(&path)?;
            // Stage the initial fixture together, then use the public commit path
            // for the insert that overflows a leaf and its full internal root.
            for key in (1..32_896).rev() {
                db.root = insert(db.pool.get_mut(), db.root, key * 2, key)?;
            }
            db.pool.get_mut().commit(&mut db.wal)?;
            db.put(0, 0)?;
            db.put(254, u64::MAX)?;
            db.put(u64::MAX, 42)?;
            drop(db);

            let db = Database::open(&path)?;
            for key in 0..32_896 {
                let expected = if key == 127 { u64::MAX } else { key };
                assert_eq!(db.get(key * 2)?, Some(expected));
            }
            assert_eq!(db.get(255)?, None);
            assert_eq!(db.get(u64::MAX)?, Some(42));

            let expected: std::collections::BTreeMap<_, _> = (0..32_896)
                .map(|key| (key * 2, if key == 127 { u64::MAX } else { key }))
                .chain([(u64::MAX, 42)])
                .collect();
            assert!(db
                .scan(..)?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .eq(expected.iter().map(|(&key, &value)| (key, value))));
            assert!(db
                .scan(253..=800)?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .eq(expected.range(253..=800).map(|(&key, &value)| (key, value))));
            let max_exclusive = (
                std::ops::Bound::Excluded(u64::MAX),
                std::ops::Bound::Unbounded,
            );
            assert!(db.scan(max_exclusive)?.next().is_none());

            let mut pager = Pager::open(&path)?;
            let metadata = pager.read_page(PageId(0))?;
            let root_id = PageId(u64::from_le_bytes(metadata[16..24].try_into().unwrap()));
            let root = pager.read_page(root_id)?;
            let first_child = PageId(u64::from_le_bytes(root[8..16].try_into().unwrap()));
            assert_eq!(root[0], 2);
            assert_eq!(pager.read_page(first_child)?[0], 2);
            Ok(())
        })
    }
}
