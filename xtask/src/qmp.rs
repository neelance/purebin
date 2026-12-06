//! Minimal QMP (QEMU Machine Protocol) client: just enough to copy guest
//! memory to files (`pmemsave`) and quit QEMU. QMP is JSON, one message per
//! line; we only need to tell replies from asynchronous events.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

pub(crate) struct Qmp {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    /// Connects to QEMU's `-qmp unix:<path>,server=on,wait=off` socket.
    pub(crate) fn connect(socket: &Path) -> Result<Qmp, String> {
        let writer = UnixStream::connect(socket)
            .map_err(|e| format!("QMP connect to {}: {e}", socket.display()))?;
        let reader = BufReader::new(writer.try_clone().map_err(|e| e.to_string())?);
        let mut qmp = Qmp { reader, writer };
        qmp.read_line()?; // greeting
        qmp.execute(r#"{"execute":"qmp_capabilities"}"#)?;
        Ok(qmp)
    }

    fn read_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => Err("QMP: QEMU closed the connection".into()),
            Ok(_) => Ok(line),
            Err(e) => Err(format!("QMP: {e}")),
        }
    }

    /// Sends one command and waits for its reply, skipping events.
    pub(crate) fn execute(&mut self, command: &str) -> Result<(), String> {
        writeln!(self.writer, "{command}").map_err(|e| format!("QMP: {e}"))?;
        loop {
            let line = self.read_line()?;
            if line.starts_with(r#"{"return""#) {
                return Ok(());
            }
            if line.starts_with(r#"{"error""#) {
                return Err(format!("QMP {command}: {}", line.trim()));
            }
        }
    }

    /// Copies `len` bytes of guest physical memory at `addr` into `file`.
    pub(crate) fn pmemsave(&mut self, addr: u64, len: u64, file: &Path) -> Result<(), String> {
        let file = json_string(&file.to_string_lossy());
        self.execute(&format!(
            r#"{{"execute":"pmemsave","arguments":{{"val":{addr},"size":{len},"filename":{file}}}}}"#
        ))
    }

    /// Ends QEMU. It may close the connection before replying.
    pub(crate) fn quit(mut self) {
        let _ = self.execute(r#"{"execute":"quit"}"#);
    }
}

fn json_string(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out += "\\\"",
            '\\' => out += "\\\\",
            c if (c as u32) < 0x20 => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
