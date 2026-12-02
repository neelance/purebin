//! The file tree: a program (`bin/files`, from `user/`: Rust std, static)
//! that serves a page browsing the trees the harness shows it, refreshing
//! itself once a second, on [`PORT`] in a `Net`.
//!
//! ```ignore
//! let tree = purebin_dashboard_files::serve(k, net);
//! tree.show("/app", app).show("/node_modules", deps);
//! tree.reachable_from_host();                           // reachable from the Mac
//! dash.link("Files", purebin_dashboard_files::PORT);  // on the dashboard
//! ```
//!
//! It sees only what it's shown: each tree is mounted read-only at
//! `/srv/<name>` in its own file system, and its syscall table has
//! sockets in the `Net` (to serve), reading files and directories, and
//! what Rust's runtime needs to start. Nothing else.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin_machine::Kernel;
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};

/// The file tree's port in its network namespace.
pub const PORT: u16 = 7001;

/// The file tree program (see the [module docs](self)).
pub struct FileTree {
    net: &'static Net,
    files: &'static Files,
    /// What it shows, at each path: what it serves is a function of it.
    shown: RefCell<Vec<(&'static str, purebin_posix::fs::Mounted)>>,
}

/// Starts the file tree program on [`PORT`] in `net`, showing nothing
/// until [`FileTree::show`].
pub fn serve(k: &mut Kernel, net: &'static Net) -> &'static FileTree {
    const _: () = assert!(PORT == 7001); // the argument below
    let p = k.process(purebin_machine::include_aligned!("../bin/files"), &["files", "7001"]);
    p.named("files");
    k.serve(p); // runs for as long as the kernel does
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty().dir("/srv"));
    Sockets::new(net, fds).register(p);
    purebin_machine::syscalls!(p, {
        // Rust's runtime and musl: memory, the main thread, signals.
        BRK               => purebin_posix::mem::brk,
        MMAP              => purebin_posix::mem::mmap,
        MUNMAP            => purebin_posix::mem::munmap,
        MREMAP            => purebin_posix::mem::mremap_copy, // realloc of a large response
        MPROTECT          => purebin_posix::ignore,
        SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
        RT_SIGACTION      => purebin_posix::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => purebin_posix::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => purebin_posix::signal::sigaltstack_ignore,
        PPOLL             => purebin_posix::console::ppoll_none_ready, // std checks stdin/out/err are open
        EXIT_GROUP        => purebin_posix::process::exit,

        // Connections are closed after each response; a panic message goes
        // to stderr.
        CLOSE             => fds.close(),
        FCNTL             => fds.fcntl(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),

        // The trees: looking things up, listing directories, reading files
        // and links.
        OPENAT            => files.openat(),
        NEWFSTATAT        => files.newfstatat(),
        GETDENTS64        => fds.getdents64(),
        READ              => fds.read(),
        READLINKAT        => files.readlinkat(),
    });
    Box::leak(Box::new(FileTree { net, files, shown: RefCell::default() }))
}

impl FileTree {
    /// Shows a file system or a variable (an output, a map's result:
    /// its current tree) read-only as the top-level directory `at` (e.g.
    /// `"/node_modules"`).
    pub fn show(&self, at: &'static str, fs: impl Into<purebin_posix::fs::Mounted>) -> &Self {
        assert!(at.starts_with('/') && at.len() > 1 && !at[1..].contains('/'), "files: show a tree at a top-level path like \"/name\": {at}");
        let path: &'static str = purebin_machine::leak_str(format!("/srv{at}").as_bytes());
        let fs = fs.into();
        self.shown.borrow_mut().push((at, fs));
        self.files.mount_live(path, fs); // the current state, not a run's snapshot
        self
    }

    /// Makes it reachable from the host (xtask prints where).
    pub fn reachable_from_host(&self) -> &Self {
        const _: () = assert!(PORT == 7001); // the record needs a literal
        self.net.reachable_from_host(purebin_net::host_port!(7001, "files"));
        self
    }

}

/// It serves the trees it shows: its answers change exactly when one of
/// them does (a file system shown that isn't a variable counts by which
/// one it is). A client's run takes `net.serving(PORT, tree)`.
impl purebin_net::Server for FileTree {
    fn serving(&self) -> bool {
        true
    }
    fn identity(&self) -> Option<String> {
        let mut text = String::from("files");
        for (at, m) in self.shown.borrow().iter() {
            let hash = match *m {
                purebin_posix::fs::Mounted::Var(v) => purebin_machine::hash::hex(&v.tree().hash()),
                purebin_posix::fs::Mounted::Fs(fs) => format!("fs {:p}", fs as *const dyn purebin_posix::fs::FileSystem as *const ()),
            };
            text += &format!(" {at}={hash}");
        }
        Some(text)
    }
}
