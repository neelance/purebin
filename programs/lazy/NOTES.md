# lazy

Two programs (`user/say.c`: prints its first argument, exits with its
second) make the kernel's exit code
(`k.exit_code(exit_code::first_failure(&[hello, fails]))`: the second
exits with 3, so the kernel does). Next to them, nothing anyone needs:
a third program nobody names, a map (`purebin_map`, codegen's `gen`
over one `.def` file) whose tree no program mounts, and a Nix store
path (GNU hello) no program mounts. None of them runs (evaluation
pulls: `purebin::kernel::Node`): the third program never starts, the
map doesn't run its tool, and the store path isn't fetched. A report
(`purebin_timeline::then`) prints what ran once both programs ended; the kernel
then exits with their merged code.

`bin/gen` is `programs/codegen`'s (a link); `bin/say` is built by
xtask from `user/say.c` (zig).
