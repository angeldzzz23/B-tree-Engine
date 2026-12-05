//! Bounded write-back cache for database pages.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::num::NonZeroUsize;

use crate::pager::{Page, PageId, Pager};

struct Frame {
    page: Page,
    dirty: bool,
}

pub(crate) struct BufferPool {
    pager: Pager,
    capacity: usize,
    frames: HashMap<PageId, Frame>,
    // Least recently used page at the front.
    order: VecDeque<PageId>,
}

impl BufferPool {
    pub fn new(pager: Pager, capacity: NonZeroUsize) -> Self {
        Self {
            pager,
            capacity: capacity.get(),
            frames: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn allocate_page(&mut self) -> io::Result<PageId> {
        self.pager.allocate_page()
    }

    // Owned page copies let callers decode outside the pool without pinning a frame.
    pub fn read_page(&mut self, id: PageId) -> io::Result<Page> {
        if let Some(frame) = self.frames.get(&id) {
            let page = frame.page;
            self.touch(id);
            return Ok(page);
        }
        let page = self.pager.read_page(id)?;
        self.write_frame(id, Frame { page, dirty: false })?;
        Ok(page)
    }

    pub fn write_page(&mut self, id: PageId, page: &Page) -> io::Result<()> {
        self.write_frame(
            id,
            Frame {
                page: *page,
                dirty: true,
            },
        )
    }

    pub fn flush(&mut self) -> io::Result<()> {
        for (&id, frame) in &mut self.frames {
            if frame.dirty {
                self.pager.write_page(id, &frame.page)?;
                frame.dirty = false;
            }
        }
        self.pager.sync()
    }

    fn touch(&mut self, id: PageId) {
        if let Some(index) = self.order.iter().position(|&page| page == id) {
            self.order.remove(index);
        }
        self.order.push_back(id);
    }

    fn write_frame(&mut self, id: PageId, frame: Frame) -> io::Result<()> {
        if self.frames.len() == self.capacity && !self.frames.contains_key(&id) {
            let victim = *self
                .order
                .front()
                .expect("full cache has an eviction candidate");
            let cached = &self.frames[&victim];
            if cached.dirty {
                self.pager.write_page(victim, &cached.page)?;
            }
            self.frames.remove(&victim);
            self.order.pop_front();
        }
        self.frames.insert(id, frame);
        self.touch(id);
        Ok(())
    }
}
