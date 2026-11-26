# CPU emulation vs. hardware acceleration

`cargo xtask run|trace|test` run the kernel under the Mac's hypervisor
where there is one (`-accel hvf -cpu host`: guest code runs directly on
the Apple Silicon CPU), and emulate the CPU elsewhere or with `--emulate`
(QEMU TCG, `-cpu cortex-a72`). `--accel` insists on the hypervisor. Until
2026-11-26 emulation was the default (see "Recommendation").

Measured 2026-11-21 on an Apple Silicon Mac, QEMU 11.1.3. Benchmarks are
`programs/bench` (C) and `programs/bench-lua` (Lua); they print timings, so
they have no `expected.txt` and aren't part of `xtask test`.

## Results

**Inside the guest** (one run each; timings from the guest's own clock):

| Workload | Emulated | Accelerated | Speedup |
|---|---|---|---|
| Syscall round trip (`getpid`) | 1025 ns | 74 ns | 14× |
| Tight integer loop (dependent ops) | 1.56 ns/iter | 1.62 ns/iter | 1.0× |
| `malloc` 32 MiB (kernel maps + zeroes it) | 14.3 ms | 9.5 ms | 1.5× |
| `memset` 32 MiB | 7.0 GB/s | 10.5 GB/s | 1.5× |
| Lua: recursive `fib(27)` | 66.0 ms | 4.7 ms | 14× |
| Lua: sort 200k numbers | 471 ms | 41 ms | 11× |
| Lua: build and scan a 1 MB string | 461 ms | 43 ms | 11× |

**End to end** (QEMU start → exit, median of 9 runs):

| Program | Emulated | Accelerated | Speedup |
|---|---|---|---|
| smoke (no program) | 29 ms | 28 ms | 1.0× |
| hello-asm | 33 ms | 29 ms | 1.1× |
| hello-c | 39 ms | 32 ms | 1.2× |
| hello-rust | 49 ms | 35 ms | 1.4× |
| lua | 56 ms | 34 ms | 1.6× |
| sysinfo | 39 ms | 32 ms | 1.2× |
| hashfiles | 45 ms | 34 ms | 1.3× |
| sqlite3 | 79 ms | 36 ms | 2.2× |
| bench | 323 ms | 121 ms | 2.7× |
| bench-lua | 993 ms | 111 ms | 9.0× |

Whole test suite (`cargo xtask test`, 8 programs, including cargo's build
check): 0.73 s emulated, 0.47 s accelerated.

## What this means

- **QEMU startup dominates small programs.** Starting and stopping QEMU
  costs ~28 ms in both modes; our test programs run for only a few ms on
  top, so acceleration saves 5-40 ms per run.
- **Emulation cost depends on the code.** Simple dependent integer
  arithmetic translates almost 1:1 and runs at native speed. Interpreters,
  branches, memory access and syscalls are 10-15× slower emulated. Programs
  like Lua, SQLite, or anything compute-heavy are where `--accel` matters.
- **Syscalls are cheap with acceleration** (~74 ns round trip, including our
  trap, dispatch and register save/restore), so kernel overhead won't matter
  for most programs.

## Trade-offs

| | Emulated (`--emulate`) | Accelerated (default where possible) |
|---|---|---|
| Speed | 10-15× slower for real workloads | Near native |
| Runs on | Any host QEMU runs on (CI, Linux x86) | macOS on Apple Silicon only (Linux arm64 would use `-accel kvm`; untested) |
| Instruction tracing (`-d in_asm`, `-d exec`) | Yes (7043 instructions for hello-asm) | No: QEMU doesn't see guest instructions |
| Debugger (`-s -S` + lldb/gdb) | Breakpoints work | Breakpoints work (tested with lldb) |
| Deterministic time (`-icount`) | Available (not used yet) | Not available |
| Counter frequency (`CNTFRQ_EL0`) | 62.5 MHz | 24 MHz (lower clock resolution) |
| CPU model | Cortex-A72 | The host CPU; programs are told its features (`AT_HWCAP`, `AT_HWCAP2`: from the ID registers, `arch::hwcaps`) |
| Fidelity | QEMU's model of the architecture | Real hardware: caches, alignment and timing as on a real chip |
| Parallel runs | Yes | Yes (4 VMs at once tested) |
| Test results | All 8 pass | All 8 pass, identical output |

## Changes this needed

- **Semihosting doesn't work under HVF.** It relies on QEMU intercepting the
  `HLT` instruction, which only happens when QEMU emulates the CPU; under
  HVF the kernel hung on its first log line. The kernel now uses the virt
  board's second UART for its log and program stderr, and exits by writing
  an exit marker line and powering off with PSCI (`crates/purebin/src/console.rs`).
  Same mechanism in both modes.
- **Our cache maintenance is now exercised for real.** Emulation doesn't
  model caches, so `mmu::sync_icache` was untested until now. It works.

## Recommendation

First (2026-11-21, 8 tests, 0.73 s emulated): keep emulation as the
default, it runs everywhere, supports instruction tracing, and was fast
enough. Since 2026-11-26 the hypervisor is the default where there is
one: the suite had grown to 34 tests, and those running programs from
the Nix store (Node, npm, git) unpack ~240 MB at each boot, which
emulated takes ~10 s per test. Measured: 19.6 s accelerated, 80.9 s
emulated (33 tests, `devserver` aside). Use `--emulate` for instruction
tracing and as a second check (`cargo xtask test --emulate`): each mode
has caught bugs the other didn't (`programs/stuck` needs the
hypervisor; emulation models the architecture, not a chip).

Not measured: KVM on Linux arm64, `-icount`, and programs that need more
than the fixed 1 GiB of RAM (128 MiB when this was measured).
