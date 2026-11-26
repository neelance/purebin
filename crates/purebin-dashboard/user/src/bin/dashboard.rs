//! The dashboard program: serves its page (`dashboard.html`) and
//! `/api/state`, which is the file `/state/state.json`: the kernel makes
//! it each time it's opened (the re-run rules, outputs, links). The port
//! comes as the only argument.

use std::io::Read;

const PAGE: &str = include_str!("../../../src/dashboard.html");
const STATE: &str = "/state/state.json";

fn main() {
    http::serve(http::port_arg(), |path, _query| match path {
        "/" => ("200 OK", "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        "/api/state" => match state() {
            Ok(json) => ("200 OK", "application/json", json),
            Err(e) => ("500 Internal Server Error", "text/plain", format!("{STATE}: {e}\n").into_bytes()),
        },
        _ => http::not_found(),
    })
}

/// The state file's bytes (read to the end: its size says 0 until opened).
fn state() -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(STATE)?;
    let mut out = Vec::new();
    let mut buf = [0u8; 16 << 10];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}
