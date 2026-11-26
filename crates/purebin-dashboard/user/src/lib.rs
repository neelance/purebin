//! What the dashboard's programs share (the dashboard and
//! `purebin-dashboard-files`): a tiny HTTP server (GET only, one
//! request per connection, `Connection: close`, one at a time) and JSON
//! strings.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

/// A response: status line (`"200 OK"`), content type, body.
pub type Response = (&'static str, &'static str, Vec<u8>);

/// The port, from the program's only argument.
pub fn port_arg() -> u16 {
    std::env::args().nth(1).and_then(|p| p.parse().ok()).expect("usage: <program> <port>")
}

/// Answers GET requests on `port` (all addresses) with `respond(path,
/// query)`, forever.
pub fn serve(port: u16, respond: impl Fn(&str, &str) -> Response) -> ! {
    let listener = TcpListener::bind(("0.0.0.0", port)).expect("bind");
    loop {
        if let Ok((conn, _)) = listener.accept() {
            let _ = answer(conn, &respond);
        }
    }
}

fn answer(mut conn: TcpStream, respond: &impl Fn(&str, &str) -> Response) -> std::io::Result<()> {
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
    let (status, kind, body) = if method == "GET" { respond(path, query) } else { ("405 Method Not Allowed", "text/plain", b"GET only\n".to_vec()) };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    conn.write_all(&body)
}

/// 404, as text.
pub fn not_found() -> Response {
    ("404 Not Found", "text/plain", b"not found\n".to_vec())
}

/// `s` as a JSON string.
pub fn json_str(s: &str) -> String {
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
pub fn url_decode(s: &str) -> String {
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
