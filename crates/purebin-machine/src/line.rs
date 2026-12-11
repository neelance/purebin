//! A line formatted without an allocator.

use core::{fmt, str};

/// Fixed-size line buffer for formatting without an allocator.
#[doc(hidden)]
pub struct Line {
    buf: [u8; 512],
    len: usize,
}

impl Line {
    #[doc(hidden)]
    pub const fn new() -> Self {
        Line {
            buf: [0; 512],
            len: 0,
        }
    }
    #[doc(hidden)]
    pub fn as_str(&self) -> &str {
        str::from_utf8(&self.buf[..self.len]).unwrap_or("<invalid utf-8>")
    }
}

impl fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}
