//! What the dashboard's programs share (the dashboard and
//! `purebin-dashboard-files`): an HTTP server (GET and HEAD, hyper on
//! one thread, connections kept open and answered side by side) and JSON
//! strings.

use std::convert::Infallible;
use std::sync::Arc;

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

/// A response: status line (`"200 OK"`), content type, body.
pub type Response = (&'static str, &'static str, Vec<u8>);

/// The port, from the program's only argument.
pub fn port_arg() -> u16 {
    std::env::args().nth(1).and_then(|p| p.parse().ok()).expect("usage: <program> <port>")
}

/// Answers GET (and HEAD) requests on `port` (all addresses) with
/// `respond(path, query)`, forever. Each connection is a task of its own,
/// so one that sends nothing (a browser opens some ahead of time) holds up
/// no other.
pub fn serve(port: u16, respond: impl Fn(&str, &str) -> Response + Send + Sync + 'static) -> ! {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build().expect("runtime");
    let respond = Arc::new(respond);
    runtime.block_on(async move {
        let listener = TcpListener::bind(("0.0.0.0", port)).await.expect("bind");
        loop {
            let Ok((conn, _)) = listener.accept().await else { continue };
            let respond = respond.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let answer = answer(&req, &*respond);
                    async move { Ok::<_, Infallible>(answer) }
                });
                // A connection's errors (gone, not HTTP) end it alone.
                let _ = http1::Builder::new().serve_connection(TokioIo::new(conn), service).await;
            });
        }
    })
}

fn answer(req: &Request<Incoming>, respond: &impl Fn(&str, &str) -> Response) -> hyper::Response<Full<Bytes>> {
    let (status, kind, body) = match *req.method() {
        // hyper leaves out a HEAD response's body.
        Method::GET | Method::HEAD => respond(req.uri().path(), req.uri().query().unwrap_or("")),
        _ => ("405 Method Not Allowed", "text/plain", b"GET only\n".to_vec()),
    };
    let code = status.split(' ').next().and_then(|c| c.parse().ok()).and_then(|c| StatusCode::from_u16(c).ok());
    hyper::Response::builder()
        .status(code.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(CONTENT_TYPE, kind)
        .header(CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(body)))
        .expect("response")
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
