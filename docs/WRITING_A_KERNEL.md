# Writing a kernel for a program

You have a static AArch64 Linux binary and want it to run on its own tiny
kernel. You don't implement Linux; you implement exactly the syscalls this
binary makes, with whatever shortcuts are safe for it.

## The loop

```bash
cargo xtask new <name> path/to/binary   # scaffolds programs/<name>/
cargo xtask run <name>                  # stops at the first missing syscall
# add the handler it suggests to programs/<name>/src/main.rs, run again, repeat
```

A stop looks like this:

```
[kernel] STOP: unimplemented syscall mmap#222(0x0, 0x1f000, 0x3, 0x22, -1, 0x0)
[kernel]   at pc 0x1016bc0 <mmap+0xa0>, lr(x30) 0x1016550 <heap.PageAllocator.map+0xbc>
[kernel]   ready-made handler: k.syscalls(&[sys::mem::MMAP])
```

- `name#number(args)` shows only the syscall's real arguments; arguments that
  point at text in program memory are shown in quotes.
- `xtask` adds `<function+offset>` to addresses using the binary's symbol
  table. `lr` is usually the caller of the libc wrapper: it tells you *why*
  the program makes this call. Keep symbols in binaries (strip debug info only).

When the output is right, record it and run the test:

```bash
# programs/<name>/expected.txt   exact stdout
# programs/<name>/expected_exit  exit code, if not 0
cargo xtask test <name>
```

`cargo xtask trace <name>` logs every syscall with its result. Use it to
see what the program does before and after a problem.

## The setup function

```rust
purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    k.program(include_bytes!("../bin/hello"), &["hello"]); // ELF and argv
    k.env(&["HOME=/"]);                                     // optional
    k.syscalls(&[sys::io::WRITE, sys::process::EXIT_GROUP]); // ready-made
    k.syscall(nr::IOCTL, |_ctx, _args| Err(Errno::ENOTTY));  // custom
}
```

- `nr::*` has every AArch64 syscall number.
- Ready-made handlers live in `purebin/src/sys/`; each documents its shortcuts.
- Custom handler: `fn(&mut Ctx, [u64; 6]) -> SysResult`. The array is x0..x5.
  Return `Ok(value)` or `Err(Errno::...)`; the program sees `-errno`.
- `Ctx` reads and writes program memory safely: `user_bytes`, `user_bytes_mut`,
  `user_cstr`, `read_user::<T>`, `write_user`. All return `EFAULT` for
  unmapped addresses.
- `k.permissive()` makes every missing syscall return `-ENOSYS` (logged)
  instead of stopping. Useful to see how far a program gets; don't ship it.

## Ready-made handlers

| Handler | Shortcut |
|---|---|
| `sys::io::WRITE`, `WRITEV` | fd 1 → stdout, fd 2 → stderr, other fds `EBADF` |
| `sys::io::IOCTL_NOT_A_TTY` | every ioctl fails with `ENOTTY` |
| `sys::mem::BRK` | grows up to 64 MiB past the image |
| `sys::mem::MMAP` | anonymous only; file mappings fail with `ENODEV` |
| `sys::mem::MUNMAP`, `MPROTECT`, `MADVISE` | do nothing |
| `sys::process::EXIT`, `EXIT_GROUP` | end the kernel with the status |
| `sys::process::SET_TID_ADDRESS` | returns tid 1 |
| `sys::process::SCHED_GETAFFINITY` | one CPU |

Typical static musl C program: `SET_TID_ADDRESS, IOCTL_NOT_A_TTY, WRITEV,
EXIT_GROUP`, plus `BRK`/`MMAP`/`MUNMAP` if it allocates.

If a handler would be useful to other programs, add it to `purebin/src/sys/`
and to the `ALL` list in `sys/mod.rs` (so stop reports suggest it).

## Getting a binary

- C: `zig cc -target aarch64-linux-musl -static -O2 -o out prog.c`, then
  `llvm-objcopy --strip-debug out` (see `programs/hello-c/user/build.sh`).
  Note: zig's musl uses Zig's allocator for malloc (mmap only, asks for CPU count).
- Assembly: see `programs/hello-asm/user/build.sh`.
- Keep the source and build script in `programs/<name>/user/`.

## Choosing a shortcut

Prefer the smallest behavior that keeps *this* program correct:

- A syscall whose result the program ignores: return `Ok(0)`.
- A query with a fixed answer (uid, terminal size, clock): return a constant.
- Something the program can live without (signals, `madvise`): `Ok(0)`, or an
  error the program handles (check with `trace`).
- Anything the output depends on: implement it properly.

Write every shortcut down in `programs/<name>/NOTES.md`, so a later change
to the binary doesn't silently break an assumption.

## Exit codes

| Code | Meaning |
|---|---|
| program's own | the program called `exit`/`exit_group` |
| 101 | kernel panic or kernel fault (bug in the kernel or a handler) |
| 102 | STOP: unimplemented syscall |
| 132 / 133 / 135 / 139 | program crashed: illegal instruction / BRK / bus error / segfault (like a shell's 128 + signal) |

A crash prints the decoded fault (e.g. "data abort (write), translation fault
at level 2 (address not mapped)"), the fault address, pc (with function name),
sp and all registers. To see the instructions:
`llvm-objdump -d --start-address=<pc> bin/<file>` (llvm-objdump ships in
`$(rustc --print sysroot)/lib/rustlib/<host>/bin/`).

## What the kernel provides

- The ELF's `PT_LOAD` segments mapped and copied in (static or static-pie;
  static-pie loads at `0x10_0000_0000`). Shortcut: all pages are RWX.
- A 1 MiB stack at the top of the 39-bit address space (`k.stack_size(..)`),
  with argc/argv/envp/auxv as Linux lays them out. Shortcut: `AT_RANDOM` is
  fixed, so runs are reproducible.
- `ctx.process()` has the load bias, entry, end of the image (the initial
  program break) and the stack bottom.
- Single core, single thread, no interrupts. 128 MiB RAM, never freed.

## Output channels

- Program fd 1 → QEMU stdout (what `test` compares).
- Program fd 2 and `[kernel]` lines → QEMU stderr.
