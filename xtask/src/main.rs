//! Host-side tool. Usage:
//!   cargo xtask new <program> <linux-binary>  scaffold programs/<program>/
//!   cargo xtask run <program> [--release]     build and boot interactively
//!   cargo xtask trace <program> [--release]   same, logging every syscall
//!
//! `--accel` runs QEMU with the host's hypervisor (macOS: HVF) instead of
//! emulating the CPU; works with run, trace and test.
//!   cargo xtask test [program...]             build, boot, compare with expected output
//!
//! A program lives in `programs/<name>/`. `test` compares the UART output with
//! `expected.txt` and the exit code with `expected_exit` (default 0).

mod symbols;

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

const TARGET: &str = "aarch64-unknown-none-softfloat";
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let release = args.iter().any(|a| a == "--release");
    ACCEL.store(args.iter().any(|a| a == "--accel"), std::sync::atomic::Ordering::Relaxed);
    let rest: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with("--")).collect();
    match rest.as_slice() {
        ["new", name, binary] => new(name, Path::new(binary)),
        ["run", name] => run(name, release, false),
        ["trace", name] => run(name, release, true),
        ["test", names @ ..] => test(names, release),
        _ => {
            eprintln!(
                "usage: cargo xtask new <program> <linux-binary>\n       \
                 cargo xtask run <program> [--release] [--accel]\n       \
                 cargo xtask trace <program> [--release] [--accel]\n       \
                 cargo xtask test [program...] [--release] [--accel]"
            );
            ExitCode::from(2)
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Builds a program kernel and returns the path to its ELF.
fn build(name: &str, release: bool, trace: bool) -> Result<PathBuf, String> {
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
    cmd.current_dir(root()).args(["build", "--quiet", "--package", name, "--target", TARGET]);
    if release {
        cmd.arg("--release");
    }
    if trace {
        cmd.args(["--features", "purebin/trace"]);
    }
    let ok = cmd.status().map_err(|e| e.to_string())?.success();
    if !ok {
        return Err(format!("build of `{name}` failed"));
    }
    let profile = if release { "release" } else { "debug" };
    Ok(root().join("target").join(TARGET).join(profile).join(name))
}

/// QEMU command: first UART on stdout (program output), second UART on stderr
/// (kernel log, program stderr, and the exit marker).
/// Set by `--accel`: use the host hypervisor instead of CPU emulation.
static ACCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn qemu(kernel: &Path) -> Command {
    let mut cmd = Command::new("qemu-system-aarch64");
    if ACCEL.load(std::sync::atomic::Ordering::Relaxed) {
        cmd.args(["-accel", "hvf", "-cpu", "host"]);
    } else {
        cmd.args(["-cpu", "cortex-a72"]);
    }
    cmd.args(["-machine", "virt", "-m", "128M"])
        .args(["-display", "none", "-monitor", "none", "-serial", "stdio"])
        .args(["-serial", "file:/dev/stderr"])
        .arg("-kernel")
        .arg(kernel);
    cmd
}

fn run(name: &str, release: bool, trace: bool) -> ExitCode {
    let kernel = match build(name, release, trace) {
        Ok(k) => k,
        Err(e) => return fail(&e),
    };
    let symbols = symbols::Symbols::for_program(&root().join("programs").join(name));
    let mut child = match qemu(&kernel).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return fail(&format!("could not start QEMU: {e}")),
    };
    // Forward the kernel log, adding function names to program addresses,
    // and pick out the exit marker.
    let err = BufReader::new(child.stderr.take().unwrap());
    let mut exit_code = None;
    for line in err.split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line);
        let (text, code) = split_exit_marker(&line);
        exit_code = exit_code.or(code);
        if let Some(text) = text {
            match &symbols {
                Some(s) => eprintln!("{}", s.annotate(text)),
                None => eprintln!("{text}"),
            }
        }
    }
    let status = match child.wait() {
        Ok(s) => s,
        Err(e) => return fail(&e.to_string()),
    };
    match exit_code {
        Some(code) => ExitCode::from(code as u8),
        None => fail(&format!("QEMU ended without an exit code from the kernel ({status})")),
    }
}

/// Must match `purebin::console::EXIT_MARKER`.
const EXIT_MARKER: &str = "\x1bpurebin-exit=";

/// Splits a kernel stderr line into the text to show (if any) and the exit
/// code it reports (if it carries the exit marker).
fn split_exit_marker(line: &str) -> (Option<&str>, Option<i32>) {
    match line.find(EXIT_MARKER) {
        None => (Some(line), None),
        Some(at) => {
            let code = line[at + EXIT_MARKER.len()..].trim().parse().ok();
            let before = &line[..at];
            (if before.is_empty() { None } else { Some(before) }, code)
        }
    }
}

fn test(names: &[&str], release: bool) -> ExitCode {
    let names: Vec<String> = if names.is_empty() {
        let mut all: Vec<String> = std::fs::read_dir(root().join("programs"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().join("expected.txt").exists())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        all.sort();
        all
    } else {
        names.iter().map(|s| s.to_string()).collect()
    };

    let mut failed = 0;
    for name in &names {
        match test_one(name, release) {
            Ok(()) => println!("PASS {name}"),
            Err(e) => {
                failed += 1;
                println!("FAIL {name}\n{}", indent(&e));
            }
        }
    }
    println!("{} passed, {failed} failed", names.len() - failed);
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn test_one(name: &str, release: bool) -> Result<(), String> {
    let dir = root().join("programs").join(name);
    let expected = std::fs::read(dir.join("expected.txt")).map_err(|e| format!("expected.txt: {e}"))?;
    let expected_exit: i32 = match std::fs::read_to_string(dir.join("expected_exit")) {
        Ok(s) => s.trim().parse().map_err(|e| format!("expected_exit: {e}"))?,
        Err(_) => 0,
    };

    let kernel = build(name, release, false)?;
    let mut child = qemu(&kernel)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start QEMU: {e}"))?;

    // Drain pipes on threads so QEMU never blocks on a full pipe.
    let mut out_pipe = child.stdout.take().unwrap();
    let mut err_pipe = child.stderr.take().unwrap();
    let out_t = std::thread::spawn(move || { let mut b = Vec::new(); let _ = out_pipe.read_to_end(&mut b); b });
    let err_t = std::thread::spawn(move || { let mut b = Vec::new(); let _ = err_pipe.read_to_end(&mut b); b });

    // Wait for QEMU without polling; a watchdog thread kills it on timeout.
    let pid = child.id();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        if done_rx.recv_timeout(TEST_TIMEOUT).is_err() {
            let _ = Command::new("kill").arg(pid.to_string()).status();
            return true; // timed out
        }
        false
    });
    let exit = child.wait().map_err(|e| e.to_string())?;
    let _ = done_tx.send(());
    let status = if watchdog.join().unwrap_or(false) { None } else { Some(exit) };
    // The UART adds \r before \n for terminals; compare without it.
    let stdout = String::from_utf8_lossy(&out_t.join().unwrap()).replace("\r\n", "\n");
    let raw_stderr = String::from_utf8_lossy(&err_t.join().unwrap()).into_owned();
    let symbols = symbols::Symbols::for_program(&dir);
    let mut stderr = String::new();
    let mut exit_code = None;
    for line in raw_stderr.lines() {
        let (text, code) = split_exit_marker(line);
        exit_code = exit_code.or(code);
        if let Some(text) = text {
            stderr += &symbols.as_ref().map_or(text.to_string(), |s| s.annotate(text));
            stderr += "\n";
        }
    }

    let mut problems = Vec::new();
    match (status, exit_code) {
        (None, _) => problems.push(format!("timed out after {}s", TEST_TIMEOUT.as_secs())),
        (Some(s), None) => problems.push(format!("QEMU ended without an exit code from the kernel ({s})")),
        (Some(_), Some(code)) if code != expected_exit => {
            problems.push(format!("exit code {code}, expected {expected_exit}"))
        }
        _ => {}
    }
    if stdout.as_bytes() != expected.as_slice() {
        problems.push(format!(
            "stdout differs\n--- expected\n{}--- actual\n{stdout}",
            String::from_utf8_lossy(&expected)
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        problems.push(format!("--- stderr (kernel log)\n{stderr}"));
        Err(problems.join("\n"))
    }
}

fn new(name: &str, binary: &Path) -> ExitCode {
    let valid = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.starts_with(|c: char| c.is_ascii_lowercase());
    if !valid {
        return fail("program name must be lowercase letters, digits and dashes, starting with a letter");
    }
    let dir = root().join("programs").join(name);
    if dir.exists() {
        return fail(&format!("{} already exists", dir.display()));
    }
    let elf = match std::fs::read(binary) {
        Ok(b) => b,
        Err(e) => return fail(&format!("{}: {e}", binary.display())),
    };
    if let Err(e) = check_elf(&elf) {
        return fail(&format!("{}: {e}", binary.display()));
    }
    let bin_name = binary.file_name().unwrap().to_string_lossy().into_owned();

    let files: [(&str, String); 4] = [
        ("Cargo.toml", format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\npurebin = {{ path = \"../../purebin\" }}\n"
        )),
        ("build.rs", "fn main() {\n    let script = std::env::var(\"DEP_PUREBIN_LINKER_SCRIPT\").unwrap();\n    \
             println!(\"cargo:rustc-link-arg=-T{script}\");\n}\n".into()),
        ("src/main.rs", format!(
            "//! Kernel for `{bin_name}`. See NOTES.md for the shortcuts taken.\n\n\
             #![no_std]\n#![no_main]\n\n\
             #[allow(unused_imports)]\nuse purebin::{{Ctx, Errno, Kernel, SysResult, nr, sys}};\n\n\
             purebin::entry!(setup);\n\n\
             fn setup(k: &mut Kernel) {{\n    \
             k.program(include_bytes!(\"../bin/{bin_name}\"), &[\"{bin_name}\"]);\n    \
             // `cargo xtask run {name}` stops at the first syscall without a handler\n    \
             // and suggests one. Register handlers here, one per line:\n    \
             // k.syscall(nr::WRITE, sys::io::write);\n}}\n"
        )),
        ("NOTES.md", format!(
            "# {name}\n\nKernel for `bin/{bin_name}`.\n\n\
             ## Shortcuts taken\n\n- (none yet)\n\n\
             ## Where the binary comes from\n\n- (how it was built, or where it was downloaded)\n"
        )),
    ];
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(dir.join("src"))?;
        std::fs::create_dir_all(dir.join("bin"))?;
        for (path, content) in &files {
            std::fs::write(dir.join(path), content)?;
        }
        std::fs::write(dir.join("bin").join(&bin_name), &elf)?;
        Ok(())
    })();
    if let Err(e) = result {
        return fail(&e.to_string());
    }
    println!("created programs/{name}/ with src/main.rs, bin/{bin_name}, NOTES.md");
    println!("next: cargo xtask run {name}   (stops at the first unimplemented syscall)");
    println!("also add, as needed:");
    println!("  programs/{name}/expected.txt   exact stdout, for `cargo xtask test`");
    println!("  programs/{name}/expected_exit  exit code, if not 0");
    println!("  programs/{name}/user/          the binary's source and build script");
    println!("  programs/{name}/files/         data files the program reads (k.file)");
    println!("guide: docs/WRITING_A_KERNEL.md");
    ExitCode::SUCCESS
}

/// Checks that `elf` is a static AArch64 Linux executable.
fn check_elf(elf: &[u8]) -> Result<(), String> {
    if elf.len() < 64 || &elf[..4] != b"\x7fELF" {
        return Err("not an ELF file".into());
    }
    if elf[4] != 2 || elf[5] != 1 {
        return Err("not a 64-bit little-endian ELF".into());
    }
    let u16_at = |o: usize| u16::from_le_bytes([elf[o], elf[o + 1]]);
    if u16_at(18) != 183 {
        return Err(format!("not AArch64 (e_machine {})", u16_at(18)));
    }
    if !matches!(u16_at(16), 2 | 3) {
        return Err("not an executable (ET_EXEC or static-pie ET_DYN)".into());
    }
    let phoff = u64::from_le_bytes(elf[32..40].try_into().unwrap()) as usize;
    for i in 0..u16_at(56) as usize {
        let o = phoff + i * 56;
        if elf.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())) == Some(3) {
            return Err("dynamically linked (has PT_INTERP); only static binaries are supported".into());
        }
    }
    Ok(())
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("  {l}\n")).collect()
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("xtask: {msg}");
    ExitCode::FAILURE
}
