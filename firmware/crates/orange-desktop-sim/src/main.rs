//! RayNeoOrange OS Desktop Simulator, Live 60 fps Browser Server, Waveguide PNG Frame Dumper &
//! Animation Filmstrip Generator.
//!
//! Default mode dumps 15 deterministic PNG artifacts:
//! - `01`..`11`: Single screens (`540×220` / 2× `1080×440`)
//! - `12_nav_3d_stereo_lr.png`: Binocular Left/Right stereo pair (`1080×220`)
//! - `13`..`15`: Vertical 4-panel animation progression filmstrips (`540×880`)
//!
//! Live Interactive mode (`--serve [PORT]`):
//! - Serves the real compiled Rust `OrangeShell` + all 5 OS Apps live at `http://127.0.0.1:8765`
//!   with zero external Cargo dependencies.
//!
//! Usage:
//! ```text
//! cargo run -p orange-desktop-sim --target x86_64-pc-windows-msvc -- \
//!     --out-dir <dir> [--scale 1|2] [--font <path.ttf>]
//!
//! cargo run -p orange-desktop-sim --target x86_64-pc-windows-msvc -- \
//!     --serve [PORT] [--font <path.ttf>]
//! ```

use std::env;
use std::path::PathBuf;
use std::process;

use orange_desktop_sim::{
    DEFAULT_LIVE_PORT, SoftBackend, dump_all_scenes, serve_live_simulator,
};

fn parse_port(val: &str) -> u16 {
    let port = val.parse::<u16>().unwrap_or_else(|_| {
        eprintln!("error: invalid --serve port '{val}' (expected 1..=65535)");
        process::exit(2);
    });
    if port == 0 {
        eprintln!("error: --serve port must be between 1 and 65535");
        process::exit(2);
    }
    port
}

fn main() {
    let mut out_dir = PathBuf::from("sim_frames");
    let mut scale: usize = 2;
    let mut font_path: Option<PathBuf> = None;
    let mut serve_port: Option<u16> = None;

    let mut args = env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        if let Some(val) = arg.strip_prefix("--serve=") {
            serve_port = Some(parse_port(val));
            continue;
        }
        match arg.as_str() {
            "--serve" => {
                let port = match args.peek() {
                    Some(next) if !next.starts_with('-') => {
                        let val = args.next().unwrap();
                        parse_port(&val)
                    }
                    _ => DEFAULT_LIVE_PORT,
                };
                serve_port = Some(port);
            }
            "--out-dir" => {
                let Some(val) = args.next() else {
                    eprintln!("error: --out-dir requires a directory argument");
                    process::exit(2);
                };
                out_dir = PathBuf::from(val);
            }
            "--scale" => {
                let Some(val) = args.next() else {
                    eprintln!("error: --scale requires an integer (1 or 2)");
                    process::exit(2);
                };
                scale = val.parse::<usize>().unwrap_or_else(|_| {
                    eprintln!("error: invalid --scale value '{val}'");
                    process::exit(2);
                });
                if scale == 0 || scale > 4 {
                    eprintln!("error: --scale must be between 1 and 4");
                    process::exit(2);
                }
            }
            "--font" => {
                let Some(val) = args.next() else {
                    eprintln!("error: --font requires a TTF file path");
                    process::exit(2);
                };
                font_path = Some(PathBuf::from(val));
            }
            "-h" | "--help" => {
                println!(
                    concat!(
                        "orange-desktop-sim — RayNeoOrange OS waveguide frame dumper & live 60 fps simulator\n",
                        "\n",
                        "OPTIONS:\n",
                        "  --serve [PORT]     Start live interactive 60 fps browser simulator on\n",
                        "                     http://127.0.0.1:<PORT> (default: {port})\n",
                        "  --out-dir <DIR>    Output directory for PNG frames (default: sim_frames)\n",
                        "  --scale <1..4>     Integer pixel upscale for 01..11 (default: 2 => 1080x440;\n",
                        "                     12 stereo is 1080x220, 13..15 filmstrips are 540x880)\n",
                        "  --font <PATH>      Optional TrueType CJK font override\n",
                        "  -h, --help         Show this help",
                    ),
                    port = DEFAULT_LIVE_PORT
                );
                return;
            }
            other => {
                eprintln!("error: unknown argument '{other}' (use --help)");
                process::exit(2);
            }
        }
    }

    if let Some(port) = serve_port {
        if let Err(err) = serve_live_simulator(port, font_path.as_deref()) {
            eprintln!("error: live simulator failed: {err}");
            process::exit(1);
        }
        return;
    }

    let mut backend = match SoftBackend::with_font_path(font_path.as_deref()) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("error: {err}");
            process::exit(1);
        }
    };

    if let Some(fp) = backend.font_path() {
        println!("Font: {} (CJK TTF active)", fp.display());
    } else {
        println!("Font: built-in ASCII fallback (no TTF found)");
    }

    let reports = match dump_all_scenes(&mut backend, &out_dir, scale) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: failed to dump frames: {err}");
            process::exit(1);
        }
    };

    println!(
        "Dumped {} screens to {} (atlas hits={}, misses={}, evictions={}):",
        reports.len(),
        out_dir.display(),
        backend.atlas().cache_hits(),
        backend.atlas().cache_misses(),
        backend.atlas().evictions(),
    );
    for rep in &reports {
        if let Some(diff) = rep.stereo_diff_pixels {
            println!(
                "  {:<26} {:>4}x{:<3}  lit={:<6} bright={:<5} max={:<3} stereo_diff_px={}",
                rep.name, rep.width, rep.height, rep.non_zero_pixels, rep.bright_pixels, rep.max_luma, diff
            );
        } else {
            println!(
                "  {:<26} {:>4}x{:<3}  lit={:<6} bright={:<5} max={:<3}",
                rep.name, rep.width, rep.height, rep.non_zero_pixels, rep.bright_pixels, rep.max_luma
            );
        }
    }
}
