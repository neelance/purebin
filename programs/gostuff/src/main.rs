//! Kernel for `gostuff`, a Go program (goroutines, channels, mutex,
//! WaitGroup, a timer, maps, panic/recover), built from `user/` by Go
//! 1.27.4 from the Nix store (`purebin_fetch::nix`) in the kernel: `go
//! build` as a tool's run (`purebin_posix::run::Tool`) starting its compiler,
//! assembler and linker as child processes (`purebin_posix::spawn`), its result
//! kept in the action cache across tests (`Tool::identity`); then the
//! binary it built runs. See NOTES.md for the shortcuts.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;

use purebin_machine::syscall::Errno;
use purebin_machine::{Kernel, Process};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source};
use purebin_posix::run::Tool;
use purebin_posix::spawn::Processes;

purebin_machine::entry!(setup);

/// nixpkgs' Go, from Hydra's `nixpkgs:unstable:go.aarch64-linux` (build
/// 354496167).
const GO: &str = "/nix/store/aaa80c8sj82cqbjr0k185w3d793fk97z-go-1.27.4";

/// Where the go command finds its tools, in Go's store path.
const TOOLS: &str = "share/go/pkg/tool/linux_arm64";

/// The go command's environment: no toolchain or module downloads, no cgo,
/// paths independent of where the source is; its caches in the scratch
/// root (gone after the run).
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
    // The go binary is trimmed (no GOROOT built in).
    "GOROOT=/nix/store/aaa80c8sj82cqbjr0k185w3d793fk97z-go-1.27.4/share/go",
];

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs(); // the build answered from the cache when it can be
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let go = downloads.nix().closure(GO);
    // The source.
    let src = Source::new();
    src.file("/main.go", include_bytes!("../user/main.go"));
    src.file("/go.mod", include_bytes!("../user/go.mod"));

    // The go command, a tool; the processes it starts share its files.
    let procs = Processes::new();
    let scratch = purebin_posix::fs::Tree::empty().dir("/tmp");
    // Telemetry off (else the go command maps counter files shared and
    // starts a sidecar process).
    let scratch = scratch.file("/tmp/.config/go/telemetry/mode", b"off");
    let go_tool = Tool::at(k, "go", go.file("bin/go"), &["/nix/store", "/src"], move |p, fds, files| {
        files.mount("/dev", purebin_posix::fs::Dev::new()); // /dev/null
        procs.started(p, fds, files);
        go_syscalls(p, fds, files, procs);
    });
    // Its records are keyed by this label, not by the kernel image: a
    // build stands for later boots and other kernels.
    // Its output: the binary in /out (not Go's build cache in its root).
    go_tool.env(ENV).root(scratch).keep(purebin_posix::fs::written_under(&["/out"])).identity("go build 2");
    procs.adopt(go_tool.program(), move |p, fds, files| go_syscalls(p, fds, files, procs)); // its vfork children, until they exec
    // The tools it execs: the compiler, assembler and linker.
    let tools: Vec<_> = ["compile", "asm", "link"]
        .into_iter()
        .map(|name| {
            let path = go.file(&format!("{TOOLS}/{name}"));
            (path, procs.program_at(k, name, path, tool_syscalls))
        })
        .collect();
    procs.on_exec(go_tool.program(), move |e| match tools.iter().find(|(path, _)| *path == e.full_path()) {
        Some((_, t)) => e.run(t),
        None => {
            purebin_machine::klog!("gostuff: refused exec of {}", e.full_path());
            e.refuse(Errno::ENOENT)
        }
    });
    let build = go_tool.run(&["go", "-C", "/src", "build", "-o", "/out/gostuff", "."], &[go.store().into(), src.into()]);

    // The binary it built, run: a tool whose input is the build's output
    // at /build (it executes once the build has its result). Files (a
    // tree at /, written over in its layer), file descriptors (stdin,
    // stdout, stderr, open files), the path syscalls over them, and
    // eventfd/epoll.
    let gostuff = Tool::at(k, "gostuff", "/build/gostuff", &["/build"], |p, fds, files| {
        let poll = purebin_posix::poll::Poll::new(fds);

        // Go runtime startup: CPU count (GOMAXPROCS = 1), huge-page size and
        // cgroup limits (both ENOENT), std fd check, rlimit for os.
        purebin_machine::syscalls!(p, {
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            OPENAT            => files.openat(),
            FCNTL             => fds.fcntl(),
            PRLIMIT64         => purebin_posix::process::prlimit64,

            // Memory: Go reserves ~600 MiB of address space; mmap is demand-zero.
            MMAP              => purebin_posix::mem::mmap,
            // Go unmaps after failed address hints.
            MUNMAP            => purebin_posix::mem::munmap,
            // Go's scavenger frees memory with MADV_DONTNEED and reuses it as
            // zeroed; huge-page hints do nothing.
            MADVISE           => purebin_posix::mem::madvise,
            // Shortcut: prctl(PR_SET_VMA) only names mappings for /proc.
            PRCTL             => purebin_posix::ignore,

            // Signals: Go installs handlers for every signal; none is ever delivered.
            RT_SIGACTION      => purebin_posix::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => purebin_posix::signal::rt_sigprocmask_ignore,
            SIGALTSTACK       => purebin_posix::signal::sigaltstack_ignore,

            // Threads (Go's Ms): sysmon and spare Ms, synchronized with futexes.
            CLONE             => purebin_posix::thread::clone,
            GETTID            => purebin_posix::thread::gettid,
            FUTEX             => purebin_posix::thread::futex,
            NANOSLEEP         => purebin_posix::thread::nanosleep,
            CLOCK_GETTIME     => purebin_posix::time::clock_gettime,
            // Not called in a normal run; Go uses them under contention / to preempt.
            SCHED_YIELD       => purebin_posix::thread::sched_yield,
            TGKILL            => purebin_posix::thread::tgkill_drop_sigurg,
            GETPID            => purebin_posix::process::getpid,
            EXIT              => purebin_posix::thread::exit_thread,

            // Timers: Go's network poller sleeps in epoll_pwait until the next timer.
            EVENTFD2          => poll.eventfd2(),
            READ              => fds.read(), // drains the eventfd
            CLOSE             => fds.close(),

            WRITE             => fds.write(),
            EXIT_GROUP        => purebin_posix::process::exit,
        });
        poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    });
    let run = gostuff.run(&["gostuff"], &[build.output().at("/out").into()]);
    // The output is gostuff's; the kernel log says whether the build ran.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(run)], move |_, _| {
        purebin_machine::klog!("gostuff: built {}x, {} cache hits", build.executions(), build.hits());
    }));
}

/// What every Go program here needs of process `p` (the go command and
/// its tools): Go's runtime (CPU count, rlimits, memory, signals, threads,
/// its timer) and reading files.
fn go_runtime(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    let poll = purebin_posix::poll::Poll::new(fds);
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    purebin_machine::syscalls!(p, {
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        PRLIMIT64         => purebin_posix::process::prlimit64,
        MMAP              => fds.mmap(), // the linker maps its output shared
        MUNMAP            => fds.munmap(), // ...and unmaps it: written back
        MADVISE           => purebin_posix::mem::madvise, // Go's scavenger: MADV_DONTNEED
        PRCTL             => purebin_posix::ignore, // names mappings
        RT_SIGACTION      => purebin_posix::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => purebin_posix::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => purebin_posix::signal::sigaltstack_ignore,
        GETTID            => purebin_posix::thread::gettid,
        FUTEX             => purebin_posix::thread::futex,
        NANOSLEEP         => purebin_posix::thread::nanosleep,
        CLOCK_GETTIME     => purebin_posix::time::clock_gettime,
        EVENTFD2          => poll.eventfd2(),
        // Not called in a normal run; Go uses them under contention / to preempt.
        SCHED_YIELD       => purebin_posix::thread::sched_yield,
        TGKILL            => purebin_posix::thread::tgkill_drop_sigurg,
        GETPID            => purebin_posix::process::getpid,
        EXIT              => purebin_posix::thread::exit_thread,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        WRITE             => fds.write(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        FCNTL             => fds.fcntl(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        GETCWD            => files.getcwd(),
        EXIT_GROUP        => purebin_posix::process::exit,
    });
}

/// The go command (and its vfork children, until they exec): Go's runtime,
/// starting its tools, and its work and cache directories.
fn go_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files, procs: &'static Processes) {
    go_runtime(p, fds, files);
    let pipes = purebin_posix::pipe::Pipes::new(fds); // the tools' output, to the go command
    purebin_machine::syscalls!(p, {
        // Its threads, and child processes (vfork, exec).
        CLONE             => procs.clone(),
        EXECVE            => procs.execve(),
        WAIT4             => procs.wait4(),
        PIDFD_OPEN        => purebin_posix::unavailable, // ENOSYS: os/exec waits with wait4
        WAITID            => purebin_posix::unavailable, // ENOSYS: likewise
        PIPE2             => pipes.pipe2(),
        DUP3              => fds.dup3(),
        UNAME             => purebin_posix::process::uname,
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
/// the linker's output (removed first, sized, mapped shared).
fn tool_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    go_runtime(p, fds, files);
    purebin_machine::syscalls!(p, {
        CLONE             => purebin_posix::thread::clone, // threads only
        UNLINKAT          => files.unlinkat(),
        FTRUNCATE         => fds.ftruncate(),
        // The linker preallocates its output; not supported (it goes on).
        FALLOCATE         => |_ctx: &mut purebin_machine::syscall::Ctx, _args: [u64; 6]| -> purebin_machine::syscall::SysResult { Err(Errno::EOPNOTSUPP) },
    });
}
