//! The kernel's address under a name, `<program>.local`, while it runs:
//! announced over multicast DNS by macOS's `dns-sd` (no root, nothing to
//! set up). A second kernel of the same program gets `<program>-2.local`,
//! and so on. When `dns-sd` stops, the name goes away.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::stop;

/// How long `dns-sd` gets to say whether a name is ours.
const TIMEOUT: Duration = Duration::from_secs(5);

/// A name announced for as long as this lives.
pub(crate) struct LocalName {
    /// `devserver-host.local`.
    pub host: String,
    dns_sd: Child,
}

/// Announces `ip` as `<program>.local` (or `<program>-<n>.local` if that's
/// taken), with an HTTP service at `port`; `None` if `dns-sd` isn't there
/// or no name could be had.
pub(crate) fn announce(program: &str, ip: &str, port: u16) -> Option<LocalName> {
    let label: String = program
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    for i in 1..=9 {
        let name = if i == 1 {
            label.clone()
        } else {
            format!("{label}-{i}")
        };
        let host = format!("{name}.local");
        let mut child = Command::new("dns-sd")
            .args([
                "-P",
                &name,
                "_http._tcp",
                "local",
                &port.to_string(),
                &host,
                ip,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        stop::child(child.id());
        // Its lines, read on a thread (they're drained for as long as it runs).
        let (tx, rx) = mpsc::channel();
        let out = child.stdout.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let record = format!("record {host}:");
        let deadline = Instant::now() + TIMEOUT;
        let mut taken = false;
        loop {
            let Ok(line) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            if line.contains(&record) && line.contains("registered") {
                return Some(LocalName {
                    host,
                    dns_sd: child,
                });
            }
            if line.contains(&record) && line.contains("in use") {
                taken = true;
                break;
            }
        }
        end(&mut child);
        if !taken {
            return None; // no answer: something else is wrong
        }
    }
    None
}

fn end(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
    stop::forget_child(child.id());
}

impl Drop for LocalName {
    fn drop(&mut self) {
        end(&mut self.dns_sd);
    }
}
