use std::io;

use crate::page::{
    encode_leaf, encode_metadata, Internal, Leaf, Node, INTERNAL_CAPACITY, LEAF_CAPACITY,
};
use crate::pager::{Page, PageId, Pager};
use crate::METADATA_PAGE;

struct Parent {
    id: PageId,
    node: Internal,
    child_index: usize,
}

pub(crate) struct LeafPosition {
    pub id: PageId,
    pub leaf: Leaf,
    parents: Vec<Parent>,
}

pub(crate) fn find_leaf(pager: &mut Pager, root: PageId, key: u64) -> io::Result<LeafPosition> {
    let mut id = root;
    let mut parents: Vec<Parent> = Vec::new();
    loop {
        if parents.iter().any(|parent| parent.id == id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cyclic tree path",
            ));
        }
        match Node::decode(&read_database_page(pager, id)?)? {
            Node::Leaf(leaf) => return Ok(LeafPosition { id, leaf, parents }),
            Node::Internal(node) => {
                let child_index = node.separators.partition_point(|entry| entry.0 <= key);
                let child = node.child(child_index);
                parents.push(Parent {
                    id,
                    node,
                    child_index,
                });
                id = child;
            }
        }
    }
}

pub(crate) fn insert(pager: &mut Pager, root: PageId, key: u64, value: u64) -> io::Result<PageId> {
    let LeafPosition {
        id,
        mut leaf,
        parents,
    } = find_leaf(pager, root, key)?;
    match leaf.entries.binary_search_by_key(&key, |entry| entry.0) {
        Ok(index) => leaf.entries[index].1 = value,
        Err(index) => leaf.entries.insert(index, (key, value)),
    }
    if leaf.entries.len() <= LEAF_CAPACITY {
        pager.write_page(id, &encode_leaf(&leaf.entries, leaf.next))?;
        return Ok(root);
    }

    let right_entries = leaf.entries.split_off(leaf.entries.len() / 2);
    let mut right = pager.allocate_page()?;
    let mut separator = right_entries[0].0;
    pager.write_page(right, &encode_leaf(&right_entries, leaf.next))?;
    pager.write_page(id, &encode_leaf(&leaf.entries, right))?;

    for Parent {
        id,
        mut node,
        child_index,
    } in parents.into_iter().rev()
    {
        node.separators.insert(child_index, (separator, right));
        if node.separators.len() <= INTERNAL_CAPACITY {
            pager.write_page(id, &node.encode())?;
            return Ok(root);
        }

        let right_separators = node.separators.split_off(node.separators.len() / 2 + 1);
        // The promoted separator's right child becomes the first child of the new page.
        let (promoted, first) = node.separators.pop().unwrap();
        separator = promoted;
        right = pager.allocate_page()?;
        let right_node = Internal {
            first,
            separators: right_separators,
        };
        pager.write_page(right, &right_node.encode())?;
        pager.write_page(id, &node.encode())?;
    }

    let new_root = pager.allocate_page()?;
    let node = Internal {
        first: root,
        separators: vec![(separator, right)],
    };
    pager.write_page(new_root, &node.encode())?;
    pager.write_page(METADATA_PAGE, &encode_metadata(new_root))?;
    Ok(new_root)
}

pub(crate) fn delete(pager: &mut Pager, root: PageId, key: u64) -> io::Result<bool> {
    let LeafPosition { id, mut leaf, .. } = find_leaf(pager, root, key)?;
    let Ok(index) = leaf.entries.binary_search_by_key(&key, |entry| entry.0) else {
        return Ok(false);
    };

    // The parent separator remains the lower boundary of this leaf's range.
    leaf.entries.remove(index);
    pager.write_page(id, &encode_leaf(&leaf.entries, leaf.next))?;
    Ok(true)
}

pub(crate) fn read_database_page(pager: &mut Pager, id: PageId) -> io::Result<Page> {
    pager.read_page(id).map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidInput {
            io::Error::new(io::ErrorKind::InvalidData, error)
        } else {
            error
        }
    })
}
