# Rust conventions

Rust's own guidance (the Rust Style Guide, rustfmt's and clippy's
defaults, the API Guidelines), adapted where a kernel or a harness
needs something else. Each rule says how it's kept: a tool, or review.

## Imports

1. **Three groups**, in this order, a blank line between them:
   `core`/`alloc`/`std`; other crates (`purebin_*` included); `crate`,
   `super`, `self`. Sorted within a group. (rustfmt
   `group_imports = "StdExternalCrate"`.)
2. **One `use` per module**: `use core::cell::{Cell, RefCell};`, not one
   line per item, and not one tree for a whole crate. (rustfmt
   `imports_granularity = "Module"`.)
3. **Types, traits and macros are imported by name; functions are
   called through their module**, as the standard library is used:
   `use core::mem;` then `mem::take(..)`, `ptr::eq`, `str::from_utf8`,
   `fs::glibc(..)`. A name says where a function comes from; a type's
   name is enough on its own.
4. **No item is written by its full path more than once in a file**:
   import it. A single use may stay qualified. (rustc
   `unused_qualifications` finds the paths already imported; review
   finds the rest.) Names the prelude has (`Result`, `Error`, ...) and
   `fmt`'s types go through their module (`fmt::Result`,
   `fmt::Formatter`), so nothing shadows the prelude.
5. **No glob imports**, but `use super::*` in a `tests` module.
6. **`crate::` for the crate's own items**; `super::` only from a child
   module to its parent's items (`fs/ram.rs` to `fs`, tests).
7. **Macros by path** where they're used once (`purebin_machine::klog!`
   in a crate that rarely logs), imported where used often. Exported
   macros name their own crate as `$crate::`, others' with a leading
   `::` (as `record!` does).

### Adapted: harnesses and doc examples

8. **A harness imports what its `setup` uses**, as any Rust file does:
   modules for functions and handlers (`use purebin_posix::{fd, fs,
   process};` then `process::getpid`), types by name (`Tree`, `Tool`).
   What a harness configures stays readable: the module names a
   handler's crate area (`fs::`, `fd::`, `process::`), and the `use`
   lines at the top name every crate it uses.
9. **Doc examples and README snippets keep full paths**
   (`purebin_posix::fs::Tree::empty()`): they're read alone, without the
   file's imports.

## Lints

10. **The compiler's idiom lints are on for the workspace**
    (`[workspace.lints]` in `Cargo.toml`, `[lints] workspace = true` in
    each crate): `rust_2018_idioms` (elided lifetimes shown:
    `Ctx<'_>`, `fmt::Formatter<'_>`), `unused_qualifications`,
    `unreachable_pub` (a `pub` item no other crate can reach is
    `pub(crate)`), `trivial_numeric_casts`. (Not `trivial_casts`: its
    hits are reference-to-pointer and unsizing casts the code means.)
11. **Clippy's default set** passes (`cargo clippy`), each `allow` with
    its reason on the line (`#[allow(clippy::..)] // why`), where the
    code needs it, not crate-wide. The workspace allows one lint,
    `type_complexity` (its reason in `Cargo.toml`).
12. **Every `unsafe` block and `unsafe impl` has a `// SAFETY:`
    comment** just above it, saying why it holds (the kernel lock, the range
    checked just above, ...); every public `unsafe fn` a `# Safety`
    section (clippy `undocumented_unsafe_blocks`, in `Cargo.toml`, and
    `missing_safety_doc`).

## Comments

14. **A comment says what the code can't**: why, an invariant, a unit,
    a format, a consequence that isn't visible where it happens. It
    doesn't restate what a name and a type already say (`/// Its output
    as a variable` on `output: OnceCell<&'static RunOutput>`).
15. **Public items have docs; private ones only when they add
    something.** A doc that only points elsewhere (`(see the module
    docs)`, `([`x`](Self::x))` on the field behind `x()`) goes.
16. **Plain sentences**, one idea each. A list of parentheticals and
    colons is several sentences. Say what happens and when; say why
    when it isn't obvious.
17. **Each fact in one place.** A crate's model lives in its crate
    docs; an item's doc doesn't repeat it, and a default lives on its
    constant. The README's "Layout" is a map that points there.

## Formatting

13. rustfmt with its defaults, plus the two import options above
    (`rustfmt.toml`; those two need nightly rustfmt: `cargo +nightly
    fmt`, the build itself stays on stable).

## Checking

The lints are warnings, in every build. To see them all at once:

- `cargo clippy --workspace --exclude xtask --target aarch64-unknown-none-softfloat`
- `cargo clippy -p xtask --tests`
- `cargo +nightly fmt --all`
