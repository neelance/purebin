//! Kernel for a mapped build step (`purebin_map`): `bin/gen`, a stand-in code
//! generator, runs once per `.def` file of an input tree; each run is
//! cached on its own; the outputs are merged into the input. A script then
//! edits the input step by step and prints what ran, came from the cache
//! and was published. See NOTES.md.

#![no_std]
#![no_main]

use core::cell::Cell;

use purebin_posix::fs::{FileSystem, Ram};
use purebin::{Kernel, println};
use purebin_posix as sys;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Ram::new();
    input.file("/schema/a.def", include_bytes!("../files/schema/a.def"));
    input.file("/schema/b.def", include_bytes!("../files/schema/b.def"));
    input.file("/schema/c.def", include_bytes!("../files/schema/c.def"));
    input.file("/common.inc", include_bytes!("../files/common.inc"));
    input.file("/README", include_bytes!("../files/README"));

    // One run of gen per .def file; what each reads (its .def, the files
    // it includes) and writes is seen from the run.
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let step = purebin_map::Map::new(cache, "codegen", input, |tree, runs| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            runs.run(&["gen", path]);
        }
    });
    step.tool(k, purebin::include_aligned!("../bin/gen"), 2, |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => sys::console::ioctl_not_a_tty, // stderr, for an error message
            EXIT_GROUP      => sys::process::exit,
        });
    });

    step.demand(); // the driver reads its tree (not a mount)
    let script: &'static Script = alloc_script(Script { input, step, n: Cell::new(0) });
    k.when_settled(move || script.settled()); // once nothing else has anything to do
}

fn alloc_script(s: Script) -> &'static Script {
    extern crate alloc;
    alloc::boxed::Box::leak(alloc::boxed::Box::new(s))
}

/// Edits the input one step at a time, each time the step has settled
/// (registered after it, so it acts only when the step has nothing to do).
struct Script {
    input: &'static Ram,
    step: &'static purebin_map::Map,
    n: Cell<usize>,
}

impl Script {
    /// The output tree: its files and sizes.
    fn show(&self) {
        let out = self.step.reader().tree().mount();
        for path in purebin_map::files(out) {
            let size = out.lookup(&path.as_bytes()[1..]).map(|n| out.stat(n).size).unwrap_or(0);
            println!("   {path} ({size} bytes)");
        }
    }

    fn print_file(&self, path: &str) {
        let out = self.step.reader().tree().mount();
        let text = out.lookup(&path.as_bytes()[1..]).ok().and_then(|n| out.contents(n)).unwrap_or(b"(missing)\n");
        println!("   {path}:");
        for line in core::str::from_utf8(text).unwrap_or("?").lines() {
            println!("     {line}");
        }
    }
}

impl Script {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        let s = self.step;
        if !s.settled() {
            return false;
        }
        let n = self.n.get();
        self.n.set(n + 1);
        println!("   [gen ran {}x, {} cache hits, published {}x]", s.runs(), s.hits(), s.publishes());
        let input = self.input;
        match n {
            0 => {
                self.show();
                self.print_file("/schema/a.h");
                println!("-- edit schema/b.def (only its run read it)");
                input.file("/schema/b.def", b"struct beta\nfield one\nfield two\n");
            }
            1 => {
                self.print_file("/schema/b.count");
                println!("-- edit common.inc (a.def and c.def include it)");
                input.file("/common.inc", b"id u64\nversion u32\n");
            }
            2 => {
                self.print_file("/schema/c.h");
                println!("-- edit README (no run read it; it's in the output)");
                input.file("/README", b"Still not read by any run.\n");
            }
            3 => {
                println!("-- add schema/d.def");
                input.file("/schema/d.def", b"struct delta\n");
            }
            4 => {
                self.show();
                println!("-- put back the first schema/b.def (a run with those reads is cached)");
                input.file("/schema/b.def", include_bytes!("../files/schema/b.def"));
            }
            5 => {
                self.print_file("/schema/b.count");
                println!("-- add schema/a.h to the input (a.def's run writes it: a conflict)");
                input.file("/schema/a.h", b"// hand-written\n");
            }
            6 => {
                println!("-- remove it again");
                let _ = FileSystem::unlink(input, b"schema/a.h");
            }
            7 => {
                println!("-- make schema/b.def fail");
                input.file("/schema/b.def", b"struct beta\nfail\n");
            }
            8 => {
                println!("-- fix schema/b.def (as edited before: cached)");
                input.file("/schema/b.def", b"struct beta\nfield one\nfield two\n");
            }
            9 => {
                println!("-- make it fail again (the failed run is cached too)");
                input.file("/schema/b.def", b"struct beta\nfail\n");
            }
            10 => {
                println!("-- remove schema/b.def (its run isn't asked for any more)");
                let _ = FileSystem::unlink(input, b"schema/b.def");
            }
            _ => {
                self.show();
                println!("-- done");
                purebin::exit(0);
            }
        }
        true
    }
}
