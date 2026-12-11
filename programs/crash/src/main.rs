//! Kernel for a crash in a graph: runs of the tool `crash`
//! (`user/crash.rs`), one told to crash (a null write, killed by SIGSEGV)
//! and two not. One of those runs beside the crash, the other after it,
//! as phases: the crash fails its run (status 139) and nothing else, and
//! the kernel's exit code is the last run's, 0. A fault ends its process,
//! never the kernel.

#![no_std]
#![no_main]

use purebin_machine::{Kernel, exit_code, println};
use purebin_posix::fs::Tree;
use purebin_posix::{mem, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let crash = Tool::new(k, "/bin/crash", &[], |p, _fds, _files| {
        process::startup(p);
        mem::heap(p);
    })
    .identity("crash 1")
    .files(
        "/bin",
        Tree::empty().file("/crash", purebin_machine::include_aligned!("../bin/crash")),
    );
    k.serve(purebin_run::evaluate(crash.run(&["beside"], &[])));
    k.exit_code(exit_code::phases(
        &[
            purebin_run::evaluate(crash.run(&["crash"], &[])),
            purebin_run::evaluate(crash.run(&[], &[])),
        ],
        |i, status| println!("{}: exit {status}", ["crash", "after it"][i]),
    ));
}
