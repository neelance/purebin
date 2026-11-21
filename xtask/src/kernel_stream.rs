//! Parses the kernel's stderr stream (the second UART): log lines, exported
//! files, and the exit marker. See `purebin/src/console.rs` for the format.

use std::io::BufRead;

/// Must match `purebin::console::EXIT_MARKER`.
const EXIT_MARKER: &[u8] = b"\x1bpurebin-exit=";
/// Must match `purebin::console::FILE_MARKER`.
const FILE_MARKER: &[u8] = b"\x1bpurebin-file=";

pub enum Event {
    /// A log line (kernel log or program stderr), without the newline.
    Line(String),
    /// A file exported with `k.export`; `None` if it didn't exist at exit.
    File { path: String, data: Option<Vec<u8>> },
    /// The kernel's exit code.
    Exit(i32),
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Reads events until the stream ends, calling `on` for each.
pub fn read(mut r: impl BufRead, mut on: impl FnMut(Event)) {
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
        let marker = [EXIT_MARKER, FILE_MARKER].into_iter().filter_map(|m| find(&buf, m).map(|at| (at, m))).min();
        let Some((at, marker)) = marker else {
            on(Event::Line(String::from_utf8_lossy(&buf).into_owned()));
            continue;
        };
        if at > 0 {
            on(Event::Line(String::from_utf8_lossy(&buf[..at]).into_owned()));
        }
        let rest = String::from_utf8_lossy(&buf[at + marker.len()..]).into_owned();
        if marker == EXIT_MARKER {
            if let Ok(code) = rest.trim().parse() {
                on(Event::Exit(code));
            }
            continue;
        }
        // File header: "<len> <path>", then exactly <len> raw bytes.
        let Some((len, path)) = rest.split_once(' ') else { continue };
        let path = path.to_string();
        match len.parse::<i64>() {
            Ok(-1) => on(Event::File { path, data: None }),
            Ok(n) if n >= 0 => {
                let mut data = vec![0; n as usize];
                if r.read_exact(&mut data).is_err() {
                    return;
                }
                on(Event::File { path, data: Some(data) });
            }
            _ => {}
        }
    }
}
