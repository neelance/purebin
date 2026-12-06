//! [`Generated`]: a directory of read-only files whose bytes are made by
//! the kernel each time one is opened (a snapshot for that descriptor),
//! like Linux's `/proc`. A program reads the kernel's state through plain
//! file reads:
//!
//! ```ignore
//! let state = purebin_posix::fs::Generated::new();
//! state.file("state.json", move || my_state_as_json());
//! files.mount("/state", state);
//! ```
//!
//! A file's size (`stat`) is 0 until it's opened; the open file's is its
//! snapshot's, as `/proc` files say 0 (programs read to the end).

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin_machine::Bytes;
use purebin_machine::syscall::Errno;

use super::{Access, DT_REG, FileSystem, put_listing};
use crate::fd::{OpenFile, S_IFDIR, S_IFREG, Stat, copy_at};

/// The generated files (see `fs/generated.rs`'s module docs).
pub struct Generated {
    dev: u64,
    /// Name and maker; node `i + 1` is entry `i`, node 0 the directory.
    files: RefCell<Vec<(&'static str, Rc<dyn Fn() -> Vec<u8>>)>>,
}

impl Generated {
    pub fn new() -> &'static Generated {
        Box::leak(Box::new(Generated {
            dev: super::next_dev(),
            files: RefCell::default(),
        }))
    }

    /// Adds file `name` (no `/`), whose bytes `make` returns at each open.
    pub fn file(&self, name: &'static str, make: impl Fn() -> Vec<u8> + 'static) -> &Self {
        assert!(
            !name.is_empty() && !name.contains('/'),
            "generated: a file name without '/': {name}"
        );
        self.files.borrow_mut().push((name, Rc::new(make)));
        self
    }

    fn stat_node(&self, node: usize, size: usize) -> Stat {
        let mode = if node == 0 {
            S_IFDIR | 0o555
        } else {
            S_IFREG | 0o444
        };
        Stat {
            dev: self.dev,
            ino: node as u64 + 1,
            mode,
            nlink: 1,
            size: size as i64,
            blksize: 4096,
            ..Stat::default()
        }
    }
}

impl FileSystem for Generated {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        if path.is_empty() {
            return Ok(0);
        }
        let files = self.files.borrow();
        files
            .iter()
            .position(|f| f.0.as_bytes() == path)
            .map(|i| i + 1)
            .ok_or(Errno::ENOENT)
    }
    fn stat(&self, node: usize) -> Stat {
        self.stat_node(node, 0)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(if node == 0 {
                Errno::EISDIR
            } else {
                Errno::EACCES
            });
        }
        // Made outside the borrow: a maker may look at anything.
        let bytes = if node == 0 {
            Vec::new()
        } else {
            let make = self.files.borrow()[node - 1].1.clone();
            make()
        };
        Ok(Rc::new(Snapshot {
            fs: self,
            node,
            bytes,
        }))
    }
    fn contents(&self, _node: usize) -> Option<Bytes> {
        None
    }
    fn read_only(&self) -> bool {
        true
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        if node != 0 {
            return Vec::new();
        }
        self.files
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, f)| (f.0.as_bytes().to_vec(), i + 1))
            .collect()
    }
}

/// An open generated file (its bytes as of the open), or the directory.
struct Snapshot {
    fs: &'static Generated,
    node: usize,
    bytes: Vec<u8>,
}

impl OpenFile for Snapshot {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        if self.node == 0 {
            return Err(Errno::EISDIR);
        }
        Ok(copy_at(&self.bytes, off, buf))
    }
    fn seekable(&self) -> bool {
        true
    }
    fn stat(&self) -> Stat {
        self.fs.stat_node(self.node, self.bytes.len())
    }
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        if self.node != 0 {
            return Err(Errno::ENOTDIR);
        }
        let files = self.fs.files.borrow();
        put_listing(out, pos, 1, 1, |i| {
            files.get(i).map(|f| (i as u64 + 2, DT_REG, f.0.as_bytes()))
        })
    }
}
