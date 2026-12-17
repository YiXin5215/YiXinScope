//! 编译 CTP C++ bridge 并链接官方行情库 / 交易库。
//!
//! 仅在启用 `ctp` feature 时执行；未启用时直接跳过，
//! 保证没有 CTP SDK 的机器也能 `cargo build` 通过。
//!
//! 行情与交易是两套 SDK（头文件同名但内容不同），因此分别用独立的
//! `cc::Build` 编译、各自指定 include 目录，避免同名头文件互相覆盖：
//! - 行情：`CTP_SDK_INCLUDE` / `CTP_SDK_LIB_DIR` / `CTP_SDK_LIB_NAME`
//! - 交易：`CTP_TRADE_SDK_INCLUDE` / `CTP_TRADE_SDK_LIB_DIR` / `CTP_TRADE_SDK_LIB_NAME`

use std::env;
use std::path::{Path, PathBuf};

/// 一套 SDK 的位置信息。
struct Sdk {
    include: PathBuf,
    lib_dir: PathBuf,
    lib_name: String,
    dll_name: String,
}

fn main() {
    println!("cargo:rerun-if-changed=bridge/ctp_md_bridge.cpp");
    println!("cargo:rerun-if-changed=bridge/ctp_md_bridge.h");
    println!("cargo:rerun-if-changed=bridge/ctp_trade_bridge.cpp");
    println!("cargo:rerun-if-changed=bridge/ctp_trade_bridge.h");
    for var in [
        "CTP_SDK_INCLUDE",
        "CTP_SDK_LIB_DIR",
        "CTP_SDK_LIB_NAME",
        "CTP_TRADE_SDK_INCLUDE",
        "CTP_TRADE_SDK_LIB_DIR",
        "CTP_TRADE_SDK_LIB_NAME",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    if env::var("CARGO_FEATURE_CTP").is_err() {
        println!(
            "cargo:warning=yixin-scope-gateway-ctp: 'ctp' feature 未启用，跳过 CTP SDK 绑定编译；\
             如需接入真实 CTP，请使用 --features ctp 并提供 CTP SDK。"
        );
        return;
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    // 行情 SDK。
    let md = load_sdk(
        "CTP_SDK_INCLUDE",
        "CTP_SDK_LIB_DIR",
        "CTP_SDK_LIB_NAME",
        "CTP_SDK_DLL_NAME",
        "thostmduserapi",
        &target_os,
    );
    // 交易 SDK（头文件与行情 SDK 同名，必须单独一个 include 目录）。
    let trade = load_sdk(
        "CTP_TRADE_SDK_INCLUDE",
        "CTP_TRADE_SDK_LIB_DIR",
        "CTP_TRADE_SDK_LIB_NAME",
        "CTP_TRADE_SDK_DLL_NAME",
        "thosttraderapi",
        &target_os,
    );

    for sdk in [&md, &trade] {
        println!("cargo:rustc-link-search=native={}", sdk.lib_dir.display());
        // Windows 下 CTP 提供 import library（.lib）；Linux/macOS 是 dylib。
        if target_os == "windows" {
            println!("cargo:rustc-link-lib={}", sdk.lib_name);
        } else {
            println!("cargo:rustc-link-lib=dylib={}", sdk.lib_name);
            if target_os == "linux" {
                println!("cargo:rustc-link-arg=-Wl,-rpath,{}", sdk.lib_dir.display());
            }
        }
    }

    compile_bridge(
        &target_os,
        "ctp_md_bridge",
        &md.include,
        "bridge/ctp_md_bridge.cpp",
        is_legacy_sdk(&md.include, "ThostFtdcMdApi.h"),
    );
    compile_bridge(
        &target_os,
        "ctp_trade_bridge",
        &trade.include,
        "bridge/ctp_trade_bridge.cpp",
        is_legacy_sdk(&trade.include, "ThostFtdcTraderApi.h"),
    );

    // 把运行时动态库拷贝到产物目录，否则启动时找不到 dll/so。
    if let Some(bin_dir) = bin_dir() {
        for sdk in [&md, &trade] {
            copy_runtime_dll(&sdk.lib_dir.join(&sdk.dll_name), &bin_dir, &sdk.dll_name);
        }
    }
}

/// 解析一套 SDK 的目录：优先取环境变量，缺失或不存在时回退到默认探测路径。
fn resolve_sdk_dir(var: &str) -> PathBuf {
    if let Ok(dir) = env::var(var) {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return p;
        }
    }
    default_sdk_dir()
}

/// 未设置环境变量时的默认 SDK 位置：
/// 优先 `%USERPROFILE%\ctp\v6.7.7`，其次项目内 `third_party/ctp`。
fn default_sdk_dir() -> PathBuf {
    if let Ok(home) = env::var("USERPROFILE").or_else(|_| env::var("HOME")) {
        let p = PathBuf::from(&home).join("ctp").join("v6.7.7");
        if p.is_dir() {
            return p;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("third_party")
        .join("ctp")
}

/// 读取一套 SDK 的路径；库名/目录均可省略，默认使用 `_se` 版本与自动探测目录。
fn load_sdk(
    include_var: &str,
    lib_dir_var: &str,
    lib_name_var: &str,
    dll_var: &str,
    base: &str,
    target_os: &str,
) -> Sdk {
    // 官方 Windows / Linux / macOS 包均带 `_se` 后缀。
    let lib_name = env::var(lib_name_var).unwrap_or_else(|_| format!("{base}_se"));
    let dll_name = env::var(dll_var).unwrap_or_else(|_| match target_os {
        "windows" => format!("{lib_name}.dll"),
        "macos" => format!("lib{lib_name}.dylib"),
        _ => format!("lib{lib_name}.so"),
    });
    let include = resolve_sdk_dir(include_var);
    let lib_dir = resolve_sdk_dir(lib_dir_var);
    if !include.is_dir() {
        panic!(
            "启用 ctp feature 时找不到 CTP SDK 头文件目录：{}\n\
             请设置 {include_var} 指向 SDK 目录，\
             或把 SDK 放到 %USERPROFILE%\\ctp\\v6.7.7（或 third_party/ctp）。",
            include.display()
        );
    }
    Sdk {
        include,
        lib_dir,
        lib_name,
        dll_name,
    }
}

/// 编译一个 bridge；每个 bridge 单独一个 `cc::Build`，互不共享 include 目录。
fn compile_bridge(target_os: &str, out: &str, include: &Path, source: &str, legacy: bool) {
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .include(include)
        .include("bridge")
        .file(source);
    // 6.7.11 之前的 SDK 没有生产/测评模式参数，用宏切掉。
    if legacy {
        build.define("CTP_LEGACY_API", None);
    }
    if target_os == "windows" {
        build.flag("/std:c++14");
    } else {
        build.flag("-std=c++11");
    }
    build.compile(out);
}

/// 判断 SDK 是否缺少生产/测评模式参数（6.7.11 之前的老版本）。
///
/// 头文件注释是 GBK 编码，不能按 UTF-8 读，直接按字节找 ASCII 关键字。
fn is_legacy_sdk(include: &Path, header: &str) -> bool {
    let Ok(bytes) = std::fs::read(include.join(header)) else {
        return false;
    };
    let needle = b"bIsProductionMode";
    !bytes.windows(needle.len()).any(|w| w == needle)
}

/// 产物目录：从 OUT_DIR 上溯，找到名为 `debug` / `release` 的 profile 目录。
///
/// 不写死层数：cargo 对 workspace 内包用的是
/// `<target>/<profile>/build/<pkg>/<hash>/out`，与 registry 包的
/// `build/<pkg>-<hash>/out` 层数不同。
fn bin_dir() -> Option<PathBuf> {
    let out_dir = env::var("OUT_DIR").ok()?;
    PathBuf::from(&out_dir)
        .ancestors()
        .find_map(|p| match p.file_name().and_then(|s| s.to_str()) {
            Some("debug") | Some("release") => Some(p.to_path_buf()),
            _ => None,
        })
}

fn copy_runtime_dll(src: &Path, bin_dir: &Path, name: &str) {
    if src.exists() {
        match std::fs::copy(src, bin_dir.join(name)) {
            Ok(_) => println!("cargo:warning=已把 {name} 拷贝到 {}", bin_dir.display()),
            Err(e) => println!("cargo:warning=拷贝 {name} 失败: {e}"),
        }
    } else {
        println!(
            "cargo:warning=未找到运行时库 {}，请手动拷贝到可执行文件目录",
            src.display()
        );
    }
}
