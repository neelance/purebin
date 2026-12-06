//! Parses the kernel's stderr stream (the second UART): log lines, announced
//! files, and the exit marker. The format is
//! `crates/purebin-machine/src/console.rs`'s.

use std::io::BufRead;

/// Must match `purebin_machine::console::EXIT_MARKER`.
const EXIT_MARKER: &[u8] = b"\x1bpurebin-exit=";
/// Must match `purebin_machine::console::FILE_MARKER`.
const FILE_MARKER: &[u8] = b"\x1bpurebin-file=";

pub(crate) enum Event {
    /// A log line (kernel log or program stderr), without the newline.
    Line(String),
    /// A file exported with `files.export`: where its contents are in guest
    /// physical memory, or `None` if it didn't exist at exit.
    File {
        path: String,
        region: Option<Region>,
    },
    /// The kernel's exit code.
    Exit(i32),
}

/// Bytes in guest physical memory.
#[derive(Clone, Copy)]
pub(crate) struct Region {
    pub addr: u64,
    pub len: u64,
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Reads events until the stream ends, calling `on` for each.
pub(crate) fn read(mut r: impl BufRead, mut on: impl FnMut(Event)) {
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        // A marker can follow program stderr output that had no newline.
        let marker = [EXIT_MARKER, FILE_MARKER]
            .into_iter()
            .filter_map(|m| find(&buf, m).map(|at| (at, m)))
            .min();
        let Some((at, marker)) = marker else {
            on(Event::Line(String::from_utf8_lossy(&buf).into_owned()));
            continue;
        };
        if at > 0 {
            on(Event::Line(
                String::from_utf8_lossy(&buf[..at]).into_owned(),
            ));
        }
        let rest = String::from_utf8_lossy(&buf[at + marker.len()..]).into_owned();
        if marker == EXIT_MARKER {
            if let Ok(code) = rest.trim().parse() {
                on(Event::Exit(code));
            }
            continue;
        }
        // File announcement: "<len> <addr> <path>"; len -1 if missing.
        let mut parts = rest.splitn(3, ' ');
        let (Some(len), Some(addr), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let region = match (
            len.parse::<i64>(),
            u64::from_str_radix(addr.trim_start_matches("0x"), 16),
        ) {
            (Ok(-1), _) => None,
            (Ok(len), Ok(addr)) if len >= 0 => Some(Region {
                addr,
                len: len as u64,
            }),
            _ => continue,
        };
        on(Event::File {
            path: path.to_string(),
            region,
        });
    }
}
