//! fetch: downloads HTTPS URLs into files.
//!
//! ```text
//! fetch <https://host/path> <output file>
//! fetch --list <list file>     # lines: <https://host/path> <output file>
//! ```
//!
//! A purebin kernel runs it as a restricted program (`sys::download`): it
//! may connect only to the hosts the harness allows, and the kernel checks
//! what it wrote against a pinned SHA-256, so nothing here is trusted.
//! TLS with rustls (ring), certificates checked against Mozilla's roots
//! (webpki-roots). Follows up to 5 redirects; reads `Content-Length` and
//! chunked bodies. Exits 0 on success, 1 with a message on stderr otherwise.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

type Error = Box<dyn std::error::Error>;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let jobs: Vec<(String, String)> = match &args[1..] {
        [flag, list] if flag == "--list" => match std::fs::read_to_string(list) {
            Ok(text) => text
                .lines()
                .filter_map(|l| l.split_once(' '))
                .map(|(url, out)| (url.to_string(), out.to_string()))
                .collect(),
            Err(e) => {
                eprintln!("fetch: {list}: {e}");
                std::process::exit(1);
            }
        },
        [url, out] => vec![(url.clone(), out.clone())],
        _ => {
            eprintln!("usage: fetch <https://host/path> <output file> | fetch --list <list file>");
            std::process::exit(2);
        }
    };
    let mut total = 0;
    for (url, out) in &jobs {
        match fetch(url, out) {
            Ok(n) => total += n,
            Err(e) => {
                eprintln!("fetch: {url}: {e}");
                std::process::exit(1);
            }
        }
    }
    match &jobs[..] {
        [(url, _)] => eprintln!("fetch: {total} bytes from {url}"),
        _ => eprintln!("fetch: {total} bytes from {} URLs", jobs.len()),
    }
}

/// `https://host[:port]/path` → (host, port, path).
fn parse(url: &str) -> Result<(String, u16, String), Error> {
    let rest = url.strip_prefix("https://").ok_or("only https:// URLs")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse()?),
        None => (authority, 443),
    };
    Ok((host.to_string(), port, path.to_string()))
}

fn fetch(url: &str, out_path: &str) -> Result<u64, Error> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = Arc::new(rustls::ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());

    let mut url = url.to_string();
    for _ in 0..6 {
        let (host, port, path) = parse(&url)?;
        let tcp = TcpStream::connect((host.as_str(), port))?;
        let conn = rustls::ClientConnection::new(config.clone(), host.clone().try_into()?)?;
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        write!(tls, "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: purebin-fetch\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n")?;
        tls.flush()?;

        let mut r = BufReader::with_capacity(64 << 10, tls);
        let mut status = String::new();
        r.read_line(&mut status)?;
        let code: u32 = status.split_whitespace().nth(1).ok_or("no HTTP status")?.parse()?;
        let (mut length, mut chunked, mut location) = (None, false, None);
        loop {
            let mut line = String::new();
            r.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let v = v.trim();
                match k.to_ascii_lowercase().as_str() {
                    "content-length" => length = Some(v.parse::<u64>()?),
                    "transfer-encoding" => chunked = v.eq_ignore_ascii_case("chunked"),
                    "location" => location = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        if (300..400).contains(&code) {
            let to = location.ok_or("redirect without Location")?;
            url = if to.starts_with('/') { format!("https://{host}{to}") } else { to };
            continue;
        }
        if code != 200 {
            return Err(format!("HTTP {code}").into());
        }

        let mut out = std::fs::File::create(out_path)?;
        let n = if chunked { copy_chunked(&mut r, &mut out)? } else { copy_body(&mut r, &mut out, length)? };
        out.flush()?;
        return Ok(n);
    }
    Err("too many redirects".into())
}

fn copy_body(r: &mut impl Read, out: &mut impl Write, length: Option<u64>) -> Result<u64, Error> {
    let n = match length {
        Some(len) => std::io::copy(&mut r.take(len), out)?,
        None => std::io::copy(r, out)?,
    };
    if length.is_some_and(|len| len != n) {
        return Err(format!("connection closed after {n} of {} bytes", length.unwrap()).into());
    }
    Ok(n)
}

fn copy_chunked(r: &mut impl BufRead, out: &mut impl Write) -> Result<u64, Error> {
    let mut total = 0;
    loop {
        let mut line = String::new();
        r.read_line(&mut line)?;
        let size = u64::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16)?;
        if size == 0 {
            return Ok(total);
        }
        let n = std::io::copy(&mut r.take(size), out)?;
        if n != size {
            return Err("connection closed inside a chunk".into());
        }
        total += n;
        let mut crlf = [0; 2];
        r.read_exact(&mut crlf)?;
    }
}
