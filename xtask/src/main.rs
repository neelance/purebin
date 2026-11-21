//! Host-side tool. Usage:
//!   cargo xtask run <program> [--release]   build and boot interactively
//!   cargo xtask test [program...]           build, boot, compare with expected output
//!
//! A program lives in `programs/<name>/`. `test` compares the UART output with
//! `expected.txt` and the exit code with `expected_exit` (default 0).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const TARGET: &str = "aarch64-unknown-none";
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let release = args.iter().any(|a| a == "--release");
    let rest: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with("--")).collect();
    match rest.as_slice() {
        ["run", name] => run(name, release),
        ["test", names @ ..] => test(names, release),
        _ => {
            eprintln!("usage: cargo xtask run <program> [--release]\n       cargo xtask test [program...] [--release]");
            ExitCode::from(2)
        }
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Builds a program kernel and returns the path to its ELF.
fn build(name: &str, release: bool) -> Result<PathBuf, String> {
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
    cmd.current_dir(root()).args(["build", "--quiet", "--package", name, "--target", TARGET]);
    if release {
        cmd.arg("--release");
    }
    let ok = cmd.status().map_err(|e| e.to_string())?.success();
    if !ok {
        return Err(format!("build of `{name}` failed"));
    }
    let profile = if release { "release" } else { "debug" };
    Ok(root().join("target").join(TARGET).join(profile).join(name))
}

/// QEMU command: UART on stdout, semihosting (kernel log, exit code) on stderr.
fn qemu(kernel: &Path) -> Command {
    let mut cmd = Command::new("qemu-system-aarch64");
    cmd.args(["-machine", "virt", "-cpu", "cortex-a72", "-m", "128M"])
        .args(["-display", "none", "-monitor", "none", "-serial", "stdio"])
        .args(["-semihosting-config", "enable=on,target=native"])
        .arg("-kernel")
        .arg(kernel);
    cmd
}

fn run(name: &str, release: bool) -> ExitCode {
    let kernel = match build(name, release) {
        Ok(k) => k,
        Err(e) => return fail(&e),
    };
    match qemu(&kernel).status() {
        Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
        Err(e) => fail(&format!("could not start QEMU: {e}")),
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

    let kernel = build(name, release)?;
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

    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(s);
        }
        if start.elapsed() > TEST_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // The UART adds \r before \n for terminals; compare without it.
    let stdout = String::from_utf8_lossy(&out_t.join().unwrap()).replace("\r\n", "\n");
    let stderr = String::from_utf8_lossy(&err_t.join().unwrap()).into_owned();

    let mut problems = Vec::new();
    match status {
        None => problems.push(format!("timed out after {}s", TEST_TIMEOUT.as_secs())),
        Some(s) if s.code() != Some(expected_exit) => {
            problems.push(format!("exit code {:?}, expected {expected_exit}", s.code()))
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

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("  {l}\n")).collect()
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("xtask: {msg}");
    ExitCode::FAILURE
}
