# Trees and runs (design)

Status: design; steps 1 to 5 implemented, step 5 without the lockfile
output (see "Migration"). Replaces the "writable file system" as
something harnesses hand to programs with two ideas: **trees are values**
and **a run writes only into a layer of its own**. See "Migration" for
the steps; every step keeps the tests passing.

## Why

One mutable kind of object, the writable file system (`sys::fs::Ram`),
does four different jobs today:

| Job | Today |
|---|---|
| an input | `app` in `programs/devserver`: a `Ram` the harness edits, mounted writable in npm's namespace |
| scratch space | a program's root `Ram`, put back as set up at each run (`FileSystem::new_run`, the setup log, `mount_point`) |
| an output | `Output`'s writer: a fresh `Ram` per run, published at exit |
| state for the next run | `Output::start_from`: each run starts as a copy of the last published tree |

Each job got a rule of its own, and the bugs were in the gaps between
them:

- **An action could write its own input.** npm's `/app` is the writable
  `app` `Ram`; nothing stops npm from changing it, and the rule watching
  its reads would start it again: a loop that a functional model can't
  express. (Only `npm ci` writing nothing outside `node_modules` hides
  it.)
- **Untracked writable mounts are hidden inputs.** npm's cache in its
  root survived reruns until the root reset. `cache.action` still can't
  tell whether a program has a writable mount that is neither its output
  nor tracked (`IDEAS.md`).
- **A harness reading a program's files can be left with freed bytes.**
  `purebin-git` took its clone's bytes from git's root by reference;
  the root reset frees them at the next run (now copied, by hand).
- **The lockfile has nowhere to go.** `npm install` writes
  `/app/package-lock.json` next to `node_modules`; an output is a whole
  mount (`/app/node_modules`), so a file written beside it is either
  lost (the root) or written into the input.
- **A tree can change under a running program.** A consumer mounts
  `out.reader()`, which shows the latest published tree, also when a
  new one is published halfway through the consumer's run.

## The model

**Trees are values.** A tree is an immutable snapshot: paths, kinds,
contents, link targets. Nothing changes it. Things that change over
time (a host directory, the test's editor, an output) are *sources*:
each change makes a new tree; a program never sees a tree change.

**A run sees trees and writes one layer.** A program's namespace for one
run is:

- **inputs**: trees mounted at paths, read-only, each the snapshot taken
  when the run started (`/app`: the app as it was; `/nix/store`; the
  harness's base files at `/`);
- **the layer**: one private, initially empty tree on top of all of
  them. Every write goes there, anywhere in the namespace: a write under
  an input path copies the file up into the layer (as overlayfs does),
  an unlink there leaves a whiteout. Inputs can't be changed: there is
  nothing to protect.

Spawned processes, forks and execs of the run share its namespace and
its layer: they are part of the run.

**Outputs are paths of the layer's view.** The harness declares which
paths are outputs (`/app/node_modules`, `/app/package-lock.json`). When
the run ends with an exit status, the view at each output path (input
and layer merged) is taken as a tree: the output's new value. Published
or not per its `Publish` rule; stored by the action cache either way
(see `sys::run`: an exit with any status is a result). Everything else
in the layer is dropped: npm's cache, `/tmp`, logs. An aborted run
(`Program::abort`) has no outputs.

**The next run continues from an output by mounting it as an input.**
git's commands on one repository: input `/repo` = the last value of
output `/repo`; `git commit` writes on top; the output `/repo` is the
repository after the commit. This is `Output::start_from` without a
special case. A failed command (non-zero exit, `Publish::Exit`) doesn't
publish, so the next one starts from the last good repository.

**What a run read is what its cache key is.** Inputs come in three
kinds (`sys::fs::Kind`), decided by the source, not by the harness
author, and tracked unless the source says otherwise:

- **fixed**: the content is in the kernel image (files embedded with
  `include_bytes!`, the harness's base files, `ReadOnly` trees), or not
  an input (a run's own root and outputs). The kernel image's hash is
  already part of every cache key: nothing to record. Only file systems
  whose bytes are image data can say so; nothing fetched at run time.
- **named**: content-addressed (the Nix store: `/<hash>-<name>` names its
  contents). Reads are recorded by name only (what exists, as what),
  with the tree's identity (a store path, for a tree inside one): cheap,
  and right whichever store path a harness picked.
- **tracked**: sources that change (host directories, trees the harness
  builds at run time, outputs of other runs, git checkouts: a commit
  given at boot or resolved from a branch isn't in the image), and any
  file system that doesn't say otherwise. Every read of one is recorded
  (`Reads`) automatically: there's no `files.track(fs)` to forget, and
  a file system that forgets its kind costs hashing, never a wrong
  cache hit.

A cached action's key is then complete by construction: the kernel
image and the reads of its tracked inputs. Its result is its outputs,
exit status and terminal output (`sys::run::Run`).

## API sketch

```rust
// Sources: trees over time.
let app = sys::fs::Source::new();                  // built by the harness
app.file("/package.json", include_bytes!("../app/package.json"));
// (or purebin_host::Host::new(host_dir!(...)): a host directory)

// One program's namespace: inputs, outputs; the layer is implicit.
let base = sys::fs::Tree::build(|t| { t.dir("/tmp"); t.file("/root/.npmrc", b"..."); });
let files = sys::fs::Files::new(fds, base);        // base: a pinned input at /
files.input("/app", app);                          // tracked: a snapshot per run
files.input("/nix/store", node.store());           // pinned
let deps = files.output("/app/node_modules", Publish::Exit);
let lock = files.output("/app/package-lock.json", Publish::Exit);

// A consumer mounts an output as an input: its last value, per run.
server_files.input("/app/node_modules", deps);

// git: each command continues from the last repository.
let repo = git_files.output("/repo", Publish::Exit);
git_files.input("/repo", repo);
```

`cache.action(name, program, &[deps, lock])` needs no read sets: the
program's tracked inputs are its key.

## What goes away

| Today | Then |
|---|---|
| `Ram` shared between harness and programs | `Source` (harness edits make new trees) and `Tree` (values) |
| root reset per run: `FileSystem::new_run`, `Ram`'s setup log, `mount_point` | a new run gets a new, empty layer |
| `Output::writer`, `Output::new_later`, `produced_by` | outputs are paths of the layer |
| `Output::start_from` | the output mounted as an input |
| `files.track(fs)` | tracked by kind of source |
| "copy what you keep from a root" | the harness reads outputs, which are values |
| `Fds::stdout(file)` into a file the harness reads (`purebin-git`) | stdout to a file under an output path |

`Generated` (`/proc`, the dashboard's `/state`) stays as it is: a file
made by the kernel at each open. It's an input that isn't a value, so a
cached action can't have one (the cache refuses it); the dashboard and
the file tree aren't cached actions.

## How the programs map

| Program | Inputs | Outputs |
|---|---|---|
| devserver npm | `/` base, `/nix/store`, npm, `/app` (tracked) | `/app/node_modules` (+ `/app/package-lock.json` with `npm install`) |
| devserver server | `/` base, store, `/app` (tracked), `/app/node_modules` = npm's output | none (a server) |
| git-clone | `/` base with `~/.gitconfig` and `/hooks`, store, `/repo` and `/copy` = their own last outputs | `/repo`, `/copy`, `/tmp/hook.txt` |
| restart (Lua) | `/run.lua`, `/state` = its last output | `/state` |
| purebin-git | base, store | `/repo<n>`, `/out/stdout` |
| download fetcher | base, `/in/list` | `/out` |
| purebin-map runs | the input tree at `/` | `/out` (as today) |
| npm-install, esbuild, sqlite3-rw | base, store, the project | the exported paths (`files.export` becomes an output sent to the host) |

## Open questions

- **Snapshots of host directories.** A `Ram`-built source snapshots in
  O(entries) and shares bytes (`Ram::copy_of`). A host directory over
  9P can't be frozen cheaply. Proposal: no snapshot; reads go to the
  host as today, and if a tracked read changes during the run, the run
  is stale: its result isn't stored, and the rule starts it again (the
  rerun rule nearly does this today). Correct, without copying.
- **Writing under an input that isn't the root** (`/app/package-lock.json`
  with `/app` mounted from a `Source`): the root's layer is a copy of
  its base (step 2); a mounted input could get the same, a per-run
  copy of its snapshot that the run writes (both are `Ram`s sharing
  bytes), instead of an overlay. Decided in step 3.
- **Freeing trees.** Snapshots are never freed today. With a snapshot
  per input per run that adds up for a long `devserver-host` session:
  trees should be reference counted (a run, a record, a published value
  holds one).
- **Output paths that are files** (`package-lock.json`): a tree with one
  file, or a file value. A tree of one file keeps one kind of value.
- **Large layers.** npm's cache is written and dropped each run: the
  layer's RAM is freed at the end of the run (today's root reset does
  the same).

## Migration

Each step keeps `cargo xtask test --accel` passing and is a commit of
its own; code size is measured before and after (`PLAN.md` entries).

1. **Trees and sources** (done). `sys::fs::Source`: a tree the harness
   builds and edits; programs can't write it. `Files::mount` gives a
   program a per-run view of anything that changes (a `Source`, an
   output's reader): one snapshot (`Ram::copy_of`, sharing bytes) per
   run, taken at the run's first look, read-only; `Reads` compare what
   the run saw with the latest state. `Files::mount_live` is for a
   program that shows the current state (the file tree). The devserver
   app is a `Source` (npm can no longer write its input). A `Tree` type
   of its own waits for step 3, where outputs become values. Code: +125
   lines.
2. **The layer** (done, for the root). A program whose root is a `Ram`
   (the base) sees and writes `base.view()`: a `Ram` that each run
   starts as a fresh copy of the base, sharing the bytes until written
   (as embedded files are), so no overlay is needed: no whiteouts, no
   merged listings. What a run writes never reaches the base and is
   gone at the next run; the harness reads it in `base.view()` until
   then. The program and the processes it starts share it. The root
   reset's setup log went (`Ram`'s entries are the base itself). First
   tried as an overlay (base read live, layer on top): 298 lines; the
   copy is a few dozen. Writing under other mounts (`/app`) is still
   `EROFS`: that's for step 3, where an output path can be under an
   input. Code: -9 lines.
3. **Outputs as paths** (done). `files.output(path, out)` puts an output
   at a path of a program's namespace; that program is its producer (no
   `producer` argument, no `new_later`/`produced_by`), and processes it
   starts write the same tree, but only the program's own exit
   (`!Program::is_spawned()`) ends the run and publishes. `Files` starts
   and ends the output's runs; `Output` no longer watches programs.
   `start_from` stays: it is how "the output mounted as an input" is
   said. Not done here, because nothing needs it yet: an output path
   under an input (`/app/package-lock.json`), which needs writable,
   per-run copies of mounted inputs and reads that ignore what the run
   wrote itself (step 5); `purebin-git` and the downloads keep reading
   their program's layer (`root.view()`, step 2), and `files.export`
   stays. Code: +2 lines.
4. **Tracking by kind** (done). `FileSystem::tracked`: a `Source`, an
   output's reader, a host directory and `purebin-map`'s input say so;
   `Files` records the reads of every such mount (`files.inputs()`, in
   mount order). `files.track` is gone; `rerun::when_changed(p, files)`
   and `cache.action(name, p, files, out)` take a program's inputs from
   its `Files`, and a cached action refuses a `Generated` mount
   (`FileSystem::made_at_open`). The read-tracking test's tree is a
   `Source` (`Source::remove` for its edits). Code: +43 lines, mostly
   the one-line kinds.
5. **npm without a complete lockfile** (done, but for the lockfile
   output). `node.npm_registry_unpinned(label)`: the mirror also serves
   package metadata, cached under a key with the label
   (`Mirror::snapshot`; a new label: fresh metadata). The devserver
   scenario's `Lockfile::Unpinned(label)` runs `npm install --no-save`,
   which keeps the lockfile's pins, resolves what it doesn't pin from
   the snapshot, and writes nothing outside `node_modules`;
   `devserver-host` uses it. Checked live: `semver` added to
   `package.json` alone installed 7.6.3, the lockfile untouched. The
   new `package-lock.json` as an output isn't done: it needs a
   writable, per-run `/app`, and in `devserver-host` that's a host
   directory (see "Snapshots of host directories"). Code: +24 lines.
