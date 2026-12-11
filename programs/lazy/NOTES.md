# lazy

Two runs of a tool (`user/say.rs`: prints its first argument, exits with
its second) make the kernel's exit code
(`purebin_run::graph::first_failure(&[hello, fails])`, evaluated: the second
exits with 3, so the kernel does). Next to them, nothing anyone needs:
a third run nobody needs, a map (`purebin_map`, codegen's `gen`
over one `.def` file) whose tree no program mounts, and a Nix store
path (GNU hello) no program mounts. None of them runs (evaluation
pulls: `purebin_graph::Node`): the third run never executes, the
map doesn't run its tool, and the store path isn't fetched. A report
(`purebin_machine::exit_code::phases` with one phase) prints what ran once both runs ended; the kernel
then exits with their merged code.

`bin/gen` is `programs/codegen`'s (a link); `bin/say` is built by
xtask from `user/say.rs` (rustc).
