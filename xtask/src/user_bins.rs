//! The binaries programs run, built from their source, since they aren't
//! in the repository, for the chosen architecture (`arch.rs`): a binary
//! `<name>` is `bin/<name>.<arch>`, which `include_aligned!("../bin/<name>")`
//! embeds. Each program (`programs/<name>/`) or crate (`crates/<name>/`),
//! and a kernel's crate elsewhere that `run` boots, with a build script, `user/build.sh`, gets its `bin/` from it (with
//! `PUREBIN_ARCH` and `PUREBIN_TARGET`, the musl target, in its
//! environment). Without one, xtask builds a Rust project
//! (`user/Cargo.toml`, `build_rust`), or else makes each Rust file
//! `user/<name>.rs` into `bin/<name>.<arch>` (`build_files`): a static
//! Linux binary (musl), with `rustc --target <arch>-unknown-linux-musl -C
//! opt-level=2`, debug info stripped (symbols kept, for reports). Such a
//! file is a program of its own, `no_std`, calling musl's libc: see
//! `build_files` for how they're written.
//!
//! A stamp per architecture, `bin/.built.<arch>`, holds a hash of the
//! files under `user/` (but `target/`) the last build was made from. A
//! build runs again when they changed, or when the stamp is missing (a
//! fresh checkout). Out-of-date ones build side by side. So everything a
//! binary is built from is under `user/`, a page it embeds too: a file
//! elsewhere wouldn't rebuild it. A build that failed (source that's for
//! one architecture only, a Rust target not installed) stamps
//! `bin/.failed.<arch>` with the hash, the toolchain's targets and its
//! error instead: it isn't tried again until one of those changes, and a
//! kernel that embeds one of its binaries fails with that error
//! ([`check_embedded`]). A build first removes the architecture's old
//! binaries (`bin/*.<arch>`), so a failed one leaves none: a binary
//! there was built from the sources as they are.
//!
//! Before a kernel is built, its own `user/` is built if out of date, and
//! with it purebin's crates' (whose code embeds their binaries) and the
//! `user/` of each binary its harness embeds by path
//! (`include_aligned!("../../codegen/bin/gen")`), so those are there; no
//! other program's. `test` of every program builds them all.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::{env, fs, thread};

use crate::{arch, hex, relative, root};

/// The stamp: a hash of the sources the binaries in `bin/` were built
/// from, for the chosen architecture.
fn stamp() -> String {
    format!(".built.{}", arch().name())
}

/// The stamp of a failed build: the hash, a newline, the error.
fn failed_stamp() -> String {
    format!(".failed.{}", arch().name())
}

/// Builds every out-of-date `bin/` of purebin's programs and crates.
pub(crate) fn build_all() {
    build(
        ["programs", "crates"]
            .iter()
            .flat_map(|parent| dirs_in(&root().join(parent)))
            .collect(),
    );
}

/// Builds the out-of-date `bin/`s the kernels whose crates are at `kernels`
/// may embed: their own, purebin's crates', and those of the binaries
/// their harnesses embed by path ([`embedded`]).
pub(crate) fn build_for(kernels: &[PathBuf]) {
    let mut dirs = dirs_in(&root().join("crates"));
    for kernel in kernels {
        dirs.push(kernel.clone());
        // `<dir>/bin/<name>`: `<dir>/user/` builds it.
        let owners = embedded(&kernel.join("src"))
            .into_iter()
            .map(|(_, _, file)| file);
        dirs.extend(owners.filter_map(|file| Some(file.parent()?.parent()?.to_path_buf())));
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if !unique.iter().any(|d| same_dir(d, &dir)) {
            unique.push(dir);
        }
    }
    build(unique);
}

/// The directories in `parent`.
fn dirs_in(parent: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(parent).into_iter().flatten().flatten();
    entries.map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// Builds each of `dirs`' `bin/` whose sources changed since it was built,
/// for the chosen architecture. A failure is recorded, not returned: it
/// matters only to a kernel embedding one of its binaries
/// ([`check_embedded`]).
fn build(dirs: Vec<PathBuf>) {
    let toolchain = toolchain();
    let mut stale = Vec::new();
    for dir in dirs {
        let user = dir.join("user");
        if !user.join("build.sh").is_file()
            && !user.join("Cargo.toml").is_file()
            && sources(&user, "rs").is_empty()
        {
            continue;
        }
        let hash = sources_hash(&dir.join("user"));
        let bin = dir.join("bin");
        let built = fs::read_to_string(bin.join(stamp())).ok();
        let failed = fs::read_to_string(bin.join(failed_stamp())).ok();
        let failed_with = format!("{hash} {toolchain}");
        if built.as_deref() != Some(hash.as_str())
            && failed.as_deref().and_then(|f| f.lines().next()) != Some(failed_with.as_str())
        {
            stale.push((dir, hash));
        }
    }
    if stale.is_empty() {
        return;
    }
    stale.sort();
    let names: Vec<String> = stale.iter().map(|(d, _)| relative(d)).collect();
    eprintln!(
        "[xtask] building {} program binar{} from source for {}: {}",
        stale.len(),
        if stale.len() == 1 { "y" } else { "ies" },
        arch().name(),
        names.join(", ")
    );
    let threads = thread::available_parallelism().map_or(4, |n| n.get());
    let queue = Mutex::new(stale.into_iter());
    let failed = Mutex::new(Vec::new());
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let Some((dir, hash)) = queue.lock().unwrap().next() else {
                        return;
                    };
                    let bin = dir.join("bin");
                    let _ = fs::remove_file(bin.join(failed_stamp()));
                    let _ = fs::remove_file(bin.join(stamp()));
                    remove_binaries(&bin);
                    if let Err(e) = build_one(&dir, &hash) {
                        let _ =
                            fs::write(bin.join(failed_stamp()), format!("{hash} {toolchain}\n{e}"));
                        failed.lock().unwrap().push(relative(&dir));
                    }
                }
            });
        }
    });
    let mut failed = failed.into_inner().unwrap();
    if !failed.is_empty() {
        failed.sort();
        eprintln!(
            "[xtask] {} of them failed for {} (a kernel embedding one of their binaries says why): {}",
            failed.len(),
            arch().name(),
            failed.join(", ")
        );
    }
}

/// Removes `bin`'s binaries for the chosen architecture (`*.<arch>`),
/// before they're built again: a build that fails must not leave the last
/// good ones for a kernel to embed.
fn remove_binaries(bin: &Path) {
    let suffix = format!(".{}", arch().name());
    for entry in fs::read_dir(bin).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(&suffix));
        if ours && path.is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Checks that each binary the harness at `src` (its `src/` directory)
/// embeds (`include_aligned!("path")`, a literal) is there for the chosen
/// architecture, `path.<arch>`. If not: an error naming it, with its
/// `user/`'s build error if it failed.
pub(crate) fn check_embedded(src: &Path) -> Result<(), String> {
    for (rs, path, file) in embedded(src) {
        // `<dir>/bin/<name>`: `<dir>/user/` builds it. Its last build
        // failed: a binary still there is older than the sources.
        let dir = file.parent().and_then(Path::parent);
        let failure = dir
            .and_then(|d| fs::read_to_string(d.join("bin").join(failed_stamp())).ok())
            .map(|f| f.split_once('\n').map_or(f.clone(), |(_, e)| e.to_string()));
        if file.is_file() && failure.is_none() {
            continue;
        }
        let why = match failure {
            Some(e) => format!(": building its user/ for {} failed:\n  {e}", arch().name()),
            None => String::new(),
        };
        return Err(format!(
            "{}: no binary `{path}` for {} (no current file {}){why}",
            relative(&rs),
            arch().name(),
            relative(&file),
        ));
    }
    Ok(())
}

/// The binaries the harness at `src` (its `src/` directory) embeds
/// (`include_aligned!("path")`, a literal): the file naming it, the path
/// as written, and the binary for the chosen architecture, `path.<arch>`.
fn embedded(src: &Path) -> Vec<(PathBuf, String, PathBuf)> {
    const MACRO: &str = "include_aligned!(\"";
    let mut found = Vec::new();
    for rs in sources(src, "rs") {
        let text = fs::read_to_string(&rs).unwrap_or_default();
        for part in text.split(MACRO).skip(1) {
            let Some(path) = part.split('"').next() else {
                continue;
            };
            let file = normalize(&src.join(format!("{path}.{}", arch().name())));
            found.push((rs.clone(), path.to_string(), file));
        }
    }
    found
}

/// `path` without `.` and `..` components (a path from a harness's
/// `include_aligned!`, relative to its `src/`).
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Runs `dir/user/build.sh`, or builds its Rust project or files, then
/// writes the stamp.
fn build_one(dir: &Path, hash: &str) -> Result<(), String> {
    let (bin, user) = (dir.join("bin"), dir.join("user"));
    fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    if user.join("build.sh").is_file() {
        let out = own_cargo(
            Command::new("sh")
                .arg(user.join("build.sh"))
                .env("PUREBIN_ARCH", arch().name())
                .env("PUREBIN_TARGET", arch().musl_target()),
        )
        .output()
        .map_err(|e| format!("could not run user/build.sh: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "user/build.sh failed ({}):\n  {}",
                out.status,
                tail(&[out.stdout, out.stderr].concat())
            ));
        }
    } else if user.join("Cargo.toml").is_file() {
        build_rust(dir)?;
    } else {
        build_files(dir)?;
    }
    fs::write(bin.join(stamp()), hash).map_err(|e| e.to_string())
}

/// `cmd` with cargo working on its own project (`user/`, its own workspace
/// and target), not xtask's.
fn own_cargo(cmd: &mut Command) -> &mut Command {
    for (k, _) in env::vars() {
        if k.starts_with("CARGO_") && k != "CARGO_HOME" {
            cmd.env_remove(&k);
        }
    }
    cmd
}

/// The last 20 lines of a command's output.
fn tail(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n  ")
}

/// Builds a Rust `dir/user/`, its own workspace, with `cargo build
/// --release` for the musl target, linked by Rust's lld. Each binary goes
/// into `dir/bin/` (`<name>.<arch>`), stripped with Rust's `llvm-objcopy`. A program's loses
/// its debug info, keeping symbols for reports. A crate's loses
/// everything, since it's embedded in every kernel using the crate.
///
/// C in its dependencies (ring's, for TLS) is compiled by the host's
/// clang for the architecture's Linux, freestanding: Rust's bundled musl
/// has no headers, and ring needs none (`RING_CORE_NOSTDLIBINC`).
fn build_rust(dir: &Path) -> Result<(), String> {
    let target = arch().musl_target().replace('-', "_");
    let out = own_cargo(
        Command::new("cargo")
            .args([
                "build",
                "--release",
                "--quiet",
                "--message-format=json-render-diagnostics",
                "--target",
                arch().musl_target(),
            ])
            .env(
                format!("CARGO_TARGET_{}_LINKER", target.to_uppercase()),
                "rust-lld",
            )
            .env(format!("CC_{target}"), "clang")
            .env(
                format!("CFLAGS_{target}"),
                format!(
                    "--target={}-unknown-linux-gnu -ffreestanding -DRING_CORE_NOSTDLIBINC=1",
                    arch().name()
                ),
            )
            .env(format!("AR_{target}"), rust_tool("llvm-ar")?)
            .current_dir(dir.join("user")),
    )
    .output()
    .map_err(|e| format!("cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo build failed ({}):\n  {}",
            out.status,
            tail(&out.stderr)
        ));
    }
    let strip = if dir.parent().is_some_and(|p| p.ends_with("crates")) {
        "--strip-all"
    } else {
        "--strip-debug"
    };
    let objcopy = rust_tool("llvm-objcopy")?;
    const KEY: &str = "\"executable\":\"";
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(at) = line.find(KEY) else { continue }; // a library's is null
        let exe = Path::new(line[at + KEY.len()..].split('"').next().unwrap_or_default());
        run(Command::new(&objcopy)
            .arg(strip)
            .arg(exe)
            .arg(dir.join("bin").join(format!(
                "{}.{}",
                exe.file_name().unwrap_or_default().to_string_lossy(),
                arch().name()
            ))))?;
    }
    Ok(())
}

/// The files in `user` with extension `ext` (`<name>.<ext>`), sorted.
fn sources(user: &Path, ext: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(user).map_or_else(
        |_| Vec::new(),
        |d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == ext))
                .collect()
        },
    );
    files.sort();
    files
}

/// Builds each `dir/user/<name>.rs` into `dir/bin/<name>.<arch>`, a
/// static musl binary, debug info stripped with Rust's `llvm-objcopy`.
///
/// They're test programs, whose syscalls the kernels' tables and
/// expectations are made for, so they call musl's functions as a C
/// program would (declared in the file, `#[link(name = "c")] unsafe
/// extern "C"`), stdio's `printf` included: the same calls, buffered the
/// same way. `#![no_std]` and `#![no_main]`, with a C `main` that musl's
/// start calls and a panic handler that aborts: nothing of Rust's runtime
/// (std's setup polls fds 0 to 2, ignores SIGPIPE and sets up an
/// alternate signal stack), and no std (518 KB for `hello`, against 42
/// KB).
fn build_files(dir: &Path) -> Result<(), String> {
    let objcopy = rust_tool("llvm-objcopy")?;
    for rs in sources(&dir.join("user"), "rs") {
        let out = dir.join("bin").join(format!(
            "{}.{}",
            rs.file_stem().unwrap().to_string_lossy(),
            arch().name()
        ));
        let name = rs.file_stem().unwrap().to_string_lossy().replace('-', "_");
        run(own_cargo(&mut Command::new("rustc"))
            .args([
                "--edition=2024",
                "-Clinker=rust-lld",
                "-Copt-level=2",
                "-Cpanic=abort",
                // So core's panics (an index's bounds) are compiled for
                // panic=abort: its prebuilt ones need an unwinder's
                // `rust_eh_personality`, which nothing links.
                "-Clto=fat",
                "--crate-name",
            ])
            .arg(name)
            .arg(format!("--target={}", arch().musl_target()))
            .arg("-o")
            .arg(&out)
            .arg(&rs))?;
        run(Command::new(&objcopy).arg("--strip-debug").arg(&out))?;
    }
    Ok(())
}

/// The Rust toolchain's installed targets (its sysroot's `lib/rustlib/`),
/// part of a failed build's stamp: a target added since may make it
/// build.
fn toolchain() -> String {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let mut targets: Vec<String> = fs::read_dir(Path::new(&sysroot).join("lib/rustlib"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    targets.sort();
    targets.join(",")
}

/// Rust's copy of an LLVM tool (`llvm-objcopy`), in its sysroot.
pub(crate) fn rust_tool(name: &str) -> Result<PathBuf, String> {
    let text = |args: &[&str]| -> Result<String, String> {
        let out = Command::new("rustc")
            .args(args)
            .output()
            .map_err(|e| format!("rustc: {e}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let sysroot = text(&["--print", "sysroot"])?;
    let host = text(&["-vV"])?
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_string))
        .ok_or("rustc -vV: no host")?;
    Ok(Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin")
        .join(name))
}

/// Runs `cmd`, returning its output if it fails.
fn run(cmd: &mut Command) -> Result<(), String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{:?} failed ({}):\n  {}",
        cmd.get_program(),
        out.status,
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat())
            .trim_end()
            .replace('\n', "\n  ")
    ))
}

/// A hash of the paths and contents of the files under `user`, without
/// build outputs (`target/`) and hidden files.
fn sources_hash(user: &Path) -> String {
    use sha2::{Digest, Sha256};
    let mut files = Vec::new();
    collect(user, user, &mut files);
    files.sort();
    let mut h = Sha256::new();
    for (rel, path) in files {
        h.update(rel.as_bytes());
        h.update([0]);
        h.update(fs::read(&path).unwrap_or_default());
        h.update([0]);
    }
    hex(&h.finalize())
}

fn collect(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && name != ".cargo" || name == "target" {
            continue;
        }
        let path = e.path();
        if path.is_dir() {
            collect(base, &path, out);
        } else {
            out.push((
                path.strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                path,
            ));
        }
    }
}

/// True if `a` and `b` are the same directory.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}
