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
