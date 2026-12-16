//! Loading the program: ELF segments, initial stack, and the jump to EL0.

use core::ops::Range;
use core::sync::atomic::Ordering;
use core::{fmt, ptr, str};

use crate::mmu::{self, PAGE_SIZE, align_down, align_up};
use crate::process::{Label, StateRef};
use crate::signal::Actions;
use crate::trap::TrapFrame;
use crate::{Bytes, Process, arch, klog, process, subsystem, syscall};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// The first process's id, also its main thread's id, in its
/// [domain](crate::domain). Later processes and threads get the next ids.
pub const PID: u64 = 1;

/// How far the program break may grow past the end of the image.
pub const BRK_MAX: usize = 64 << 20;
/// Where anonymous mappings without `MAP_FIXED` are placed, growing upwards.
pub const MMAP_BASE: usize = 0x20_0000_0000;

/// Load address for position-independent (static-pie) executables.
pub const PIE_BASE: usize = 0x10_0000_0000;
/// Load address for the dynamic loader of a dynamically linked program,
/// between the program and the anonymous mappings at `MMAP_BASE`.
pub const INTERP_BASE: usize = 0x18_0000_0000;
/// Where the vDSO is mapped, just below the dynamic loader.
const VDSO_BASE: usize = INTERP_BASE - (1 << 20);
/// Top of the program's stack (exclusive).
pub const STACK_TOP: usize = 0x7f_ffff_f000;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;

const AT_NULL: u64 = 0;
const AT_IGNORE: u64 = 1;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_FLAGS: u64 = 8;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_PLATFORM: u64 = 15;
const AT_HWCAP: u64 = 16;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_HWCAP2: u64 = 26;
const AT_EXECFN: u64 = 31;
const AT_SYSINFO_EHDR: u64 = 33;

/// The vDSO (`user/`, built into `bin/vdso.so`): `clock_gettime` and
/// `clock_getres` without a syscall for the clocks that only read the
/// counter, as Linux's. Each process gets it unless its program opted out
/// ([`Process::no_vdso`]). It's under a page, copied into each process's
/// own page, where the loader writes the counter's rate if the vDSO has a
/// place for it (`__purebin_counter_hz`: x86_64's, whose programs can't
/// read the TSC's).
static VDSO: Option<&[u8]> = Some(crate::include_aligned!("../../bin/vdso.so"));

/// The address of the vDSO's function `name` once mapped, from its
/// dynamic symbols. Its addresses are its file offsets (`user/vdso.lds`).
fn vdso_symbol(name: &[u8]) -> Option<usize> {
    let elf = VDSO?;
    let (phoff, phnum) = (u64_at(elf, 32), u16_at(elf, 56) as usize);
    let dynamic = (0..phnum)
        .map(|i| phoff + i * 56)
        .find(|&o| u32_at(elf, o) == PT_DYNAMIC)
        .map(|o| u64_at(elf, o + 8))?;
    let (mut symtab, mut strtab, mut hash) = (0, 0, 0);
    for entry in (dynamic..elf.len() - 15).step_by(16) {
        match u64_at(elf, entry) {
            0 => break,                           // DT_NULL
            4 => hash = u64_at(elf, entry + 8),   // DT_HASH
            5 => strtab = u64_at(elf, entry + 8), // DT_STRTAB
            6 => symtab = u64_at(elf, entry + 8), // DT_SYMTAB
            _ => {}
        }
    }
    let count = u32_at(elf, hash + 4) as usize; // the chain's length
    (0..count)
        .map(|i| symtab + 24 * i)
        .find(|&sym| {
            let at = strtab + u32_at(elf, sym) as usize;
            elf[at..].split(|&b| b == 0).next() == Some(name)
        })
        .map(|sym| VDSO_BASE + u64_at(elf, sym + 8))
}

/// Facts about the loaded program, available to syscall handlers.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessInfo {
    /// Entry point (with bias).
    pub entry: usize,
    /// End of the highest loaded segment, page-aligned: the initial program break.
    pub image_end: usize,
    /// Lowest mapped stack address.
    pub stack_bottom: usize,
    /// How far the program break may grow (exclusive): `image_end` plus
    /// [`BRK_MAX`], or less if the kernel's device or RAM region comes
    /// first.
    pub brk_end: usize,
    /// Current program break (starts at `image_end`).
    pub brk: usize,
    /// Next address for an anonymous `mmap` without `MAP_FIXED`.
    pub mmap_next: usize,
    /// Where a signal handler without a restorer returns: the vDSO's
    /// The vDSO's `__kernel_rt_sigreturn`, or 0 without one (no vDSO,
    /// or x86_64's, where libc always gives its own restorer).
    pub sigreturn: u64,
    /// Its signals' actions.
    pub signals: Actions,
}

impl ProcessInfo {
    /// Before a program is loaded.
    pub(crate) const EMPTY: ProcessInfo = ProcessInfo {
        entry: 0,
        image_end: 0,
        stack_bottom: 0,
        brk_end: 0,
        brk: 0,
        mmap_next: 0,
        sigreturn: 0,
        signals: Actions::DEFAULT,
    };
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}
fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], off: usize) -> usize {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap()) as usize
}

struct Phdr {
    kind: u32,
    offset: usize,
    vaddr: usize,
    filesz: usize,
    memsz: usize,
}

impl Phdr {
    /// Where its bytes are, if they're in the file.
    fn range(&self, elf: &[u8]) -> Option<Range<usize>> {
        let end = self.offset.checked_add(self.filesz)?;
        (end <= elf.len()).then_some(self.offset..end)
    }

    /// The path a `PT_INTERP` names, without its NUL.
    fn path(&self, file: &Bytes) -> Option<Bytes> {
        let at = self.range(file.as_slice())?;
        let last = *file.as_slice()[at.clone()].last()?;
        Some(file.slice(at.start..at.end - usize::from(last == 0)))
    }
}

/// The program headers of `elf`, at least a 64-byte ELF header. `None` if
/// the table is bad.
fn phdrs(elf: &[u8]) -> Option<impl ExactSizeIterator<Item = Phdr>> {
    let phoff = u64_at(elf, 32);
    let phnum = u16_at(elf, 56) as usize;
    let end = phoff.checked_add(phnum * 56)?; // phnum < 2^16
    (u16_at(elf, 54) == 56 && end <= elf.len()).then(|| {
        (0..phnum).map(move |i| {
            let o = phoff + i * 56;
            Phdr {
                kind: u32_at(elf, o),
                offset: u64_at(elf, o + 8),
                vaddr: u64_at(elf, o + 16),
                filesz: u64_at(elf, o + 32),
                memsz: u64_at(elf, o + 40),
            }
        })
    })
}

/// The path of the dynamic loader the program `file` names (`PT_INTERP`).
/// `None` for a static one, or no ELF file.
#[doc(hidden)]
pub fn dynamic_loader(file: &Bytes) -> Option<Bytes> {
    let elf = file.as_slice();
    if elf.len() < 64 || &elf[0..4] != b"\x7fELF" {
        return None;
    }
    phdrs(elf)?.find(|p| p.kind == PT_INTERP)?.path(file)
}

/// What [`load`] put in memory.
struct Loaded {
    /// Entry point (with bias).
    entry: usize,
    /// Start of the lowest segment.
    start: usize,
    /// End of the highest segment, page-aligned.
    end: usize,
    /// Address of the program headers, and their count.
    phdr: usize,
    phnum: usize,
}

/// Maps one `PT_LOAD` segment: file bytes `offset..offset+filesz` at
/// `start`, zeros up to `end`.
///
/// If the ELF's bytes are page-aligned (`purebin_machine::include_aligned!`,
/// or a file in frames: [`Bytes::frame_at`](crate::Bytes::frame_at)), every
/// page that lies entirely in the file's bytes is mapped to those bytes
/// themselves, shared and copy-on-write, as Linux maps a file's pages. The
/// mapping holds them. Only pages with `.bss` in them, or past the file's
/// end, get RAM of their own and a copy.
fn map_segment(file: &Bytes, start: usize, offset: usize, filesz: usize, end: usize) {
    let elf = file.as_slice();
    // ELF lays segments out so that offset and address agree modulo the
    // page size: page `p` of the segment holds file bytes from `file_page`.
    let shareable = file.frame_at(0).is_some() && offset % PAGE_SIZE == start % PAGE_SIZE;
    let file_end = start + filesz;
    let mut page = align_down(start, PAGE_SIZE);
    while page < end {
        // Offset of `page` in the file (wraps only if not shareable).
        let file_page = (offset + page).wrapping_sub(start);
        let whole = page + PAGE_SIZE <= file_end && file_page.wrapping_add(PAGE_SIZE) <= elf.len();
        if shareable && whole && !mmu::is_user_mapped(page) {
            mmu::map_user_shared(page, file.frame_at(file_page).expect("a page of the file"));
        } else {
            mmu::map_user_page(page);
            mmu::sync();
            mmu::copy_on_write(page);
            let (from, to) = (page.max(start), (page + PAGE_SIZE).min(file_end));
            if from < to {
                let src = &elf[offset + (from - start)..offset + (to - start)];
                // SAFETY: `from..to` is in the segment's pages, mapped and
                // made writable just above; the ELF bytes are the kernel's,
                // so they don't overlap the program's memory.
                unsafe { ptr::copy_nonoverlapping(src.as_ptr(), from as *mut u8, src.len()) };
            }
        }
        page += PAGE_SIZE;
    }
    mmu::sync();
    mmu::sync_icache(start, file_end);
}

/// Why a binary can't be loaded: what the run's abort says. The file is
/// the program's (from its files), so a bad one ends its run, not the
/// kernel.
type Bad = &'static str;

/// Logs why `what` can't be loaded and returns it.
fn bad(what: &str, why: Bad) -> Bad {
    klog!("{}{what}: {why}", Label);
    why
}

/// Copies `elf`'s `PT_LOAD` segments into user memory, `bias` added to their
/// addresses. `what` names the file in messages. Every offset and address
/// in it is the file's, so checked.
fn load(file: &Bytes, bias: usize, what: &str) -> Result<Loaded, Bad> {
    let elf = file.as_slice();
    if elf.len() < 64 || &elf[0..4] != b"\x7fELF" {
        return Err(bad(what, "not an ELF file"));
    }
    if elf[4] != 2 || elf[5] != 1 {
        return Err(bad(what, "not a 64-bit little-endian ELF"));
    }
    if u16_at(elf, 18) != arch::ELF_MACHINE {
        return Err(bad(what, "not an ELF for this architecture (e_machine)"));
    }
    let Some(phdrs) = phdrs(elf) else {
        return Err(bad(what, "bad program header table"));
    };
    let (phoff, phnum) = (u64_at(elf, 32), phdrs.len());

    let mut end = 0;
    let mut lowest = usize::MAX;
    let mut phdr_addr = None;
    for p in phdrs {
        match p.kind {
            PT_INTERP if p.path(file).is_none() => return Err(bad(what, "bad PT_INTERP")),
            PT_PHDR => phdr_addr = Some(p.vaddr.wrapping_add(bias)),
            PT_LOAD => {
                let start = p.vaddr.checked_add(bias);
                let seg_end = start.and_then(|s| s.checked_add(p.memsz));
                let (Some(start), Some(seg_end)) = (start, seg_end) else {
                    return Err(bad(what, "a PT_LOAD segment past the address space"));
                };
                if p.range(elf).is_none() || p.filesz > p.memsz {
                    return Err(bad(what, "bad PT_LOAD segment"));
                }
                if p.memsz > 0 && !mmu::user_span(start, seg_end) {
                    return Err(bad(what, "a PT_LOAD segment outside user memory"));
                }
                map_segment(file, start, p.offset, p.filesz, seg_end);
                end = end.max(align_up(seg_end, PAGE_SIZE));
                lowest = lowest.min(start);
                // The program headers usually live inside the first segment.
                if phdr_addr.is_none() && p.offset <= phoff && phoff < p.offset + p.filesz {
                    phdr_addr = Some(start + (phoff - p.offset));
                }
            }
            _ => {}
        }
    }
    let Some(phdr) = phdr_addr else {
        return Err(bad(what, "program headers not inside any loaded segment"));
    };
    Ok(Loaded {
        entry: u64_at(elf, 24).wrapping_add(bias),
        start: lowest,
        end,
        phdr,
        phnum,
    })
}

/// Loads process `p`'s program into the current address space (its own)
/// and builds its stack. Returns the registers it starts with.
///
/// A dynamically linked program names its dynamic loader in `PT_INTERP`.
/// A subsystem must provide that file (`purebin_posix::fs::Files` does);
/// the kernel loads it too and starts there, as Linux does. A binary or
/// loader that can't be loaded is the run's fault: `Err` says why.
pub(crate) fn load_program(p: &'static Process, file: &Bytes) -> Result<TrapFrame, Bad> {
    let elf = file.as_slice();
    let (own_argv, own_envp) = {
        let s = p.state();
        (s.argv.clone(), s.envp.clone())
    };
    let (program_envp, stack_size, vdso) = {
        let t = p.program().state();
        (t.envp, t.stack_size, t.vdso)
    };
    let argv: Vec<&str> = own_argv.iter().map(|a| &**a).collect();
    let envp: Vec<&str> = match &own_envp {
        Some(e) => e.iter().map(|a| &**a).collect(),
        None => program_envp.to_vec(),
    };
    if elf.len() < 64 || &elf[0..4] != b"\x7fELF" {
        return Err(bad("program", "not an ELF file"));
    }
    let bias = match u16_at(elf, 16) {
        2 => 0,        // ET_EXEC
        3 => PIE_BASE, // ET_DYN (position-independent)
        _ => return Err(bad("program", "not an executable (ELF type)")),
    };
    let program = load(file, bias, "program")?;
    let entry = program.entry;
    let image_end = program.end;
    // With several programs, reports name each one's own code too.
    if process::several_processes() {
        // argv[0] without its directory: the binary's file name.
        let a0 = argv.first().copied().unwrap_or("?");
        let name = a0.rsplit('/').next().unwrap_or(a0);
        add_module(name.as_bytes(), bias, program.start, image_end);
    }

    // The dynamic loader, if any: the program starts in it, and it finds the
    // program through AT_PHDR/AT_ENTRY and itself through AT_BASE.
    let (start_pc, interp_base) = match dynamic_loader(file) {
        None => (entry, 0),
        Some(path) => {
            let path = path.as_slice();
            let name = str::from_utf8(path).unwrap_or("?");
            let Some(ld) = subsystem::hooks(p).find_map(|s| s.file(path)) else {
                klog!(
                    "{}program is dynamically linked: it needs a file system \
                     (purebin_posix::fs::Files) with its dynamic loader at {name} (and the \
                     shared libraries it needs)",
                    Label
                );
                return Err("its dynamic loader isn't in its files");
            };
            if ld.len() < 18 || u16_at(ld.as_slice(), 16) != 3 {
                return Err(bad(name, "the dynamic loader isn't a shared object (ET_DYN)"));
            }
            let loaded = load(&ld, INTERP_BASE, name)?;
            add_module(path, INTERP_BASE, INTERP_BASE, loaded.end);
            (loaded.entry, INTERP_BASE)
        }
    };
    let mut sigreturn = 0;
    if let (true, Some(code)) = (vdso, VDSO) {
        // The kernel's own: a bad one is the kernel's bug.
        let vdso = load(&Bytes::from_static(code), VDSO_BASE, "the vDSO");
        let loaded = vdso.expect("the vDSO loads");
        if process::several_processes() {
            add_module(b"[vdso]", VDSO_BASE, VDSO_BASE, loaded.end);
        }
        if let Some(at) = vdso_symbol(b"__purebin_counter_hz") {
            let rate = arch::counter().1.to_ne_bytes();
            let written = mmu::copy_out(mmu::UserAddr::new(at as u64), &rate);
            assert!(written, "the vDSO's counter rate is mapped");
        }
        sigreturn = vdso_symbol(b"__kernel_rt_sigreturn").map_or(0, |a| a as u64);
    }
    let phdr_addr = program.phdr;
    let phnum = program.phnum;
    let phentsize = 56;

    // Demand-zero: pages get RAM when first touched, so a large stack is free.
    let stack_bottom = STACK_TOP - align_up(stack_size, PAGE_SIZE);
    assert!(
        mmu::reserve_lazy(stack_bottom, STACK_TOP),
        "stack doesn't fit in the address space"
    );
    // The program break's whole range, likewise (`brk` only moves a marker).
    // It stops short of the kernel's regions (a big image ends close to the
    // device region at 128 MiB); malloc then uses mmap.
    let mut brk_end = image_end + BRK_MAX;
    for r in [mmu::DEVICE_REGION, mmu::KERNEL_REGION] {
        if image_end <= r.start && brk_end > r.start {
            brk_end = r.start;
        }
    }
    assert!(
        image_end == brk_end || mmu::reserve_lazy(image_end, brk_end),
        "brk range doesn't fit in the address space"
    );

    let info = ProcessInfo {
        entry,
        image_end,
        stack_bottom,
        brk_end,
        brk: image_end,
        mmap_next: MMAP_BASE,
        sigreturn,
        signals: Actions::DEFAULT, // handlers go at an exec
    };
    p.state().process = info;

    let mut stack = StackWriter { sp: STACK_TOP };
    let mut at_random = [0u8; 16];
    crate::random::fill(&mut at_random);
    let random = stack.push_bytes(&at_random);
    let platform = stack.push_cstr(arch::PLATFORM);
    // The strings back to back, the first lowest. Each one's address is the
    // last one's plus its length and NUL, so no table is needed.
    for a in argv.iter().rev() {
        stack.push_cstr(a);
    }
    let argv_at = stack.sp;
    for e in envp.iter().rev() {
        stack.push_cstr(e);
    }
    let envp_at = stack.sp;
    let execfn = if argv.is_empty() { 0 } else { argv_at };

    let (hwcap, hwcap2) = arch::hwcaps(); // what this CPU has
    let auxv: [(u64, u64); 20] = [
        (AT_PHDR, phdr_addr as u64),
        (AT_PHENT, phentsize as u64),
        (AT_PHNUM, phnum as u64),
        (AT_PAGESZ, PAGE_SIZE as u64),
        (AT_BASE, interp_base as u64),
        (AT_FLAGS, 0),
        (AT_ENTRY, entry as u64),
        (AT_UID, 0),
        (AT_EUID, 0),
        (AT_GID, 0),
        (AT_EGID, 0),
        (AT_PLATFORM, platform as u64),
        (AT_HWCAP, hwcap),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
        (AT_RANDOM, random as u64),
        (AT_HWCAP2, hwcap2),
        (AT_EXECFN, execfn as u64),
        if vdso && VDSO.is_some() {
            (AT_SYSINFO_EHDR, VDSO_BASE as u64)
        } else {
            (AT_IGNORE, 0)
        },
        (AT_NULL, 0),
    ];

    // argc, argv..., NULL, envp..., NULL, auxv pairs; sp must be 16-byte aligned.
    let words = 1 + argv.len() + 1 + envp.len() + 1 + 2 * auxv.len();
    let sp = align_down(stack.sp - words * 8, 16);
    assert!(
        mmu::user_range(sp, stack.sp - sp, false),
        "the stack is mapped"
    );
    let mut w = sp as *mut u64;
    // SAFETY: the `words` words from `sp` are below the stack's top,
    // faulted in just above, and in the program's fresh stack, which
    // nothing else uses yet.
    let mut push = |v: u64| unsafe {
        w.write(v);
        w = w.add(1);
    };
    push(argv.len() as u64);
    let mut at = argv_at;
    for a in argv {
        push(at as u64);
        at += a.len() + 1;
    }
    push(0);
    let mut at = envp_at;
    for e in envp {
        push(at as u64);
        at += e.len() + 1;
    }
    push(0);
    for (k, v) in auxv {
        push(k);
        push(v);
    }

    if syscall::TRACE {
        klog!(
            "{}loaded program: entry {entry:#x}, image end {image_end:#x}, stack {stack_bottom:#x}..{STACK_TOP:#x}, {} pages shared, {} KiB RAM free",
            Label,
            mmu::SHARED_PAGES.load(Ordering::Relaxed),
            mmu::free_memory() >> 10
        );
    }

    // Linux enters with all registers zero but these.
    Ok(TrapFrame::entry(start_pc as u64, sp as u64))
}

/// Code loaded from files other than the program: the dynamic loader and
/// executable file mappings (shared libraries). Reports name these instead
/// of a bare address, e.g. `pc 0x2000123456 (libc.so.6+0x23456)`.
#[derive(Clone)]
struct Module {
    /// Address of file offset 0, and the end of the code mapped so far.
    base: usize,
    end: usize,
    /// The file's name, its last path component.
    name: Box<[u8]>,
}

/// A process's modules. Each process has its own address space, so its own
/// addresses.
#[derive(Clone, Default)]
pub(crate) struct Modules(Vec<Module>);

/// The current process's modules. `None` before a process exists, or while
/// its state is in use: reports then leave them out.
fn modules() -> Option<StateRef<'static, Vec<Module>>> {
    process::try_current_process()?
        .try_state()
        .map(|s| s.map(|s| &mut s.modules.0))
}

/// Records that `start..end` holds code from file `path` (its last
/// component is kept), with file offset 0 at `base`. Mappings of the same
/// file at the same base are merged.
#[doc(hidden)]
pub fn add_module(path: &[u8], base: usize, start: usize, end: usize) {
    let name = path.rsplit(|&b| b == b'/').next().unwrap_or(path);
    let Some(mut table) = modules() else { return };
    for m in table.iter_mut() {
        if m.base == base && *m.name == *name {
            m.end = m.end.max(end);
            return;
        }
    }
    table.push(Module {
        base,
        end: end.max(start),
        name: name.into(),
    });
}

/// An address for a report: `0x2000123456`, followed by
/// ` (libc.so.6+0x23456)` if it is in a module ([`add_module`]).
/// `cargo xtask` adds the function name from that file's symbols.
pub struct Addr(pub u64);

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)?;
        let a = self.0 as usize;
        let Some(table) = modules() else {
            return Ok(());
        };
        let found = table
            .iter()
            .filter(|m| m.base <= a && a < m.end)
            .max_by_key(|m| m.base);
        if let Some(m) = found {
            let name = str::from_utf8(&m.name).unwrap_or("?");
            write!(f, " ({name}+{:#x})", a - m.base)?;
        }
        Ok(())
    }
}

/// Pushes data downwards from the top of the user stack.
struct StackWriter {
    sp: usize,
}

impl StackWriter {
    fn push_bytes(&mut self, bytes: &[u8]) -> usize {
        self.sp -= bytes.len();
        assert!(
            mmu::user_range(self.sp, bytes.len(), false),
            "the stack is mapped"
        );
        // SAFETY: the bytes below the old sp are the program's stack,
        // faulted in just above; `bytes` are the kernel's, so they don't
        // overlap.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), self.sp as *mut u8, bytes.len()) };
        self.sp
    }

    fn push_cstr(&mut self, s: &str) -> usize {
        self.push_bytes(&[0]);
        self.push_bytes(s.as_bytes())
    }
}
