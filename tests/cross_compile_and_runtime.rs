use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu_xcompile_{name}_{}_{}",
        std::process::id(),
        unique
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn minimal_pe_binary(machine: u16) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x80];
    bytes[0..2].copy_from_slice(b"MZ");
    bytes[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
    bytes[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
    bytes
}

fn minimal_macho64_binary(cputype: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
    bytes[4..8].copy_from_slice(&cputype.to_le_bytes());
    bytes
}

#[test]
fn cross_compile_yxb_and_standalone_validate_target_and_discover_cached_runtime() {
    let root = temp_dir("cross");
    let pkg = root.join("跨端示例");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(
        pkg.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"cross_demo\"\n版本 = \"0.1.0\"\n入口 = \"主.yx\"\n\n[依赖]\n",
    )
    .unwrap();
    fs::write(pkg.join("主.yx"), "言「跨平台成功」；\n").unwrap();

    let yanxu = env!("CARGO_BIN_EXE_yanxu");

    // 1. 交叉编译 .yxb 到 Windows x86_64 目标
    let yxb_out = root.join("cross-win.yxb");
    let compile_yxb = Command::new(yanxu)
        .args(["compile"])
        .arg(&pkg)
        .args(["--release", "--target", "x86_64-pc-windows-msvc", "-o"])
        .arg(&yxb_out)
        .output()
        .unwrap();
    assert!(
        compile_yxb.status.success(),
        "{}",
        String::from_utf8_lossy(&compile_yxb.stderr)
    );
    let archive = yanxu::application::read_archive(&yxb_out).unwrap();
    assert_eq!(archive.target, "x86_64-pc-windows-msvc");
    assert_eq!(archive.profile, "release");

    // 2. 交叉编译 --standalone（通过 --runtime 显式指定 Windows x64 PE 运行时，默认输出自动附带 .exe）
    let fake_pe_x64 = root.join("win-x64-runtime.exe");
    fs::write(&fake_pe_x64, minimal_pe_binary(0x8664)).unwrap();
    let out_dir = root.join("out-win");
    fs::create_dir_all(&out_dir).unwrap();
    let compile_win = Command::new(yanxu)
        .current_dir(&out_dir)
        .args(["compile"])
        .arg(&pkg)
        .args([
            "--release",
            "--standalone",
            "--target=x86_64-pc-windows-msvc",
            "--runtime",
        ])
        .arg(&fake_pe_x64)
        .output()
        .unwrap();
    assert!(
        compile_win.status.success(),
        "{}",
        String::from_utf8_lossy(&compile_win.stderr)
    );
    let win_exe = out_dir.join("跨端示例.exe");
    assert!(win_exe.is_file(), "expected {}", win_exe.display());
    let embedded_win = yanxu::application::read_embedded(&win_exe)
        .unwrap()
        .unwrap();
    assert_eq!(embedded_win.target, "x86_64-pc-windows-msvc");

    // 3. 架构不匹配的运行时必须被拒绝（用 ARM64 PE 假装 x86_64）
    let fake_pe_arm64 = root.join("win-arm64-runtime.exe");
    fs::write(&fake_pe_arm64, minimal_pe_binary(0xaa64)).unwrap();
    let wrong_arch = Command::new(yanxu)
        .args(["compile"])
        .arg(&pkg)
        .args([
            "--standalone",
            "--target",
            "x86_64-pc-windows-msvc",
            "--runtime",
        ])
        .arg(&fake_pe_arm64)
        .args(["-o"])
        .arg(root.join("bad.exe"))
        .output()
        .unwrap();
    assert!(!wrong_arch.status.success());
    assert!(
        String::from_utf8_lossy(&wrong_arch.stderr).contains("格式或架构与目标"),
        "{}",
        String::from_utf8_lossy(&wrong_arch.stderr)
    );

    // 4. 自动发现 YANXU_RUNTIME_DIR/<target>/yanxu-runtime 缓存并交叉打包 macOS arm64
    let cache_dir = root.join("runtime-cache");
    let mac_runtime = cache_dir.join("aarch64-apple-darwin").join("yanxu-runtime");
    fs::create_dir_all(mac_runtime.parent().unwrap()).unwrap();
    fs::write(&mac_runtime, minimal_macho64_binary(0x0100_000c)).unwrap();
    let mac_out = root.join("cross-mac-arm64");
    let compile_mac = Command::new(yanxu)
        .env("YANXU_RUNTIME_DIR", &cache_dir)
        .args(["compile"])
        .arg(&pkg)
        .args(["--standalone", "--target", "aarch64-apple-darwin", "-o"])
        .arg(&mac_out)
        .output()
        .unwrap();
    assert!(
        compile_mac.status.success(),
        "{}",
        String::from_utf8_lossy(&compile_mac.stderr)
    );
    let embedded_mac = yanxu::application::read_embedded(&mac_out)
        .unwrap()
        .unwrap();
    assert_eq!(embedded_mac.target, "aarch64-apple-darwin");

    // 5. 二次覆盖写入同一输出路径（原子新 inode 重命名）保持合法，且拒绝二次嵌套打包已有 YXB 载荷的制品
    let compile_mac_again = Command::new(yanxu)
        .env("YANXU_RUNTIME_DIR", &cache_dir)
        .args(["compile"])
        .arg(&pkg)
        .args(["--standalone", "--target", "aarch64-apple-darwin", "-o"])
        .arg(&mac_out)
        .output()
        .unwrap();
    assert!(
        compile_mac_again.status.success(),
        "{}",
        String::from_utf8_lossy(&compile_mac_again.stderr)
    );
    assert!(
        yanxu::application::read_embedded(&mac_out)
            .unwrap()
            .is_some()
    );

    let double_embed = yanxu::application::write_standalone(&mac_out, &archive, root.join("dup"));
    assert!(double_embed.is_err());
    assert!(
        double_embed
            .unwrap_err()
            .to_string()
            .contains("已包含嵌入的 YXB 载荷")
    );

    // 6. 缺少目标运行时时给出明确提示
    let missing_rt = Command::new(yanxu)
        .env("YANXU_RUNTIME_DIR", root.join("empty-cache"))
        .env("HOME", root.join("empty-home"))
        .args(["compile"])
        .arg(&pkg)
        .args([
            "--standalone",
            "--target",
            "aarch64-unknown-linux-gnu",
            "-o",
        ])
        .arg(root.join("missing"))
        .output()
        .unwrap();
    assert!(!missing_rt.status.success());
    let stderr = String::from_utf8_lossy(&missing_rt.stderr);
    assert!(stderr.contains("--runtime"), "{stderr}");

    fs::remove_dir_all(root).ok();
}
