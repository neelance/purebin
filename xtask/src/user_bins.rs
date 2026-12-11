//! The binaries programs run, built from their source, since they aren't
//! in the repository. Each program (`programs/<name>/`) or crate
//! (`crates/<name>/`) with a build script, `user/build.sh`, gets its `bin/`
//! from it. Without one, xtask builds a Rust project (`user/Cargo.toml`,
//! `build_rust`), or else makes each Rust file `user/<name>.rs` into
//! `bin/<name>` (`build_files`): a static AArch64 Linux binary (musl),
//! with `rustc --target aarch64-unknown-linux-musl -C opt-level=2`, debug
//! info stripped (symbols kept, for reports). Such a file is a program of
//! its own, `no_std`, calling musl's libc: see `build_files` for how
//! they're written.
//!
//! A stamp, `bin/.built`, holds a hash of the files under `user/` (but
//! `target/`) the last build was made from. A build runs again when they
//! changed, or when the stamp is missing (a fresh checkout). Out-of-date
//! ones build side by side. So everything a binary is built from is under
//! `user/`, a page it embeds too: a file elsewhere wouldn't rebuild it.
//!
//! Links in `bin/` to another program's binary (`programs/lazy/bin/gen` to
//! codegen's) are in the repository. Every out-of-date `user/` is built
//! before any kernel, so what they point at is there.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::{env, fs, thread};

use crate::{hex, relative, root};

/// The stamp: a hash of the sources the binaries in `bin/` were built from.
const STAMP: &str = ".built";

/// Builds every `bin/` whose sources changed since it was built.
pub(crate) fn build_all() -> Result<(), String> {
    let root = root();
    let mut stale = Vec::new();
    for parent in ["programs", "crates"] {
        let Ok(entries) = fs::read_dir(root.join(parent)) else {
            continue;
        };
        for e in entries.flatten() {
            let dir = e.path();
            let user = dir.join("user");
            if !user.join("build.sh").is_file()
                && !user.join("Cargo.toml").is_file()
                && sources(&user, "rs").is_empty()
                && sources(&user, "c").is_empty()
            {
                continue;
            }
            let hash = sources_hash(&dir.join("user"));
            if fs::read_to_string(dir.join("bin").join(STAMP))
                .ok()
                .as_deref()
                != Some(hash.as_str())
            {
                stale.push((dir, hash));
            }
        }
    }
    if stale.is_empty() {
        return Ok(());
    }
    stale.sort();
    let names: Vec<String> = stale.iter().map(|(d, _)| relative(d)).collect();
    eprintln!(
        "[xtask] building {} program binar{} from source: {}",
        stale.len(),
        if stale.len() == 1 { "y" } else { "ies" },
        names.join(", ")
    );
    let threads = thread::available_parallelism().map_or(4, |n| n.get());
    let queue = Mutex::new(stale.into_iter());
    let failures = Mutex::new(Vec::new());
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let Some((dir, hash)) = queue.lock().unwrap().next() else {
                        return;
                    };
                    if let Err(e) = build_one(&dir, &hash) {
                        failures
                            .lock()
                            .unwrap()
                            .push(format!("{}: {e}", relative(&dir)));
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "building program binaries failed:\n{}",
            failures.join("\n")
        ))
    }
}

/// Runs `dir/user/build.sh`, or builds its Rust project or files, then
/// writes the stamp.
fn build_one(dir: &Path, hash: &str) -> Result<(), String> {
    let (bin, user) = (dir.join("bin"), dir.join("user"));
    fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    if user.join("build.sh").is_file() {
        let out = own_cargo(Command::new("sh").arg(user.join("build.sh")))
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
        build_c(dir)?;
    }
    fs::write(bin.join(STAMP), hash).map_err(|e| e.to_string())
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

/// Builds a Rust `dir/user/`, its own workspace whose `.cargo/config.toml`
/// picks the musl target, with `cargo build --release`. Each binary goes
/// into `dir/bin/`, stripped with Rust's `llvm-objcopy`. A program's loses
/// its debug info, keeping symbols for reports. A crate's loses
/// everything, since it's embedded in every kernel using the crate.
fn build_rust(dir: &Path) -> Result<(), String> {
    let out = own_cargo(
        Command::new("cargo")
            .args([
                "build",
                "--release",
                "--quiet",
                "--message-format=json-render-diagnostics",
            ])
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
            .arg(dir.join("bin").join(exe.file_name().unwrap_or_default())))?;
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

/// Builds each `dir/user/<name>.rs` into `dir/bin/<name>`, a static
/// musl binary, debug info stripped with Rust's `llvm-objcopy`.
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
        let out = dir.join("bin").join(rs.file_stem().unwrap());
        let name = rs.file_stem().unwrap().to_string_lossy().replace('-', "_");
        run(own_cargo(&mut Command::new("rustc"))
            .args([
                "--edition=2024",
                "--target=aarch64-unknown-linux-musl",
                "-Clinker=rust-lld",
                "-Copt-level=2",
                "-Cpanic=abort",
                "--crate-name",
            ])
            .arg(name)
            .arg("-o")
            .arg(&out)
            .arg(&rs))?;
        run(Command::new(&objcopy).arg("--strip-debug").arg(&out))?;
    }
    Ok(())
}

/// Builds each `dir/user/<name>.c` into `dir/bin/<name>`: zig's musl,
/// static, debug info stripped with Rust's `llvm-objcopy`.
fn build_c(dir: &Path) -> Result<(), String> {
    let objcopy = rust_tool("llvm-objcopy")?;
    for c in sources(&dir.join("user"), "c") {
        let out = dir.join("bin").join(c.file_stem().unwrap());
        run(Command::new("zig")
            .args([
                "cc",
                "-target",
                "aarch64-linux-musl",
                "-static",
                "-O2",
                "-o",
            ])
            .arg(&out)
            .arg(&c))?;
        run(Command::new(&objcopy).arg("--strip-debug").arg(&out))?;
    }
    Ok(())
}

/// Rust's copy of an LLVM tool (`llvm-objcopy`), in its sysroot.
fn rust_tool(name: &str) -> Result<PathBuf, String> {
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
