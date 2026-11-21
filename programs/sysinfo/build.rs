fn main() {
    let script = std::env::var("DEP_PUREBIN_LINKER_SCRIPT").unwrap();
    println!("cargo:rustc-link-arg=-T{script}");
}
