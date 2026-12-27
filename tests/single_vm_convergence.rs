use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu_single_vm_{name}_{}_{}",
        std::process::id(),
        unique
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_file_package_debug_test_and_engine_override_converge_on_vm() {
    let root = temp_dir("cli");
    let script = root.join("主.yx");
    fs::write(
        &script,
        r#"引「标准:环境」为 环境；
令 环 为 【1】；
追加（环，环）；
言 环；
定 参 为 环境.参数（）；
若 长度（参） 大于 0 则
    言 参【0】；
终
"#,
    )
    .unwrap();

    let yanxu = env!("CARGO_BIN_EXE_yanxu");

    // 1. 默认 `yanxu <file>` 走字节码 VM（并正确透传 `--` 后参数）
    let run_vm_default = Command::new(yanxu)
        .arg(&script)
        .args(["--", "甲"])
        .output()
        .unwrap();
    assert!(
        run_vm_default.status.success(),
        "{}",
        String::from_utf8_lossy(&run_vm_default.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_vm_default.stdout),
        "【1，【<循环引用>】】\n甲\n"
    );

    // 2. `--engine interpreter` 与 `YANXU_ENGINE=interpreter` 回退同样可用
    let run_interp_flag = Command::new(yanxu)
        .args(["--engine", "interpreter"])
        .arg(&script)
        .args(["--", "乙"])
        .output()
        .unwrap();
    assert!(
        run_interp_flag.status.success(),
        "{}",
        String::from_utf8_lossy(&run_interp_flag.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_interp_flag.stdout),
        "【1，【<循环引用>】】\n乙\n"
    );

    let run_interp_env = Command::new(yanxu)
        .env("YANXU_ENGINE", "解释器")
        .arg(&script)
        .args(["--", "丙"])
        .output()
        .unwrap();
    assert!(
        run_interp_env.status.success(),
        "{}",
        String::from_utf8_lossy(&run_interp_env.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_interp_env.stdout),
        "【1，【<循环引用>】】\n丙\n"
    );

    // 3. 非法引擎名必须被拒绝
    let bad_engine = Command::new(yanxu)
        .args(["--engine=invalid"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(!bad_engine.status.success());
    assert!(
        String::from_utf8_lossy(&bad_engine.stderr).contains("不支持的执行引擎"),
        "{}",
        String::from_utf8_lossy(&bad_engine.stderr)
    );

    // 4. `yanxu debug <file>` 默认走字节码 VM 并输出踪迹
    let debug_script = root.join("追踪.yx");
    fs::write(
        &debug_script,
        "法 算（数甲：数）：数 则\n    归 数甲 加 1；\n终\n言 算（41）；\n",
    )
    .unwrap();
    let debug_out = Command::new(yanxu)
        .args(["debug"])
        .arg(&debug_script)
        .output()
        .unwrap();
    assert!(
        debug_out.status.success(),
        "{}",
        String::from_utf8_lossy(&debug_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&debug_out.stdout), "42\n");
    let debug_stderr = String::from_utf8_lossy(&debug_out.stderr);
    assert!(debug_stderr.contains("—— 执行踪迹 ——"), "{debug_stderr}");
    assert!(debug_stderr.contains("法“算” @ "), "{debug_stderr}");

    // 5. `yanxu package run` 默认走字节码 VM 并遵守清单权限与参数
    let pkg = root.join("示例包");
    fs::create_dir_all(&pkg).unwrap();
    fs::write(
        pkg.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"vm_pkg\"\n版本 = \"0.1.0\"\n入口 = \"入口.yx\"\n\n[依赖]\n\n[权限]\n文件 = []\n网络 = []\n环境 = []\n进程 = false\n",
    )
    .unwrap();
    fs::write(
        pkg.join("入口.yx"),
        "引「标准:环境」为 环境；\n言 长度（环境.参数（））；\n",
    )
    .unwrap();
    let pkg_out = Command::new(yanxu)
        .args(["package", "run"])
        .arg(&pkg)
        .args(["--", "一", "二"])
        .output()
        .unwrap();
    assert!(
        pkg_out.status.success(),
        "{}",
        String::from_utf8_lossy(&pkg_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&pkg_out.stdout), "2\n");

    // 6. `yanxu test` 运行在字节码 VM 上
    let tests_dir = root.join("specs");
    fs::create_dir_all(&tests_dir).unwrap();
    fs::write(
        tests_dir.join("快槽.yx"),
        "# 期：55\n法 求和（限：数）：数 则\n    令 和 为 0；\n    令 计 为 1；\n    当 计 小于等于 限 则\n        试 则\n            置 和 为 和 加 计；\n        救 误 则\n        终\n        置 计 为 计 加 1；\n    终\n    归 和；\n终\n言 求和（10）；\n",
    )
    .unwrap();
    let test_out = Command::new(yanxu)
        .args(["test"])
        .arg(&tests_dir)
        .output()
        .unwrap();
    assert!(
        test_out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&test_out.stdout),
        String::from_utf8_lossy(&test_out.stderr)
    );

    fs::remove_dir_all(root).ok();
}

#[test]
fn repl_runs_on_vm_with_persistent_globals_load_and_clear() {
    let root = temp_dir("repl");
    let helper = root.join("载入.yx");
    fs::write(&helper, "定 外部值 为 100；\n").unwrap();

    let yanxu = env!("CARGO_BIN_EXE_yanxu");
    let mut child = Command::new(yanxu)
        .env("HOME", &root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "令 甲 为 20；").unwrap();
        writeln!(stdin, "甲 加 22；").unwrap();
        writeln!(stdin, ":载 {}", helper.display()).unwrap();
        writeln!(stdin, "外部值 加 甲；").unwrap();
        writeln!(stdin, ":清").unwrap();
        writeln!(stdin, "甲；").unwrap();
        writeln!(stdin, ":退").unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("⇒ 42"), "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("⇒ 120"), "stdout={stdout}\nstderr={stderr}");
    assert!(
        stdout.contains("上下文已清。"),
        "stdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stderr.contains("VM 运行有误") && stderr.contains("未曾定义“甲”"),
        "cleared REPL should run on VM and forget 甲; stderr={stderr}"
    );

    fs::remove_dir_all(root).ok();
}
