fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // Every kernel links with its architecture's linker script: a search path and a library
    // naming the file, both of which reach every crate that depends on this
    // one (a build script's `rustc-link-arg` would reach only this package).
    // The linker reads a file it can't recognize as a linker script.
    // Not `-Tlinker.ld` in `.cargo/config.toml`: cargo joins `rustflags`
    // from every config above the current directory, so in a worktree
    // inside the repository (`.claude/worktrees/`) the script came twice.
    println!("cargo:rustc-link-search=native={dir}");
    // One script per architecture (`linker-<arch>.ld`); a target of
    // neither (the host, for docs) links none.
    let script = match std::env::var("TARGET").unwrap().as_str() {
        "aarch64-unknown-none-softfloat" => Some("linker-aarch64.ld"),
        "x86_64-unknown-none" => Some("linker-x86_64.ld"),
        _ => None,
    };
    if let Some(script) = script {
        println!("cargo:rustc-link-lib=static:-bundle,+verbatim={script}");
    }
    println!("cargo:rerun-if-changed=linker-aarch64.ld");
    println!("cargo:rerun-if-changed=linker-x86_64.ld");
}
