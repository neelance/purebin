//! Kernel for `gostuff`, a Go program (goroutines, channels, mutex,
//! WaitGroup, a timer, maps, panic/recover), built from `user/` in the
//! kernel by Go 1.27.4 from the Nix store (`purebin_fetch::nix`). `go
//! build` is a tool's run (`purebin_run::Tool`) that starts its compiler,
//! assembler and linker as child processes (`purebin_posix::spawn`). Its
//! result is kept in the action cache across tests (`Tool::identity`).
//! Then the binary it built runs. See NOTES.md for the shortcuts.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;

use purebin_fetch::download::Downloads;
use purebin_machine::syscall::{Ctx, Errno, SysResult};
use purebin_machine::{Failure, Kernel, Process};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Dev, Files, Source, Tree};
use purebin_posix::poll::Poll;
use purebin_posix::spawn::Processes;
use purebin_posix::{fd, mem, process, signal, thread, time};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// nixpkgs' Go, from Hydra evaluation 1832688 of `nixpkgs:unstable`.
const GO: &str = purebin_fetch::pin!(aarch64: "/nix/store/aaa80c8sj82cqbjr0k185w3d793fk97z-go-1.27.4", x86_64: "/nix/store/94mdpmz6bvm0mib9db3b2shbf4dlzlzf-go-1.27.4");

/// Where the go command finds its tools, in Go's store path: Go's name
/// for the architecture, which its builds target too (GOARCH's default).
#[cfg(target_arch = "aarch64")]
const TOOLS: &str = "share/go/pkg/tool/linux_arm64";
#[cfg(target_arch = "x86_64")]
const TOOLS: &str = "share/go/pkg/tool/linux_amd64";

/// The go command's environment: no toolchain or module downloads, no cgo,
/// and paths independent of where the source is. Its caches are in the
/// scratch root, gone after the run. The go binary is trimmed, so `GOROOT`
/// is added: no GOROOT is built in.
const ENV: &[&str] = &[
    "HOME=/tmp",
    "GOCACHE=/tmp/gocache",
    "GOPATH=/tmp/go",
    "GOTOOLCHAIN=local",
    "GOPROXY=off",
    "GOFLAGS=-trimpath -buildvcs=false",
    "CGO_ENABLED=0",
    "GOGC=25", // the compiler's heap within the VM's RAM
    "PATH=/usr/bin",
];

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // the build answered from the cache when it can be
    let downloads = Downloads::new(k, cache, net);
    let go = downloads.nix().closure(GO);
    let src = Source::new();
    src.file("/main.go", include_bytes!("../user/main.go"));
    src.file("/go.mod", include_bytes!("../user/go.mod"));

    // The go command, a tool; the processes it starts share its files.
    let procs = Processes::new();
    let scratch = Tree::empty().dir("/tmp");
    // Telemetry off; otherwise the go command maps counter files shared and
    // starts a sidecar process.
    let scratch = scratch.file("/tmp/.config/go/telemetry/mode", b"off");
    let go_tool = Tool::new(
        k,
        go.file("bin/go"),
        move |p, fds, files| {
            files.mount("/dev", Dev::new()); // /dev/null
            procs.started(p, fds, files);
            go_syscalls(p, fds, files, procs);
        },
    );
    // Its records are keyed by this label, not by the kernel image, so a
    // build stands for later boots and other kernels. Its output is the
    // binary in /out; Go's build cache is in /tmp, which isn't output.
    let goroot: &'static str = format!("GOROOT={GO}/share/go").leak();
    let env: Vec<&'static str> = ENV.iter().copied().chain([goroot]).collect();
    // Its runs: the store at /nix/store, the source at /src.
    let go_tool = go_tool
        .env(env.leak())
        .mount("/", scratch)
        .identity("go build 3")
        .mount("/nix/store", go.store())
        .mount("/src", src);
    procs.adopt(go_tool.program(), move |p, fds, files| {
        go_syscalls(p, fds, files, procs)
    }); // its vfork children, until they exec
    let tools: Vec<_> = ["compile", "asm", "link"]
        .into_iter()
        .map(|name| {
            let path = go.file(&format!("{TOOLS}/{name}"));
            (path, procs.program_at(k, name, path, tool_syscalls))
        })
        .collect();
    procs.on_exec(go_tool.program(), move |e| {
        match tools.iter().find(|(path, _)| *path == e.full_path()) {
            Some((_, t)) => e.run(t),
            None => {
                purebin_machine::klog!("gostuff: refused exec of {}", e.full_path());
                e.refuse(Errno::ENOENT)
            }
        }
    });
    let build = go_tool.run(&["-C", "/src", "build", "-o", "/out/gostuff", "."]);

    // The binary it built, run by a tool whose input is the build's output
    // at /build, so it executes once the build has its result.
    let gostuff = Tool::new(k, "/build/gostuff", |p, fds, files| {
        let poll = Poll::new(fds);
        mem::heap(p); // Go reserves ~600 MiB of address space; mmap is demand-zero
        fd::io(p, fds);

        // Go runtime startup: CPU count (GOMAXPROCS = 1), huge-page size and
        // cgroup limits (both ENOENT), the std fd check, rlimit for os.
        purebin_machine::syscalls!(p, {
            SCHED_GETAFFINITY => process::sched_getaffinity_all_cpus,
            OPENAT            => files.openat(),
            FCNTL             => fds.fcntl(),
            PRLIMIT64         => process::prlimit64,

            // Go's scavenger frees memory with MADV_DONTNEED and reuses it as
            // zeroed; huge-page hints do nothing.
            MADVISE           => mem::madvise,
            // Shortcut: prctl(PR_SET_VMA) only names mappings for /proc.
            PRCTL             => purebin_posix::ignore,

            // Signals: Go installs handlers for every signal; none is ever delivered.
            RT_SIGACTION      => signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => signal::rt_sigprocmask_ignore,
            SIGALTSTACK       => signal::sigaltstack_ignore,

            // Threads (Go's Ms): sysmon and spare Ms, synchronized with futexes.
            CLONE             => thread::clone,
            GETTID            => thread::gettid,
            FUTEX             => thread::futex,
            NANOSLEEP         => thread::nanosleep,
            CLOCK_GETTIME     => time::clock_gettime,
            // Not called in a normal run; Go uses them under contention / to preempt.
            SCHED_YIELD       => thread::sched_yield,
            TGKILL            => thread::tgkill_drop_sigurg,
            GETPID            => process::getpid,
            EXIT              => thread::exit_thread,

            // Timers: Go's network poller sleeps in epoll_pwait until the next timer.
            EVENTFD2          => poll.eventfd2(),

            EXIT_GROUP        => process::exit,
        });
        poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    });
    let run = gostuff.mount("/build", build.output().at("/out")).run(&[]);
    // The output is gostuff's; the kernel log says whether the build ran.
    async move {
        let status = purebin_run::wait(run).await;
        purebin_machine::klog!(
            "gostuff: built {}x, {} cache hits",
            build.executions(),
            build.hits()
        );
        status
    }
}

/// What every Go program here needs, the go command and its tools: Go's
/// runtime (CPU count, rlimits, memory, signals, threads, its timer) and
/// reading files.
fn go_runtime(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    let poll = Poll::new(fds);
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    fd::io(p, fds);
    fds.register_mmap(p); // the linker maps its output shared, unmaps it: written back
    purebin_machine::syscalls!(p, {
        SCHED_GETAFFINITY => process::sched_getaffinity_all_cpus,
        PRLIMIT64         => process::prlimit64,
        MADVISE           => mem::madvise, // Go's scavenger: MADV_DONTNEED
        PRCTL             => purebin_posix::ignore, // names mappings
        RT_SIGACTION      => signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => signal::sigaltstack_ignore,
        GETTID            => thread::gettid,
        FUTEX             => thread::futex,
        NANOSLEEP         => thread::nanosleep,
        CLOCK_GETTIME     => time::clock_gettime,
        EVENTFD2          => poll.eventfd2(),
        // Not called in a normal run; Go uses them under contention / to preempt.
        SCHED_YIELD       => thread::sched_yield,
        TGKILL            => thread::tgkill_drop_sigurg,
        GETPID            => process::getpid,
        EXIT              => thread::exit_thread,
        OPENAT            => files.openat(),
        FCNTL             => fds.fcntl(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        GETCWD            => files.getcwd(),
        EXIT_GROUP        => process::exit,
    });
}

/// The go command and its vfork children, until they exec: Go's runtime,
/// starting its tools, and its work and cache directories.
fn go_syscalls(
    p: &'static Process,
    fds: &'static Fds,
    files: &'static Files,
    procs: &'static Processes,
) {
    go_runtime(p, fds, files);
    purebin_machine::syscalls!(p, {
        // Its threads, and child processes (vfork, exec).
        CLONE             => procs.clone(),
        EXECVE            => procs.execve(),
        WAIT4             => procs.wait4(),
        PIDFD_OPEN        => purebin_posix::unavailable, // ENOSYS: os/exec waits with wait4
        WAITID            => purebin_posix::unavailable, // ENOSYS: likewise
        PIPE2             => fds.pipe2(), // the tools' output, to the go command
        DUP3              => fds.dup3(),
        UNAME             => process::uname,
        // The work and cache directories.
        GETDENTS64        => fds.getdents64(),
        MKDIRAT           => files.mkdirat(),
        UNLINKAT          => files.unlinkat(),
        RENAMEAT          => files.renameat(),
        CHDIR             => files.chdir(),
        FACCESSAT2        => files.faccessat(),
        PREAD64           => fds.pread64(),
        PWRITE64          => fds.pwrite64(),
        FTRUNCATE         => fds.ftruncate(),
        COPY_FILE_RANGE   => purebin_posix::unavailable, // ENOSYS: io.Copy reads and writes
        FCHMODAT          => files.fchownat_fchmodat_ignore(),
        // Shortcut: the build cache's lock is always granted (one go command).
        FLOCK             => fds.flock(),
        // Shortcut: file times aren't kept (the go command marks cache
        // entries used; only its trimming reads that).
        UTIMENSAT         => purebin_posix::ignore,
    });
}

/// The compiler, assembler and linker: Go's runtime and its threads, and
/// the linker's output, removed first, sized and mapped shared.
fn tool_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    go_runtime(p, fds, files);
    purebin_machine::syscalls!(p, {
        CLONE             => thread::clone, // threads only
        UNLINKAT          => files.unlinkat(),
        FTRUNCATE         => fds.ftruncate(),
        // The linker preallocates its output; not supported (it goes on).
        FALLOCATE         => |_ctx: &mut Ctx<'_>, _args: [u64; 6]| -> SysResult { Err(Errno::EOPNOTSUPP) },
    });
}
