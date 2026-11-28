# lazy

One plain program (Lua printing a line) is the kernel's goal: it runs,
as every program that produces no value does. Next to it, a map
(`purebin_map`, codegen's `gen` over one `.def` file) whose tree no
program mounts, and a Nix store path (GNU hello) no program mounts.
Nothing needs either (evaluation pulls: `purebin::kernel::Node`): the map doesn't run its
tool, and the store path isn't fetched.

`bin/lua` is `programs/lua`'s, `bin/gen` `programs/codegen`'s (links).
