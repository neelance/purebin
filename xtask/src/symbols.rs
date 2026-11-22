//! Maps program addresses in kernel reports (`pc 0x...`) to function names,
//! using the Linux binary's ELF symbol table (and shared libraries').

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Must match `purebin::process::PIE_BASE`.
const PIE_BASE: u64 = 0x10_0000_0000;

/// The functions of one ELF file.
struct Table {
    /// (start, size, name), sorted by start.
    funcs: Vec<(u64, u64, String)>,
    /// Where its `PT_LOAD` segments are; addresses outside aren't in this file.
    range: (u64, u64),
}

pub struct Symbols {
    program: Table,
    /// `programs/<name>/`, searched for shared libraries by file name.
    dir: PathBuf,
    /// Shared libraries' tables, by file name (`None`: not found).
    libs: RefCell<HashMap<String, Option<Table>>>,
}

impl Symbols {
    /// Symbols of the binary in `programs/<name>/bin/` (the first file there).
    /// Addresses the kernel reports as `(libc.so.6+0x1234)` are looked up in
    /// the file of that name anywhere under `programs/<name>/`.
    pub fn for_program(program_dir: &Path) -> Option<Symbols> {
        let mut files: Vec<_> = std::fs::read_dir(program_dir.join("bin"))
            .ok()?
            .filter_map(|e| e.ok())
            .filter(|e| std::fs::metadata(e.path()).is_ok_and(|m| m.is_file())) // links too
            .collect();
        files.sort_by_key(|e| e.file_name());
        let elf = std::fs::read(files.first()?.path()).ok()?;
        let bias = if elf.get(16..18) == Some(&[3, 0]) { PIE_BASE } else { 0 };
        Some(Symbols { program: Table::parse(&elf, bias)?, dir: program_dir.to_path_buf(), libs: RefCell::new(HashMap::new()) })
    }

    /// `name+0xoff` for an address inside a known function of the program.
    pub fn lookup(&self, addr: u64) -> Option<String> {
        self.program.lookup(addr)
    }

    /// `name+0xoff` for offset `off` in the shared library `file`.
    fn lookup_lib(&self, file: &str, off: u64) -> Option<String> {
        let mut libs = self.libs.borrow_mut();
        let table = libs.entry(file.to_string()).or_insert_with(|| {
            let path = find_file(&self.dir, file)?;
            Table::parse(&std::fs::read(path).ok()?, 0)
        });
        table.as_ref()?.lookup(off)
    }

    /// Appends `<function+off>` after every `pc 0x...` and `lr(x30) 0x...` in a
    /// log line: from the program's symbols, or, when the kernel added
    /// `(libfoo.so+0x...)`, from that library's.
    pub fn annotate(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len() + 32);
        let mut rest = line;
        while let Some(pos) = ["pc 0x", "lr(x30) 0x"].iter().filter_map(|m| rest.find(m).map(|p| (p, m.len()))).min() {
            let (at, mlen) = pos;
            let hex_start = at + mlen;
            let hex_len = rest[hex_start..].find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(rest.len() - hex_start);
            let mut end = hex_start + hex_len;
            let mut sym = u64::from_str_radix(&rest[hex_start..end], 16).ok().and_then(|a| self.lookup(a));
            // ` (file+0xoff)` from the kernel's module table.
            if let Some(module) = rest[end..].strip_prefix(" (").and_then(|m| Some(&m[..m.find(')')?])) {
                if let Some((file, off)) = module.rsplit_once("+0x") {
                    sym = u64::from_str_radix(off, 16).ok().and_then(|o| self.lookup_lib(file, o));
                    end += 2 + module.len() + 1;
                }
            }
            out.push_str(&rest[..end]);
            if let Some(sym) = sym {
                out.push_str(&format!(" <{sym}>"));
            }
            rest = &rest[end..];
        }
        out.push_str(rest);
        out
    }
}

/// Every symbol name in `elf`'s symbol table (functions and data), demangled.
pub fn all_names(elf: &[u8]) -> Vec<String> {
    let u16_at = |o: usize| elf.get(o..o + 2).map(|b| u16::from_le_bytes(b.try_into().unwrap()));
    let u32_at = |o: usize| elf.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let u64_at = |o: usize| elf.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()) as usize);
    let mut names = Vec::new();
    if elf.get(..4) != Some(b"\x7fELF") {
        return names;
    }
    let (Some(shoff), Some(shnum)) = (u64_at(40), u16_at(60)) else { return names };
    let section = |i: usize| shoff + i * 64;
    for i in 0..shnum as usize {
        let sh = section(i);
        if u32_at(sh + 4) != Some(2) {
            continue; // not SHT_SYMTAB
        }
        let (Some(off), Some(size), Some(link)) = (u64_at(sh + 24), u64_at(sh + 32), u32_at(sh + 40)) else { continue };
        let Some(strtab) = u64_at(section(link as usize) + 24) else { continue };
        for s in (off..off + size).step_by(24) {
            let Some(name_off) = u32_at(s).map(|n| strtab + n as usize) else { break };
            let Some(bytes) = elf.get(name_off..) else { continue };
            let len = bytes.iter().position(|&b| b == 0).unwrap_or(0);
            if len > 0 {
                names.push(demangle(&String::from_utf8_lossy(&bytes[..len])));
            }
        }
    }
    names
}

/// The first file named `name` under `dir` (depth-first, skipping `target`).
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    // Links count (e.g. a binary shared with another program's directory).
    for e in &entries {
        if e.file_name() == name && std::fs::metadata(e.path()).is_ok_and(|m| m.is_file()) {
            return Some(e.path());
        }
    }
    entries
        .iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != "target")
        .find_map(|e| find_file(&e.path(), name))
}

impl Table {
    /// Function symbols from `.symtab`, or `.dynsym` if the file is stripped
    /// (shared libraries keep their exported functions there).
    fn parse(elf: &[u8], bias: u64) -> Option<Table> {
        let u16_at = |o: usize| Some(u16::from_le_bytes(elf.get(o..o + 2)?.try_into().ok()?));
        let u32_at = |o: usize| Some(u32::from_le_bytes(elf.get(o..o + 4)?.try_into().ok()?));
        let u64_at = |o: usize| Some(u64::from_le_bytes(elf.get(o..o + 8)?.try_into().ok()?));
        if elf.get(..4)? != b"\x7fELF" {
            return None;
        }
        let shoff = u64_at(40)? as usize;
        let shnum = u16_at(60)? as usize;
        let section = |i: usize| shoff + i * 64;

        let (phoff, phnum) = (u64_at(32)? as usize, u16_at(56)? as usize);
        let mut range = (u64::MAX, 0);
        for i in 0..phnum {
            let ph = phoff + i * 56;
            if u32_at(ph)? == 1 {
                let (vaddr, memsz) = (u64_at(ph + 16)?, u64_at(ph + 40)?);
                range = (range.0.min(vaddr + bias), range.1.max(vaddr + bias + memsz));
            }
        }

        let has_symtab = (0..shnum).any(|i| u32_at(section(i) + 4) == Some(2));
        let wanted = if has_symtab { 2 } else { 11 }; // SHT_SYMTAB, SHT_DYNSYM
        let mut funcs = Vec::new();
        for i in 0..shnum {
            let sh = section(i);
            if u32_at(sh + 4)? != wanted {
                continue;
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
        Some(Table { funcs, range })
    }

    /// `name+0xoff` for an address inside a known function.
    fn lookup(&self, addr: u64) -> Option<String> {
        if addr < self.range.0 || addr >= self.range.1 {
            return None;
        }
        let i = self.funcs.partition_point(|f| f.0 <= addr).checked_sub(1)?;
        let (start, size, name) = &self.funcs[i];
        if *size != 0 && addr >= start + size {
            return None;
        }
        Some(if addr == *start { name.clone() } else { format!("{name}+{:#x}", addr - start) })
    }
}

/// Best-effort Rust demangling (v0 `_R...` and legacy `_ZN...E`) to a readable
/// path like `std::sys::pal::unix::stack_overflow::imp::make_handler`.
/// Generic arguments are flattened into the path; other names pass through.
pub fn demangle(name: &str) -> String {
    // Legacy Rust names are `_ZN...17h<16 hex digits>E`; other `_ZN` names
    // are C++ (Itanium mangling), which this doesn't decode: shown as is.
    fn rust_legacy(b: &str) -> Option<&str> {
        let b = b.strip_suffix('E')?;
        let hash = b.get(b.len().checked_sub(19)?..)?;
        (hash.starts_with("17h") && hash[3..].bytes().all(|c| c.is_ascii_hexdigit())).then_some(b)
    }
    let (body, v0) = if let Some(b) = name.strip_prefix("_R") {
        (b, true)
    } else if let Some(b) = name.strip_prefix("_ZN").and_then(rust_legacy) {
        (b, false)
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
            if n == 0 || i.checked_add(n).is_none_or(|end| end > bytes.len()) {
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
