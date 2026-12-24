use std::env;
use std::path::Path;
use std::process::Command;

fn main() {
    // Keep the macOS release portable when LLVM links Homebrew zstd and z3.
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    if let Ok(output) = Command::new("brew").args(["--prefix", "zstd"]).output()
        && output.status.success()
    {
        let prefix = String::from_utf8_lossy(&output.stdout);
        let archive = Path::new(prefix.trim()).join("lib/libzstd.a");
        if archive.is_file() {
            println!(
                "cargo:rustc-link-arg-bins=-Wl,-force_load,{}",
                archive.display()
            );
        }
    }
    println!("cargo:rustc-link-arg-bins=-Wl,-dead_strip_dylibs");
}
