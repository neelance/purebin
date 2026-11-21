# purebin

Tiny per-program kernels (Rust, AArch64, QEMU `virt`) that each run one static
Linux binary. See `docs/PLAN.md` for the goal, decisions and milestone status.

## Layout

- `purebin/` — the `no_std` library (boot, UART, semihosting, ...). Linker script lives here.
- `programs/<name>/` — one kernel crate per program. Needs `build.rs` (passes
  the linker script), `expected.txt`, optional `expected_exit`.
- `xtask/` — host tool.

## Commands

rustup is keg-only from Homebrew: prefix with `export PATH=/opt/homebrew/opt/rustup/bin:$PATH` if `cargo` is missing.

- `cargo xtask run <program>` — build and boot in QEMU (exit code = kernel's exit code)
- `cargo xtask test [program...]` — build, boot, compare stdout/exit code with expectations

Program crates build only for `aarch64-unknown-none`; plain `cargo build` at the
root builds just `xtask`.

## Channels

- `println!` → UART → QEMU stdout: the program's output (what tests compare).
- `klog!` → semihosting → QEMU stderr: kernel diagnostics.
- `purebin::exit(code)` → QEMU exit code. Kernel panic exits with 101.
