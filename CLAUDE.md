# purebin

`README.md` is the guide: what purebin is, the commands, how a kernel
talks to the Mac, pitfalls in harness code, and the layout of the
repository (where to start in each crate). Read it first. The goal and
the principles: the `purebin-machine` crate's docs
(`crates/purebin-machine/src/lib.rs`). `docs/CONVENTIONS.md`: how the
Rust is written (imports, lints, rustfmt: `cargo +nightly fmt --all`).
`docs/IDEAS.md` holds improvements deferred until a program needs them.

History is the git log: each commit message says what changed and why,
with its code size (lines) against the estimate. Docs describe what is,
not how it came to be.

rustup is keg-only: prefix commands with `export
PATH=/opt/homebrew/opt/rustup/bin:$PATH` if `cargo` is missing.

## Principles

The `purebin-machine` crate's docs state them; the two that most often
decide a change:

- **Code, not configuration.** Kernels are configured only by their Rust
  code (`setup`). xtask options only choose how to run (`--emulate`,
  `trace --only`); improve the library API instead of adding options or
  config files.
- **Computed or observed.** A run's result is computed from its inputs; a
  test's output is observed under its conditions. A result that depends
  on more than its files names that state as an input (`world()`).

## Fixing bugs

For every bug found, ask: is there an architecture change (ideally a
simplification) that would have made this bug less likely? If there is,
make that change instead of, or as well as, the local fix, and say in
the commit message which kind of bug it rules out.

## Gotchas in the library

The README's "Pitfalls" hold those for handlers and harnesses; these are
for changing the library itself.

- The kernel never touches FP/SIMD registers, and traps don't save them.
  Code that uses them runs inside `simd::with`, and `xtask test` rejects
  any other; `--fp-save-always` is the diagnostic (`simd` module docs).
- Never make a `virtio-drivers` transport just to look at a device:
  dropping one resets it (`virtio::devices`, `Slot::transport`).
- A device's interrupt only makes the devices due a poll; the idle
  duty's core polls them if it sleeps, else whoever lets go of the
  kernel lock (`subsystem::poll_if_due`). A connection the kernel serves
  makes them due when a program changes it (`subsystem::poll_soon`).
- The kernel uses every core QEMU gives it (xtask: `-smp` = the host's
  cores). A trap takes its thread's domain's lock; page faults and the
  handlers on `local_list.rs` run under it alone, any other handler takes
  the kernel lock too (`cores` module docs: the locks and their order).
  A handler goes on that list only if it touches nothing but the calling
  process; one with a path that needs more calls `ctx.kernel_lock()?`
  first. A process's threads run on several cores at once (their
  traps take turns on its domain's lock; `mmu` module docs: page tables
  changed under them); one idle core has the idle duty (devices,
  `Subsystem::idle`, the decision in `thread::pick`), under the kernel
  lock.
- While no thread can run, the subsystems act (`Subsystem::idle`; the
  graph's evaluator steps there, `purebin_run::graph`). `thread::pick` is
  the one place that decides to go on, exit, report a deadlock or stop
  behind a failure; the `thread` and `goals` module docs describe it.
- RAM is `mmu::RAM_SIZE` (24 GiB), which must match xtask's `-m 24G`.
- The ready-made handler list (`ready_list.rs`) holds strings only
  (`ready` module docs).
- Items one crate needs from another but harnesses shouldn't use are
  `#[doc(hidden)] pub`.
- `nr.rs` is generated; don't edit its numbers.
