use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Supported exact byte sizes of BEST1700 BT radio core program blobs (`bt_controller.bin`):
/// - `613_996` B (`0x95E6C`): Stock `1.0.7.15` / `1.0.7.22` / `1.0.8.13`
/// - `625_364` B (`0x98AD4`): Stock `1.0.4.12`
const SUPPORTED_BLOB_LENS: [u64; 2] = [613_996, 625_364];

fn clean_abs_path(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = canonical.to_string_lossy();
    // Strip Windows extended-length path prefix (`\\?\`) for cleaner compiler diagnostics.
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned()
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_bt_radio_blob)");
    println!("cargo:rustc-check-cfg=cfg(bt_radio_10813)");
    println!("cargo:rerun-if-env-changed=ORANGE_BT_RADIO_BIN");
    println!("cargo:rerun-if-env-changed=ORANGE_BT_RADIO_EXTERNAL");

    if matches!(
        env::var("ORANGE_BT_RADIO_EXTERNAL").ok().as_deref(),
        Some("1" | "true" | "TRUE" | "yes")
    ) {
        // Static `BTRD` NOR partition (`0x30B5_0000`) carries `bt_radio.bin`; keep the
        // Rust firmware binary compact (~160 KiB) for 5-second BLE Fast Rust OTA updates!
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let default_path = manifest_dir.join("../../target/bt_radio.bin");
    println!("cargo:rerun-if-changed={}", default_path.display());

    let candidate = match env::var_os("ORANGE_BT_RADIO_BIN") {
        Some(val) if !val.is_empty() => {
            let p = PathBuf::from(val);
            println!("cargo:rerun-if-changed={}", p.display());
            p
        }
        _ => default_path,
    };

    if let Ok(meta) = fs::metadata(&candidate)
        && meta.is_file()
        && SUPPORTED_BLOB_LENS.contains(&meta.len())
    {
        let abs = clean_abs_path(&candidate);
        println!("cargo:rustc-cfg=has_bt_radio_blob");
        if meta.len() == 613_996 {
            println!("cargo:rustc-cfg=bt_radio_10813");
        }
        println!("cargo:rustc-env=ORANGE_BT_RADIO_PATH={abs}");
        println!("cargo:rerun-if-changed={abs}");
    }
}
