//! In-memory read-only files and the file descriptor table.
//!
//! Files are byte slices compiled into the kernel (`k.file(path, data)`).
//! There are no directories: a path names a file directly, and relative paths
//! are relative to `/`. fd 0 reads from `k.stdin(data)` (empty by default),
//! fd 1 and 2 write to stdout and stderr.

use crate::syscall::Errno;

pub const MAX_FILES: usize = 64;
pub const MAX_FDS: usize = 64;

/// A file the program can open.
#[derive(Clone, Copy, Debug)]
pub struct File {
    pub path: &'static str,
    pub data: &'static [u8],
}

/// What an open file descriptor refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fd {
    /// Reads from the kernel's stdin bytes.
    Stdin { pos: usize },
    /// Writes to the UART (QEMU stdout).
    Stdout,
    /// Writes to the host's stderr.
    Stderr,
    /// An open in-memory file (index into the file list) and its offset.
    File { file: usize, pos: usize },
}

pub struct FileSystem {
    files: [Option<File>; MAX_FILES],
    fds: [Option<Fd>; MAX_FDS],
    stdin: &'static [u8],
}

impl FileSystem {
    pub(crate) const fn new() -> Self {
        let mut fds = [None; MAX_FDS];
        fds[0] = Some(Fd::Stdin { pos: 0 });
        fds[1] = Some(Fd::Stdout);
        fds[2] = Some(Fd::Stderr);
        FileSystem { files: [None; MAX_FILES], fds, stdin: &[] }
    }

    pub(crate) fn add_file(&mut self, path: &'static str, data: &'static [u8]) {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        let slot = self.files.iter().position(|f| f.is_none()).expect("too many files (max 64)");
        self.files[slot] = Some(File { path, data });
    }

    pub(crate) fn set_stdin(&mut self, data: &'static [u8]) {
        self.stdin = data;
    }

    /// Index of the file at `path` (absolute, or relative to `/`).
    pub fn lookup(&self, path: &[u8]) -> Option<usize> {
        let mut p = path;
        while let Some(rest) = p.strip_prefix(b"./") {
            p = rest;
        }
        let p = p.strip_prefix(b"/").unwrap_or(p);
        self.files.iter().position(|f| f.is_some_and(|f| &f.path.as_bytes()[1..] == p))
    }

    /// The file with index `idx` (from [`lookup`](Self::lookup) or an `Fd::File`).
    pub fn file(&self, idx: usize) -> File {
        self.files[idx].expect("bad file index")
    }

    /// Installs `fd` at the lowest free descriptor number, like Linux.
    pub fn alloc(&mut self, fd: Fd) -> Result<u64, Errno> {
        let n = self.fds.iter().position(|f| f.is_none()).ok_or(Errno::EMFILE)?;
        self.fds[n] = Some(fd);
        Ok(n as u64)
    }

    /// The open descriptor `fd`, or `EBADF`.
    pub fn get(&mut self, fd: u64) -> Result<&mut Fd, Errno> {
        self.fds.get_mut(fd as usize).and_then(|f| f.as_mut()).ok_or(Errno::EBADF)
    }

    pub fn close(&mut self, fd: u64) -> Result<(), Errno> {
        self.get(fd)?;
        self.fds[fd as usize] = None;
        Ok(())
    }

    /// Reads from the current offset and advances it.
    pub fn read(&mut self, fd: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        let stdin = self.stdin;
        let files = self.files;
        let (data, pos) = match self.get(fd)? {
            Fd::Stdin { pos } => (stdin, pos),
            Fd::File { file, pos } => (files[*file].unwrap().data, pos),
            Fd::Stdout | Fd::Stderr => return Err(Errno::EBADF),
        };
        let n = copy_at(data, *pos, buf);
        *pos += n;
        Ok(n)
    }

    /// Writes to stdout or stderr. Files are read-only (`EBADF`, as for a
    /// descriptor not opened for writing).
    pub fn write(&mut self, fd: u64, bytes: &[u8]) -> Result<usize, Errno> {
        match self.get(fd)? {
            Fd::Stdout => crate::uart::write_bytes(bytes),
            Fd::Stderr => crate::semihosting::write_stderr(bytes),
            Fd::Stdin { .. } | Fd::File { .. } => return Err(Errno::EBADF),
        }
        Ok(bytes.len())
    }

    /// Contents behind a readable descriptor (stdin or a file).
    pub fn contents(&mut self, fd: u64) -> Result<&'static [u8], Errno> {
        let stdin = self.stdin;
        let files = self.files;
        match self.get(fd)? {
            Fd::Stdin { .. } => Ok(stdin),
            Fd::File { file, .. } => Ok(files[*file].unwrap().data),
            Fd::Stdout | Fd::Stderr => Err(Errno::EBADF),
        }
    }
}

/// Copies `data[pos..]` into `buf`; returns the number of bytes copied.
pub fn copy_at(data: &[u8], pos: usize, buf: &mut [u8]) -> usize {
    let avail = data.get(pos..).unwrap_or(&[]);
    let n = avail.len().min(buf.len());
    buf[..n].copy_from_slice(&avail[..n]);
    n
}
