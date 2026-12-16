//! Kernel for a run that decides on an identity, without the contents.
//! `make` (`lost-blob`'s binary) writes a 1.5 MiB output, and `sum`
//! (`cache-trees`' binary) reads it, cached as one (`fs::cache_as_one`),
//! with the input. `make.txt` changes, and both execute again. Then it
//! changes back while this boot forgets its results (`Cache::evict` of no
//! blob). `make`'s first result is a hit read back from the host, known by
//! its hash. `sum`'s first result holds by the identity of `make`'s
//! output's `/out` (a `(hash, path)` record), without reading `make`'s
//! contents. Then `sum.txt` changes, also forgotten: `sum` executes, over
//! the part of `make`'s output it used, which alone was stored: another
//! run given all of it didn't read it.
//!
//! Then the same for a part that was only compared, never read: `part`'s
//! output changes outside its `/out`, so its consumer hits. A later boot
//! has `part`'s result without executing it. Last, for a folder cut from
//! an overlay with `part`'s output in it. And two that can't wait: a
//! map's mapping and setup's own code, each given an output once its
//! contents are here. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use core::str;

use purebin_machine::{Bytes, Failure, Kernel, Process, println};
use purebin_map::Map;
use purebin_net::Net;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::{fd, fs, mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    cache.use_for_runs();
    let v0 = Tree::empty()
        .file("/make.txt", b"make\n")
        .file("/sum.txt", b"sum\n");
    let v1 = v0.file("/make.txt", b"make, edited\n");
    let v2 = v0.file("/sum.txt", b"sum, edited\n");
    let input = Source::new();
    input.set(v0.clone());
    let edits = [
        ("/make.txt edited", v1),
        ("/make.txt back; this boot's results forgotten", v0),
        ("/sum.txt edited; this boot's results forgotten", v2),
    ];
    let bin = Tree::empty().file(
        "/make",
        purebin_machine::include_aligned!("../../lost-blob/bin/make"),
    );
    let make = Tool::new(k, "/bin/make", c_syscalls)
        .mount("/src", input)
        .mount_read_only("/bin", bin.clone())
        .run(&["a line"]); // another output for another `make.txt`
    // `make` again, given all of the first's output, which it doesn't read.
    let again = Tool::new(k, "/bin/make", c_syscalls)
        .mount("/src", input)
        .mount("/given", make.output())
        .mount_read_only("/bin", bin)
        .run(&["a line"]);
    // `sum`'s binary is in its input too, as a package's in `node_modules`.
    let sum_in = Source::new();
    sum_in.set(Tree::empty().file(
        "/bin/sum",
        purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
    ));
    let out = fs::overlay(&[make.output().at("/out"), sum_in]);
    let sum = Tool::new(k, "/in/bin/sum", c_syscalls)
        .mount("/in", fs::cache_as_one(out))
        .mount("/in/src", input)
        .run(&[]);
    // `part`'s output changes with its input outside `/out` only. Its
    // consumer is given `/out`, and `/none`, where nothing is: over `/out`
    // and on its own.
    let part_input = Source::new();
    // Each boot's outputs are its own: a part's hash is recorded under the
    // output's, whatever kernel made it, and an earlier test's record would
    // hide one this boot failed to keep.
    let boot = purebin_machine::clock::unix_ns();
    let part_version = move |text: &str| {
        let text = alloc::format!("{text}{boot}\n");
        let bytes = Bytes::copy_of(text.as_bytes()).expect("RAM");
        Tree::empty().file_bytes("/part.txt", bytes)
    };
    part_input.set(part_version("0\n"));
    let part = Tool::new(k, "/bin/part", c_syscalls)
        .mount("/src", part_input)
        .mount_read_only(
            "/bin",
            Tree::empty().file("/part", purebin_machine::include_aligned!("../bin/part")),
        )
        .run(&[]);
    let more = Source::new();
    more.set(Tree::empty());
    let compares = Tool::new(k, "/bin/sum", c_syscalls)
        .mount(
            "/in",
            fs::cache_as_one(fs::overlay(&[
                part.output().at("/out"),
                part.output().at("/none"),
            ])),
        )
        .mount("/in/more", more)
        .mount("/none", fs::cache_as_one(part.output().at("/none")))
        .mount_read_only(
            "/bin",
            Tree::empty().file(
                "/sum",
                purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
            ),
        )
        .run(&[]);
    // A folder cut from an overlay with `part`'s output in it, cached as
    // one: known by the overlay and the path.
    let cut = Tool::new(k, "/bin/sum", c_syscalls)
        .mount(
            "/in",
            fs::cache_as_one(fs::at(fs::overlay(&[part_input, part.output()]), "/out")),
        )
        .mount_read_only(
            "/bin",
            Tree::empty().file(
                "/sum",
                purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
            ),
        )
        .run(&[]);
    // What the overlay has where `part` writes nothing: its input's file.
    let beside = fs::at(fs::overlay(&[part_input, part.output()]), "/part.txt");
    // A map over the output of `sum` with an argument, which writes that
    // file: its mapping looks at the output's names.
    let named = Source::new();
    named.set(Tree::empty());
    let writes = Tool::new(k, "/bin/sum", c_syscalls)
        .mount("/out", named)
        .mount_read_only(
            "/bin",
            Tree::empty().file(
                "/sum",
                purebin_machine::include_aligned!("../../cache-trees/bin/sum"),
            ),
        )
        .run(&["/out/new.txt"]);
    let map = Map::new("names", writes.output(), move |tree| {
        println!("the map sees {} file", tree.files().len());
        [writes.output().at("/out").into()].into()
    });
    async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            let status = purebin_run::wait(sum).await;
            println!(
                "make: ran {}x, {} hits; sum: ran {}x, {} hits; make's contents read {}x",
                make.executions(),
                make.hits(),
                sum.executions(),
                sum.hits(),
                cache.contents_read()
            );
            if step == 0 {
                // Only the part `sum` read is stored, not all of `make`'s
                // output, which `again` was given but didn't read.
                purebin_run::wait(again).await?;
                let all = make.output().tree();
                println!(
                    "make's output stored: all of it {}, its /out {}",
                    cache.contents_kept(&all.hash()),
                    cache.contents_kept(&all.at("/out").hash())
                );
            }
            if step >= 1 {
                cache.evict(b"none");
            }
            let Some((label, tree)) = edits.next() else {
                status?;
                break;
            };
            input.set(tree);
            println!("-- {label}");
            step += 1;
        }
        let steps: [(&str, &str, bool); 5] = [
            ("part: the first version", "0\n", false),
            ("part: the second, only /outside.txt differs", "1\n", false),
            ("part: the third, so too", "2\n", false),
            ("part: the first again, results forgotten: its /out was read", "0\n", true),
            ("part: the second again, results forgotten: its /out was compared", "1\n", true),
        ];
        for (label, text, forget) in steps {
            println!("-- {label}");
            if forget {
                cache.evict(b"none");
            }
            part_input.set(part_version(text));
            purebin_run::wait(compares).await?;
            println!(
                "part: ran {}x, {} hits; its consumer: ran {}x, {} hits",
                part.executions(),
                part.hits(),
                compares.executions(),
                compares.hits()
            );
        }
        println!("-- part: its consumer's other input, results forgotten");
        cache.evict(b"none");
        more.set(Tree::empty().file("/more.txt", b"more\n"));
        part_input.set(part_version("2\n"));
        purebin_run::wait(compares).await?;
        println!(
            "part: ran {}x, {} hits; its consumer: ran {}x, {} hits",
            part.executions(),
            part.hits(),
            compares.executions(),
            compares.hits()
        );
        for (label, text) in [
            ("a folder of an overlay: the first version", "0\n"),
            ("a folder of an overlay: the second", "1\n"),
            ("a folder of an overlay: the first again, results forgotten", "0\n"),
        ] {
            println!("-- {label}");
            cache.evict(b"none");
            part_input.set(part_version(text));
            purebin_run::wait(cut).await?;
            println!(
                "part: ran {}x, {} hits; its consumer: ran {}x, {} hits",
                part.executions(),
                part.hits(),
                cut.executions(),
                cut.hits()
            );
        }
        let there = Tree::empty().file("/new.txt", b"before\n");
        for (label, before) in [
            ("a map over an output: the first version", Tree::empty()),
            ("a map over an output: its file was there", there),
            ("a map over an output: the first again, results forgotten", Tree::empty()),
        ] {
            println!("-- {label}");
            cache.evict(b"none");
            named.set(before);
            let tree = purebin_run::tree(map.reader()).await?;
            println!(
                "the map's input: ran {}x, {} hits; /new.txt has {} bytes",
                writes.executions(),
                writes.hits(),
                tree.read("/new.txt").map_or(0, |b| b.len())
            );
        }
        println!("-- part: read in an overlay, where it has nothing; results forgotten");
        for _ in 0..2 {
            cache.evict(b"none"); // the second time, it was stored
            part_input.set(part_version("3\n"));
            let text = purebin_run::tree(beside).await?.read("");
            println!(
                "/part.txt: {:?}; part: ran {}x, {} hits",
                text.as_deref().and_then(first_line),
                part.executions(),
                part.hits()
            );
            part_input.set(part_version("0\n"));
            purebin_run::wait(part).await?;
        }
        println!("-- part: all of it read here, results forgotten: only its /out was stored");
        for _ in 0..2 {
            cache.evict(b"none"); // the second time, it was stored
            part_input.set(part_version("2\n"));
            let text = purebin_run::tree(part.output()).await?.read("/outside.txt");
            println!(
                "/outside.txt: {:?}; part: ran {}x, {} hits",
                text.as_deref().and_then(first_line),
                part.executions(),
                part.hits()
            );
            part_input.set(part_version("0\n"));
            purebin_run::wait(part).await?;
        }
        println!("-- make: all of its output stored, and its /out's hash; results forgotten");
        let folder = fs::at(make.output(), "/out");
        let version = |text: &str| {
            let text = alloc::format!("{text} {boot}\n");
            Tree::empty().file_bytes("/make.txt", Bytes::copy_of(text.as_bytes()).expect("RAM"))
        };
        input.set(version("first"));
        purebin_run::tree(make.output()).await?;
        purebin_run::until(Box::new([folder as _])).await;
        input.set(version("second"));
        purebin_run::until(Box::new([folder as _])).await; // the first is forgotten
        let (ran, hits) = (make.executions(), make.hits());
        cache.evict(b"none");
        input.set(version("first"));
        let small = purebin_run::tree(folder).await?.read("/small.txt");
        println!(
            "its /out read: {}; make: ran {}x more, {} hits more",
            small.is_some_and(|b| b.starts_with(b"first")),
            make.executions() - ran,
            make.hits() - hits
        );
        Ok(())
    }
}

fn first_line(b: &[u8]) -> Option<&str> {
    str::from_utf8(b).ok()?.lines().next()
}

/// What `make` and `sum` (musl, stdio) call.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT     => files.openat(),
        MKDIRAT    => files.mkdirat(),
        NEWFSTATAT => files.newfstatat(),
        FSTAT      => fds.fstat(),
        FCNTL      => fds.fcntl(),
        GETDENTS64 => fds.getdents64(),
    });
}
