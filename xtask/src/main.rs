//! Host-side tool. Usage:
//!
//! ```text
//!   cargo xtask new <program> <source.rs>    scaffold programs/<program>/
//!   cargo xtask run <program> [--release]     build and boot interactively
//!       (or a path to a kernel's crate outside programs/, see below)
//!   cargo xtask trace <program> [--release]   same, logging every syscall
//!       [--only=futex,clone]                  ... or only these syscalls
//!   cargo xtask test [program...]             build, boot, compare with expectations
//!                                             (and purebin-graph's, purebin-duty's and xtask's host tests)
//!                                             (up to 8 boots at once)
//! ```
//!
//! Each takes `--arch=aarch64|x86_64`, the architecture to build and boot
//! for; the default is the host's (`arch.rs`).
//!
//! QEMU runs the kernel with the host's hypervisor where there is one
//! (HVF on macOS on Apple Silicon, KVM on arm64 Linux), else it emulates
//! the CPU. `--emulate`
//! asks for emulation (instruction tracing, a second check), `--accel` for
//! the hypervisor. Both work with run, trace and test.
//!
//! Only emulation lets QEMU see guest instructions (`-d in_asm`, `-d
//! exec`) and offers deterministic time (`-icount`, unused so far).
//! Debugger breakpoints (`-s -S`) work in both. The counter runs at
//! 62.5 MHz emulated (a Cortex-A72) and 24 MHz under HVF (the host CPU),
//! so clock resolution differs. Each mode has caught bugs the other
//! didn't: `programs/stuck` needs the hypervisor, and emulation models the
//! architecture, not a chip's caches and timing. So `test --emulate` is a
//! second check.
//!
//! For ports a kernel makes reachable (`host_port!`), gvproxy forwards
//! the same port on the host's `127.0.0.1` to the kernel's; xtask prints
//! each URL. A port another process has fails the run.
//!
//! Before building kernels, `run`, `trace` and `test` build the binaries
//! programs run from their source where it changed: `user/` into `bin/`,
//! which isn't in the repository (`user_bins.rs`).
//!
//! A program lives in `programs/<name>/`. `run` and `trace` also take a
//! path to a kernel's crate elsewhere, with a `/` in it (`cargo xtask run
//! ../project/harness`). That's a workspace of its own whose package
//! depends on purebin's crates by path, built into purebin's `target/`.
//! Its `host_dir!` paths are relative to its source file, like every
//! kernel's.
//!
//! `test` compares the UART output with `expected.txt`, the exit code with
//! `expected_exit` (default 0; `expected.<arch>.txt` and
//! `expected_exit.<arch>` instead where they are), and each file under `expected_files/` with
//! the file the kernel exported at that path (`files.export`). `run`,
//! `trace` and `test` save exported files under
//! `target/purebin-files/<name>/`. It also checks every kernel's code for
//! FP/SIMD instructions ([`check_no_fp`]) and for symbols listed in
//! `expected_absent` ([`check_absent`]). `expected_log` lists lines the
//! kernel's log (stderr) must have, each within a line of it
//! ([`check_log`]): for what only the log says, such as why a kernel
//! stopped behind a failure.
//!
//! The kernel's two UARTs are QEMU's stdout (the programs' output) and
//! stderr (the kernel's log, the programs' stderr, announced files and the
//! exit marker, parsed by `kernel_stream.rs`). xtask exits with the code in
//! the marker (`purebin_machine::exit` lists the kernel's own).
//!
//! What else a kernel gets from the host follows from the records it
//! declares ([`Records`]), each read in [`qemu`]:
//! - `host_dir!`: its trees, served on a virtio console port
//!   ([`host_dirs`], `host_tree.rs`).
//! - `outbound!`: gvproxy's network out ([`Gvproxy`], [`outbound_hosts`]).
//! - `host_port!`: ports gvproxy forwards from the host ([`Gvproxy`],
//!   [`host_ports`]).
//! - `host_cache!`: bazel-remote, reached through gvproxy, and the
//!   kernel's identity ([`uses_cache`], `remote_cache.rs`); with a Google
//!   Cloud Storage bucket behind it if the record names one
//!   ([`cache_bucket`]). With `--bucket-only`, the bucket alone, which
//!   the kernel reads and writes itself, for a machine whose disk is gone
//!   after the run (CI's).
//! - `.purebin_nix_prefetch`: the fetcher's store paths, put in the cache
//!   before boot ([`nix_prefetch`]).
//! - `kernel_arg!`: the names `name=value` arguments may use, given in
//!   fw_cfg ([`kernel_arg_names`]).

mod arch;
mod host_tree;
mod kernel_stream;
mod qmp;
mod remote_cache;
mod stop;
mod symbols;
mod user_bins;

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::slice::ChunksExact;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, io, process, str, thread, time};

use arch::{Arch, arch};
use kernel_stream::Event;

const TEST_TIMEOUT: Duration = Duration::from_secs(60);
/// For kernels that may reach the internet (`purebin_net::outbound!`),
/// since a download on the first run (e.g. Node, 60 MB) takes a while.
const TEST_TIMEOUT_ONLINE: Duration = Duration::from_secs(600);

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    // An unknown flag (a typo like `--acel`) would otherwise be ignored.
    if let Some(bad) = args.iter().find(|a| {
        a.starts_with("--")
            && !FLAGS.contains(&a.as_str())
            && !a.starts_with("--only=")
            && !a.starts_with("--arch=")
    }) {
        eprintln!(
            "unknown option `{bad}` (known: {}, --arch=..., --only=... for trace)",
            FLAGS.join(", ")
        );
        return ExitCode::from(2);
    }
    if let Some(name) = args.iter().find_map(|a| a.strip_prefix("--arch=")) {
        let Some(a) = Arch::parse(name) else {
            let known: Vec<&str> = Arch::ALL.iter().map(|a| a.name()).collect();
            eprintln!(
                "--arch={name}: no such architecture (known: {})",
                known.join(", ")
            );
            return ExitCode::from(2);
        };
        arch::choose(a);
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has("--accel") && has("--emulate") {
        eprintln!("--accel and --emulate: choose one");
        return ExitCode::from(2);
    }
    let rest: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with("--"))
        .collect();
    // `name=value` after the program: kernel arguments (`purebin_machine::kernel_arg!`).
    let (rest, kargs): (Vec<&str>, Vec<&str>) = rest.into_iter().partition(|a| !a.contains('='));
    if args.iter().any(|a| a.starts_with("--only=")) && rest.first() != Some(&"trace") {
        eprintln!("--only=... is for trace");
        return ExitCode::from(2);
    }
    if !kargs.is_empty() && !matches!(rest.first(), Some(&"run" | &"trace")) {
        eprintln!("kernel arguments (name=value) are for run and trace");
        return ExitCode::from(2);
    }
    // QEMU and gvproxy stop with xtask, whatever signal stops it.
    stop::install();
    let accel = if has("--emulate") { None } else { hypervisor() };
    if has("--accel") && accel.is_none() {
        eprintln!(
            "--accel: this host has no hypervisor QEMU can use (HVF, KVM) for {} kernels",
            arch().name()
        );
        return ExitCode::from(2);
    }
    let opts = Options {
        release: has("--release"),
        accel,
        only: args
            .iter()
            .find_map(|a| a.strip_prefix("--only="))
            .map(|l| l.split(',').map(str::to_string).collect()),
        kernel_args: kargs.iter().map(|a| a.to_string()).collect(),
        bucket_only: has("--bucket-only"),
    };
    let code = match rest.as_slice() {
        ["new", name, source] => new(name, Path::new(source)),
        ["run", name] => run(name, false, &opts),
        ["trace", name] => run(name, true, &opts),
        ["test", names @ ..] => test(names, &opts),
        _ => {
            let flags = "[--arch=aarch64|x86_64] [--release] [--accel|--emulate] [--bucket-only]";
            eprintln!(
                "usage: cargo xtask new <program> <source.rs>\n       \
                 cargo xtask run <program|path> [name=value...] {flags}\n       \
                 cargo xtask trace <program|path> [name=value...] {flags} [--only=futex,clone,...]\n       \
                 cargo xtask test [program...] {flags}"
            );
            ExitCode::from(2)
        }
    };
    remote_cache::stop();
    code
}

/// The flags that choose how to build and run a kernel, never what it does
/// (the `purebin-machine` crate docs, "Code, not configuration"). All take
/// `--arch=` too (`arch.rs`); `trace` also takes `--only=`.
const FLAGS: [&str; 4] = ["--release", "--accel", "--emulate", "--bucket-only"];

/// The command line's choices: [`FLAGS`] and kernel arguments.
struct Options {
    release: bool,
    /// Use the host hypervisor instead of CPU emulation: where there is
    /// one, unless `--emulate`; always with `--accel`.
    /// The hypervisor QEMU uses (`-accel`), or none: emulation.
    accel: Option<&'static str>,
    /// `trace --only=a,b`: the syscalls whose trace lines are shown.
    only: Option<Vec<String>>,
    /// `name=value` arguments for the kernel (`purebin_machine::kernel_arg!`),
    /// from `run` and `trace`.
    kernel_args: Vec<String>,
    /// `--bucket-only`: the action cache is its bucket alone, with no
    /// bazel-remote on the host (`remote_cache::Route`).
    bucket_only: bool,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// A kernel's crate: `programs/<name>/`, or a workspace elsewhere.
struct Program {
    /// The package's name, also its kernel's file name.
    name: String,
    dir: PathBuf,
    /// The workspace's manifest, for a crate outside `programs/`.
    manifest: Option<PathBuf>,
}

impl Program {
    /// `arg` is a program's name, or a path with a `/` to a crate outside
    /// `programs/`.
    fn find(arg: &str) -> Result<Program, String> {
        if !arg.contains('/') {
            return Ok(Program {
                name: arg.to_string(),
                dir: root().join("programs").join(arg),
                manifest: None,
            });
        }
        let dir = Path::new(arg)
            .canonicalize()
            .map_err(|e| format!("{arg}: {e}"))?;
        let manifest = dir.join("Cargo.toml");
        let toml =
            fs::read_to_string(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
        // The first `name = "..."` is [package]'s, which by convention
        // comes first.
        let name = toml
            .lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("name")?
                    .trim_start()
                    .strip_prefix('=')?
                    .trim()
                    .strip_prefix('"')?
                    .split('"')
                    .next()
                    .map(str::to_string)
            })
            .ok_or_else(|| format!("{}: no package name", manifest.display()))?;
        Ok(Program {
            name,
            dir,
            manifest: Some(manifest),
        })
    }

    /// Its workspace's root, which its sources' `file!()` paths are
    /// relative to.
    fn source_root(&self) -> PathBuf {
        if self.manifest.is_some() {
            self.dir.clone()
        } else {
            root()
        }
    }
}

/// Builds a program kernel and returns the path to its ELF.
fn build(program: &Program, trace: bool, opts: &Options) -> Result<PathBuf, String> {
    let name = &program.name;
    user_bins::check_embedded(&program.dir.join("src"))?;
    let mut cmd = Command::new(env::var("CARGO").unwrap_or("cargo".into()));
    // From purebin's root, whatever the workspace, for its
    // `.cargo/config.toml` (the software SHA-256) and
    // toolchain.
    // The package by its manifest, not by name (`--package`): a program
    // may be named as a dependency is (`programs/spin`, the `spin` crate).
    cmd.current_dir(root())
        .args([
            "build",
            "--quiet",
            "--target",
            arch().kernel_target(),
            "--manifest-path",
        ])
        .arg(program.dir.join("Cargo.toml"));
    if program.manifest.is_some() {
        cmd.arg("--target-dir").arg(root().join("target"));
    }
    if opts.release {
        cmd.arg("--release");
    }
    if trace {
        cmd.args(["--features", "purebin-machine/trace"]);
    }
    let ok = cmd.status().map_err(|e| e.to_string())?.success();
    if !ok {
        return Err(format!("build of `{name}` failed"));
    }
    Ok(kernel_path(program, opts))
}

/// Where `build` puts a program's kernel.
fn kernel_path(program: &Program, opts: &Options) -> PathBuf {
    let profile = if opts.release { "release" } else { "debug" };
    root()
        .join("target")
        .join(arch().kernel_target())
        .join(profile)
        .join(&program.name)
}

/// The host's cores, each a core of the kernel's.
fn host_cores() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get())
}

/// The host's hypervisor, as QEMU's `-accel` names it, for kernels of the
/// host's architecture: HVF on macOS on Apple Silicon with the Hypervisor
/// framework available (`sysctl kern.hv_support`), KVM on Linux where
/// `/dev/kvm` opens.
fn hypervisor() -> Option<&'static str> {
    if arch() != Arch::host() {
        None
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Command::new("sysctl")
            .args(["-n", "kern.hv_support"])
            .output()
            .is_ok_and(|o| o.stdout.trim_ascii() == b"1")
            .then_some("hvf")
    } else if cfg!(target_os = "linux") {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .is_ok()
            .then_some("kvm")
    } else {
        None
    }
}

/// A path as a QEMU option value, which escapes a comma by doubling it.
fn qemu_path(path: &Path) -> String {
    path.display().to_string().replace(',', ",,")
}

/// QEMU's `virt` for AArch64 (`purebin_machine::arch`'s aarch64 module):
/// GICv3, PSCI, a second UART (the kernel's stderr), every host core.
fn aarch64_machine(opts: &Options) -> Command {
    let mut cmd = Command::new("qemu-system-aarch64");
    if let Some(accel) = opts.accel {
        cmd.args(["-accel", accel, "-cpu", "host"]);
    } else {
        cmd.args(["-cpu", "cortex-a72"]);
    }
    // The first UART on stdout, the second on stderr.
    cmd.args(["-serial", "stdio", "-serial", "file:/dev/stderr"]);
    // GICv3 in both modes; emulated, QEMU would pick v2
    // (`purebin_machine::irq`).
    // RAM: purebin_machine::mmu::RAM_SIZE. QEMU touches only the pages the
    // kernel uses, but Linux refuses to reserve more than RAM and swap
    // (heuristic overcommit) on a smaller host, so there it's mapped
    // without a reservation (MAP_NORESERVE; Linux-only in QEMU).
    if cfg!(target_os = "linux") {
        cmd.args([
            "-object",
            "memory-backend-ram,id=ram,size=24G,reserve=off",
            "-machine",
            "virt,gic-version=3,memory-backend=ram",
            "-m",
            "24G",
        ]);
    } else {
        cmd.args(["-machine", "virt,gic-version=3", "-m", "24G"]);
    }
    // Every core the host has: the kernel uses them all (`purebin_machine::cores`).
    cmd.args(["-smp", &host_cores().to_string()]);
    cmd
}

/// QEMU's `microvm` (`purebin_machine::arch`'s x86_64 module): PVH boot
/// of the kernel's ELF, the local and I/O APICs (one I/O APIC: 8 virtio
/// transports), the PIT and the RTC, a second UART at port 0x2f8 (the
/// kernel's stderr), and `isa-debug-exit` at port 0xf4 (power off). RAM:
/// the kernel's 24 GiB from 4 GiB (`mmu::RAM_SIZE`), with what the machine
/// puts below 4 GiB on top. The host's cores, as on AArch64.
fn x86_64_machine(opts: &Options) -> Command {
    let mut cmd = Command::new("qemu-system-x86_64");
    if let Some(accel) = opts.accel {
        cmd.args(["-accel", accel, "-cpu", "host"]);
    } else {
        cmd.args(["-cpu", "max"]);
    }
    let machine = "microvm,pit=on,pic=off,rtc=on,ioapic2=off,acpi=off";
    if cfg!(target_os = "linux") {
        cmd.args([
            "-object",
            "memory-backend-ram,id=ram,size=28G,reserve=off",
            "-machine",
            &format!("{machine},memory-backend=ram"),
        ]);
    } else {
        cmd.args(["-machine", machine]);
    }
    cmd.args([
        "-m",
        "28G",
        "-smp",
        &host_cores().to_string(),
        "-serial",
        "stdio",
    ])
    .args(["-chardev", "file,id=kernel-log,path=/dev/stderr"])
    .args([
        "-device",
        "isa-serial,chardev=kernel-log,iobase=0x2f8,irq=3",
    ])
    .args(["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"]);
    cmd
}

/// The QEMU command: the first UART on stdout (program output), the second
/// on stderr (kernel log, program stderr, file announcements, and the exit
/// marker).
fn qemu(
    records: &Records,
    cache_dir: &Path,
    fresh: bool,
    tmp: &Path,
    opts: &Options,
) -> Result<(Command, (Option<Gvproxy>, Option<host_tree::Watched>)), String> {
    let kernel = &records.path;
    let mut cmd = match arch() {
        Arch::Aarch64 => aarch64_machine(opts),
        Arch::X86_64 => x86_64_machine(opts),
    };
    cmd.args(["-display", "none", "-monitor", "none"])
        .arg("-kernel")
        .arg(kernel);
    // The seed of the kernel's randomness, new each boot
    // (`purebin_machine::random`).
    let mut seed = [0u8; 32];
    Read::read_exact(
        &mut File::open("/dev/urandom").map_err(|e| e.to_string())?,
        &mut seed,
    )
    .map_err(|e| format!("/dev/urandom: {e}"))?;
    let hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
    cmd.arg("-fw_cfg")
        .arg(format!("name=opt/purebin/seed,string={hex}"));
    let declared = kernel_arg_names(records);
    let given = &opts.kernel_args;
    for a in given {
        let name = &a[..a.find('=').unwrap()];
        if !declared.iter().any(|d| d == name) {
            let known = if declared.is_empty() {
                "none".into()
            } else {
                declared.join(", ")
            };
            return Err(format!(
                "the kernel has no argument `{name}` (it declares: {known})"
            ));
        }
        if a.contains('\n') {
            return Err(format!("kernel argument `{name}`: no newlines"));
        }
    }
    if !given.is_empty() {
        // The kernel reads them from fw_cfg (`purebin_machine::kernel_args`).
        let file = tmp.join("args");
        fs::write(
            &file,
            given.iter().map(|a| format!("{a}\n")).collect::<String>(),
        )
        .map_err(|e| format!("{}: {e}", file.display()))?;
        cmd.arg("-fw_cfg")
            .arg(format!("name=opt/purebin/args,file={}", qemu_path(&file)));
        eprintln!("[xtask] kernel arguments: {}", given.join(" "));
    }
    let shares = host_dirs(records)?;
    let ports = host_ports(records);
    let outbound = outbound_hosts(records);
    let cache = uses_cache(records, cache_dir, tmp, &mut cmd, fresh)?;
    if !shares.is_empty() || !ports.is_empty() || !outbound.is_empty() || cache {
        // virtio devices use the modern interface (`purebin_machine::virtio`).
        cmd.args(["-global", "virtio-mmio.force-legacy=false"]);
    }
    let route = if records.has(".purebin_host_cache") {
        Some(remote_cache::route(
            cache_dir,
            cache_bucket(records)?.as_deref(),
            opts.bucket_only,
        )?)
    } else {
        None
    };
    let gvproxy = if outbound.is_empty() && route.is_none() && ports.is_empty() {
        None
    } else {
        // gvproxy's network, for the outbound destinations a kernel declares
        // (`purebin_net::outbound!`); the kernel lets programs connect only
        // there. What comes in is what gvproxy forwards: the declared ports
        // (`purebin_net::host_port!`), from the host's 127.0.0.1. The action cache
        // (`purebin_cache::host_cache!`) is on the Mac, at gvproxy's
        // 10.0.2.100 (the Mac's 127.0.0.1) and bazel-remote's port, which
        // the kernel reads from fw_cfg (`opt/purebin/remote-cache`); or in
        // its bucket, with xtask's access tokens at that address
        // (`opt/purebin/gcs-tokens`).
        if !outbound.is_empty() {
            eprintln!("[xtask] the kernel may connect to: {}", outbound.join(", "));
        }
        let g = Gvproxy::start(tmp)?;
        for p in &ports {
            g.expose(p.port)?;
            let what = if p.name.is_empty() {
                format!("port {}", p.port)
            } else {
                format!("{} (port {})", p.name, p.port)
            };
            // 127.0.0.1, not localhost: that may be ::1, where another
            // program may have the port (macOS's AirPlay has 7000).
            eprintln!("[xtask] {what} → http://127.0.0.1:{}/", p.port);
        }
        cmd.arg("-netdev").arg(format!(
            "stream,id=net0,server=off,addr.type=unix,addr.path={}",
            qemu_path(&g.socket)
        ));
        if let Some(r) = route {
            let (name, port) = r.fw_cfg();
            let file = tmp.join("cache-route");
            fs::write(&file, port.to_string()).map_err(|e| format!("{}: {e}", file.display()))?;
            cmd.arg("-fw_cfg")
                .arg(format!("name={name},file={}", qemu_path(&file)));
        }
        cmd.args(["-device", "virtio-net-device,netdev=net0"]);
        Some(g)
    };
    // Their trees, listings and files, served on a console port
    // (`host_tree`).
    let watched = if shares.is_empty() {
        None
    } else {
        let (watched, socket) = host_tree::start(&shares, cache_dir, tmp)?;
        cmd.arg("-chardev")
            .arg(format!("socket,id=pbhost,path={}", qemu_path(&socket)));
        cmd.args([
            "-device",
            "virtio-serial-device",
            "-device",
            "virtconsole,chardev=pbhost",
        ]);
        Some(watched)
    };
    Ok((cmd, (gvproxy, watched)))
}

/// gvproxy (gvisor-tap-vsock's, as Podman runs it) for one boot: a
/// network stack in a process on the Mac that turns the kernel's
/// connections into the Mac's own, with its routes, VPNs and resolver. The
/// kernel is `10.0.2.15`, the gateway and DNS `10.0.2.2` (`purebin-net`'s
/// `host.rs`), and the Mac's 127.0.0.1 `10.0.2.100`, the remote cache's
/// address. QEMU's card reaches it over a stream socket. Stopped on drop.
struct Gvproxy {
    process: Child,
    /// The socket QEMU connects to.
    socket: PathBuf,
    /// gvproxy's HTTP API, for the forwarded ports.
    api: PathBuf,
}

impl Gvproxy {
    fn start(tmp: &Path) -> Result<Gvproxy, String> {
        let bin = gvproxy().ok_or("the kernel connects out, uses the action cache or has ports reachable from the host, which needs gvproxy: brew install podman (it comes with Podman); on Linux, Fedora's gvisor-tap-vsock or gvisor-tap-vsock's release binary (0.9.1 works; Debian 13's 0.8.1 is too old)")?;
        let socket = tmp.join("gvproxy.sock");
        let api = tmp.join("gvproxy-api.sock");
        if api.as_os_str().len() > 100 {
            return Err(format!(
                "{}: too long for a socket path (the temp dir is too deep)",
                api.display()
            ));
        }
        let log = tmp.join("gvproxy.log");
        let log_file = File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let mut process = Command::new(&bin)
            .args([
                "-subnet",
                "10.0.2.0/24",
                "-gatewayIP",
                "10.0.2.2",
                "-deviceIP",
                "10.0.2.15",
                "-hostIP",
                "10.0.2.100",
            ])
            .args(["-ssh-port", "-1"]) // no port on the Mac forwarded to the kernel's SSH
            .arg("-listen")
            .arg(format!("unix://{}", api.display()))
            .arg("-listen-qemu")
            .arg(format!("unix://{}", socket.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log_file)
            .spawn()
            .map_err(|e| format!("{}: {e}", bin.display()))?;
        stop::child(process.id());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() || !api.exists() {
            if process.try_wait().ok().flatten().is_some() || Instant::now() > deadline {
                let _ = process.kill();
                let _ = process.wait();
                stop::forget_child(process.id());
                let err = fs::read_to_string(&log).unwrap_or_default();
                return Err(format!("gvproxy didn't start: {}", err.trim()));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(Gvproxy {
            process,
            socket,
            api,
        })
    }

    /// Forwards `port` on the host's 127.0.0.1 to the kernel's, through
    /// gvproxy's API (`POST /services/forwarder/expose`).
    fn expose(&self, port: u16) -> Result<(), String> {
        let body = format!(
            r#"{{"local":"127.0.0.1:{port}","remote":"10.0.2.15:{port}","protocol":"tcp"}}"#
        );
        let mut conn =
            UnixStream::connect(&self.api).map_err(|e| format!("{}: {e}", self.api.display()))?;
        write!(
            conn,
            "POST /services/forwarder/expose HTTP/1.0\r\nHost: gvproxy\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .map_err(|e| format!("gvproxy's API: {e}"))?;
        let mut answer = String::new();
        conn.read_to_string(&mut answer)
            .map_err(|e| format!("gvproxy's API: {e}"))?;
        let ok = answer
            .lines()
            .next()
            .is_some_and(|l| l.split(' ').nth(1) == Some("200"));
        if ok {
            return Ok(());
        }
        let why = answer.split("\r\n\r\n").nth(1).unwrap_or(&answer).trim();
        Err(format!(
            "port {port} on the host: {why} (another process has it?)"
        ))
    }
}

impl Drop for Gvproxy {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        stop::forget_child(self.process.id());
    }
}

/// gvproxy, if installed: Podman's, else one on the `PATH`. Homebrew puts
/// Podman's in libexec, Podman's installer in `/opt/podman`; on Linux it's
/// in libexec (Fedora's `gvisor-tap-vsock`) or lib (Debian's
/// `gvproxy`).
fn gvproxy() -> Option<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    [
        "/opt/homebrew/opt/podman/libexec/podman/gvproxy",
        "/usr/local/opt/podman/libexec/podman/gvproxy",
        "/opt/podman/bin/gvproxy",
        "/usr/libexec/podman/gvproxy",
        "/usr/lib/podman/gvproxy",
    ]
    .iter()
    .map(PathBuf::from)
    .chain(env::split_paths(&path).map(|d| d.join("gvproxy")))
    .find(|p| p.exists())
}

/// The declarations a kernel image holds for xtask (`host_dir!`,
/// `outbound!`, ...): fixed-size records in `.purebin_*` sections, one
/// section per kind (`crates/purebin-machine/linker-<arch>.ld`). Read once per
/// kernel.
struct Records {
    /// The kernel's file.
    path: PathBuf,
    /// Where the kernel's `file!()` paths are relative to.
    source_root: PathBuf,
    /// The image, read once for every check of it. Its hash is the
    /// kernel's identity.
    elf: Vec<u8>,
    sections: BTreeMap<String, Vec<u8>>,
}

impl Records {
    fn read(kernel: &Path, source_root: PathBuf) -> Result<Records, String> {
        use object::{Object, ObjectSection};
        let elf = fs::read(kernel).map_err(|e| format!("{}: {e}", kernel.display()))?;
        let mut sections = BTreeMap::new();
        let file = object::File::parse(&*elf).map_err(|e| format!("{}: {e}", kernel.display()))?;
        for section in file.sections() {
            let Ok(name) = section.name() else { continue };
            if name.starts_with(".purebin_") {
                let data = section
                    .data()
                    .map_err(|e| format!("{}: {name}: {e}", kernel.display()))?;
                sections.insert(name.to_string(), data.to_vec());
            }
        }
        Ok(Records {
            path: kernel.to_path_buf(),
            source_root,
            elf,
            sections,
        })
    }

    /// True if the kernel declares any record of section `name`.
    fn has(&self, name: &str) -> bool {
        self.sections.contains_key(name)
    }

    /// The records of section `name`, each `size` bytes.
    fn of(&self, name: &str, size: usize) -> ChunksExact<'_, u8> {
        self.sections
            .get(name)
            .map_or(&[][..], Vec::as_slice)
            .chunks_exact(size)
    }
}

/// A NUL-padded string field of a record.
fn field(b: &[u8]) -> String {
    String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]).into_owned()
}

/// The Google Cloud Storage bucket behind a kernel's action cache
/// (`purebin_cache::host_cache!(gcs: "bucket")`), if it names one. Its
/// `.purebin_host_cache` records are a 64-byte NUL-padded bucket name,
/// empty for none; a kernel names at most one.
fn cache_bucket(records: &Records) -> Result<Option<String>, String> {
    let mut buckets: Vec<String> = records
        .of(".purebin_host_cache", 64)
        .map(field)
        .filter(|b| !b.is_empty())
        .collect();
    buckets.sort();
    buckets.dedup();
    match &buckets[..] {
        [] => Ok(None),
        [one] => Ok(Some(one.clone())),
        _ => Err(format!(
            "the kernel names several cache buckets: {}",
            buckets.join(", ")
        )),
    }
}

/// If the kernel uses the action cache (`purebin_cache::host_cache!`),
/// makes `cache_dir` and gives the kernel its identity through fw_cfg
/// (`opt/purebin/identity`). True if it uses the cache.
///
/// The identity is the SHA-256 of the kernel image, which holds everything
/// a run doesn't track as a read. Its file is in `tmp`, per QEMU process,
/// so boots of one kernel at once don't share it. With `fresh`, for a
/// test, the identity is this boot's alone: the image's hash with a nonce.
/// No record of an earlier boot is under it, since a test's output mustn't
/// depend on earlier runs, while what isn't filed under the identity
/// (blobs, fetchers' records, labelled tools' records) is shared.
fn uses_cache(
    records: &Records,
    cache_dir: &Path,
    tmp: &Path,
    cmd: &mut Command,
    fresh: bool,
) -> Result<bool, String> {
    use sha2::{Digest, Sha256};
    if !records.has(".purebin_host_cache") {
        return Ok(false);
    }
    let mut hash = Sha256::new();
    hash.update(&records.elf);
    if fresh {
        let now = SystemTime::now()
            .duration_since(time::UNIX_EPOCH)
            .unwrap_or_default();
        hash.update(format!("\0test {} {}", now.as_nanos(), temp_name()).as_bytes());
    }
    let identity = hex(&hash.finalize());
    fs::create_dir_all(cache_dir).map_err(|e| format!("{}: {e}", cache_dir.display()))?;
    let file = tmp.join("identity");
    fs::write(&file, format!("{identity}\n")).map_err(|e| format!("{}: {e}", file.display()))?;
    cmd.arg("-fw_cfg").arg(format!(
        "name=opt/purebin/identity,file={}",
        qemu_path(&file)
    ));
    Ok(true)
}

/// A port a kernel makes reachable from the host (`purebin_net::host_port!`).
struct HostPort {
    /// The port in the kernel.
    port: u16,
    /// What it is (`dashboard`), for the line xtask prints.
    name: String,
}

/// The ports a kernel forwards from the host, without duplicates. They're
/// 32-byte records in its `.purebin_host_ports` section: the port (`u16`),
/// 2 bytes of padding, a NUL-padded name.
fn host_ports(records: &Records) -> Vec<HostPort> {
    let mut ports: Vec<HostPort> = records
        .of(".purebin_host_ports", 32)
        .map(|r| HostPort {
            port: u16::from_le_bytes([r[0], r[1]]),
            name: field(&r[4..]),
        })
        .collect();
    ports.sort_by_key(|p| p.port);
    ports.dedup_by_key(|p| p.port);
    ports
}

/// The kernel arguments a kernel declares (`purebin_machine::kernel_arg!`):
/// 32-byte names in its `.purebin_kernel_args` section.
fn kernel_arg_names(records: &Records) -> Vec<String> {
    let mut names: Vec<String> = records.of(".purebin_kernel_args", 32).map(field).collect();
    names.sort();
    names.dedup();
    names
}

/// The outbound destinations a kernel declares (`purebin_net::outbound!`),
/// as `host:port`. Its `.purebin_outbound` records are a 64-byte host name,
/// a 2-byte port and 6 bytes of padding.
fn outbound_hosts(records: &Records) -> Vec<String> {
    let mut hosts: Vec<String> = records
        .of(".purebin_outbound", 72)
        .map(|r| format!("{}:{}", field(&r[..64]), u16::from_le_bytes([r[64], r[65]])))
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// The host directories a kernel declares (`purebin_host::host_dir!`), each
/// resolved (it must exist) with its tag, without duplicates.
///
/// Its `.purebin_host_dirs` records hold, in order: the declaring source
/// file (`file!()`, 256 bytes); the path relative to its directory (256
/// bytes); a tag (32 bytes); the command listing the files (512
/// bytes, arguments each ended by NUL, empty for all files); the prefix of
/// paths given to it (32 bytes); the patterns of paths whose change lists
/// all again (256 bytes, each ended by NUL).
fn host_dirs(records: &Records) -> Result<Vec<host_tree::Dir>, String> {
    let mut dirs: Vec<host_tree::Dir> = Vec::new();
    for rec in records.of(".purebin_host_dirs", 1344) {
        let (file, path, tag) = (
            field(&rec[..256]),
            field(&rec[256..512]),
            field(&rec[512..544]),
        );
        // `file!()` is relative to the workspace root.
        let base = &records.source_root;
        let dir = base.join(&file).parent().unwrap_or(base).join(&path);
        let dir = dir
            .canonicalize()
            .map_err(|e| format!("host_dir!(\"{path}\"): {}: {e}", dir.display()))?;
        if !dir.is_dir() {
            return Err(format!(
                "host_dir!(\"{path}\"): {} is not a directory",
                dir.display()
            ));
        }
        let parts = |b: &[u8]| -> Vec<Vec<u8>> {
            b.split(|&c| c == 0)
                .take_while(|p| !p.is_empty())
                .map(<[u8]>::to_vec)
                .collect()
        };
        let argv = parts(&rec[544..1056]);
        let lister = (!argv.is_empty()).then(|| host_tree::Lister {
            argv: argv
                .into_iter()
                .map(|a| String::from_utf8_lossy(&a).into_owned())
                .collect(),
            path_prefix: field(&rec[1056..1088]).into_bytes(),
            relist: parts(&rec[1088..1344]),
        });
        if !dirs.iter().any(|d| d.tag == tag) {
            dirs.push(host_tree::Dir {
                path: dir,
                tag,
                lister,
            });
        }
    }
    Ok(dirs)
}

/// If `line` is a syscall trace line (`[kernel] [t2] futex#98(...) blocks`,
/// `[kernel] futex woken = 0x0`, with several programs
/// `[kernel] [wc] [t2] read#63(...)`), the syscall's name.
fn traced_syscall(line: &str) -> Option<&str> {
    let mut rest = line.strip_prefix("[kernel] ")?;
    // Up to two bracketed labels: the program, then the thread (`[t2]`).
    for _ in 0..2 {
        if let Some(r) = rest.strip_prefix('[') {
            rest = r.split_once("] ")?.1;
        }
    }
    let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))?;
    let (name, after) = rest.split_at(end);
    let is_call = after.starts_with('#') && after[1..].starts_with(|c: char| c.is_ascii_digit());
    let is_resume = [" woken", " timed out"]
        .iter()
        .any(|w| after.starts_with(w));
    (!name.is_empty() && (is_call || is_resume)).then_some(name)
}

fn run(arg: &str, trace: bool, opts: &Options) -> ExitCode {
    let program = match Program::find(arg) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let name = program.name.as_str();
    // The host directories the last build declared: hashed while the
    // kernel is built (`host_tree::start` takes them if it still does).
    if let Ok(last) = Records::read(&kernel_path(&program, opts), program.source_root())
        && let Ok(shares) = host_dirs(&last)
        && !shares.is_empty()
    {
        host_tree::begin(shares, &root().join("target").join("purebin-cache"));
    }
    user_bins::build_for(std::slice::from_ref(&program.dir));
    let kernel =
        match build(&program, trace, opts).and_then(|k| Records::read(&k, program.source_root())) {
            Ok(k) => k,
            Err(e) => return fail(&e),
        };
    // The same check as `test`, for kernels that aren't tests.
    match check_no_fp(&kernel) {
        Ok(Some(problem)) => eprintln!("[xtask] warning: {problem}"),
        Ok(None) => {}
        Err(e) => eprintln!("[xtask] {e}"),
    }
    let symbols = symbols::Symbols::new(&kernel.elf, &program.dir);
    // Forward the kernel log, adding function names to addresses.
    let boot = boot(&kernel, None, opts, |text| {
        // `trace --only=...`: drop trace lines of other syscalls.
        if let (Some(only), Some(call)) = (&opts.only, traced_syscall(&text))
            && !only.iter().any(|o| o == call)
        {
            return;
        }
        eprintln!("{}", symbols.annotate(&text));
    });
    let boot = match boot {
        Ok(b) => b,
        Err(e) => return fail(&e),
    };
    if let Some(e) = &boot.export_error {
        eprintln!("[xtask] {e}");
    }
    for line in save_exports(name, &boot.exports) {
        eprintln!("[xtask] {line}");
    }
    match boot.exit_code {
        Some(code) => ExitCode::from(code as u8),
        None => fail(&format!(
            "QEMU ended without an exit code from the kernel ({:?})",
            boot.status
        )),
    }
}

/// What happened when a kernel ran in QEMU.
struct Boot {
    /// From the kernel's exit marker.
    exit_code: Option<i32>,
    exports: Exports,
    /// Why exported files couldn't be copied out, if they couldn't.
    export_error: Option<String>,
    /// QEMU's stdout, when captured.
    stdout: Vec<u8>,
    /// QEMU's exit status; `None` if it was killed on timeout.
    status: Option<ExitStatus>,
}

/// A directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

/// A name for a temporary file next to its final one (`.xtask-<pid>-<n>`):
/// unique also between tests running at once in this process.
pub(crate) fn temp_name() -> String {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    format!(
        ".xtask-{}-{}",
        process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    )
}

impl TempDir {
    fn new() -> Result<TempDir, String> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("purebin-{}-{n}", process::id()));
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        stop::dir(dir.clone());
        Ok(TempDir(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        stop::forget_dir(&self.0);
    }
}

/// Boots `kernel` in QEMU and waits for it to end. Kernel log lines go to
/// `on_line`. A test, killed after `test`, has its stdout captured and an
/// identity of its own (`uses_cache`). Otherwise stdout is inherited and
/// QEMU runs until the kernel exits.
///
/// For exported files, the kernel announces where each one is in guest
/// memory, writes its exit marker and waits. We then copy the bytes out
/// over QMP (`pmemsave`) and quit QEMU (`purebin_machine::console::FILE_MARKER`).
fn boot(
    records: &Records,
    test: Option<Duration>,
    opts: &Options,
    mut on_line: impl FnMut(String),
) -> Result<Boot, String> {
    let tmp = TempDir::new()?;
    let socket = tmp.0.join("qmp.sock");
    // The project's action cache, also for a test, which has an identity
    // of its own (`uses_cache`).
    let cache_dir = root().join("target").join("purebin-cache");
    nix_prefetch(records, &cache_dir, opts)?;
    let (mut cmd, _networks) = qemu(records, &cache_dir, test.is_some(), &tmp.0, opts)?;
    cmd.arg("-qmp")
        .arg(format!("unix:{},server=on,wait=off", socket.display()));
    cmd.stderr(Stdio::piped());
    if test.is_some() {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start QEMU: {e}"))?;
    stop::child(child.id());

    // Drain stdout on a thread so QEMU never blocks on a full pipe.
    let out_thread = child.stdout.take().map(|mut out| {
        thread::spawn(move || {
            let mut b = Vec::new();
            let _ = out.read_to_end(&mut b);
            b
        })
    });

    // A watchdog thread kills QEMU on timeout.
    let pid = child.id();
    let kill = move || {
        let _ = Command::new("kill").arg(pid.to_string()).status();
    };
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let watchdog = test.map(|t| {
        thread::spawn(move || {
            let timed_out = matches!(done_rx.recv_timeout(t), Err(RecvTimeoutError::Timeout));
            if timed_out {
                kill();
            }
            timed_out
        })
    });

    let mut announced = Vec::new();
    let mut exit_code = None;
    let mut exports = Exports::new();
    let mut export_error = None;
    kernel_stream::read(
        BufReader::new(child.stderr.take().unwrap()),
        |event| match event {
            Event::Line(text) => on_line(text),
            Event::File { path, region } => announced.push((path, region)),
            Event::Exit(code) => {
                exit_code = Some(code);
                // The kernel waits for us if it announced files.
                if !announced.is_empty() {
                    match fetch_exports(&socket, &tmp.0, &announced) {
                        Ok(e) => exports = e,
                        Err(e) => {
                            export_error = Some(format!("could not copy exported files: {e}"));
                            kill();
                        }
                    }
                }
            }
        },
    );
    let status = child.wait();
    stop::forget_child(child.id());
    let status = status.map_err(|e| e.to_string())?;
    let _ = done_tx.send(());
    let timed_out = watchdog.is_some_and(|w| w.join().unwrap_or(false));
    Ok(Boot {
        exit_code,
        exports,
        export_error,
        stdout: out_thread
            .map(|t| t.join().unwrap_or_default())
            .unwrap_or_default(),
        status: (!timed_out).then_some(status),
    })
}

/// Puts the closures of the store paths a kernel needs before it boots into
/// the remote cache. Those are its fetcher's own, which it can't fetch,
/// named by `.purebin_nix_prefetch` records of 128-byte store paths.
///
/// Each store path's narinfo and compressed NAR come from cache.nixos.org,
/// following the narinfos' references, and go under the names the
/// kernel's downloads look up. They're kept in `cache`'s `prefetch` too:
/// what's there already isn't fetched again, nor is a NAR the kernel has
/// unpacked into the remote cache. They're fetched with the host's curl
/// and not checked here; the kernel checks every signature and hash as
/// for what it fetches itself.
fn nix_prefetch(records: &Records, cache: &Path, opts: &Options) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    if !records.has(".purebin_nix_prefetch") {
        return Ok(());
    }
    let remote = remote_cache::route(cache, cache_bucket(records)?.as_deref(), opts.bucket_only)?;
    let store = cache.join("prefetch");
    let (cas, ac) = (store.join("cas"), store.join("ac"));
    for d in [&cas, &ac] {
        fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let fetch = |url: &str| -> Result<Vec<u8>, String> {
        let out = Command::new("curl")
            .args(["-fsSL", url])
            .output()
            .map_err(|e| format!("curl: {e}"))?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(format!(
                "curl {url}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    };
    let write = |path: PathBuf, data: &[u8]| -> Result<(), String> {
        let tmp = path.with_file_name(temp_name());
        fs::write(&tmp, data)
            .and_then(|_| fs::rename(&tmp, &path))
            .map_err(|e| format!("{}: {e}", path.display()))
    };
    let mut todo: Vec<String> = records
        .of(".purebin_nix_prefetch", 128)
        .map(|r| field(r).trim_start_matches("/nix/store/").to_string())
        .collect();
    let mut seen = HashSet::new();
    let mut fetched = 0;
    // The entries the kernel will look up.
    let mut entries: Vec<String> = Vec::new();
    // Each store path's base, NarHash, FileHash, its file's record and URL.
    let mut nars = Vec::new();
    while let Some(base) = todo.pop() {
        if base.len() < 33 || !seen.insert(base.clone()) {
            continue;
        }
        // The narinfo is a file the kernel checks by its signature, cached
        // under a record named from its URL
        // (`purebin_fetch::download::Hash::Checked`).
        let url = format!("https://cache.nixos.org/{}.narinfo", &base[..32]);
        let key = hex(&Sha256::digest(url.as_bytes()));
        let record = ac.join(hex(&Sha256::digest(
            format!("file\0checked\0{key}").as_bytes(),
        )));
        // A record names its blob and size (`blob <sha256> <size>`).
        let cached = fs::read_to_string(&record).ok().and_then(|r| {
            match r
                .strip_prefix("blob ")?
                .split_whitespace()
                .collect::<Vec<_>>()[..]
            {
                [blob, _size] => fs::read(cas.join(blob)).ok(),
                _ => None,
            }
        });
        let record_name = format!("ac/{}", record.file_name().unwrap().to_string_lossy());
        let narinfo = match cached {
            Some(n) => n,
            None => {
                let n = fetch(&url)?;
                let blob = hex(&Sha256::digest(&n));
                write(cas.join(&blob), &n)?;
                write(record, format!("blob {blob} {}\n", n.len()).as_bytes())?;
                fetched += 1;
                n
            }
        };
        entries.push(record_name);
        entries.push(format!("cas/{}", hex(&Sha256::digest(&narinfo))));
        let text = String::from_utf8_lossy(&narinfo);
        let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
        todo.extend(
            field("References:")
                .unwrap_or("")
                .split_whitespace()
                .map(String::from),
        );
        // The NAR is either compressed (FileHash), a download pinned by
        // SHA-256 with a record naming its blob, or already decompressed by
        // the kernel (NarHash), the blob itself.
        let hash = |f: &str| {
            field(f)
                .and_then(|h| h.strip_prefix("sha256:"))
                .and_then(nix_base32)
                .map(|h| hex(&h))
        };
        let (Some(file), Some(nar), Some(nar_url)) =
            (hash("FileHash:"), hash("NarHash:"), field("URL:"))
        else {
            return Err(format!("{url}: no FileHash, NarHash or URL"));
        };
        let file_record = ac.join(hex(&Sha256::digest(
            format!("file\0sha256\0{file}").as_bytes(),
        )));
        nars.push((base, nar, file, file_record, nar_url.to_string()));
    }
    // The remote cache is asked about every store path at once: each
    // question to a bucket is a request to it.
    let unpacked = at_once(&nars, |(_, nar, ..)| remote.has(&format!("cas/{nar}")));
    for ((base, _, file, file_record, nar_url), unpacked) in nars.into_iter().zip(unpacked) {
        if unpacked? {
            continue;
        }
        if !(file_record.exists() && cas.join(&file).exists()) {
            eprintln!("[xtask] fetching /nix/store/{base} for the kernel's cache");
            let data = fetch(&format!("https://cache.nixos.org/{nar_url}"))?;
            write(cas.join(&file), &data)?;
            write(
                file_record,
                format!("blob {file} {}\n", data.len()).as_bytes(),
            )?;
            fetched += 1;
        }
        entries.push(format!(
            "ac/{}",
            hex(&Sha256::digest(format!("file\0sha256\0{file}").as_bytes()))
        ));
        entries.push(format!("cas/{file}"));
    }
    for put in at_once(&entries, |e| {
        let data = fs::read(store.join(e)).map_err(|err| format!("{e}: {err}"))?;
        remote.put(e, &data)
    }) {
        put?;
    }
    if fetched > 0 {
        eprintln!(
            "[xtask] fetched {fetched} files of {} store paths for the kernel's cache",
            seen.len()
        );
    }
    Ok(())
}

/// `f` of each of `items`, up to 16 at once, in their order.
fn at_once<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<R>>> = Mutex::new(items.iter().map(|_| None).collect());
    thread::scope(|s| {
        for _ in 0..16.min(items.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let r = f(item);
                    out.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    out.into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect()
}

/// A SHA-256 in Nix's base32 (52 characters, its own alphabet and order).
fn nix_base32(s: &str) -> Option<[u8; 32]> {
    const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
    if s.len() != 52 {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, c) in s.bytes().enumerate() {
        let d = ALPHABET.iter().position(|&a| a == c)? as u16;
        let n = s.len() - idx - 1;
        let (i, j) = (n * 5 / 8, n * 5 % 8);
        out[i] |= (d << j) as u8;
        if i + 1 < out.len() {
            out[i + 1] |= (d >> (8 - j)) as u8;
        }
    }
    Some(out)
}

/// Copies announced files out of guest memory, then quits QEMU.
fn fetch_exports(
    socket: &Path,
    tmp: &Path,
    announced: &[(String, Option<kernel_stream::Region>)],
) -> Result<Exports, String> {
    let mut qmp = qmp::Qmp::connect(socket)?;
    let mut exports = Exports::new();
    for (i, (path, region)) in announced.iter().enumerate() {
        let data = match region {
            None => None,
            Some(r) if r.len == 0 => Some(Vec::new()),
            Some(r) => {
                let file = tmp.join(format!("export-{i}"));
                qmp.pmemsave(r.addr, r.len, &file)?;
                Some(fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?)
            }
        };
        exports.insert(path.clone(), data);
    }
    qmp.quit();
    Ok(exports)
}

/// Exported files by guest path. `None` if the file didn't exist at exit.
type Exports = BTreeMap<String, Option<Vec<u8>>>;

/// Where `run`/`test` save the files a program exported.
fn exports_dir(name: &str) -> PathBuf {
    root().join("target").join("purebin-files").join(name)
}

/// Saves exported files under `target/purebin-files/<name>/`, replacing the
/// previous run's, and returns one line per file saying what happened.
fn save_exports(name: &str, exports: &Exports) -> Vec<String> {
    let dir = exports_dir(name);
    let _ = fs::remove_dir_all(&dir);
    let mut lines = Vec::new();
    for (path, data) in exports {
        let Some(data) = data else {
            lines.push(format!(
                "exported {path}: the file didn't exist when the program ended"
            ));
            continue;
        };
        let dest = dir.join(path.trim_start_matches('/'));
        let saved = dest
            .parent()
            .map(fs::create_dir_all)
            .unwrap_or(Ok(()))
            .and_then(|_| fs::write(&dest, data));
        match saved {
            Ok(()) => lines.push(format!(
                "exported {path} ({} bytes) -> {}",
                data.len(),
                relative(&dest)
            )),
            Err(e) => lines.push(format!("exported {path}: could not save: {e}")),
        }
    }
    lines
}

/// Bytes as lowercase hex.
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `path` relative to the repository, if it's in it.
fn relative(path: &Path) -> String {
    path.strip_prefix(root())
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Every file under `dir`, as paths relative to it.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir.join(&rel)) else {
            continue;
        };
        for e in entries.flatten() {
            let r = rel.join(e.file_name());
            if e.path().is_dir() {
                stack.push(r)
            } else {
                out.push(r)
            }
        }
    }
    out.sort();
    out
}

/// Compares `programs/<name>/expected_files/**` with the exported files.
fn check_exports(name: &str, exports: &Exports) -> Vec<String> {
    let expected_dir = root().join("programs").join(name).join("expected_files");
    let mut problems = Vec::new();
    for rel in files_under(&expected_dir) {
        let guest = format!("/{}", rel.display());
        let expected = fs::read(expected_dir.join(&rel)).unwrap_or_default();
        match exports.get(&guest) {
            None => problems.push(format!(
                "{guest}: expected_files has it but the kernel doesn't export it; add files.export(\"{guest}\")"
            )),
            Some(None) => problems.push(format!("{guest}: the program didn't create it (or deleted it)")),
            Some(Some(actual)) if actual != &expected => {
                problems.push(describe_difference(&guest, &expected, actual, &exports_dir(name)))
            }
            Some(Some(_)) => {}
        }
    }
    problems
}

fn describe_difference(guest: &str, expected: &[u8], actual: &[u8], saved_in: &Path) -> String {
    let first = expected
        .iter()
        .zip(actual)
        .position(|(a, b)| a != b)
        .unwrap_or(expected.len().min(actual.len()));
    let mut msg = format!(
        "{guest} differs: {} bytes, expected {}; first difference at byte {first}; actual saved in {}",
        actual.len(),
        expected.len(),
        relative(&saved_in.join(guest.trim_start_matches('/')))
    );
    if let (Ok(e), Ok(a)) = (str::from_utf8(expected), str::from_utf8(actual))
        && e.len() + a.len() < 4000
    {
        msg += &format!("\n--- expected\n{e}\n--- actual\n{a}");
    }
    msg
}

fn test(names: &[&str], opts: &Options) -> ExitCode {
    let names_given = !names.is_empty();
    let names: Vec<String> = if names.is_empty() {
        let mut all: Vec<String> = fs::read_dir(root().join("programs"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| expectation(&e.path(), "expected.txt").exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        all.sort();
        all
    } else {
        names.iter().map(|s| s.to_string()).collect()
    };

    // The programs' binaries (not in the repository) from their source.
    if names_given {
        let dirs: Vec<PathBuf> = names
            .iter()
            .map(|n| root().join("programs").join(n))
            .collect();
        user_bins::build_for(&dirs);
    } else {
        user_bins::build_all();
    }

    // The ready-made handler list (`purebin_machine::ready`) names real handlers.
    let checked = Command::new(env::var("CARGO").unwrap_or("cargo".into()))
        .current_dir(root())
        .args([
            "build",
            "--quiet",
            "--package",
            "purebin-all",
            "--target",
            arch().kernel_target(),
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !checked {
        println!(
            "FAIL purebin-all: the library doesn't build for {} (cargo's errors above): a crate may lack a pin for it, or the ready-made or the local handler list (crates/purebin-machine/src/ready_list.rs, local_list.rs) names a handler that doesn't exist",
            arch().name()
        );
        return ExitCode::FAILURE;
    }

    // The host's tests, without QEMU: the graph's rules (`purebin_graph`),
    // the idle duty's (`purebin_duty`) and xtask's own (host directories'
    // trees).
    let graph = Command::new(env::var("CARGO").unwrap_or("cargo".into()))
        .current_dir(root())
        .args([
            "test",
            "--quiet",
            "--package",
            "purebin-graph",
            "--package",
            "purebin-duty",
            "--package",
            "xtask",
        ])
        .output();
    match graph {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            println!(
                "FAIL host tests (cargo test -p purebin-graph -p purebin-duty -p xtask)\n{}",
                indent(&String::from_utf8_lossy(&out.stdout))
            );
            return ExitCode::FAILURE;
        }
        Err(e) => {
            println!("FAIL host tests: cargo test: {e}");
            return ExitCode::FAILURE;
        }
    }

    // Every kernel first, one after another: cargo would make parallel
    // builds wait for each other anyway.
    let kernels: Vec<Result<PathBuf, String>> = names
        .iter()
        .map(|n| Program::find(n).and_then(|p| build(&p, false, opts)))
        .collect();
    // Then up to TEST_JOBS boots at once: each test has its own QEMU,
    // temp dir and cache. Results are printed in the names' order, each as
    // soon as the ones before it are known.
    let jobs = thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(TEST_JOBS);
    let next = AtomicUsize::new(0);
    let results: Mutex<(Vec<Option<Result<(), String>>>, usize)> =
        Mutex::new((vec![None; names.len()], 0));
    let failed = AtomicUsize::new(0);
    thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(name) = names.get(i) else { break };
                    let result = kernels[i]
                        .clone()
                        .and_then(|kernel| test_one(name, &kernel, opts));
                    let mut r = results.lock().unwrap();
                    r.0[i] = Some(result);
                    while let Some(Some(result)) = r.0.get(r.1) {
                        let name = &names[r.1];
                        match result {
                            Ok(()) => println!("PASS {name}"),
                            Err(e) => {
                                failed.fetch_add(1, Ordering::Relaxed);
                                println!("FAIL {name}\n{}", indent(e));
                            }
                        }
                        r.1 += 1;
                    }
                }
            });
        }
    });
    let failed = failed.into_inner();
    println!("{} passed, {failed} failed", names.len() - failed);
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// A program's expectation file `name` (`expected.txt`, `expected_exit`)
/// for the chosen architecture: `expected.<arch>.txt` or
/// `expected_exit.<arch>` if there is one (output that differs by
/// architecture), else `name`.
fn expectation(dir: &Path, name: &str) -> PathBuf {
    let arch = arch().name();
    let own = match name.split_once('.') {
        Some((stem, ext)) => format!("{stem}.{arch}.{ext}"),
        None => format!("{name}.{arch}"),
    };
    let own = dir.join(own);
    if own.exists() { own } else { dir.join(name) }
}

/// The most tests that boot at once, and no more than the host's CPUs.
const TEST_JOBS: usize = 8;

fn test_one(name: &str, kernel: &Path, opts: &Options) -> Result<(), String> {
    let dir = root().join("programs").join(name);
    let expected_txt = expectation(&dir, "expected.txt");
    let expected =
        fs::read(&expected_txt).map_err(|e| format!("{}: {e}", relative(&expected_txt)))?;
    let expected_exit_file = expectation(&dir, "expected_exit");
    let expected_exit: i32 = match fs::read_to_string(&expected_exit_file) {
        Ok(s) => s
            .trim()
            .parse()
            .map_err(|e| format!("{}: {e}", relative(&expected_exit_file)))?,
        Err(_) => 0,
    };

    let kernel = Records::read(kernel, root())?;
    let symbols = symbols::Symbols::new(&kernel.elf, &dir);
    let mut stderr = String::new();
    let timeout = if outbound_hosts(&kernel).is_empty() {
        TEST_TIMEOUT
    } else {
        TEST_TIMEOUT_ONLINE
    };
    let boot = boot(&kernel, Some(timeout), opts, |text| {
        stderr += &symbols.annotate(&text);
        stderr += "\n";
    })?;
    // The UART adds \r before \n for terminals; compare without it.
    let stdout = String::from_utf8_lossy(&boot.stdout).replace("\r\n", "\n");
    let (status, exit_code, exports) = (boot.status, boot.exit_code, boot.exports);
    save_exports(name, &exports);

    let mut problems = Vec::new();
    match (status, exit_code) {
        (None, _) => problems.push(format!("timed out after {}s", timeout.as_secs())),
        (Some(s), None) => problems.push(format!(
            "QEMU ended without an exit code from the kernel ({s})"
        )),
        (Some(_), Some(code)) if code != expected_exit => {
            problems.push(format!("exit code {code}, expected {expected_exit}"))
        }
        _ => {}
    }
    if stdout.as_bytes() != expected.as_slice() {
        problems.push(format!(
            "stdout differs\n--- expected\n{}--- actual\n{stdout}",
            String::from_utf8_lossy(&expected)
        ));
    }
    problems.extend(boot.export_error);
    problems.extend(check_exports(name, &exports));
    problems.extend(check_absent(&dir, &kernel)?);
    problems.extend(check_log(&dir, &stderr));
    problems.extend(check_no_fp(&kernel)?);
    if problems.is_empty() {
        return Ok(());
    }
    // Kernel log first, then the details, then one line per problem, so
    // the end of the output (what `| tail` shows) says what failed.
    let headlines: Vec<&str> = problems.iter().filter_map(|p| p.lines().next()).collect();
    Err(format!(
        "--- stderr (kernel log)\n{stderr}--- what failed\n{}\n--- summary: {}",
        problems.join("\n"),
        headlines.join("; ")
    ))
}

/// Kernel functions allowed to use FP/SIMD registers: the thread switch's,
/// which save and restore them (`crates/purebin-machine/src/thread.rs`),
/// and SHA-256 with the CPU's instructions, always called inside
/// `simd::with` (`hash.rs`).
const FP_ALLOWED: &[&str] = &[
    "__purebin_fp_save",
    "__purebin_fp_load",
    "__purebin_sha256_blocks",
];

/// Scans the kernel's code for instructions that use FP/SIMD registers.
///
/// The kernel must not touch FP/SIMD registers: traps don't save them, so
/// kernel code using them would corrupt the program's
/// (`purebin_machine::simd`'s docs). The soft-float target keeps the compiler from emitting such
/// instructions, but a dependency could still contain them, in assembly or
/// a backend enabled by runtime CPU detection.
fn check_no_fp(kernel: &Records) -> Result<Option<String>, String> {
    let found = match arch() {
        Arch::Aarch64 => fp_uses_aarch64(kernel)?,
        Arch::X86_64 => fp_uses_x86_64(kernel)?,
    };
    if found.is_empty() {
        return Ok(None);
    }
    let shown: Vec<String> = found
        .iter()
        .take(10)
        .map(|(f, n)| format!("{f} ({n} instructions)"))
        .collect();
    Ok(Some(format!(
        "kernel code uses FP/SIMD registers, which traps don't save ({} functions)\n  {}\n\
         Find them with `llvm-objdump -d`; a dependency may need its software backend forced.",
        found.len(),
        shown.join("\n  ")
    )))
}

/// AArch64: instructions of the FP/SIMD encoding groups, by function (not
/// counting [`FP_ALLOWED`]): data processing (op0 = `x111`) and
/// loads/stores of vector registers (op0 = `x1x0` with V = 1).
fn fp_uses_aarch64(kernel: &Records) -> Result<BTreeMap<String, usize>, String> {
    use object::{Object, ObjectSection, ObjectSymbol, SectionKind, SymbolKind};
    let file =
        object::File::parse(&*kernel.elf).map_err(|e| format!("{}: {e}", kernel.path.display()))?;
    let mut funcs: Vec<(u64, &str)> = file
        .symbols()
        .filter(|s| matches!(s.kind(), SymbolKind::Text | SymbolKind::Unknown) && s.is_definition())
        .filter_map(|s| Some((s.address(), s.name().ok()?)))
        .filter(|(_, n)| !n.is_empty() && !n.starts_with('$'))
        .collect();
    funcs.sort();
    let mut found: BTreeMap<String, usize> = Default::default();
    for section in file.sections().filter(|s| s.kind() == SectionKind::Text) {
        let data = section.data().map_err(|e| e.to_string())?;
        for (i, word) in data.as_chunks::<4>().0.iter().enumerate() {
            let w = u32::from_le_bytes(*word);
            let op = (w >> 25) & 0b111;
            if op != 0b111 && op != 0b110 {
                continue;
            }
            let addr = section.address() + 4 * i as u64;
            let func = funcs
                .partition_point(|f| f.0 <= addr)
                .checked_sub(1)
                .map_or("?", |i| funcs[i].1);
            if !FP_ALLOWED.contains(&func) {
                *found.entry(symbols::demangle(func)).or_default() += 1;
            }
        }
    }
    Ok(found)
}

/// x86_64: instructions with x87, MMX, SSE, AVX or mask register operands,
/// x87's (every mnemonic beginning with `f`), and those that load or save
/// their state, by function (not counting [`FP_ALLOWED`]). Its encoding is
/// variable-length, so Rust's `llvm-objdump` reads it.
fn fp_uses_x86_64(kernel: &Records) -> Result<BTreeMap<String, usize>, String> {
    let objdump = user_bins::rust_tool("llvm-objdump")?;
    let out = Command::new(&objdump)
        .args(["-d", "--no-show-raw-insn"])
        .arg(&kernel.path)
        .output()
        .map_err(|e| format!("{}: {e} (rustup component llvm-tools)", objdump.display()))?;
    if !out.status.success() {
        return Err(format!(
            "llvm-objdump -d {}: {}",
            kernel.path.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let mut found: BTreeMap<String, usize> = Default::default();
    let mut func = "?";
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        // A function: `0000000100200000 <name>:`.
        if let Some(name) = line.strip_suffix(">:").and_then(|l| l.split_once(" <")) {
            func = name.1;
            continue;
        }
        // An instruction, indented: `  100200000: \tmnemonic\toperands`.
        let Some((_, insn)) = line
            .starts_with(' ')
            .then(|| line.split_once(":\t"))
            .flatten()
        else {
            continue;
        };
        let mut parts = insn.split('\t');
        let mnemonic = parts.next().unwrap_or("").trim();
        let operands = parts.next().unwrap_or("");
        let fp = mnemonic.starts_with('f')
            || ["ldmxcsr", "stmxcsr", "emms", "xsave", "xrstor"]
                .iter()
                .any(|m| mnemonic.starts_with(m))
            || ["%xmm", "%ymm", "%zmm", "%mm", "%st", "%k"]
                .iter()
                .any(|r| operands.contains(r));
        if fp && !FP_ALLOWED.contains(&func) {
            *found.entry(symbols::demangle(func)).or_default() += 1;
        }
    }
    Ok(found)
}

/// Checks `programs/<name>/expected_log`, if there is one: each of its
/// lines must be within a line of `log`, the kernel's stderr.
fn check_log(dir: &Path, log: &str) -> Vec<String> {
    let Ok(expected) = fs::read_to_string(dir.join("expected_log")) else {
        return Vec::new();
    };
    expected
        .lines()
        .filter(|want| !want.is_empty() && !log.lines().any(|line| line.contains(want)))
        .map(|want| format!("the kernel's log has no line with `{want}` (expected_log)"))
        .collect()
}

/// Checks `programs/<name>/expected_absent`: one symbol path per line, e.g.
/// `purebin_posix::poll::`, with `#` starting a comment. The kernel must
/// contain no symbol whose demangled name contains one, also as a trait
/// impl's type (`<purebin_posix::fd::Fds as ...>::read`) or a generic
/// argument. What a kernel doesn't use must not be linked in: a subsystem
/// is in a kernel only if it creates one.
fn check_absent(dir: &Path, kernel: &Records) -> Result<Option<String>, String> {
    let Ok(list) = fs::read_to_string(dir.join("expected_absent")) else {
        return Ok(None);
    };
    let prefixes: Vec<&str> = list
        .lines()
        .map(|l| l.split('#').next().unwrap().trim())
        .filter(|l| !l.is_empty())
        .collect();
    let mut found: Vec<String> = symbols::all_names(&kernel.elf)
        .into_iter()
        .filter(|n| prefixes.iter().any(|p| n.contains(p)))
        .collect();
    found.sort();
    found.dedup();
    if found.is_empty() {
        return Ok(None);
    }
    let shown: Vec<&str> = found.iter().take(10).map(|s| s.as_str()).collect();
    let more = if found.len() > 10 {
        format!("\n  ... and {} more", found.len() - 10)
    } else {
        String::new()
    };
    Ok(Some(format!(
        "kernel links code it shouldn't ({} symbols match expected_absent)\n  {}{more}\n\
         Something the kernel uses refers to them; find what with `llvm-objdump -d` or by removing references.",
        found.len(),
        shown.join("\n  ")
    )))
}

fn new(name: &str, source: &Path) -> ExitCode {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.starts_with(|c: char| c.is_ascii_lowercase());
    if !valid {
        return fail(
            "program name must be lowercase letters, digits and dashes, starting with a letter",
        );
    }
    let dir = root().join("programs").join(name);
    if dir.exists() {
        return fail(&format!("programs/{name} already exists"));
    }
    // The binary is built from its source (`bin/` isn't in the repository).
    if source.extension().is_none_or(|e| e != "rs") {
        return fail(
            "give a Rust source (.rs: no_std, calling musl's libc, as programs/hello-c/user/hello.rs); else write programs/<name>/user/ (a Cargo project, or anything with a build.sh), or take an existing program from the Nix store (see README.md)",
        );
    }
    let rs_source = match fs::read(source) {
        Ok(b) => b,
        Err(e) => return fail(&format!("{}: {e}", source.display())),
    };
    let bin_name = source.file_stem().unwrap().to_string_lossy().into_owned();
    let made = (|| -> io::Result<()> {
        fs::create_dir_all(dir.join("user"))?;
        fs::write(dir.join("user").join(format!("{bin_name}.rs")), &rs_source)?;
        Ok(())
    })();
    if let Err(e) = made {
        return fail(&e.to_string());
    }
    user_bins::build_for(std::slice::from_ref(&dir));
    let binary = dir
        .join("bin")
        .join(format!("{bin_name}.{}", arch().name()));
    if !binary.exists() {
        return fail(&format!("{}: not built", binary.display()));
    }

    let files: [(&str, String); 3] = [
        (
            "Cargo.toml",
            format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\npurebin-machine = {{ path = \"../../crates/purebin-machine\" }}\n\
             purebin-posix = {{ path = \"../../crates/purebin-posix\" }}\n\n\
             [lints]\nworkspace = true\n"
            ),
        ),
        (
            "src/main.rs",
            format!(
                "//! Kernel for `{bin_name}`. See NOTES.md for the shortcuts taken.\n\n\
             #![no_std]\n#![no_main]\n\n\
             use purebin_machine::{{Failure, Kernel}};\n\
             \n\
             purebin_machine::entry!(setup);\n\n\
             fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {{\n    \
             let p = k.process(purebin_machine::include_aligned!(\"../bin/{bin_name}\"), &[\"{bin_name}\"]);\n    \
             // `cargo xtask run {name}` stops at the first syscall without a handler\n    \
             // and suggests one. Register handlers here, one per line:\n    \
             purebin_machine::syscalls!(p, {{\n        \
             // WRITE => purebin_posix::console::write,\n    \
             }});\n    \
             p // the kernel's output: the program's exit status\n}}\n"
            ),
        ),
        (
            "NOTES.md",
            format!(
                "# {name}\n\nKernel for `bin/{bin_name}`.\n\n\
             ## Shortcuts taken\n\n- (none yet)\n\n\
             ## Where the binary comes from\n\n`user/{bin_name}.rs`, built by xtask with rustc when it changed (`bin/`\n\
             isn't in the repository).\n"
            ),
        ),
    ];
    let result = (|| -> io::Result<()> {
        fs::create_dir_all(dir.join("src"))?;
        for (path, content) in &files {
            fs::write(dir.join(path), content)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        return fail(&e.to_string());
    }
    println!(
        "created programs/{name}/ with src/main.rs, user/{bin_name}.rs (built: bin/{bin_name}), NOTES.md"
    );
    println!("next: cargo xtask run {name}   (stops at the first unimplemented syscall)");
    println!("also add, as needed:");
    println!("  programs/{name}/expected.txt   exact stdout, for `cargo xtask test`");
    println!("  programs/{name}/expected_exit  exit code, if not 0");
    println!("  programs/{name}/files/         data files the program reads (root.file)");
    println!("  programs/{name}/expected_files/ files the program must write (files.export)");
    println!("guide: README.md");
    ExitCode::SUCCESS
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("  {l}\n")).collect()
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("xtask: {msg}");
    ExitCode::FAILURE
}
