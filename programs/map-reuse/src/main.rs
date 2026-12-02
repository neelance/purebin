//! Kernel for two runs of one tool executed in one pooled process
//! image: the result of one must not become the other's. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, println};
use purebin_map::Map;
use purebin_posix::run::Tool;
use purebin_posix::fs::Source;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let input = Source::new();
    input.file("/a.txt", b"from a\n").file("/b.txt", b"from b\n");
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs(); // every run answered from the cache when it can be
    let copy = Tool::new(k, "slowcopy", purebin_machine::include_aligned!("../bin/slowcopy"), &["/"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
            NANOSLEEP       => purebin_posix::thread::nanosleep,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            MMAP            => purebin_posix::mem::mmap,
            MUNMAP          => purebin_posix::mem::munmap,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            READV           => fds.readv(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            LSEEK           => fds.lseek(),
            CLOSE           => fds.close(),
            IOCTL           => purebin_posix::console::ioctl_not_a_tty,
            EXIT_GROUP      => purebin_posix::process::exit,
        });
    });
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
        let slow = g.run(copy, &["slowcopy", "1", "300", "/a.txt", "/x.txt"], &[input.into()]);
        let quick = g.run(copy, &["slowcopy", "2", "50", "/b.txt", "/x.txt"], &[input.into()]);
        let on_slow = g.run(copy, &["slowcopy", "3", "400", "/x.txt", "/y.txt"], &[slow.output().at("/out").into()]);
        let on_quick = g.run(copy, &["slowcopy", "3", "400", "/x.txt", "/y.txt"], &[quick.output().at("/out").into()]);
        let _ = on_slow;
        g.merge(on_quick);
    });
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(step)], move |_, _| {
        let y = step.reader().tree().read("/y.txt");
        println!("y.txt: {}", y.as_deref().map_or("(none)", |b| core::str::from_utf8(b).unwrap_or("?")).trim_end());
        println!("slowcopy ran {}x", copy.runs());
    }));
}
