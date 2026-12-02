//! Kernel with work nobody needs: two runs whose exit codes are the
//! kernel's (merged: the first failure), a run nobody needs, a map whose
//! tree nobody mounts, and a store path nobody mounts. Only the two
//! execute; the map doesn't run its tool and the store path isn't
//! fetched (`purebin_graph::Node`). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, println};
use purebin_graph::Node;
use purebin_posix::fs::Source;

purebin_machine::entry!(setup);

const HELLO: &str = "/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3";

fn setup(k: &mut Kernel) {
    // The goal: two runs of the tool "say" whose exit codes make the
    // kernel's, merged (the first failure: 3), and one nobody needs,
    // which never executes.
    let say = say(k);
    let hello = say.run(&["say", "hello from the goal"], &[]);
    let fails = say.run(&["say", "fails ran", "3"], &[]);
    let _unneeded = say.run(&["say", "unneeded ran"], &[]);

    // A map whose tree nobody mounts.
    let input = Source::new();
    input.file("/a.def", b"struct alpha\n");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    let generate = purebin_posix::run::Tool::new(k, "gen", purebin_machine::include_aligned!("../bin/gen"), &["/"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            MKDIRAT         => files.mkdirat(),
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
    let _step = purebin_map::Map::new("gen", input, move |tree, g| {
        for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
            let run = g.run(generate, &["gen", path], &[input.into()]);
            g.merge(run);
        }
    });

    // A store path nobody mounts.
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let closure = downloads.nix().closure(HELLO);

    // The output: both runs' codes merged; once known, a report of
    // what ran.
    let ran = purebin_posix::graph::first_failure(&[hello, fails]);
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(ran)], move |_, _| {
        println!("map: gen ran {}x; hello's store path here: {}", generate.runs(), closure.ready());
    }));
}

/// The tool "say" (`user/say.c`): prints its first argument, exits with
/// its second (0 if none).
fn say(k: &mut Kernel) -> &'static purebin_posix::run::Tool {
    purebin_posix::run::Tool::new(k, "say", purebin_machine::include_aligned!("../bin/say"), &[], |p, fds, _| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            WRITEV          => fds.writev(),
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    })
}

