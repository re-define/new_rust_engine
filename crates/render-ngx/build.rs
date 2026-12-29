fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_ngx)");
    #[cfg(feature = "sdk")]
    build();
}

#[cfg(feature = "sdk")]
fn build() {
    use std::{env, path::PathBuf};
    for key in ["NGX_SDK_ROOT", "VULKAN_SDK"] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    println!("cargo:rerun-if-changed=src/bridge.cpp");
    if env::var("TARGET").unwrap() != "x86_64-pc-windows-msvc" {
        println!("cargo:warning=The optional NGX bridge currently targets Win64 MSVC.");
        return;
    }
    let sdk = env::var_os("NGX_SDK_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../../target/ngx-sdk"));
    let headers = sdk.join("include");
    let lib = sdk.join("lib/Windows_x86_64/x64");
    let Some(vk) = env::var_os("VULKAN_SDK").map(|p| PathBuf::from(p).join("Include")) else {
        println!("cargo:warning=VULKAN_SDK missing. Building without NGX support.");
        return;
    };
    let crt_static = env::var("CARGO_CFG_TARGET_FEATURE")
        .is_ok_and(|features| features.split(',').any(|f| f == "crt-static"));
    let name = if crt_static {
        "nvsdk_ngx_s"
    } else {
        "nvsdk_ngx_d"
    };
    // Watch the include directory for transitive headers. A partially installed
    // SDK must not send a missing directly included header to the C++ compiler.
    if headers.is_dir() {
        println!("cargo:rerun-if-changed={}", headers.display());
    }
    for path in [
        headers.join("nvsdk_ngx_helpers_vk.h"),
        headers.join("nvsdk_ngx_helpers_dlssd_vk.h"),
        headers.join("nvsdk_ngx_helpers_dlssd_d3d.h"),
        lib.join(format!("{name}.lib")),
        vk.join("vulkan/vulkan.h"),
    ] {
        if !path.is_file() {
            println!(
                "cargo:warning={} missing. Building without NGX support.",
                path.display()
            );
            return;
        }
        if !path.starts_with(&headers) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .include(vk)
        .include(headers)
        .flag("/EHsc")
        .file("src/bridge.cpp")
        .compile("ngx_bridge");
    println!(
        "cargo:rustc-link-search=native={}",
        lib.canonicalize().unwrap().display()
    );
    println!("cargo:rustc-link-lib=static={name}");
    println!("cargo:rustc-link-lib=advapi32");
    println!("cargo:rustc-link-lib=user32");
    println!("cargo:rustc-cfg=has_ngx");
}
