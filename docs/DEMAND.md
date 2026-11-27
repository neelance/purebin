# Running on demand (design)

Status: steps 1 to 4 implemented (see "Migration"), and the rerun rule merged into the cached action; goal kinds are left. Today a kernel runs everything it
declares, as soon as it can, and runs it again whenever something it
read changed: work is *pushed* by changes and readiness. This design
*pulls* it instead, as a lazy functional language evaluates an
expression only when its value is needed: **a value is computed only if
a goal needs it, and computed again only if it's out of date when a goal
needs it.** See "Migration" for the steps; every step keeps the tests
passing.

## Why

What starts a run today, and who decides:

| Who | When it runs something |
|---|---|
| every program | at boot, unless held (`start_after`, `start_later`) |
| `start_after(signal)` | when the producer says it's ready, whether or not anything wants the program's result |
| `Rerun`, `Cached` | each polls its own read sets on every idle tick and restarts its program on a change |
| `Map` | fingerprints its whole input on every idle tick, then runs every run its mapping asks for, even with nobody mounting its tree |
| `Downloads`, `Nix` | `nix.closure()` fetches at once; `Node::v26` asks for Node and npm even if no Node program ever starts |
| `Git` | works through its checkouts in order as soon as it's idle |
| test harnesses | a `Script` subsystem acts "after the rules: acts when they don't": registration order decides |

Six polling loops in the libraries, each deciding on its own,
coordinated only by start signals and by the order they're registered
in. The code review of November 2026 found several bugs in the gaps
between them (all fixed, see `PLAN.md`):

- **A cached action decided before its inputs were there**: it checked
  the cache while git still resolved a branch, against an empty tree
  (fixed with `Program::ready_but`: an ordering rule between two loops).
- **A tree changed under a running program**: a map pushed a new tree
  into a run that was still reading the old one (fixed with
  `Swap::published`).
- **Aborted runs never ended**: each loop watched its program its own
  way; three forgot aborts (fixed with `Program::ended`).
- **Two copies of the caching rules drifted apart** (`Cached` and
  `Map`, fixed with `cache::Key`).
- **A dependency is said twice**: `files.mount("/b", b_out)` and
  `c.start_after(b_out)`. Nothing checks they agree.

And two costs that grow with the kernel, not with what changed:

- **Polling per rule**: every rule re-reads everything it read on every
  idle tick (`Reads::changed` hashes each file again). Ten rules over
  one host directory check it ten times.
- **Work nobody uses**: a map with no consumer runs; a closure no
  program mounts is fetched; after an edit, an action whose output no
  running program reads runs again anyway.

## The model

The harness is a program in a lazy language. Its parts are:

- **Values**, each a tree (or a file) in some version:
  - *leaves*, which only the harness or the host changes: a `Source`, a
    host directory, a pinned download or store path, a checkout;
  - *results*: the output of an action (`cache.action`), a map's
    merged tree.
- **Functions**: an action is `its inputs → its output tree`, run by its
  program; a map is a function of its input, made of one action per
  item. Their inputs are what they mount, their dependencies inside an
  input are what they read (`Reads`, recorded as they run, as in Shake
  or Salsa).
- **Goals**: what is evaluated for its own sake.
  - A program that produces no value: what it does is its point (it
    prints, it serves, it's in a pipeline). Every such program is a goal,
    as every program is started today; so plain kernels don't change.
  - `files.export`: the tree must be current when the kernel exits.
  - The kernel's exit code: the last program added, as today.
  - A test driver (below).

**Evaluation pulls.** A goal's program can start once every value it
mounts is current. A value that isn't current is *demanded*: a leaf is
fetched (a download, a checkout); a result's action is looked up in the
cache (`cache::Key`) and, on a miss, run, which first demands its own
inputs. What no goal reaches is never evaluated: an unused map doesn't
run, an unmounted closure isn't fetched.

**Changes invalidate; they don't run anything.** Only leaves change,
and each file system carries a version that grows with every change
(a `Source`'s edits, an output's publishes, a `Ram`'s mutations). A run
is out of date when a version it read moved *and* re-reading what it
observed finds a difference; while versions stay put, checking costs a
comparison, not a re-read (verifying on demand, as Salsa does with
revisions, rather than pushing marks along reverse edges: simpler, and
it stays pull-based). A host directory has no version: it's re-read.
Nothing runs yet. Then the goals that depend on an out-of-date value
demand it again:

- a goal that has ended (a batch program) is evaluated again only if
  it is re-run on purpose (a rule's job today: see "Goals that run
  again");
- a *service* goal (a server) is demanded continuously: when a value it
  mounts goes out of date, it's re-evaluated, and the server restarts
  once the new value is current.

**Early cutoff** is already there: reads compare contents, so a value
recomputed to the same bytes (npm reinstalling the same packages after
the lockfile was reformatted) changes nothing a consumer read, and the
consumer doesn't run again. In a demand system that's what keeps an
edit from rebuilding everything downstream.

**Effects stay at the edges.** Programs aren't pure: the server serves
the network, the fetchers reach it, a program that prints is valued for
its terminal output. Those are goals (or fetchers behind leaves), never
values another run depends on, as IO stays outside pure code in
Haskell. A value's function is a cached action: what makes it pure
enough is what makes it cacheable today (its key and tracked reads).

### Goals that run again

Today a `Rerun` rule restarts a program whose reads changed, also a
batch program that already exited. In the model that's a goal kind:

| Goal | What it means |
|---|---|
| `Goal::Once` (a plain program) | runs when its inputs are current; ends; the kernel exits with the last one's status (as today) |
| `Goal::Watch` (today `rerun::when_changed`) | runs again whenever a value or leaf it read is out of date and current again |
| `Goal::Serve` (a server) | as `Watch`, for a program that doesn't end: restarted on a new version of what it read |

`Watch` and `Serve` keep the kernel running (today's `keeps_alive`).

### Test drivers

A test advances in phases: wait until everything is done, check, edit,
repeat (`codegen`, `devserver`, most tests of this review). Today a
`Script` subsystem does that "when the rules don't act", which is
registration order. In the model, *settled* is defined by the
scheduler: every goal current and no run going. A driver is a closure
the scheduler calls when the kernel is settled:

```rust
k.when_settled(move || { /* check, print, edit a Source; or exit */ });
```

## API sketch

The devserver scenario today (`programs/devserver/src/scenario.rs`):

```rust
let deps = Output::new(Publish::Exit);
npm_files.output("/app/node_modules", deps);
let npm_rule = cache.action("npm", npm, npm_files, deps);   // starts npm at boot, polls its reads

server.start_after(deps);                                     // the dependency, once
server_files.mount("/app/node_modules", deps);                // the dependency, twice
let server_rule = sys::rerun::when_changed(server, server_files);  // polls its reads
```

With demand:

```rust
let deps = cache.action("npm", npm, npm_files, out);     // a value: computed when demanded
server_files.mount("/app/node_modules", deps);            // depending on it: the only statement
k.goal(server).serve();                                   // kept running on current values
```

npm runs only because the server needs `node_modules`; editing
`README.md` (nobody read it) invalidates nothing; editing the lockfile
invalidates npm's run, the server demands `deps` again, npm runs (or
hits the cache), and the server restarts only if `node_modules` came
out different.

## What goes away

- `Program::start_after`, `StartSignal` and `ready_but` for values: a
  mount is the dependency. (A program waiting for something that isn't
  a mount, such as a download's file, keeps a signal.)
- The polling loops in `Rerun`, `Cached` and `Map`: one scheduler
  evaluates goals; leaves are checked once each, not once per reader.
- Registration order as a rule: drivers run when the kernel is settled.
- Eager fetching: `nix.closure()` becomes a leaf fetched when demanded.

## How the programs map

| Program | Goals | Values |
|---|---|---|
| hello-*, lua, sqlite3, ... | the program (`Once`) | none: unchanged |
| pipeline | both programs (`Once`, joined by a pipe) | none |
| devserver | the server (`Serve`), the dashboard and file tree (`Serve`), the driver | `deps` (npm's action), the store paths, the registry mirror |
| codegen | the driver | the map's tree (demanded by the driver reading it) |
| git-tree, nix-hello | the program | the checkout, the store paths |
| cache-hits, argv-key, store-key, checkout-key | the driver | each cached action's output |

## Open questions

- **Values that aren't mounts.** A driver reads a map's tree through
  `step.reader()`; a download's layer asks `fetch.done()`. Reading a
  value outside a mount must demand it too: through a `demand()` call,
  or a reader that demands on first use.
- **Pipes and sockets between programs** aren't values: both ends must
  run at once. Programs joined that way are goals together (today they
  all are anyway).
- **Host directories** have no change notification over 9P: still
  polled, but once per path read, for all readers.
- **Parallelism.** Demanding several values starts their producers at
  once (as today's fetches batch), bounded per producer (a map's
  `workers`).
- **Failure.** A demanded value whose action failed or was aborted:
  the goal waits, as today a program never starts; the abort backoff
  (once `Runs::due`, now the action's) could become the scheduler's.
- **Where the scheduler lives.** The core (`purebin`) knows programs and
  signals, not trees. A graph of values belongs in `purebin-posix`
  (where mounts and reads are), with the core keeping only "start this
  program when told".

## The graph and the scheduler (step 4, as built)

In the core (`purebin::kernel`), `Node` replaces `StartSignal`:

```rust
pub trait Node {
    fn current(&self) -> bool;                        // its value is there and up to date
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {}   // must be current first
    fn advance(&self) -> bool { false }               // demanded, inputs current, itself not: make progress
    fn waits_outside(&self) -> bool { false }         // waiting for something outside: keeps the kernel up
}
```

- **Goals** are nodes registered with `kernel::goal(node)` (a rerun
  rule; a value a driver reads, `x.demand()`), then every program that
  isn't a producer's (`on_demand`), via what it waits for
  (`start_after`, its mounts).
- **One step of the scheduler**, whenever no thread can run: walk from
  the goals through `inputs` (each node once, inputs first, in a
  fixed-size table: no heap), and advance the first node that isn't
  current while its inputs are and makes progress; else start the
  waiting goal programs whose inputs are all current. One step at a
  time, as the old loops did: what a step did (a run stored, a tree
  published) is there for the next decision, so of two actions with one
  key the second is the first's cache hit. Then the engines
  (`Subsystem::idle`: the fetchers, git), then the drivers.
- **The kernel stays up** while a subsystem says so or a demanded node
  `waits_outside`.
- **What goes:** `StartSignal::demand`, `Program::demand`, `ready_but`,
  `start_ready` and the producers' own idle loops (`Cached`, `Map`,
  `Rerun`: their state machines become `advance`). A cached action's
  program no longer waits on the action: the action starts it.

## Migration

1. **Dependencies from mounts** (done: `FileSystem::ready_signal`,
   answered by `Output`, a map's reader and a checkout's tree through
   `Swap::ready_when`, and a store path's tree; `Files::mount` at setup
   holds the program on it). Mounting a value that isn't current
   yet (an `Output` not yet published, a map's reader, a checkout or a
   closure's tree not yet here) holds the program until it is, as
   `start_after` does; `start_after` stays only for what isn't mounted.
   Small, and removes the double statement. Tests: unchanged output;
   the `start_after` calls next to mounts go.
2. **Lazy producers** (done: `StartSignal::demand`; a program is a goal
   unless `Program::on_demand` (a cached action's), and the kernel
   demands what goals wait for at boot; `Output` forwards demand to its
   producer, `Cached`, `Map`, `Checkout` and `Closure` act only once
   demanded, and `nix.closure()` no longer fetches at once; drivers call
   `.demand()` on what they read outside a mount). A cached action, a map or a fetch runs only when
   a program that will run (a goal, or the producer of a value one
   demands) mounts its result. Tests: unchanged where everything is
   used; a new test with an unused map and an unmounted closure checks
   that neither runs nor fetches.
3. **Invalidation from leaves** (done, with versions instead of
   reverse edges: `FileSystem::version`; `Ram` counts its mutations,
   `Source` its edits, `Output` its publishes, `Swap` its swaps plus
   its tree's; `Reads::changed` re-reads only when the version moved
   since it last verified, and `Map` fingerprints its inputs only then.
   The loops still run but cost a comparison per input while nothing
   changes; step 4 replaces them). Tests: unchanged output;
   `programs/idle-checks` (30 idle checks with nothing changed re-read
   30 times before, once now).
4. **One scheduler, goals and drivers.** `Goal::Once/Watch/Serve`,
   `k.when_settled`; the loops become node types the scheduler
   evaluates from the goals; the tests' `Script` subsystems become
   drivers. Tests: every program's harness moves; output unchanged.
   - Done: drivers (`Kernel::when_settled`, called after every
     subsystem had nothing to do, whatever the registration order; the
     twelve test drivers moved; `programs/child-reads` registers its
     driver before its rule, which failed as a subsystem).
   - Done: the graph and the scheduler (see "The graph and the
     scheduler"): `Node` (`current`, `inputs`, `advance`,
     `waits_outside`) replaces `StartSignal`; `Cached`, `Map` and
     `Rerun` are nodes instead of loops, `Checkout` and `Closure` nodes
     that hand their work to their engines; `demand()`, `ready_but` and
     the producers' `keeps_alive` went.
   - Done after: the rerun rule and the cached action are one node,
     `sys::rerun::Action` (a program kept current; a `Memo` makes it
     cached: `cache.action` passes the action cache's). Both start their
     program themselves; an input changing mid-run restarts the run.
   - Left: goal kinds (`Watch`, `Serve` would name what
     `rerun::when_changed` does). Salsa's durability (skip verifying
     groups of inputs that rarely change) is an idea for later.

Step 1 is worth doing on its own. Steps 2 to 4 are the redesign: about
the size of `SUBSYSTEMS.md` or `PROCESSES.md`, touching every harness
with a rule or a driver.
