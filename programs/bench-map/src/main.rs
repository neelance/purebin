//! Kernel for a benchmark: a map of many short Node runs, as a build step
//! over many files is (a template per page). `files/item.js` renders one
//! generated item to HTML; each of the [`ITEMS`] runs continues a snapshot
//! taken after Node's start and the script's setup (`Tool::snapshot`), at
//! most [`AT_ONCE`] at once. A warm-up run first fetches Node and takes
//! the snapshot; then the map's runs are timed. The runs aren't answered
//! from the action cache, so every boot executes them. The output is
//! timings, so it isn't a test. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::Relaxed;

use purebin_fetch::download::Downloads;
use purebin_machine::{Kernel, clock, cores, exit_code, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_node::Node;
use purebin_posix::fs::{Source, Tree};

purebin_machine::entry!(setup);

/// The map's runs.
const ITEMS: usize = 200;
/// Executions at once: Node starts about a dozen threads each, within
/// `MAX_THREADS`. More than 8 still help on 18 cores (NOTES.md).
const AT_ONCE: usize = 16;
/// Rows per item: the work a run does after the snapshot.
const ROWS: usize = 3000;

fn setup(k: &mut Kernel) {
    let net = Net::new();
    // For Node's store paths only: the runs always execute.
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let node = Node::v26(Downloads::new(k, cache, net));
    let items = Source::new();
    items.file("/warmup.json", item(0));
    for i in 1..=ITEMS {
        items.file(String::leak(format!("/{i:03}.json")), item(i));
    }

    let render = node.node_tool(k, &["/nix/store", "/in"], |p, _, files| {
        purebin_machine::syscalls!(p, {
            MKDIRAT => files.mkdirat(),
        });
    });
    render
        .files(
            "/bench",
            Tree::empty().file("/item.js", include_bytes!("../files/item.js")),
        )
        .snapshot(&["/bench/item.js"])
        .max_executions(AT_ONCE);
    let inputs = [node.store().into(), items.into()];
    let warmup = render.run(&["warmup"], &inputs);
    let map = Map::new("items", items, move |tree, g| {
        for path in purebin_map::files(tree) {
            let name = path.trim_start_matches('/').trim_end_matches(".json");
            if name != "warmup" {
                let run = g.run(render, &[name], &inputs);
                g.merge(run);
            }
        }
    });

    static START: AtomicU64 = AtomicU64::new(0);
    k.exit_code(exit_code::phases(
        &[purebin_run::evaluate(warmup), purebin_run::evaluate(map)],
        move |phase, code| {
            let now = clock::uptime_ns();
            if phase == 0 {
                START.store(now, Relaxed);
                return;
            }
            let ms = (now - START.load(Relaxed)) / 1_000_000;
            let pages = map.reader().tree().files().len();
            let (taken, continued) = render.snapshots();
            println!(
                "{ITEMS} runs in {ms} ms ({} ms per run) on {} cores, at most {} at once; \
                 {pages} pages; snapshots: {taken} taken, {continued} continued; code {code}",
                ms / ITEMS as u64,
                cores::count(),
                render.most_at_once(),
            );
        },
    ));
}

/// Item `i`'s JSON: a title and [`ROWS`] rows.
fn item(i: usize) -> &'static [u8] {
    let mut s = format!("{{\"id\":{i},\"title\":\"Item {i}\",\"rows\":[");
    for r in 0..ROWS {
        if r > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"name\":\"row {r} of <{i}>\",\"value\":{},\"tags\":[\"a{}\",\"b&{}\"]}}",
            (i * 31 + r * 7) % 1000,
            r % 5,
            i % 3
        ));
    }
    s.push_str("]}");
    String::leak(s).as_bytes()
}
