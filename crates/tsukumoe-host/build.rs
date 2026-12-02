// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

fn main() {
    // syphon-core links Syphon.framework by an @rpath install name but only adds
    // an rpath for its own tests.
    if std::env::var_os("CARGO_FEATURE_SYPHON").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos")
    {
        // Prefer frameworks bundled alongside the app binary (.app/Contents/Frameworks).
        println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
        // In debug builds only, allow loading the universal framework assembled
        // by syphon-core under target/ without baking developer paths into release binaries.
        if std::env::var("PROFILE").is_ok_and(|p| p == "debug")
            && let Some(dir) = std::env::var_os("DEP_SYPHON_FRAMEWORK_DIR")
        {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.to_string_lossy());
        }
        // Fallback to a system-installed Syphon.framework.
        println!("cargo:rustc-link-arg=-Wl,-rpath,/Library/Frameworks");
    }
    // Spout2 (compiled in by spout-rs) imports TaskDialogIndirect, which only
    // exists in comctl32 v6. rustc links with /MANIFEST:NO, which drops the
    // manifest dependency Spout2 asks for by pragma, so the exe would not start.
    if std::env::var_os("CARGO_FEATURE_SPOUT").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc")
    {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' \
             name='Microsoft.Windows.Common-Controls' version='6.0.0.0' \
             processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}
