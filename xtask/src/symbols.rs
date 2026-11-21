//! Maps program addresses in kernel reports (`pc 0x...`) to function names,
//! using the Linux binary's ELF symbol table.

use std::path::Path;

/// Must match `purebin::process::PIE_BASE`.
const PIE_BASE: u64 = 0x10_0000_0000;

pub struct Symbols {
    /// (start, size, name), sorted by start.
    funcs: Vec<(u64, u64, String)>,
}

impl Symbols {
    /// Symbols of the binary in `programs/<name>/bin/` (the first file there).
    pub fn for_program(program_dir: &Path) -> Option<Symbols> {
        let mut files: Vec<_> = std::fs::read_dir(program_dir.join("bin")).ok()?.filter_map(|e| e.ok()).collect();
        files.sort_by_key(|e| e.file_name());
        Symbols::parse(&std::fs::read(files.first()?.path()).ok()?)
    }

    pub fn parse(elf: &[u8]) -> Option<Symbols> {
        let u16_at = |o: usize| Some(u16::from_le_bytes(elf.get(o..o + 2)?.try_into().ok()?));
        let u32_at = |o: usize| Some(u32::from_le_bytes(elf.get(o..o + 4)?.try_into().ok()?));
        let u64_at = |o: usize| Some(u64::from_le_bytes(elf.get(o..o + 8)?.try_into().ok()?));
        if elf.get(..4)? != b"\x7fELF" {
            return None;
        }
        let bias = if u16_at(16)? == 3 { PIE_BASE } else { 0 };
        let shoff = u64_at(40)? as usize;
        let shnum = u16_at(60)? as usize;
        let section = |i: usize| shoff + i * 64;

        let mut funcs = Vec::new();
        for i in 0..shnum {
            let sh = section(i);
            if u32_at(sh + 4)? != 2 {
                continue; // not SHT_SYMTAB
            }
            let (off, size) = (u64_at(sh + 24)? as usize, u64_at(sh + 32)? as usize);
            let strtab = u64_at(section(u32_at(sh + 40)? as usize) + 24)? as usize;
            for s in (off..off + size).step_by(24) {
                let kind = elf.get(s + 4)? & 0xf;
                let shndx = u16_at(s + 6)?;
                let value = u64_at(s + 8)?;
                // FUNC, or NOTYPE labels like `_start` in hand-written assembly.
                if !(kind == 2 || kind == 0) || shndx == 0 || value == 0 {
                    continue;
                }
                let name_off = strtab + u32_at(s)? as usize;
                let len = elf.get(name_off..)?.iter().position(|&b| b == 0)?;
                let name = String::from_utf8_lossy(&elf[name_off..name_off + len]).into_owned();
                if !name.is_empty() && !name.starts_with('$') {
                    funcs.push((value + bias, u64_at(s + 16)?, demangle(&name)));
                }
            }
        }
        funcs.sort();
        Some(Symbols { funcs })
    }

    /// `name+0xoff` for an address inside a known function.
    pub fn lookup(&self, addr: u64) -> Option<String> {
        let i = self.funcs.partition_point(|f| f.0 <= addr).checked_sub(1)?;
        let (start, size, name) = &self.funcs[i];
        if *size != 0 && addr >= start + size {
            return None;
        }
        Some(if addr == *start { name.clone() } else { format!("{name}+{:#x}", addr - start) })
    }

    /// Appends `<function+off>` after every `pc 0x...` and `lr(x30) 0x...` in a log line.
    pub fn annotate(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len() + 32);
        let mut rest = line;
        while let Some(pos) = ["pc 0x", "lr(x30) 0x"].iter().filter_map(|m| rest.find(m).map(|p| (p, m.len()))).min() {
            let (at, mlen) = pos;
            let hex_start = at + mlen;
            let hex_len = rest[hex_start..].find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(rest.len() - hex_start);
            let end = hex_start + hex_len;
            out.push_str(&rest[..end]);
            if let Some(sym) = u64::from_str_radix(&rest[hex_start..end], 16).ok().and_then(|a| self.lookup(a)) {
                out.push_str(&format!(" <{sym}>"));
            }
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }
}

/// Best-effort Rust demangling (v0 `_R...` and legacy `_ZN...E`) to a readable
/// path like `std::sys::pal::unix::stack_overflow::imp::make_handler`.
/// Generic arguments are flattened into the path; other names pass through.
pub fn demangle(name: &str) -> String {
    let (body, v0) = if let Some(b) = name.strip_prefix("_R") {
        (b, true)
    } else if let Some(b) = name.strip_prefix("_ZN") {
        (b.strip_suffix('E').unwrap_or(b), false)
    } else {
        return name.to_string();
    };
    let bytes = body.as_bytes();
    let mut parts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let disambiguator = c == b's' && i > 0 && matches!(bytes[i - 1], b'C' | b'N' | b't' | b'v');
        if v0 && (disambiguator || c == b'B') {
            // Disambiguator `s<base62>_` or back-reference `B<base62>_`: skip it.
            while i < bytes.len() && bytes[i] != b'_' {
                i += 1;
            }
            i += 1;
        } else if c.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let n: usize = body[start..i].parse().unwrap_or(0);
            if v0 && i < bytes.len() && bytes[i] == b'_' {
                i += 1; // separator before identifiers starting with a digit or '_'
            }
            if n == 0 || i + n > bytes.len() {
                break;
            }
            parts.push(&body[i..i + n]);
            i += n;
        } else {
            i += 1;
        }
    }
    // Legacy names end with a hash segment `h0123456789abcdef`.
    if !v0 && parts.last().is_some_and(|p| p.len() == 17 && p.starts_with('h')) {
        parts.pop();
    }
    if parts.is_empty() { name.to_string() } else { parts.join("::") }
}
