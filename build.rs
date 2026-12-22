// 把应用图标嵌入 Windows 可执行文件；其他平台无需资源编译器。
use std::env;
use std::path::PathBuf;
use std::process::Command;

fn find_resource_compiler() -> Option<PathBuf> {
    if let Some(path) = env::var_os("RC") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let host_arch = match env::var("HOST").unwrap_or_default().split('-').next() {
        Some("x86_64") => "x64",
        Some("aarch64") => "arm64",
        Some("i686") => "x86",
        _ => "x64",
    };
    let mut roots = Vec::new();
    if let Some(kits) = env::var_os("WindowsSdkDir") {
        roots.push(PathBuf::from(kits).join("bin"));
    }
    for variable in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = env::var_os(variable) {
            roots.push(
                PathBuf::from(base)
                    .join("Windows Kits")
                    .join("10")
                    .join("bin"),
            );
        }
    }
    let mut candidates = Vec::new();
    for root in &roots {
        let Ok(versions) = std::fs::read_dir(root) else {
            continue;
        };
        for version in versions.flatten() {
            let compiler = version.path().join(host_arch).join("rc.exe");
            if compiler.is_file() {
                candidates.push(compiler);
            }
        }
        // Windows Kits 8.1 没有版本层。
        let legacy = root.join(host_arch).join("rc.exe");
        if legacy.is_file() {
            candidates.push(legacy);
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let compiler = directory.join("rc.exe");
            if compiler.is_file() {
                candidates.push(compiler);
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/wx-clipper.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = manifest.join("assets").join("wx-clipper.ico");
    let script = out_dir.join("wx-clipper.rc");
    let resource = out_dir.join("wx-clipper.res");
    let escaped = icon
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    std::fs::write(&script, format!("1 ICON \"{escaped}\"\n")).expect("写入资源脚本");
    let compiler = find_resource_compiler().unwrap_or_else(|| {
        panic!("找不到 rc.exe。请安装 Windows SDK 或把资源编译器所在目录加入 PATH。")
    });
    let status = Command::new(&compiler)
        .arg("/nologo")
        .arg("/fo")
        .arg(&resource)
        .arg(&script)
        .status()
        .unwrap_or_else(|err| panic!("启动 {} 失败：{err}", compiler.display()));
    assert!(
        status.success(),
        "资源编译器 {} 失败：{status}",
        compiler.display()
    );
    println!("cargo:rustc-link-arg-bin=wx-clipper={}", resource.display());
}
