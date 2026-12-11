# outputs

A tool's output is what its run wrote, but under `/tmp` (its scratch
space). `bin/change` (`user/change.rs`) changes its input at `/` in every
way a run can: appends to `/a.txt`, deletes `/b.txt`, makes `/empty`,
writes `/tmp/scratch.txt` and its result `/out/result.txt`.

- Its output: `/a.txt`, `/empty`, `/out/result.txt`.
- `output().at("/out")`: that directory as a variable of its own.
- The input with the output overlaid (`Tree::overlay`, as a harness
  composes a run's changes with what it changed): `/b.txt` is there
  still. Outputs have no deletions; the kernel reports the deleted path
  on stderr ("deleted /b.txt: not in its output").

Then the input's second version changes `/keep/c.txt`, which the
program never reads (a `Timeline`, moved on by `purebin_timeline::steps`):
the run's result stands (one execution), and the overlay, computed
again from the new input, shows the new contents.

## Where the binary comes from

`user/change.rs`, built by xtask with rustc when it changed (`bin/` isn't
in the repository).
