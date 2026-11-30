//! Kernel for a run's last good output as an input. `check` copies
//! `/in.txt` of a timeline, failing when it says "fail"; two runs copy
//! check's output on: `strict` takes check itself (its result: when check
//! fails, strict isn't executed), `lenient` takes `check.last_good()` (the
//! tree check's last success left: a failure changes nothing for it, so
//! it isn't executed again and keeps its output). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::exit_code::ExitCode;
use purebin::{Kernel, println};
use purebin_posix as sys;
use purebin_timeline::Timeline;
use sys::fs::{Source, Tree, Var};
use sys::run::{Run, Tool};

purebin::entry!(setup);

/// What `run`'s output says (`/in.txt`), and how often it executed.
fn show(name: &str, run: &Run) {
    let out = run.tree().read("/in.txt").map(|b| alloc::string::String::from_utf8_lossy(&b[..]).trim_end().into()).unwrap_or(alloc::string::String::from("-"));
    println!("   {name}: status {:?}, executed {}x, output {out}", run.status(), run.executions());
}

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let input = Timeline::new(&[("the input", v0.clone()), ("make check fail", v0.file("/in.txt", b"fail\n")), ("a new input", v0.file("/in.txt", b"two\n"))]);
    let copy = Tool::new(k, "copy", purebin_lua::binary(), &["/", "/tool"], |p, fds, files| {
        purebin_lua::register(p, fds, files);
    });
    let script = Source::new();
    script.file("/copy.lua", include_bytes!("../files/copy.lua"));
    let argv = &["lua", "/tool/copy.lua", "/in.txt"];
    let check = copy.run(argv, &[input.into(), script.into()]);
    let strict = copy.run(argv, &[check.into(), script.into()]);
    let lenient = copy.run(argv, &[check.last_good().into(), script.into()]);
    let all = purebin::exit_code::merge(&[check, strict, lenient], |_| 0);
    k.exit_code(purebin_timeline::steps(all, input.len(), move |step, _| {
        show("check", check);
        show("strict", strict);
        show("lenient", lenient);
        if let Some(label) = input.next(step) {
            println!("-- {label}");
        }
    }));
}
