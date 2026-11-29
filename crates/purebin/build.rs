fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    // Kernels link with `-Tlinker.ld` (.cargo/config.toml); the linker
    // finds it here, a search path every crate depending on this one gets.
    println!("cargo:rustc-link-search=native={dir}");
    println!("cargo:rerun-if-changed=linker.ld");
}
