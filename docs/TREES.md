# Trees as values (design)

Status: done (2026-11-28): `sys::fs::Tree`, `sys::fs::Var`, runs given their variables' trees, store paths as trees, change detection by tree identity; step 4 settled without a change. Goal: a value changing under a running
program can't be expressed. The bug it prevents is the one
`programs/map-snapshot` checks (a map published a new tree into a reader
that was still reading the old one); that test is this design's
regression test.

## The problem

A mount holds a `&'static dyn FileSystem`, and most implementations
change: `Ram` (written in place), `Source` (edited by the harness),
`Swap` (another tree swapped in), `Output`'s reader and the map's reader
(a new tree per publish), the downloads' store (grows as store paths
arrive). A run's stability is added after the fact: `Files::mount` gives
a run one snapshot of a mount (`source::PerRun`) only if the file system
says it changes, through `FileSystem::snapshot()`. Each kind of value
opts in, and the map's reader once didn't.

The graph doesn't help here: it decides when a run starts (every value
it mounts is current), not what the run sees afterwards. The scheduler
goes on advancing other nodes whenever the running program blocks, and
a producer may publish then.

Two more costs come from the same shape:

- **Snapshots are copies.** `Ram::copy_of` copies a table entry per
  file (bytes shared), for every `Source` edit seen by a run and every
  `Output::start_from` run; npm's tree is ~4,400 entries.
- **Change detection needs counters.** `FileSystem::version` (edits,
  publishes, swaps) exists so `Reads` can skip re-reading unchanged
  inputs; every changing file system has to count correctly.

## The model

**A `Tree` is an immutable value**: directories, files, links, as a
persistent structure. Nothing changes a `Tree`; a change makes a new one
that shares everything it didn't touch. Cloning one is O(1).

**What changes over time is a variable holding a `Tree`** (`Var`): it
has a current tree and replaces it with another, never edits it. A
`Source`, an output, a map's result, a closure's store are `Var`s. As
graph nodes, a `Var` is current when its tree is up to date.

**A mount binds a variable; a run binds values.** `files.mount("/gen",
step.reader())` records the variable. When the program's run starts,
`Files` reads each mounted variable's current tree once and the run
keeps those trees until it ends. One mechanism, in one place; nothing
to opt into. A publish during the run replaces the variable's tree; the
run still holds the old one.

**Programs see only trees, plus named exceptions:**

| A run sees | Mutable? | Today |
|---|---|---|
| bound trees (inputs) | no | `PerRun` snapshots, if the file system opted in |
| its **layer**: the root it writes, starting from the base tree | yes, private to the run | `Ram::view` |
| **outputs** it writes, starting empty or from a tree | yes, private to the run | `Output`'s writer, a fresh `Ram` per run |
| **live** file systems, mounted as such by name | yes | host directories, `Generated` (`/proc`, the dashboard's state) |

A layer and an output are trees being built: writes make new trees by
path copying, and the run holds the latest. When the run ends, an
output's current tree is the value it publishes (or not, per `Publish`);
a layer's is dropped.

Live mounts are the exception made visible: `files.mount_live(at, fs)`
for a host directory or a generated file system, never by default.
Their reads stay tracked; a run whose live input changed while it ran
is stale: its result isn't stored and a rule starts it again (the IDEAS
entry on host directories). A cached action still refuses `Generated`.

## Tree

```rust
pub struct Tree(Rc<Dir>);                 // Clone: O(1)
struct Dir { entries: BTreeMap<Name, Entry>, hash: OnceCell<[u8; 32]> }
enum Entry {
    Dir(Rc<Dir>),
    File(Rc<FileData>),                   // contents + mode
    Link(Rc<[u8]>),
}
enum Bytes { Embedded(&'static [u8]), Owned(Rc<[u8]>) }
```

- **Updates copy the path**: writing `a/b/c` makes new `Dir`s for `/`,
  `a` and `a/b`, sharing every other entry; O(depth), whatever the
  tree's size. A run's layer is a `Tree` it replaces on each write.
- **Identity**: a directory's SHA-256 over its sorted entries (names,
  kinds, modes, content hashes, link targets), computed when first
  asked and cached in the node: a Merkle tree. It's the action cache's
  tree hash if the encoding matches `trees/<sha256>`'s manifest, so a
  tree stored there and one built in the kernel have the same name.
- **Freeing**: a tree lives while something holds it (a run, a
  variable, a cache record): the IDEAS entry "Freeing snapshots" is done
  by `Rc`. File contents that are `Owned` go with their last tree.
- **Read access** stays the `FileSystem` trait for the rest of the
  kernel: lookups, stat, open, listings over a bound `Tree`.

## What goes away or changes

| Today | Then |
|---|---|
| `FileSystem::snapshot`, `source::PerRun` | the run binds each mounted `Var`'s tree at its start |
| `Ram::copy_of` | `Tree::clone` |
| `FileSystem::version`, `Reads`' version shortcut | tree identity: a run's input changed iff its `Var` holds another tree; only then are its reads compared |
| `Swap` (`writable`, `input`, `named`, `published`, `ready_when`) | a `Var` (current tree, ready signal); the writable case is an output's tree being built |
| `Source` (a `Ram` plus an edit counter) | a `Var` whose edits make new trees |
| `Output` (writer `Ram`, published `Ram`, `start_from` copy) | a `Var`; a run's output starts as `Tree::empty()` or the `start_from` variable's tree |
| the map's merged `Ram`, rebuilt per publish | a tree built from the input tree and the runs' output trees (path copies, shared bytes) |
| `StoreDir`, `ClosureStore` (views filtering the shared store) | a closure's tree, made once when it's complete: its store paths' entries in one `Dir` |
| `Ram` as a program's root (`Ram::view`, `refill`) | the base `Tree` plus the run's layer |
| `Kind::Fixed` / `Named` / `Tracked` | mostly the tree's own: embedded trees are fixed (in the image), store trees name themselves, others are tracked by identity |

`Ram` either stays as the mutable structure a run's layer is written
in, frozen into a `Tree` when the run ends, or goes entirely if the
layer is a `Tree` replaced on each write. Which is cheaper for a program
writing thousands of files (npm's cache) is the first thing to measure.

## Cache keys and reads

A run's reads are recorded as today (paths, kinds, hashes, misses), but
checking them gets cheaper: if a `Var` still holds the tree the run
bound, nothing it read can differ, so no path is looked at. Only when
the tree's identity changed are the reads compared, and a directory
whose hash is unchanged can be skipped as a whole. For a cached action
over a tree whose hash is known (a store path's, a checkout's), the key
could hold the tree's hash instead of the reads: decided later, it
changes which runs share hits.

## Open questions

- **Node numbers.** `FileSystem` names files by `usize` node. Over a
  `Tree`, a node could be the address of its `Rc` (stable while the run
  holds the tree, unique within it) or an index into a per-run table.
  `st_ino` must stay stable within a run.
- **`contents()` lends `&'static` bytes** (mmap in place, hashing). With
  `Owned` bytes freed with their tree, it would return bytes tied to the
  bound tree's lifetime: a run holds its trees, so a borrow for the run
  is enough. This also closes the IDEAS entry about `Ram` freeing bytes
  it lent.
- **Big layers.** Settled for now: runs write in a `Ram`, frozen into a
  tree at the end (step 4).
- **Renaming a directory** (UNSUPPORTED in `Ram`) becomes cheap: move
  one entry. Worth doing on the way.
- **Host directories** stay live. A snapshot over 9P would need a copy;
  detecting a mid-run change and treating the run as stale avoids it.

## Migration

Each step keeps `cargo xtask test` passing and is a commit of its own,
with its code size in the commit message.

1. **`Tree`** in `purebin-posix::fs`: the persistent structure, its
   `FileSystem` impl for reads, its hash, building from embedded files
   (`Tree::build`) and from a NAR or a cache manifest. Tests: a unit of
   its own (path copying shares, hashes match the cache's manifests).
2. **Inputs**: `Var`; `Source`, `Output`'s published side and the map's
   result become `Var`s; `Files` binds trees at run start; `PerRun`,
   `snapshot()` and `Swap::published` go. map-snapshot must pass
   unchanged.
3. **Stores**: a closure's tree replaces `StoreDir` and `ClosureStore`;
   `Nix`'s shared store becomes where those trees' entries come from.
4. **Outputs and layers**: settled without a change (2026-11-28). A run
   keeps writing in a `Ram` (its root layer, an output being written, a
   map run's `/out`), frozen into a `Tree` when it publishes; the first
   option above. Measured first: publishing devserver's `node_modules`
   (`Tree::from_fs`) took 38 µs, git-clone's repository 0-1 µs; starting
   a git command's run from the last repository (`Ram::from_tree`) 1-3
   µs; refilling a root layer for a new run 0-12 µs (1-14 entries).
   Runs take tens to hundreds of milliseconds, the big trees (Node, npm,
   git) are store trees, shared since step 3, and the bug class is
   closed already: what a run writes is private to it. A layer written
   as a tree would be the overlay rejected for the root layer before
   (298 lines), or every harness's root changed from a `Ram` to a `Tree`
   (58 places), for no measurable gain. To revisit when a program writes
   a big output or root: with that program as the measurement.
5. **Change detection by identity**: `FileSystem::version` and the
   version counters go; `Reads` compares only when a bound tree's
   identity moved. `programs/idle-checks` must show the same recheck
   counts.

Estimate: several hundred lines changed across `purebin-posix`,
`purebin-map`, `purebin-fetch` and `purebin-host`; `Ram` and `Swap`
shrink or go, `Tree` and `Var` are new.
