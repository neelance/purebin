//! Kernel for a mapped step whose tool reads an input besides the map's
//! own: `gen` includes `/config/x.inc`, from a `Source` the harness edits,
//! each run's input at its tool's second mount point. An edit must bring a
//! new run, so the cache key must hold what was read there. So must an
//! edit of the map's input while a run goes. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::Cell;
use core::str;

use purebin_machine::syscall::{Ctx, Errno, SysResult};
use purebin_machine::{Failure, Kernel, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fs::{Source, Tree};
use purebin_posix::{fd, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let input = Source::new();
    input.file("/a.def", b"struct alpha\ninclude config/x.inc\n");
    // Two versions of the config: field one, then field two.
    let c0 = Tree::empty().file("/x.inc", b"field one\n");
    let config = Source::new();
    config.set(c0.clone());
    let edits = [("edit /config/x.inc", c0.file("/x.inc", b"field two\n"))];
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    // The first run's input changes while it runs, after its reads: at its
    // first mkdirat, of `/`, its output's directory. Its result is stale
    // before it is stored, so it runs again before anything is published.
    let edited: &'static Cell<bool> = Box::leak(Box::new(Cell::new(false)));
    let edit = move |_ctx: &mut Ctx<'_>, _args: [u64; 6]| -> SysResult {
        if !edited.replace(true) {
            input.file(
                "/a.def",
                b"struct alpha\nfield zero\ninclude config/x.inc\n",
            );
            println!("-- /a.def edited while gen ran");
        }
        Err(Errno::EEXIST) // `/` is there
    };
    let generate = Tool::new(k, "/bin/gen", move |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT  => files.openat(),
            MKDIRAT => edit,
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/gen",
            purebin_machine::include_aligned!("../../codegen/bin/gen"),
        ),
    );
    // The config is an input of every run besides the map's own, at
    // /config.
    let step = Map::new("gen", input, move |tree| {
        tree.files()
            .into_iter()
            .filter_map(|p| String::from_utf8(p).ok())
            .filter(|p| p.ends_with(".def"))
            .map(|path| {
                generate
                    .mount("/", input)
                    .mount("/config", config)
                    .run(&[&path])
                    .into()
            })
            .collect()
    });
    // The step's tree, observed for each version of the config: a.h as
    // published, then the next version.
    async move {
        let mut edits = edits.into_iter();
        loop {
            let out = purebin_run::tree(step.reader()).await;
            let status = u32::from(out.is_none());
            let text = out.and_then(|t| t.read("/a.h"));
            let text = text.as_deref().unwrap_or(b"(missing)\n");
            println!(
                "[gen ran {}x, published {}x] a.h:",
                generate.runs(),
                step.publishes()
            );
            for line in str::from_utf8(text).unwrap_or("?").lines().skip(1) {
                println!("  {line}");
            }
            let Some((label, tree)) = edits.next() else {
                return purebin_machine::exit::status(status);
            };
            config.set(tree);
            println!("-- {label}");
        }
    }
}
