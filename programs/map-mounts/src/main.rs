//! Kernel for a mapped step whose tool reads an input besides the map's
//! own: `gen` includes `/config/x.inc`, a `Source` the harness edits
//! (given to every run with `Map::mount`). An
//! edit must bring a new run (and the cache key must hold what was read
//! there). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Ram, Source};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Ram::new();
    input.file("/a.def", b"struct alpha\ninclude config/x.inc\n");
    let config = Source::new();
    config.file("/x.inc", b"field one\n");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let step = purebin_map::Map::new(cache, "gen", input, |tree, runs| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            runs.run(&["gen", path]);
        }
    });
    // The config: an input of every run besides the map's own.
    step.mount("/config", config);
    step.tool(k, purebin::include_aligned!("../bin/gen"), 1, move |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => sys::console::ioctl_not_a_tty,
            EXIT_GROUP      => sys::process::exit,
        });
    });
    step.demand(); // the driver reads its tree (not a mount)
    let script: &'static Script = alloc::boxed::Box::leak(alloc::boxed::Box::new(Script { config, step, n: Cell::new(0) }));
    k.when_settled(move || script.settled()); // once nothing else has anything to do
}

/// Shows a.h each time the step settles; edits /config/x.inc once.
struct Script {
    config: &'static Source,
    step: &'static purebin_map::Map,
    n: Cell<u32>,
}

impl Script {
    /// Called when the kernel is settled ([`Kernel::when_settled`]): true if it did something.
    fn settled(&self) -> bool {
        if !self.step.settled() {
            return false;
        }
        let out = self.step.reader().tree().mount();
        let text = out.lookup(b"a.h").ok().and_then(|n| out.contents(n)).unwrap_or(b"(missing)\n");
        println!("[gen ran {}x, published {}x] a.h:", self.step.runs(), self.step.publishes());
        for line in core::str::from_utf8(text).unwrap_or("?").lines().skip(1) {
            println!("  {line}");
        }
        let n = self.n.get();
        self.n.set(n + 1);
        if n == 0 {
            println!("-- edit /config/x.inc");
            self.config.file("/x.inc", b"field two\n");
            return true;
        }
        purebin::exit(0);
    }
}
