use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=ORANGE_LINKER_SCRIPT");
    let workspace_root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let script = env::var("ORANGE_LINKER_SCRIPT").unwrap_or_else(|_| "link.ld".to_string());
    let script_path = workspace_root.join(&script);
    println!("cargo:rerun-if-changed={}", script_path.display());
    println!("cargo:rustc-link-search={}", workspace_root.display());
    println!("cargo:rustc-link-arg=-T{}", script);
}
