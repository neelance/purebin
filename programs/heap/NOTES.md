# heap

Test of the kernel heap (`crates/purebin-machine/src/heap.rs`): it runs no Linux
program. `setup` allocates with `Box`, `String`, `Vec`, `Rc`/`Weak` and raw
layouts, frees, and checks that freed blocks and pages are reused, that
alignments up to 4 KiB hold, and that everything freed is accounted for.
Each output line is a fact the heap must keep, so `expected.txt` was
written by hand.
