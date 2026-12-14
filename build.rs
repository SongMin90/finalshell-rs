//! 构建脚本：把 Windows 图标 + 版本信息嵌入 exe。
//!
//! 不引入 winres 等 build-dependency —— 直接调用工具链自带的资源编译器：
//! - GNU 工具链：`windres` → COFF 对象 → `cargo:rustc-link-arg`
//! - MSVC 工具链：`rc.exe` → `.res` → `cargo:rustc-link-arg`
//!
//! 找不到编译器时只打印 cargo:warning，不影响构建（只是 exe 没有图标）。

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    // 只为 Windows 目标嵌入资源（交叉编译同样适用）
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let assets = manifest.join("assets");
    let icon = assets.join("icon.ico");
    if !icon.is_file() {
        println!("cargo:warning=assets/icon.ico 不存在，跳过图标嵌入");
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".into());

    // rc 里路径统一用正斜杠，避免反斜杠被当成转义
    let ico = icon.to_string_lossy().replace('\\', "/");
    let (fv, pv) = version_quadruple(&version);
    let rc_body = format!(
        r#"// 声明源文件编码：否则 windres 按 ANSI(GBK) 解析 UTF-8，中文会乱码
#pragma code_page(65001)

1 ICON "{ico}"

1 VERSIONINFO
FILEVERSION {fv}
PRODUCTVERSION {pv}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "FinalShell-RS"
      VALUE "FileDescription", "FinalShell-RS - SSH / SFTP / 服务器监控"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "finalshell-rs"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "finalshell-rs.exe"
      VALUE "ProductName", "FinalShell-RS"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );

    let rc_path = out_dir.join("finalshell_rs.rc");
    if let Err(e) = std::fs::write(&rc_path, rc_body) {
        println!("cargo:warning=写入 rc 失败（{e}），跳过图标嵌入");
        return;
    }

    let is_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let out_obj = out_dir.join(if is_msvc { "finalshell_rs_res.res" } else { "finalshell_rs_res.o" });

    let result = if is_msvc {
        match find_tool(&["rc.exe", "rc"]) {
            Some(rc) => Command::new(rc)
                .arg("/nologo")
                .arg("/fo").arg(&out_obj)
                .arg(&rc_path)
                .status(),
            None => {
                println!("cargo:warning=未找到 rc.exe，exe 将不带图标");
                return;
            }
        }
    } else {
        match find_tool(&["windres.exe", "windres", "x86_64-w64-mingw32-windres"]) {
            Some(windres) => Command::new(windres)
                .arg("--input").arg(&rc_path)
                .arg("--output").arg(&out_obj)
                .arg("--output-format=coff")
                .arg("-I").arg(&assets)
                .status(),
            None => {
                println!("cargo:warning=未找到 windres，exe 将不带图标（任务栏/资源管理器会显示默认图标）");
                return;
            }
        }
    };

    match result {
        Ok(s) if s.success() && out_obj.is_file() => {
            println!("cargo:rustc-link-arg={}", out_obj.display());
        }
        Ok(s) => println!("cargo:warning=资源编译失败（{s}），exe 将不带图标"),
        Err(e) => println!("cargo:warning=调用资源编译器失败（{e}），exe 将不带图标"),
    }
}

/// "1.0.0" → "1,0,0,0"（VERSIONINFO 要求四段）
fn version_quadruple(v: &str) -> (String, String) {
    let mut parts: Vec<u32> = v
        .split(['.', '-', '+'])
        .take(3)
        .map(|s| s.parse().unwrap_or(0))
        .collect();
    while parts.len() < 4 {
        parts.push(0);
    }
    let s = parts.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    (s.clone(), s)
}

/// 在 PATH 与常见 MinGW/MSYS2 目录里找工具
fn find_tool(names: &[&str]) -> Option<PathBuf> {
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in names {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    for base in [
        r"C:\msys64\mingw64\bin",
        r"C:\msys64\ucrt64\bin",
        r"C:\mingw64\bin",
        r"C:\MinGW\bin",
        r"C:\ProgramData\chocolatey\bin",
    ] {
        for name in names {
            let p = PathBuf::from(base).join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}
