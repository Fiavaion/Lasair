//! Compiles Ableton Link's C wrapper (`extensions/abl_link`) when its
//! source is there (`link-src/link`, from packaging/link/fetch-link.sh, or
//! `LSR_LINK_SRC`), and sets `cfg(link)`. Without it the plugin builds as
//! a stub that says Link is not in it, so `cargo build --workspace` works
//! on any machine; with `LSR_LINK_REQUIRED` set (CI's Link job), a missing
//! source is an error instead. The defines and include folders are those
//! of Link's own CMake (`cmake_include/ConfigureAbletonLink.cmake`,
//! `ConfigureAsioStandalone.cmake`).

use std::path::PathBuf;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(link)");
    println!("cargo:rerun-if-env-changed=LSR_LINK_SRC");
    println!("cargo:rerun-if-env-changed=LSR_LINK_REQUIRED");
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    let src = std::env::var_os("LSR_LINK_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("link-src/link"));
    let wrapper = src.join("extensions/abl_link/src/abl_link.cpp");
    // Watching a path that does not exist would rerun this on every build:
    // the crate's folder is watched instead, so a fetch is noticed.
    if wrapper.is_file() {
        println!("cargo:rerun-if-changed={}", wrapper.display());
    } else {
        println!("cargo:rerun-if-changed={}", manifest.display());
    }
    if !wrapper.is_file() {
        if std::env::var_os("LSR_LINK_REQUIRED").is_some_and(|v| !v.is_empty() && v != "0") {
            panic!(
                "LSR_LINK_REQUIRED is set but there is no Ableton Link source at {} (run \
                 packaging/link/fetch-link.sh)",
                src.display()
            );
        }
        println!(
            "cargo:warning=lsr-plugin-link: no Ableton Link source at {}; building a stub \
             (run packaging/link/fetch-link.sh)",
            src.display()
        );
        return;
    }
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let asio = src.join("modules/asio-standalone/include");
    let version = std::fs::read_to_string(asio.join("asio/version.hpp")).unwrap_or_default();
    let asio_version: u32 = version
        .lines()
        .find_map(|l| l.strip_prefix("#define ASIO_VERSION "))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .expect("ASIO_VERSION in asio/version.hpp");
    let namespace = format!(
        "link_asio_{}_{}_{}",
        asio_version / 100_000,
        asio_version / 100 % 1000,
        asio_version % 100
    );
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .file(&wrapper)
        .include(src.join("include"))
        .include(src.join("extensions/abl_link/include"))
        .include(&asio)
        .define("ASIO_NO_TYPEID", "1")
        .define("ASIO_STANDALONE", "1")
        .define("ASIO_VERSION_NAMESPACE", namespace.as_str())
        .warnings(false);
    match target.as_str() {
        "macos" => {
            build.define("LINK_PLATFORM_UNIX", "1");
            build.define("LINK_PLATFORM_MACOSX", "1");
        }
        "windows" => {
            build.define("LINK_PLATFORM_WINDOWS", "1");
            build.define("INCL_EXTRA_HTON_FUNCTIONS", "1");
            build.define("_WIN32_WINNT", "0x0601");
            // C++ exceptions, which MSVC unwinds only when asked.
            build.flag_if_supported("/EHsc");
        }
        _ => {
            build.define("LINK_PLATFORM_UNIX", "1");
            build.define("LINK_PLATFORM_LINUX", "1");
        }
    }
    build.compile("abl_link");
    if target == "linux" {
        println!("cargo:rustc-link-lib=atomic");
    }
    println!("cargo:rustc-cfg=link");
}
