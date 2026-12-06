//! Kernel for two runs of one tool executed in one pooled process
//! image: the result of one must not become the other's. See NOTES.md.

#![no_std]
#![no_main]

use core::str;

use purebin_machine::{Kernel, exit_code, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fs::{Source, Tree};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Source::new();
    input
        .file("/a.txt", b"from a\n")
        .file("/b.txt", b"from b\n");
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    let copy = Tool::new(k, "/bin/slowcopy", &["/"], |p, fds, files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            NANOSLEEP => thread::nanosleep,
            OPENAT    => files.openat(),
        });
    })
    .files(
        "/bin",
        Tree::empty().file(
            "/slowcopy",
            purebin_machine::include_aligned!("../bin/slowcopy"),
        ),
    );
    // The map keeps its runs in order (by arguments, then inputs), and the
    // scheduler advances the first one that can go:
    // - slow (300 ms) and quick (50 ms) run at once; quick ends first;
    // - then on_quick runs (its input is quick), in quick's released image;
    // - slow ends; on_slow, ahead of on_quick, has the same arguments (one
    //   cache key) and waits for on_quick's run;
    // - on_quick ends: on_slow, first, finds no record that holds for its
    //   input (slow's x.txt, not quick's) and runs, in the image on_quick
    //   just released, before on_quick has taken its result.
    // on_quick's y.txt must still come from quick's x.txt.
    let step = Map::new("reuse", input, move |_, g| {
        let slow = g.run(copy, &["1", "300", "/a.txt", "/x.txt"], &[input.into()]);
        let quick = g.run(copy, &["2", "50", "/b.txt", "/x.txt"], &[input.into()]);
        let on_slow = g.run(
            copy,
            &["3", "400", "/x.txt", "/y.txt"],
            &[slow.output().into()],
        );
        let on_quick = g.run(
            copy,
            &["3", "400", "/x.txt", "/y.txt"],
            &[quick.output().into()],
        );
        let _ = on_slow;
        g.merge(on_quick);
    });
    k.exit_code(exit_code::phases(
        &[purebin_run::evaluate(step)],
        move |_, _| {
            let y = step.reader().tree().read("/y.txt");
            println!(
                "y.txt: {}",
                y.as_deref()
                    .map_or("(none)", |b| str::from_utf8(b).unwrap_or("?"))
                    .trim_end()
            );
            println!("slowcopy ran {}x", copy.runs());
        },
    ));
}
