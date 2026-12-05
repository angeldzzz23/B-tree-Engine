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
fn insert_splits_leaves_and_internal_pages() -> Result<(), btree_engine::DbError> {
    use btree_engine::Database;

    let directory = TempDir::create()?;
    let path = directory.0.join("storage.db");
    let mut db = Database::create(&path)?;
    // Descending inserts split the leftmost leaf repeatedly. At real page
    // capacity this is enough to overflow an internal root.
    for key in (0..33_000).rev() {
        db.put(key * 2, key)?;
    }
    db.put(254, u64::MAX)?;
    db.put(u64::MAX, 42)?;
    drop(db);

    let db = Database::open(&path)?;
    for key in 0..33_000 {
        let expected = if key == 127 { u64::MAX } else { key };
        assert_eq!(db.get(key * 2)?, Some(expected));
    }
    assert_eq!(db.get(255)?, None);
    assert_eq!(db.get(u64::MAX)?, Some(42));

    let expected: std::collections::BTreeMap<_, _> = (0..33_000)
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
}

#[test]
fn delete_preserves_routing_through_empty_leaves() -> Result<(), btree_engine::DbError> {
    use std::collections::BTreeMap;

    use btree_engine::Database;

    let directory = TempDir::create()?;
    let path = directory.0.join("storage.db");
    let mut db = Database::create(&path)?;
    let mut expected = BTreeMap::new();
    for key in 0..384 {
        db.put(key, key * 2)?;
        expected.insert(key, key * 2);
    }

    // Ascending inserts produce boundaries at 128 and 256.
    for key in 128..256 {
        assert_eq!(db.delete(key)?, expected.remove(&key).is_some());
        assert_eq!(db.get(key)?, None);
    }
    assert!(!db.delete(128)?);
    assert!(!db.delete(u64::MAX)?);
    drop(db);

    let mut db = Database::open(&path)?;
    assert_eq!(
        db.scan(127..=256)?.collect::<Result<Vec<_>, _>>()?,
        expected
            .range(127..=256)
            .map(|(&key, &value)| (key, value))
            .collect::<Vec<_>>()
    );
    assert_eq!(db.scan(128..)?.next().transpose()?, Some((256, 512)));

    for (key, value) in [(128, 1), (200, 2), (256, 3)] {
        db.put(key, value)?;
        expected.insert(key, value);
    }
    drop(db);

    let db = Database::open(&path)?;
    assert_eq!(db.get(128)?, Some(1));
    assert_eq!(db.get(200)?, Some(2));
    assert_eq!(
        db.scan(..)?.collect::<Result<Vec<_>, _>>()?,
        expected.into_iter().collect::<Vec<_>>()
    );
    Ok(())
}

#[test]
fn tiny_buffer_pool_writes_back_evictions_and_flushes() -> Result<(), btree_engine::DbError> {
    use std::num::NonZeroUsize;

    use btree_engine::Database;

    let directory = TempDir::create()?;
    let path = directory.0.join("storage.db");
    let capacity = NonZeroUsize::new(3).unwrap();
    let mut db = Database::create_with_cache_capacity(&path, capacity)?;
    for key in 0..1024 {
        db.put(key, key + 1)?;
    }

    // Ascending inserts have moved far enough right to evict the original leaf.
    let mut disk = Pager::open(&path)?;
    let first_leaf = disk.read_page(PageId(1))?;
    assert_eq!(
        u16::from_le_bytes(first_leaf[2..4].try_into().unwrap()),
        128
    );
    drop(disk);

    assert_eq!(db.get(0)?, Some(1));
    assert!(db.delete(0)?);
    db.put(512, 7)?;
    db.flush()?;

    let mut disk = Pager::open(&path)?;
    let first_leaf = disk.read_page(PageId(1))?;
    assert_eq!(
        u16::from_le_bytes(first_leaf[2..4].try_into().unwrap()),
        127
    );
    drop(disk);
    drop(db);

    let reopened = Database::open_with_cache_capacity(&path, capacity)?;
    let expected = (1..1024)
        .map(|key| (key, if key == 512 { 7 } else { key + 1 }))
        .collect::<Vec<_>>();
    assert_eq!(reopened.scan(..)?.collect::<Result<Vec<_>, _>>()?, expected);
    Ok(())
}
