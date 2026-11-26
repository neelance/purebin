//! Loading the program: ELF segments, initial stack, and the jump to EL0.

use crate::klog;
use crate::mmu::{self, PAGE_SIZE, align_down, align_up};
use crate::trap::{self, TrapFrame};

/// The first program's process id (also its main thread's id); later
/// programs get the next free ids.
pub const PID: u64 = 1;

/// How far the program break may grow past the end of the image.
pub const BRK_MAX: usize = 64 << 20;
/// Where anonymous mappings without `MAP_FIXED` are placed, growing upwards.
pub const MMAP_BASE: usize = 0x20_0000_0000;

/// Load address for position-independent (static-pie) executables.
pub const PIE_BASE: usize = 0x10_0000_0000;
/// Load address for the dynamic loader of a dynamically linked program
/// (between the program and the anonymous mappings at `MMAP_BASE`).
pub const INTERP_BASE: usize = 0x18_0000_0000;
/// Top of the program's stack (exclusive).
pub const STACK_TOP: usize = 0x7f_ffff_f000;

/// Shortcut: AT_RANDOM bytes are fixed so runs are reproducible.
const AT_RANDOM_BYTES: [u8; 16] = *b"purebin-not-rand";
/// FP, ASIMD, AES, PMULL, SHA1, SHA2, CRC32 (what QEMU's cortex-a72 has).
const HWCAP: u64 = 0b1111_1011;

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;

const AT_NULL: u64 = 0;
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

/// Facts about the loaded program, available to syscall handlers.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessInfo {
    /// Added to every ELF virtual address (0 for non-PIE executables).
    pub load_bias: usize,
    /// Entry point (with bias).
    pub entry: usize,
    /// End of the highest loaded segment, page-aligned: the initial program break.
    pub image_end: usize,
    /// Lowest mapped stack address.
    pub stack_bottom: usize,
    /// How far the program break may grow (exclusive): `image_end` plus
    /// [`BRK_MAX`](BRK_MAX), or less if the kernel's
    /// device or RAM region comes first.
    pub brk_end: usize,
    /// Current program break (starts at `image_end`).
    pub brk: usize,
    /// Next address for an anonymous `mmap` without `MAP_FIXED`.
    pub mmap_next: usize,
    /// The program read the host's real time (`clock_gettime_host`):
    /// absolute `CLOCK_REALTIME` timeouts are on that clock too.
    pub host_clock: bool,
}

impl ProcessInfo {
    /// Before a program is loaded.
    pub(crate) const EMPTY: ProcessInfo = ProcessInfo { load_bias: 0, entry: 0, image_end: 0, stack_bottom: 0, brk_end: 0, brk: 0, mmap_next: 0, host_clock: false };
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
    /// The `PT_INTERP` path (the dynamic loader), without its NUL.
    interp: Option<&'static [u8]>,
}

/// Maps one `PT_LOAD` segment: file bytes `offset..offset+filesz` at
/// `start`, zeros up to `end`. If the ELF is page-aligned in the kernel
/// image (`purebin::include_aligned!`), every page that lies entirely in
/// the file's bytes is mapped to the embedded bytes themselves, shared and
/// copy-on-write (as Linux maps a file's pages); only pages with `.bss` in
/// them, or past the file's end, get RAM of their own and a copy.
fn map_segment(elf: &'static [u8], start: usize, offset: usize, filesz: usize, end: usize) {
    // ELF lays segments out so that offset and address agree modulo the
    // page size: page `p` of the segment holds file bytes from `file_page`.
    let shareable = elf.as_ptr() as usize % PAGE_SIZE == 0 && offset % PAGE_SIZE == start % PAGE_SIZE;
    let file_end = start + filesz;
    let mut page = align_down(start, PAGE_SIZE);
    while page < end {
        // Offset of `page` in the file (wraps only if not shareable).
        let file_page = (offset + page).wrapping_sub(start);
        let whole = page + PAGE_SIZE <= file_end && file_page.wrapping_add(PAGE_SIZE) <= elf.len();
        if shareable && whole && !mmu::is_user_mapped(page) {
            mmu::map_user_shared(page, elf.as_ptr() as usize + file_page);
        } else {
            mmu::map_user_page(page);
            mmu::sync();
            mmu::make_writable(page, PAGE_SIZE);
            let (from, to) = (page.max(start), (page + PAGE_SIZE).min(file_end));
            if from < to {
                let src = &elf[offset + (from - start)..offset + (to - start)];
                unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), from as *mut u8, src.len()) };
            }
        }
        page += PAGE_SIZE;
    }
    mmu::sync();
    mmu::sync_icache(start, file_end);
}

/// Copies `elf`'s `PT_LOAD` segments into user memory, `bias` added to their
/// addresses. `what` names the file in panic messages.
fn load(elf: &'static [u8], bias: usize, what: &str) -> Loaded {
    assert!(elf.len() >= 64 && &elf[0..4] == b"\x7fELF", "{what} is not an ELF file");
    assert!(elf[4] == 2 && elf[5] == 1, "{what} is not a 64-bit little-endian ELF");
    assert!(u16_at(elf, 18) == 183, "{what} is not an AArch64 ELF (e_machine {})", u16_at(elf, 18));
    let phoff = u64_at(elf, 32);
    let phentsize = u16_at(elf, 54) as usize;
    let phnum = u16_at(elf, 56) as usize;
    assert!(phentsize == 56 && phoff + phnum * phentsize <= elf.len(), "{what}: bad program header table");

    let phdr = |i: usize| {
        let o = phoff + i * phentsize;
        Phdr {
            kind: u32_at(elf, o),
            offset: u64_at(elf, o + 8),
            vaddr: u64_at(elf, o + 16),
            filesz: u64_at(elf, o + 32),
            memsz: u64_at(elf, o + 40),
        }
    };

    let mut end = 0;
    let mut lowest = usize::MAX;
    let mut phdr_addr = None;
    let mut interp = None;
    for i in 0..phnum {
        let p = phdr(i);
        match p.kind {
            PT_INTERP => {
                assert!(p.offset + p.filesz <= elf.len() && p.filesz > 0, "{what}: bad PT_INTERP");
                let path = &elf[p.offset..p.offset + p.filesz];
                interp = Some(path.strip_suffix(&[0]).unwrap_or(path));
            }
            PT_PHDR => phdr_addr = Some(p.vaddr + bias),
            PT_LOAD => {
                assert!(p.offset + p.filesz <= elf.len() && p.filesz <= p.memsz, "{what}: bad PT_LOAD segment {i}");
                let start = p.vaddr + bias;
                let seg_end = start + p.memsz;
                map_segment(elf, start, p.offset, p.filesz, seg_end);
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
    let phdr = phdr_addr.unwrap_or_else(|| panic!("{what}: program headers are not inside any loaded segment"));
    Loaded { entry: u64_at(elf, 24) + bias, start: lowest, end, phdr, phnum, interp }
}

/// Starts every program: gives each its address space, loads it, and makes
/// a main thread for each but the first, which then runs.
pub(crate) fn start_all() -> ! {
    let mut first = None;
    for p in crate::kernel::programs() {
        let (index, pid, held) = {
            let has_binary = p.template().state().elf.is_some();
            let mut s = p.state();
            s.space = mmu::new_space();
            if !has_binary && !s.held {
                // No binary yet (Kernel::program_later), and nothing else
                // to wait for: starts when it gets one. (A program that
                // waits for a signal asks for its start then.)
                s.held = true;
                s.start_requested = true;
            }
            (s.index, s.pid, s.held)
        };
        if held {
            continue; // started later (Program::start_after, set_binary)
        }
        for sub in crate::kernel::hooks(p) {
            sub.run_starting(p);
        }
        crate::kernel::switch_program(index);
        let frame = load_program(p);
        if index == 0 {
            first = Some(frame);
        } else {
            crate::thread::spawn_main(frame, index, pid);
        }
    }
    match first {
        Some(frame) => {
            crate::kernel::switch_program(0);
            trap::enter_user(frame)
        }
        // The first program waits (Program::start_after): run whatever
        // can run, once something can (idle subsystems may start programs).
        None => trap::enter_user(crate::thread::first_runnable()),
    }
}

/// Loads program `p` into the current address space (its own) and builds
/// its stack; returns the registers it starts with. A dynamically linked
/// program names its dynamic loader in `PT_INTERP`; a subsystem must
/// provide that file (`sys::fs::Files` does), and the kernel loads it too
/// and starts there, as Linux does.
pub(crate) fn load_program(p: &'static crate::Program) -> TrapFrame {
    let (argv, own_envp) = {
        let s = p.state();
        (s.argv, s.envp)
    };
    let (elf, envp, stack_size) = {
        let t = p.template().state();
        (t.elf.expect("program without an ELF"), own_envp.unwrap_or(t.envp), t.stack_size)
    };
    let bias = match elf.get(16..18).map(|b| u16::from_le_bytes([b[0], b[1]])) {
        Some(2) => 0,        // ET_EXEC
        Some(3) => PIE_BASE, // ET_DYN (position-independent)
        Some(t) => panic!("unsupported ELF type {t} (need an executable)"),
        None => panic!("program is not an ELF file"),
    };
    let program = load(elf, bias, "program");
    let entry = program.entry;
    let image_end = program.end;
    // With several programs, reports name each one's own code too.
    if crate::kernel::several_programs() {
        add_module(p.binary_name().as_bytes(), bias, program.start, image_end);
    }

    // The dynamic loader, if any: the program starts in it, and it finds the
    // program through AT_PHDR/AT_ENTRY and itself through AT_BASE.
    let (start_pc, interp_base) = match program.interp {
        None => (entry, 0),
        Some(path) => {
            let name = core::str::from_utf8(path).unwrap_or("?");
            let Some(ld) = crate::kernel::hooks(p).find_map(|s| s.file(path)) else {
                panic!(
                    "program is dynamically linked: it needs a file system (sys::fs::Files) with its \
                     dynamic loader at {name} (and the shared libraries it needs)"
                );
            };
            assert!(ld.len() >= 18 && u16_at(ld, 16) == 3, "dynamic loader {name} is not a shared object (ET_DYN)");
            let loaded = load(ld, INTERP_BASE, name);
            add_module(path, INTERP_BASE, INTERP_BASE, loaded.end);
            (loaded.entry, INTERP_BASE)
        }
    };
    let phdr_addr = program.phdr;
    let phnum = program.phnum;
    let phentsize = 56;

    // Demand-zero: pages get RAM when first touched, so a large stack is free.
    let stack_bottom = STACK_TOP - align_up(stack_size, PAGE_SIZE);
    assert!(mmu::reserve_lazy(stack_bottom, STACK_TOP), "stack doesn't fit in the address space");
    // The program break's whole range, likewise (`brk` only moves a marker).
    // It stops short of the kernel's regions (a big image ends close to the
    // device region at 128 MiB); malloc then uses mmap.
    let mut brk_end = image_end + BRK_MAX;
    for r in [mmu::DEVICE_REGION, mmu::KERNEL_REGION] {
        if image_end <= r.start && brk_end > r.start {
            brk_end = r.start;
        }
    }
    assert!(image_end == brk_end || mmu::reserve_lazy(image_end, brk_end), "brk range doesn't fit in the address space");

    let info = ProcessInfo {
        load_bias: bias,
        entry,
        image_end,
        stack_bottom,
        brk_end,
        brk: image_end,
        mmap_next: MMAP_BASE,
        host_clock: false,
    };
    crate::kernel::current_program().state().process = info;

    let mut stack = StackWriter { sp: STACK_TOP };
    let random = stack.push_bytes(&AT_RANDOM_BYTES);
    let platform = stack.push_cstr("aarch64");
    let mut argv_ptrs = [0usize; 64];
    let mut envp_ptrs = [0usize; 64];
    assert!(argv.len() <= 64 && envp.len() <= 64, "at most 64 argv and 64 envp entries");
    for (i, a) in argv.iter().enumerate().rev() {
        argv_ptrs[i] = stack.push_cstr(a);
    }
    for (i, e) in envp.iter().enumerate().rev() {
        envp_ptrs[i] = stack.push_cstr(e);
    }
    let execfn = argv_ptrs.first().copied().filter(|_| !argv.is_empty()).unwrap_or(0);

    let auxv: [(u64, u64); 19] = [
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
        (AT_HWCAP, HWCAP),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
        (AT_RANDOM, random as u64),
        (AT_HWCAP2, 0),
        (AT_EXECFN, execfn as u64),
        (AT_NULL, 0),
    ];

    // argc, argv..., NULL, envp..., NULL, auxv pairs; sp must be 16-byte aligned.
    let words = 1 + argv.len() + 1 + envp.len() + 1 + 2 * auxv.len();
    let sp = align_down(stack.sp - words * 8, 16);
    mmu::fault_in_range(sp, stack.sp - sp);
    let mut w = sp as *mut u64;
    let mut push = |v: u64| unsafe {
        w.write(v);
        w = w.add(1);
    };
    push(argv.len() as u64);
    argv_ptrs[..argv.len()].iter().for_each(|&p| push(p as u64));
    push(0);
    envp_ptrs[..envp.len()].iter().for_each(|&p| push(p as u64));
    push(0);
    for (k, v) in auxv {
        push(k);
        push(v);
    }

    if crate::syscall::TRACE {
        klog!(
            "{}loaded program: entry {entry:#x}, image end {image_end:#x}, stack {stack_bottom:#x}..{STACK_TOP:#x}, {} pages shared, {} KiB RAM free",
            crate::kernel::Label,
            mmu::SHARED_PAGES.load(core::sync::atomic::Ordering::Relaxed),
            mmu::free_memory() >> 10
        );
    }

    // Linux enters with all registers zero (x0 = 0 means "no rtld fini").
    TrapFrame { sp: sp as u64, pc: start_pc as u64, ..TrapFrame::default() }
}

/// Code loaded from files other than the program: the dynamic loader and
/// executable file mappings (shared libraries). Reports name these instead
/// of a bare address, e.g. `pc 0x2000123456 (libc.so.6+0x23456)`.
#[derive(Clone)]
struct Module {
    /// Address of file offset 0, and the end of the code mapped so far.
    base: usize,
    end: usize,
    name: [u8; 48],
    name_len: usize,
}

const MAX_MODULES: usize = 32;

/// A program's modules (each program has its own address space, so its own
/// addresses).
#[derive(Clone)]
pub(crate) struct Modules([Option<Module>; MAX_MODULES]);

impl Modules {
    pub(crate) const fn new() -> Self {
        Modules([const { None }; MAX_MODULES])
    }

    /// Writes an empty table at `m` in place.
    ///
    /// # Safety
    /// `m` must be valid for writes of a `Modules`.
    pub(crate) unsafe fn init(m: *mut Modules) {
        for i in 0..MAX_MODULES {
            unsafe { core::ptr::addr_of_mut!((*m).0[i]).write(None) };
        }
    }
}

/// The current program's modules (none before a program exists, or while
/// its state is in use: reports then just leave them out).
fn modules() -> Option<crate::kernel::StateRef<'static, [Option<Module>; MAX_MODULES]>> {
    crate::kernel::try_current_program()?.try_state().map(|s| s.map(|s| &mut s.modules.0))
}

/// Records that `start..end` holds code from file `path` (its last
/// component is kept), with file offset 0 at `base`. Mappings of the same
/// file at the same base are merged.
#[doc(hidden)]
pub fn add_module(path: &[u8], base: usize, start: usize, end: usize) {
    let name = path.rsplit(|&b| b == b'/').next().unwrap_or(path);
    let n = name.len().min(48);
    let Some(mut table) = modules() else { return };
    for m in table.iter_mut().flatten() {
        if m.base == base && &m.name[..m.name_len] == &name[..n] {
            m.end = m.end.max(end);
            return;
        }
    }
    if let Some(slot) = table.iter_mut().find(|m| m.is_none()) {
        let mut buf = [0; 48];
        buf[..n].copy_from_slice(&name[..n]);
        *slot = Some(Module { base, end: end.max(start), name: buf, name_len: n });
    }
}

/// An address for a report: `0x2000123456`, followed by
/// ` (libc.so.6+0x23456)` if it is in a module (see [`add_module`]).
/// `cargo xtask` adds the function name from that file's symbols.
pub struct Addr(pub u64);

impl core::fmt::Display for Addr {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{:#x}", self.0)?;
        let a = self.0 as usize;
        let Some(table) = modules() else { return Ok(()) };
        let found = table.iter().flatten().filter(|m| m.base <= a && a < m.end).max_by_key(|m| m.base);
        if let Some(m) = found {
            let name = core::str::from_utf8(&m.name[..m.name_len]).unwrap_or("?");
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
        mmu::fault_in_range(self.sp, bytes.len());
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.sp as *mut u8, bytes.len()) };
        self.sp
    }

    fn push_cstr(&mut self, s: &str) -> usize {
        self.push_bytes(&[0]);
        self.push_bytes(s.as_bytes())
    }
}
