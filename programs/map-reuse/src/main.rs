//! Kernel for two runs of one tool executed in one pooled process
//! image: the result of one must not become the other's. See NOTES.md.

#![no_std]
#![no_main]

use core::str;

use purebin_machine::{Failure, Kernel, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fs::{Source, Tree};
use purebin_posix::{fd, mem, process, thread};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let input = Source::new();
    input
        .file("/a.txt", b"from a\n")
        .file("/b.txt", b"from b\n");
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    let copy = Tool::new(k, "/bin/slowcopy", |p, fds, files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            NANOSLEEP => thread::nanosleep,
            OPENAT    => files.openat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/slowcopy",
            purebin_machine::include_aligned!("../bin/slowcopy"),
        ),
    );
    // The scheduler advances the first run that can go, in the order of the
    // map's layers, each after its input (slow, on_slow, quick,
    // on_quick):
    // - slow (300 ms) and quick (50 ms) run at once; quick ends first.
    // - on_quick runs (its input is quick), in quick's released image.
    // - slow ends. on_slow, ahead of on_quick, has the same arguments (one
    //   cache key) and waits for on_quick's run.
    // - on_quick ends. on_slow, first, finds no record that holds for its
    //   input (slow's x.txt, not quick's) and runs in the image on_quick
    //   just released, before on_quick has taken its result.
    // on_quick's y.txt must still come from quick's x.txt.
    let step = Map::new("reuse", input, move |_| {
        let slow = copy.mount("/", input).run(&["1", "300", "/a.txt", "/x.txt"]);
        let quick = copy.mount("/", input).run(&["2", "50", "/b.txt", "/x.txt"]);
        let on_slow = copy.mount("/", slow.output()).run(&["3", "400", "/x.txt", "/y.txt"]);
        let on_quick = copy.mount("/", quick.output()).run(&["3", "400", "/x.txt", "/y.txt"]);
        // on_quick's output last: its y.txt wins.
        [on_slow.into(), on_quick.into()].into()
    });
    async move {
        let out = purebin_run::tree(step.reader()).await;
        let status = u32::from(out.is_none());
        let y = out.and_then(|t| t.read("/y.txt"));
        println!(
            "y.txt: {}",
            y.as_deref()
                .map_or("(none)", |b| str::from_utf8(b).unwrap_or("?"))
                .trim_end()
        );
        println!("slowcopy ran {}x", copy.runs());
        purebin_machine::exit::status(status)
    }
}
