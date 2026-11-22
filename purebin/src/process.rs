//! Loading the program: ELF segments, initial stack, and the jump to EL0.

use crate::klog;
use crate::mmu::{self, PAGE_SIZE, align_down, align_up};
use crate::trap::{self, TrapFrame};

/// Load address for position-independent (static-pie) executables.
pub const PIE_BASE: usize = 0x10_0000_0000;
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
    /// Current program break (starts at `image_end`).
    pub brk: usize,
    /// Next address for an anonymous `mmap` without `MAP_FIXED`.
    pub mmap_next: usize,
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

/// Loads `elf` into user memory, builds the stack, and jumps to the entry point.
pub(crate) fn start(elf: &[u8], argv: &[&str], envp: &[&str], stack_size: usize) -> ! {
    assert!(elf.len() >= 64 && &elf[0..4] == b"\x7fELF", "program is not an ELF file");
    assert!(elf[4] == 2 && elf[5] == 1, "program is not a 64-bit little-endian ELF");
    assert!(u16_at(elf, 18) == 183, "program is not an AArch64 ELF (e_machine {})", u16_at(elf, 18));
    let bias = match u16_at(elf, 16) {
        2 => 0,          // ET_EXEC
        3 => PIE_BASE,   // ET_DYN (static-pie)
        t => panic!("unsupported ELF type {t} (need an executable)"),
    };
    let entry = u64_at(elf, 24) + bias;
    let phoff = u64_at(elf, 32);
    let phentsize = u16_at(elf, 54) as usize;
    let phnum = u16_at(elf, 56) as usize;
    assert!(phentsize == 56 && phoff + phnum * phentsize <= elf.len(), "bad program header table");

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

    let mut image_end = 0;
    let mut phdr_addr = None;
    for i in 0..phnum {
        let p = phdr(i);
        match p.kind {
            PT_INTERP => panic!("program is dynamically linked (has PT_INTERP); only static binaries are supported"),
            PT_PHDR => phdr_addr = Some(p.vaddr + bias),
            PT_LOAD => {
                assert!(p.offset + p.filesz <= elf.len() && p.filesz <= p.memsz, "bad PT_LOAD segment {i}");
                let start = p.vaddr + bias;
                let end = start + p.memsz;
                mmu::map_user_range(start, end);
                unsafe {
                    core::ptr::copy_nonoverlapping(elf[p.offset..].as_ptr(), start as *mut u8, p.filesz);
                }
                mmu::sync_icache(start, start + p.filesz);
                image_end = image_end.max(align_up(end, PAGE_SIZE));
                // The program headers usually live inside the first segment.
                if phdr_addr.is_none() && p.offset <= phoff && phoff < p.offset + p.filesz {
                    phdr_addr = Some(start + (phoff - p.offset));
                }
            }
            _ => {}
        }
    }
    let phdr_addr = phdr_addr.expect("program headers are not inside any loaded segment");

    // Demand-zero: pages get RAM when first touched, so a large stack is free.
    let stack_bottom = STACK_TOP - align_up(stack_size, PAGE_SIZE);
    assert!(mmu::reserve_lazy(stack_bottom, STACK_TOP), "stack doesn't fit in the address space");
    // The program break's whole range, likewise (`brk` only moves a marker).
    assert!(mmu::reserve_lazy(image_end, image_end + crate::sys::mem::BRK_MAX), "brk range doesn't fit in the address space");

    let info = ProcessInfo {
        load_bias: bias,
        entry,
        image_end,
        stack_bottom,
        brk: image_end,
        mmap_next: crate::sys::mem::MMAP_BASE,
    };
    crate::kernel::get().process = info;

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
        (AT_BASE, 0),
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
            "loaded program: entry {entry:#x}, image end {image_end:#x}, stack {stack_bottom:#x}..{STACK_TOP:#x}, {} KiB RAM free",
            mmu::free_memory() >> 10
        );
    }

    // Linux enters with all registers zero (x0 = 0 means "no rtld fini").
    trap::enter_user(TrapFrame { sp: sp as u64, pc: entry as u64, ..TrapFrame::default() })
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
