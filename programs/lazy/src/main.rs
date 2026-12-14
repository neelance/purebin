//! Kernel with work nobody needs: two runs whose exit codes make the
//! kernel's (the first failure), a run nobody needs, a map whose tree
//! nobody mounts, and a store path nobody mounts. Only the two execute;
//! the map doesn't run its tool and the store path isn't fetched
//! (`purebin_graph::Node`). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;

use purebin_fetch::download::Downloads;
use purebin_graph::Node;
use purebin_machine::{Failure, Kernel, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fs::{Source, Tree};
use purebin_posix::{fd, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// nixpkgs' hello, from Hydra evaluation 1832688 of `nixpkgs:unstable`.
const HELLO: &str = purebin_fetch::pin!(aarch64: "/nix/store/cwn3i5s0ad1p1rn9ydg1wd3ql0rm2lri-hello-2.12.3", x86_64: "/nix/store/dcg4mi1h810kl0q5skk995b8nb2idg1g-hello-2.12.3");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    // The goal: two runs of the tool "say" whose exit codes make the
    // kernel's (the first failure: 3), and one nobody needs, which never
    // executes. The second takes the first's output, so it runs after it
    // and their lines come in this order.
    let say = say(k);
    let hello = say.mount("/in", Tree::empty()).run(&["hello from the goal"]);
    let fails = say.mount("/in", hello).run(&["fails ran", "3"]);
    let _unneeded = say.mount("/in", Tree::empty()).run(&["unneeded ran"]);

    // A map whose tree nobody mounts.
    let input = Source::new();
    input.file("/a.def", b"struct alpha\n");
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    let generate = Tool::new(k, "/bin/gen", |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT  => files.openat(),
            MKDIRAT => files.mkdirat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/gen",
            purebin_machine::include_aligned!("../../codegen/bin/gen"),
        ),
    );
    let _step = Map::new("gen", input, move |tree| {
        tree.files()
            .into_iter()
            .filter_map(|p| String::from_utf8(p).ok())
            .filter(|p| p.ends_with(".def"))
            .map(|path| generate.mount("/", input).run(&[&path]).into())
            .collect()
    });

    // A store path nobody mounts.
    let downloads = Downloads::new(k, cache, net);
    let closure = downloads.nix().closure(HELLO);

    // Both runs' codes combined; once known, a report of what ran.
    let ran = [hello, fails];
    async move {
        let status = purebin_run::first_failure(&ran).await;
        println!(
            "map: gen ran {}x; hello's store path here: {}",
            generate.runs(),
            closure.ready()
        );
        status
    }
}

/// The tool "say" (`user/say.rs`) prints its first argument and exits with
/// its second (0 if none). Its input (at `/in`) only orders runs.
fn say(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "/bin/say", |p, fds, _| {
        process::startup(p);
        purebin_machine::syscalls!(p, {
            WRITEV => fds.writev(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file("/say", purebin_machine::include_aligned!("../bin/say")),
    )
}
