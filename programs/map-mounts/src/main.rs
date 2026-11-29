//! Kernel for a mapped step whose tool reads an input besides the map's
//! own: `gen` includes `/config/x.inc`, a `Source` the harness edits
//! (each run's input at its tool's second mount point). An
//! edit must bring a new run (and the cache key must hold what was read
//! there); so must an edit of the map's input while a run goes. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Source, Tree};
use purebin_timeline::Timeline;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Source::new();
    input.file("/a.def", b"struct alpha\ninclude config/x.inc\n");
    // Two versions of the config: field one, then field two.
    let c0 = Tree::empty().file("/x.inc", b"field one\n");
    let config = Timeline::new(&[("the first", c0.clone()), ("edit /config/x.inc", c0.file("/x.inc", b"field two\n"))]);
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    // The first run's input changes while it runs (after its reads, at
    // its mkdirat of /out): its stored result answers nothing current, so
    // it runs again before anything is published.
    let edited: &'static core::cell::Cell<bool> = alloc::boxed::Box::leak(alloc::boxed::Box::new(core::cell::Cell::new(false)));
    let edit = move |_ctx: &mut purebin::syscall::Ctx, _args: [u64; 6]| -> purebin::syscall::SysResult {
        if !edited.replace(true) {
            input.file("/a.def", b"struct alpha\nfield zero\ninclude config/x.inc\n");
            println!("-- /a.def edited while gen ran");
        }
        Err(purebin::syscall::Errno::EEXIST) // /out is there
    };
    let generate = purebin_map::Tool::new(k, cache, "gen", purebin::include_aligned!("../bin/gen"), &["/", "/config"], move |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => edit,
            IOCTL           => sys::console::ioctl_not_a_tty,
            EXIT_GROUP      => sys::process::exit,
        });
    });
    // The config: an input of every run besides the map's own, at
    // /config.
    let step = purebin_map::Map::new("gen", input, move |tree, g| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            let run = g.run(generate, &["gen", path], &[input.into(), config.into()]);
            g.merge(run);
        }
    });
    // The output: the step's status, observed for each version of the
    // config: a.h as published, then the next version.
    k.exit_code(purebin_timeline::steps(step, config.len(), move |n, _| {
        let view = step.reader().tree().view();
        let out: &dyn purebin_posix::fs::FileSystem = &view;
        let text = out.lookup(b"a.h").ok().and_then(|n| out.contents(n));
        let text = text.as_deref().unwrap_or(b"(missing)\n");
        println!("[gen ran {}x, published {}x] a.h:", generate.runs(), step.publishes());
        for line in core::str::from_utf8(text).unwrap_or("?").lines().skip(1) {
            println!("  {line}");
        }
        if let Some(label) = config.next(n) {
            println!("-- {label}");
        }
    }));
}
