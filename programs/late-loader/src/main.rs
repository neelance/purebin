//! Kernel for a dynamically linked program in a tree that comes late:
//! nixpkgs' `hello`, its store's directories and files each arriving a
//! while after something first asks for them. It runs as a tool, and is
//! exec'd by a program that is all there (`user/start.rs`). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use core::cell::{OnceCell, RefCell};

use futures_util::FutureExt;
use purebin_fetch::download::Downloads;
use purebin_graph::Node;
use purebin_machine::clock::{Timer, uptime_ns};
use purebin_machine::hash::sha256;
use purebin_machine::syscall::Errno;
use purebin_machine::{Failure, Kernel, KernelLocked, Process, println};
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{self, Files, Item, Lost, Tree, TreeBuilder, Var};
use purebin_posix::random;
use purebin_posix::spawn::Processes;
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// `programs/nix-hello`'s.
const HELLO: &str = purebin_fetch::pin!(aarch64: "/nix/store/cwn3i5s0ad1p1rn9ydg1wd3ql0rm2lri-hello-2.12.3", x86_64: "/nix/store/dcg4mi1h810kl0q5skk995b8nb2idg1g-hello-2.12.3");
const START: &[u8] = purebin_machine::include_aligned!("../bin/start");
/// How long a directory's entries or a file's bytes take (ns).
const LATE: u64 = 2_000_000;

/// The files whose bytes something asked for, in order.
static ASKED: KernelLocked<RefCell<String>> = KernelLocked::new(RefCell::new(String::new()));

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let hello = Downloads::new(k, cache, net).nix().closure(HELLO);
    let path = hello.file("bin/hello");
    let timer = Timer::new();
    // A tree of its own for each run, so each is the first to ask.
    let store = || -> &'static Late {
        alloc::boxed::Box::leak(alloc::boxed::Box::new(Late {
            timer,
            store: hello.store(),
            made: OnceCell::new(),
        }))
    };

    let as_tool = Tool::new(k, path, syscalls)
        .mount_read_only("/nix/store", store())
        .run(&["--greeting=hello, run as a tool"]);

    let procs = Processes::new();
    let image = procs.program_at(k, "hello", path, syscalls);
    let start = Tool::new(k, "/start", move |p, fds, files| {
        procs.started(p, fds, files);
        syscalls(p, fds, files);
        purebin_machine::syscalls!(p, { EXECVE => procs.execve() });
    })
    .mount("/", Tree::empty().file("/start", START))
    .mount_read_only("/nix/store", store());
    procs.adopt(start.program(), |_, _, _| {});
    procs.on_exec(start.program(), move |e| match e.path() == path {
        true => e.run(image),
        false => e.refuse(Errno::ENOENT),
    });

    async move {
        purebin_run::wait(as_tool).await?;
        println!("asked for: {}", ASKED.take());
        let execd = start.run(&[path, "--greeting=hello, exec'd"]);
        purebin_run::wait(execd).await?;
        println!("asked for: {}", ASKED.take());
        Ok(())
    }
}

/// The store, each directory and file of it late.
struct Late {
    timer: &'static Timer,
    store: &'static dyn Var,
    made: OnceCell<Tree>,
}

impl Node for Late {
    fn ready(&self) -> bool {
        self.store.ready()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.store);
    }
}

impl Var for Late {
    fn tree(&self) -> Tree {
        if !self.ready() {
            return Tree::empty();
        }
        let late = || {
            // Without the closure's name, so that each part has its hash.
            let mut b = TreeBuilder::new();
            b.tree("/store", self.store.tree());
            late(self.timer, &b.finish().at("/store"))
        };
        self.made.get_or_init(late).clone()
    }
}

/// `tree`, with what its root holds known only by its hash, and so on
/// inside: each comes [`LATE`] after it's first asked for.
fn late(timer: &'static Timer, tree: &Tree) -> Tree {
    let mut b = TreeBuilder::new();
    for (path, item) in tree.walk() {
        let path = core::str::from_utf8(&path).expect("the store's names are text");
        if path.rfind('/') != Some(0) {
            continue; // deeper: in its directory's
        }
        let come = async move || timer.until(uptime_ns() + LATE).await;
        match item {
            Item::File { bytes } => {
                let bytes = bytes.expect("the store is here");
                let name = String::from(&path[1..]);
                let (size, sha) = (bytes.len(), sha256(&bytes));
                let fetch = async move {
                    let before = ASKED.take();
                    let gap = if before.is_empty() { "" } else { " " };
                    ASKED.replace([&before, gap, &name].concat());
                    come().await;
                    Ok::<_, Lost>(bytes)
                };
                b.file_fetched(path, size, sha, fetch.boxed_local().shared());
            }
            Item::Link(target) => b.symlink(path, &target),
            Item::Dir => {
                let dir = tree.at(path);
                let hash = dir.hash();
                let entries = async move {
                    come().await;
                    Ok(late(timer, &dir))
                };
                b.dir_fetched(path, hash, entries.boxed_local().shared());
            }
        }
    }
    b.finish()
}

fn syscalls(p: &Process, fds: &'static Fds, files: &'static Files) {
    fs::glibc(p, fds, files);
    purebin_machine::syscalls!(p, {
        PREAD64   => fds.pread64(),
        GETRANDOM => random::getrandom,
    });
}
