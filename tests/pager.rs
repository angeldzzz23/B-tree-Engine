use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use btree_engine::pager::{PageId, Pager, PAGE_SIZE};

struct TempDir(PathBuf);

impl TempDir {
    fn create() -> io::Result<Self> {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "btree-engine-pager-{}-{}",
            std::process::id(),
            timestamp.as_nanos()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn pages_survive_reopen_at_their_expected_offsets() -> io::Result<()> {
    let directory = TempDir::create()?;
    let path = directory.0.join("storage.db");
    let mut pager = Pager::create(&path)?;
    let first = pager.allocate_page()?;
    let second = pager.allocate_page()?;
    assert_eq!((first, second), (PageId(0), PageId(1)));
    assert_eq!(pager.read_page(first)?, [0; PAGE_SIZE]);

    pager.write_page(first, &[0xAA; PAGE_SIZE])?;
    pager.write_page(second, &[0xBB; PAGE_SIZE])?;
    pager.sync()?;
    drop(pager);

    let bytes = fs::read(&path)?;
    assert_eq!(bytes.len(), 2 * PAGE_SIZE);
    assert_eq!(bytes[..PAGE_SIZE], [0xAA; PAGE_SIZE]);
    assert_eq!(bytes[PAGE_SIZE..], [0xBB; PAGE_SIZE]);

    let mut reopened = Pager::open(&path)?;
    assert_eq!(reopened.read_page(first)?, [0xAA; PAGE_SIZE]);
    assert_eq!(reopened.read_page(second)?, [0xBB; PAGE_SIZE]);
    assert_eq!(reopened.allocate_page()?, PageId(2));
    assert_eq!(reopened.read_page(PageId(2))?, [0; PAGE_SIZE]);
    Ok(())
}

#[test]
fn rejects_invalid_page_access_and_file_layout() -> io::Result<()> {
    let directory = TempDir::create()?;
    let path = directory.0.join("storage.db");
    let mut pager = Pager::create(&path)?;

    assert_eq!(
        pager.read_page(PageId(0)).err().unwrap().kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        pager
            .write_page(PageId(u64::MAX), &[0; PAGE_SIZE])
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        Pager::create(&path).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    drop(pager);

    fs::write(&path, [0])?;
    assert_eq!(
        Pager::open(&path).err().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}

#[test]
fn database_reopens_using_the_root_from_metadata() -> Result<(), btree_engine::DbError> {
    use btree_engine::Database;

    let directory = TempDir::create()?;
    let path = directory.0.join("storage.db");
    let mut db = Database::create(&path)?;
    assert_eq!(db.get(42)?, None);
    db.put(42, 100)?;
    db.put(12, 250)?;
    db.put(42, 200)?;
    drop(db);

    // Relocate the root to check that open follows the on-disk page ID.
    let mut pager = Pager::open(&path)?;
    let root = pager.read_page(PageId(1))?;
    let new_root = pager.allocate_page()?;
    pager.write_page(new_root, &root)?;
    pager.write_page(PageId(1), &[0; PAGE_SIZE])?;
    let mut metadata = pager.read_page(PageId(0))?;
    metadata[16..24].copy_from_slice(&new_root.0.to_le_bytes());
    pager.write_page(PageId(0), &metadata)?;
    drop(pager);

    let reopened = Database::open(&path)?;
    assert_eq!(reopened.get(12)?, Some(250));
    assert_eq!(reopened.get(42)?, Some(200));
    assert_eq!(reopened.get(99)?, None);
    Ok(())
}

#[test]
fn a_full_leaf_can_update_but_cannot_grow() -> Result<(), btree_engine::DbError> {
    use btree_engine::{Database, DbError};

    let directory = TempDir::create()?;
    let mut db = Database::create(directory.0.join("storage.db"))?;
    for key in (0..255).rev() {
        db.put(key, key)?;
    }

    assert!(matches!(db.put(255, 255), Err(DbError::PageFull)));
    db.put(254, u64::MAX)?;
    assert_eq!(db.get(254)?, Some(u64::MAX));
    assert_eq!(db.get(255)?, None);
    Ok(())
}
