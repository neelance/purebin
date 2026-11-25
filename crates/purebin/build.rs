fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:linker_script={dir}/linker.ld");
    println!("cargo:rerun-if-changed=linker.ld");
}
