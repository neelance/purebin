fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // Every kernel links with `linker.ld`: a search path and a library
    // naming the file, both of which reach every crate that depends on this
    // one (a build script's `rustc-link-arg` would reach only this package).
    // The linker reads a file it can't recognize as a linker script.
    // Not `-Tlinker.ld` in `.cargo/config.toml`: cargo joins `rustflags`
    // from every config above the current directory, so in a worktree
    // inside the repository (`.claude/worktrees/`) the script came twice.
    println!("cargo:rustc-link-search=native={dir}");
    if std::env::var("TARGET").unwrap() == "aarch64-unknown-none-softfloat" {
        println!("cargo:rustc-link-lib=static:-bundle,+verbatim=linker.ld");
    }
    println!("cargo:rerun-if-changed=linker.ld");
}
