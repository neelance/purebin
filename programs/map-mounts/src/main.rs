//! Kernel for a mapped step whose tool reads an input besides the map's
//! own: `gen` includes `/config/x.inc`, a `Source` the harness edits
//! (given to every run with `Map::mount`). An
//! edit must bring a new run (and the cache key must hold what was read
//! there). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Source, Timeline, Tree};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Source::new();
    input.file("/a.def", b"struct alpha\ninclude config/x.inc\n");
    // Two versions of the config: field one, then field two.
    let c0 = Tree::empty().file("/x.inc", b"field one\n");
    let config = Timeline::new(&[("the first", c0.clone()), ("edit /config/x.inc", c0.file("/x.inc", b"field two\n"))]);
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
    // The output: the step's status, observed for each version of the
    // config: a.h as published, then the next version.
    k.exit_code(purebin::exit_code::steps(step, config.len(), move |n, _| {
        let out = step.reader().tree().mount();
        let text = out.lookup(b"a.h").ok().and_then(|n| out.contents(n)).unwrap_or(b"(missing)\n");
        println!("[gen ran {}x, published {}x] a.h:", step.runs(), step.publishes());
        for line in core::str::from_utf8(text).unwrap_or("?").lines().skip(1) {
            println!("  {line}");
        }
        if n + 1 < config.len() {
            println!("-- {}", config.label(n + 1));
            config.go_to(n + 1);
        }
    }));
}
