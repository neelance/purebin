//! Maps addresses in kernel reports (`pc 0x...`) to function names: the
//! kernel's own, from the kernel image, and the program's, from the Linux
//! binary's and shared libraries' ELF symbol tables.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use object::{Object, ObjectSegment, ObjectSymbol, SymbolKind};

/// Must match `purebin_machine::process::PIE_BASE`.
const PIE_BASE: u64 = 0x10_0000_0000;

/// The functions of one ELF file.
struct Table {
    /// (start, size, name), sorted by start.
    funcs: Vec<(u64, u64, String)>,
    /// Where its `PT_LOAD` segments are; addresses outside aren't in this file.
    range: (u64, u64),
}

pub(crate) struct Symbols {
    /// The kernel image's functions, for a fault in the kernel.
    kernel: Option<Table>,
    /// The program's. `None` without a binary in `bin/`, e.g. for a
    /// downloaded one.
    program: Option<Table>,
    /// `programs/<name>/`, searched for shared libraries by file name.
    dir: PathBuf,
    /// Shared libraries' tables, by file name. `None` for one not found.
    libs: RefCell<HashMap<String, Option<Table>>>,
}

impl Symbols {
    /// Symbols of `kernel` (its ELF image) and of the binary in
    /// `programs/<name>/bin/`, the first there for the chosen architecture. Addresses the kernel
    /// reports as `(libc.so.6+0x1234)` are looked up in the file of that
    /// name anywhere under `programs/<name>/`.
    pub(crate) fn new(kernel: &[u8], program_dir: &Path) -> Symbols {
        let kernel = Table::parse(kernel, 0);
        let program = (|| {
            let mut files: Vec<_> = fs::read_dir(program_dir.join("bin"))
                .ok()?
                .filter_map(|e| e.ok())
                .filter(|e| fs::metadata(e.path()).is_ok_and(|m| m.is_file())) // links too
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    !name.starts_with('.') // the build stamps
                        && name.ends_with(&format!(".{}", crate::arch().name()))
                })
                .collect();
            files.sort_by_key(|e| e.file_name());
            let elf = fs::read(files.first()?.path()).ok()?;
            let bias = if elf.get(16..18) == Some(&[3, 0]) {
                PIE_BASE
            } else {
                0
            };
            Table::parse(&elf, bias)
        })();
        Symbols {
            kernel,
            program,
            dir: program_dir.to_path_buf(),
            libs: RefCell::new(HashMap::new()),
        }
    }

    /// `name+0xoff` for an address inside a known function of the kernel
    /// or the program. Their address ranges don't overlap.
    pub(crate) fn lookup(&self, addr: u64) -> Option<String> {
        [&self.kernel, &self.program]
            .into_iter()
            .flatten()
            .find_map(|t| t.lookup(addr))
    }

    /// `name+0xoff` for offset `off` in the shared library `file`.
    fn lookup_lib(&self, file: &str, off: u64) -> Option<String> {
        let mut libs = self.libs.borrow_mut();
        let table = libs.entry(file.to_string()).or_insert_with(|| {
            let path = find_file(&self.dir, file)?;
            Table::parse(&fs::read(path).ok()?, 0)
        });
        table.as_ref()?.lookup(off)
    }

    /// Appends `<function+off>` after every `pc 0x...` and `lr(x30) 0x...`
    /// in a log line, from the program's symbols, or from a library's when
    /// the kernel added `(libfoo.so+0x...)`.
    pub(crate) fn annotate(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len() + 32);
        let mut rest = line;
        while let Some(pos) = ["pc 0x", "lr(x30) 0x"]
            .iter()
            .filter_map(|m| rest.find(m).map(|p| (p, m.len())))
            .min()
        {
            let (at, mlen) = pos;
            let hex_start = at + mlen;
            let hex_len = rest[hex_start..]
                .find(|c: char| !c.is_ascii_hexdigit())
                .unwrap_or(rest.len() - hex_start);
            let mut end = hex_start + hex_len;
            let mut sym = u64::from_str_radix(&rest[hex_start..end], 16)
                .ok()
                .and_then(|a| self.lookup(a));
            // ` (file+0xoff)` from the kernel's module table.
            if let Some(module) = rest[end..]
                .strip_prefix(" (")
                .and_then(|m| Some(&m[..m.find(')')?]))
                && let Some((file, off)) = module.rsplit_once("+0x")
            {
                sym = u64::from_str_radix(off, 16)
                    .ok()
                    .and_then(|o| self.lookup_lib(file, o));
                end += 2 + module.len() + 1;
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
pub(crate) fn all_names(elf: &[u8]) -> Vec<String> {
    let Ok(file) = object::File::parse(elf) else {
        return Vec::new();
    };
    file.symbols()
        .filter_map(|s| s.name().ok())
        .filter(|n| !n.is_empty())
        .map(demangle)
        .collect()
}

/// The first file named `name` under `dir`, depth-first, skipping `target`.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(dir).ok()?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    // Links count, e.g. a binary shared with another program's directory.
    for e in &entries {
        if e.file_name() == name && fs::metadata(e.path()).is_ok_and(|m| m.is_file()) {
            return Some(e.path());
        }
    }
    entries
        .iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != "target")
        .find_map(|e| find_file(&e.path(), name))
}

impl Table {
    /// Function symbols from `.symtab`, or from `.dynsym` if the file is
    /// stripped: shared libraries keep their exported functions there.
    fn parse(elf: &[u8], bias: u64) -> Option<Table> {
        let file = object::File::parse(elf).ok()?;
        let mut range = (u64::MAX, 0);
        for seg in file.segments() {
            // `segments()` are the PT_LOAD ones.
            // Saturating: a malformed segment (a bad address or size) mustn't
            // panic the report.
            let start = seg.address().saturating_add(bias);
            range = (
                range.0.min(start),
                range.1.max(start.saturating_add(seg.size())),
            );
        }
        let symbols: Vec<_> = if file.symbols().next().is_some() {
            file.symbols().collect()
        } else {
            file.dynamic_symbols().collect()
        };
        let mut funcs: Vec<(u64, u64, String)> = symbols
            .iter()
            // Functions, or untyped labels like `_start` in hand-written assembly.
            .filter(|s| {
                matches!(s.kind(), SymbolKind::Text | SymbolKind::Unknown)
                    && s.is_definition()
                    && s.address() != 0
            })
            .filter_map(|s| {
                let name = s.name().ok()?;
                (!name.is_empty() && !name.starts_with('$'))
                    .then(|| (s.address().saturating_add(bias), s.size(), demangle(name)))
            })
            .collect();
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
        if *size != 0 && addr >= start.saturating_add(*size) {
            return None;
        }
        Some(if addr == *start {
            name.clone()
        } else {
            format!("{name}+{:#x}", addr - start)
        })
    }
}

/// A readable name: Rust symbols (legacy and v0 mangling) without their
/// hash, C++ symbols (Itanium mangling, e.g. Node's), others as they are.
pub(crate) fn demangle(name: &str) -> String {
    if let Ok(d) = rustc_demangle::try_demangle(name) {
        return format!("{d:#}");
    }
    if name.starts_with("_Z")
        && let Ok(sym) = cpp_demangle::Symbol::new(name)
        && let Ok(d) = sym.demangle()
    {
        return d;
    }
    name.to_string()
}

#[cfg(test)]
mod tests {
    use super::demangle;

    #[test]
    fn rust_legacy() {
        assert_eq!(
            demangle("_ZN4core3fmt5write17h0123456789abcdefE"),
            "core::fmt::write"
        );
    }

    #[test]
    fn rust_v0() {
        assert_eq!(demangle("_RNvCs1234_7mycrate3foo"), "mycrate::foo");
    }

    #[test]
    fn cpp() {
        assert_eq!(
            demangle("_ZN2v88internal7Isolate4InitEv"),
            "v8::internal::Isolate::Init()"
        );
    }

    #[test]
    fn plain() {
        assert_eq!(demangle("memcpy"), "memcpy");
    }
}
