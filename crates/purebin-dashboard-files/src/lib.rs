//! The file tree: a program (`bin/files`, from `user/`: Rust std, static)
//! serving a page on [`PORT`] in a `Net` that browses the trees the harness
//! shows it. The page (`user/src/files.html`) refreshes itself once a second.
//!
//! ```ignore
//! let tree = purebin_dashboard_files::serve(k, net);
//! tree.show("/app", app).show("/node_modules", deps);
//! tree.reachable_from_host();                           // reachable from the Mac
//! dash.link("Files", purebin_dashboard_files::PORT);  // on the dashboard
//! ```
//!
//! It sees only what it's shown: each tree is mounted read-only at
//! `/srv/<name>` in its own file system. Its syscall table has sockets in
//! the `Net` to serve, reading files and directories, and what Rust's
//! runtime needs to start. Nothing else.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin_machine::Kernel;
use purebin_machine::hash::hex;
use purebin_net::{Net, Server, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Mounted, Tree};
use purebin_posix::process;

/// The file tree's port in its network namespace.
pub const PORT: u16 = 7401;

/// The file tree program.
pub struct FileTree {
    net: &'static Net,
    files: &'static Files,
    /// What it shows, at each path. What it serves is a function of it.
    shown: RefCell<Vec<(&'static str, Mounted)>>,
}

/// Starts the file tree program on [`PORT`] in `net`, showing nothing
/// until [`FileTree::show`].
pub fn serve(k: &mut Kernel, net: &'static Net) -> &'static FileTree {
    const _: () = assert!(PORT == 7401); // the argument below
    let p = k.process(
        purebin_machine::include_aligned!("../bin/files"),
        &["files", "7401"],
    );
    p.named("files");
    k.serve(p); // runs for as long as the kernel does
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty().dir("/srv"));
    Sockets::new(net, fds).register(p);
    process::rust_tokio(p, fds); // hyper's server
    purebin_machine::syscalls!(p, {
        // Sockets' flags (tokio's are non-blocking); a panic message goes
        // to stderr.
        FCNTL          => fds.fcntl(),

        // The trees: looking things up, listing directories, reading files
        // and links.
        OPENAT         => files.openat(),
        NEWFSTATAT     => files.newfstatat(),
        GETDENTS64     => fds.getdents64(),
        READLINKAT     => files.readlinkat(),
    });
    Box::leak(Box::new(FileTree {
        net,
        files,
        shown: RefCell::default(),
    }))
}

impl FileTree {
    /// Shows a file system, or a variable's current tree (an output, a
    /// map's result), read-only as the top-level directory `at`
    /// (`"/node_modules"`, say).
    pub fn show(&self, at: &'static str, fs: impl Into<Mounted>) -> &Self {
        assert!(
            at.starts_with('/') && at.len() > 1 && !at[1..].contains('/'),
            "files: show a tree at a top-level path like \"/name\": {at}"
        );
        let path: &'static str = purebin_machine::leak_str(format!("/srv{at}").as_bytes());
        let fs = fs.into();
        self.shown.borrow_mut().push((at, fs));
        self.files.mount_live(path, fs); // the current state, not a run's snapshot
        self
    }

    /// Makes it reachable from the host (xtask prints where).
    pub fn reachable_from_host(&self) -> &Self {
        const _: () = assert!(PORT == 7401); // the record needs a literal
        self.net
            .reachable_from_host(purebin_net::host_port!(7401, "files"));
        self
    }
}

/// It serves the trees it shows, so its answers change exactly when one of
/// them does. A file system shown that isn't a variable counts by which one
/// it is. A client's run depends on `net.serving(PORT, tree)`.
impl Server for FileTree {
    fn serving(&self) -> bool {
        true
    }
    fn identity(&self) -> Option<String> {
        let mut text = String::from("files");
        for (at, m) in self.shown.borrow().iter() {
            let shown = match *m {
                Mounted::Var(v) => hex(&v.tree().identity()),
                Mounted::Fs(fs) => format!("fs {:p}", fs as *const dyn FileSystem as *const ()),
            };
            text += &format!(" {at}={shown}");
        }
        Some(text)
    }
}
