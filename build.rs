//! Link the Common Controls v6 activation context into the Windows binary.

use std::{env, path::PathBuf};

/// Select the side-by-side Common Controls v6 assembly before GPUI imports
/// TaskDialogIndirect. The legacy system32 Common Controls v5 lacks it.
fn main() {
    println!("cargo:rerun-if-changed=assets/flux-terminal.manifest");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets the package directory"))
        .join("assets")
        .join("flux-terminal.manifest");
    println!("cargo:rustc-link-arg-bin=flux-terminal=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=flux-terminal=/MANIFESTINPUT:{}", manifest.display());
}
