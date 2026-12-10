//! The dashboard program: serves its pages (`dashboard.html`, `reads.html`),
//! `/api/state`, which is the file `/state/state.json`, and
//! `/api/reads?run=<id>`, the file `/state/reads-<id>`: the kernel makes
//! each when it's opened. The port comes as the only argument.

use std::io::Read;

const PAGE: &str = include_str!("../dashboard.html");
const READS_PAGE: &str = include_str!("../reads.html");

fn main() {
    http::serve(http::port_arg(), |path, query| match path {
        "/" => ("200 OK", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        "/reads" => ("200 OK", "text/html; charset=utf-8", READS_PAGE.as_bytes().to_vec()),
        "/api/state" => json_file("/state/state.json"),
        "/api/reads" => {
            let run = query.split('&').find_map(|kv| kv.strip_prefix("run="));
            match run {
                Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
                    json_file(&format!("/state/reads-{id}"))
                }
                _ => http::not_found(),
            }
        }
        _ => http::not_found(),
    })
}

/// The kernel's file at `path` as a JSON response: not found if there's no
/// such file.
fn json_file(path: &str) -> http::Response {
    match read(path) {
        Ok(json) => ("200 OK", "application/json", json),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => http::not_found(),
        Err(e) => ("500 Internal Server Error", "text/plain", format!("{path}: {e}\n").into_bytes()),
    }
}

/// A generated file's bytes (read to the end: its size says 0 until opened).
fn read(path: &str) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 16 << 10];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}
