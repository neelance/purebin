//! The file tree program: serves a page (`files.html`) that browses the
//! directories under `/srv`, refreshing itself, and the JSON it reads:
//! `/api/files?path=/name/...` is `/srv/name/...` (a directory's entries,
//! a file's text up to 64 KiB, or a link's target).
//!
//! What it can see is what the kernel mounts under `/srv` (read-only);
//! the port comes as its only argument. One request per connection
//! (`Connection: close`), GET only, one at a time.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

const PAGE: &str = include_str!("../../src/files.html");
/// The directory shown as `/`.
const ROOT: &str = "/srv";
/// Most bytes of a file shown.
const MAX_SHOWN: u64 = 64 << 10;

fn main() {
    let port: u16 = std::env::args().nth(1).and_then(|p| p.parse().ok()).expect("usage: files <port>");
    let listener = TcpListener::bind(("0.0.0.0", port)).expect("files: bind");
    for conn in listener.incoming().flatten() {
        let _ = serve(conn);
    }
}

fn serve(mut conn: TcpStream) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut buf = [0u8; 4096];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = conn.read(&mut buf)?;
        if n == 0 || request.len() > 16 << 10 {
            return Ok(()); // gone, or not HTTP
        }
        request.extend_from_slice(&buf[..n]);
    }
    let line = String::from_utf8_lossy(request.split(|&b| b == b'\r').next().unwrap_or(b""));
    let mut parts = line.split(' ');
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (status, kind, body) = if method != "GET" {
        ("405 Method Not Allowed", "text/plain", b"GET only\n".to_vec())
    } else {
        match path {
            "/" => ("200 OK", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
            "/api/files" => {
                let wanted = query.split('&').find_map(|kv| kv.strip_prefix("path=")).map(url_decode).unwrap_or_else(|| "/".into());
                match file(&wanted) {
                    Some(json) => ("200 OK", "application/json", json.into_bytes()),
                    None => ("404 Not Found", "application/json", b"{\"error\":\"not found\"}".to_vec()),
                }
            }
            _ => ("404 Not Found", "text/plain", b"not found\n".to_vec()),
        }
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    conn.write_all(&body)
}

/// `/api/files` for `path` (`/`-separated, under [`ROOT`]) as JSON;
/// `None` if there's nothing there (or the path tries to leave the root).
fn file(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.contains(&"..") {
        return None;
    }
    let shown = format!("/{}", parts.join("/"));
    let mut real = PathBuf::from(ROOT);
    real.extend(&parts);
    let meta = fs::symlink_metadata(&real).ok()?;
    let mut j = format!("{{\"path\":{}", json_str(&shown));
    if meta.is_dir() {
        let mut entries: Vec<(String, fs::Metadata, Option<String>)> = fs::read_dir(&real)
            .ok()?
            .flatten()
            .filter_map(|e| {
                let m = e.metadata().ok()?; // not followed: a link is a link
                let target = m.file_type().is_symlink().then(|| fs::read_link(e.path()).ok()).flatten().map(|t| t.to_string_lossy().into_owned());
                Some((e.file_name().to_string_lossy().into_owned(), m, target))
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        j.push_str(",\"kind\":\"dir\",\"entries\":[");
        for (i, (name, m, target)) in entries.iter().enumerate() {
            let kind = if m.is_dir() { "dir" } else if m.file_type().is_symlink() { "link" } else { "file" };
            if i > 0 {
                j.push(',');
            }
            j.push_str(&format!("{{\"name\":{},\"kind\":\"{kind}\"", json_str(name)));
            // The top level lists what's shown: names only.
            if !parts.is_empty() {
                j.push_str(&format!(",\"size\":{}", m.size()));
            }
            if let Some(t) = target {
                j.push_str(&format!(",\"target\":{}", json_str(t)));
            }
            j.push('}');
        }
        j.push_str("]}");
    } else if meta.file_type().is_symlink() {
        let target = fs::read_link(&real).map(|t| t.to_string_lossy().into_owned()).unwrap_or_default();
        j.push_str(&format!(",\"kind\":\"link\",\"target\":{}}}", json_str(&target)));
    } else {
        let mut data = Vec::new();
        fs::File::open(&real).ok()?.take(MAX_SHOWN).read_to_end(&mut data).ok()?;
        let size = meta.size();
        j.push_str(&format!(
            ",\"kind\":\"file\",\"size\":{size},\"truncated\":{},\"text\":{}}}",
            size > data.len() as u64,
            json_str(&String::from_utf8_lossy(&data))
        ));
    }
    Some(j)
}

/// `s` as a JSON string.
fn json_str(s: &str) -> String {
    let mut j = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => j.push_str("\\\""),
            '\\' => j.push_str("\\\\"),
            '\n' => j.push_str("\\n"),
            '\r' => j.push_str("\\r"),
            '\t' => j.push_str("\\t"),
            c if (c as u32) < 0x20 => j.push_str(&format!("\\u{:04x}", c as u32)),
            c => j.push(c),
        }
    }
    j.push('"');
    j
}

/// `%XX` escapes (and `+`) decoded.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
