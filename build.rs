// build.rs - 生成 Windows 资源（图标 + 版本信息）
//
// 版本号直接取自 Cargo.toml，避免 exe 资源与包版本不一致。
// GNU 工具链用 windres，MSVC 工具链用 rc.exe；工具缺失时仅警告，不阻断构建。
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());

    let mut parts: Vec<u32> = version
        .split('.')
        .map(|p| p.trim().parse::<u32>().unwrap_or(0))
        .collect();
    while parts.len() < 4 {
        parts.push(0);
    }
    let version_tuple = format!("{}, {}, {}, {}", parts[0], parts[1], parts[2], parts[3]);
    let icon_path = manifest_dir
        .join("assets")
        .join("icon.ico")
        .display()
        .to_string()
        .replace('\\', "/");

    let rc = format!(
        r#"#pragma code_page(65001)

1 ICON "{icon}"

1 VERSIONINFO
FILEVERSION {v}
PRODUCTVERSION {v}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "xionghaixu"
            VALUE "FileDescription", "MiniMax Code 桌面端本地中转"
            VALUE "FileVersion", "{ver}"
            VALUE "InternalName", "minimax-relay"
            VALUE "LegalCopyright", "Copyright (c) 2026 xionghaixu"
            VALUE "OriginalFilename", "minimax-relay.exe"
            VALUE "ProductName", "MiniMax Relay"
            VALUE "ProductVersion", "{ver}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = icon_path,
        v = version_tuple,
        ver = version,
    );

    let rc_path = out_dir.join("minimax-relay.rc");
    if let Err(e) = std::fs::write(&rc_path, rc) {
        println!("cargo:warning=写入资源脚本失败: {e}");
        return;
    }

    let res_path = out_dir.join("minimax-relay.res");
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let ok = if target_env == "msvc" {
        Command::new("rc.exe")
            .arg("/nologo")
            .arg("/fo")
            .arg(&res_path)
            .arg(&rc_path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        Command::new("windres")
            .arg("--codepage=65001")
            .arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&res_path)
            .arg("--output-format=coff")
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };

    if !ok {
        println!("cargo:warning=资源编译失败（缺少 windres / rc.exe），跳过图标与版本信息");
        return;
    }
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
