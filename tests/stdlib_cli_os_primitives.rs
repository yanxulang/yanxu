use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use yanxu::interpreter::Interpreter;
use yanxu::permissions::PermissionSet;
use yanxu::vm::Vm;

fn temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu_batch2_test_{name}_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_both_engines(source: &str, permissions: PermissionSet) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse");
    let type_result = yanxu::type_checker::check(&statements);
    assert!(
        type_result.is_ok(),
        "unexpected type errors: {type_result:?}"
    );

    let mut interpreter = Interpreter::silent_with_permissions(permissions.clone());
    interpreter.execute(&statements).expect("interpreter run");
    let interp_out = interpreter.output().to_vec();

    let chunk = yanxu::bytecode::compile(&statements).expect("compile");
    let mut vm = Vm::silent_with_permissions(permissions);
    vm.execute(&chunk).expect("vm run");
    let vm_out = vm.output().to_vec();

    assert_eq!(interp_out, vm_out, "interpreter vs VM output mismatch");
    vm_out
}

#[test]
fn text_number_binary_encodings_gzip_tar_and_regex_match_across_engines() {
    let source = r#"
引「标准:文字」为 文字；
引「标准:字节」为 字节；
引「标准:哈希」为 哈希；
引「标准:编码」为 编码；
引「标准:Base64」为 Base64；
引「标准:正则」为 正则；

// 文 <-> 数
言 文字.转数（「  -42.5  」）；
言 文字.从数（123）；
言 文字.从数（3.25）；

// 二进制 Base64 / Hex / SHA256（含非 UTF-8 字节 0x00, 0xFF, 0x80）
定 原始：字节串 为 字节.从数列（【0，128，255，10，65】）；
定 十六：文 为 编码.十六进制字节（原始）；
言 十六；
定 还原十六：字节串 为 编码.解十六进制字节（十六）；
言 哈希.恒时相等（原始，还原十六）；
言 哈希.SHA256字节（原始）；

定 标编：文 为 Base64.编码字节（原始）；
言 标编；
言 哈希.恒时相等（原始，Base64.解码字节（标编））；
定 网编：文 为 Base64.网址编码字节（原始）；
言 哈希.恒时相等（原始，Base64.解网址编码字节（网编））；

// Gzip 与 Tar 往返
定 压缩后：字节串 为 字节.Gzip压缩（原始）；
言 哈希.恒时相等（原始，字节.Gzip解压（压缩后））；

定 归档：字节串 为 字节.Tar打包（{「a/hello.txt」：字节.从文字（「你好」），「bin.dat」：原始}）；
定 解包：典<文，字节串> 为 字节.Tar解包（归档）；
言 字节.转文字（解包【「a/hello.txt」】）；
言 哈希.恒时相等（原始，解包【「bin.dat」】）；

// 正则 查找全部 与 捕获（含重复模式命中缓存）
定 全部：列<文> 为 正则.查找全部（「[0-9]+」，「a12b345c6」）；
言 文字.联结（全部，「,」）；
定 捕：列<文?>? 为 正则.捕获（「([a-z]+)-([0-9]+)(?:-([a-z]+))?」，「ver-42」）；
若 捕 不等于 空 则
    言 捕【0】；
    言 捕【1】；
    言 捕【2】；
    言 捕【3】；
终
言 正则.捕获（「[0-9]+」，「无数字」）；
"#;
    let out = run_both_engines(source, PermissionSet::sandboxed());
    assert_eq!(
        out,
        vec![
            "-42.5",
            "123",
            "3.25",
            "0080ff0a41",
            "真",
            "2048f8e5e8513a2fd00dbf362c1842c24d43edab88ae97a3bace4cb139f79441",
            "AID/CkE=",
            "真",
            "真",
            "真",
            "你好",
            "真",
            "12,345,6",
            "ver-42",
            "ver",
            "42",
            "空",
            "空",
        ]
    );
}

#[test]
fn file_rename_copy_temp_dir_and_chmod_work_and_enforce_sandbox() {
    let dir = temp_dir("file_ops");
    let allowed = dir.join("allowed");
    let forbidden = dir.join("forbidden");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&forbidden).unwrap();

    let allowed_str = allowed.to_string_lossy().replace('\\', "/");
    let forbidden_str = forbidden.to_string_lossy().replace('\\', "/");

    let source = format!(
        r#"
引「标准:文件」为 文件；
文件.写入（「{allowed_str}/src.txt」，「hello-world」）；
定 字节数：数 为 文件.复制（「{allowed_str}/src.txt」，「{allowed_str}/copied.txt」）；
言 字节数；
文件.重命名（「{allowed_str}/copied.txt」，「{allowed_str}/moved.txt」）；
言 文件.存在（「{allowed_str}/copied.txt」）；
言 文件.读取（「{allowed_str}/moved.txt」）；
文件.设权限（「{allowed_str}/moved.txt」，493）；
言 长度（文件.临时目录（）） 大于 0；
"#
    );

    let perms = PermissionSet::sandboxed().allow_file(&allowed);
    let statements = yanxu::parse(&source).unwrap();
    let mut interpreter = Interpreter::silent_with_permissions(perms.clone());
    interpreter.execute(&statements).expect("interpreter ops");
    assert_eq!(interpreter.output(), vec!["11", "假", "hello-world", "真"]);

    // Clean and re-run on VM
    let _ = fs::remove_file(allowed.join("moved.txt"));
    let _ = fs::remove_file(allowed.join("src.txt"));
    let chunk = yanxu::bytecode::compile(&statements).unwrap();
    let mut vm = Vm::silent_with_permissions(perms.clone());
    vm.execute(&chunk).expect("vm ops");
    assert_eq!(vm.output(), vec!["11", "假", "hello-world", "真"]);

    // Verify rename outside sandbox is blocked on both engines
    let escape_source = format!(
        r#"
引「标准:文件」为 文件；
文件.重命名（「{allowed_str}/moved.txt」，「{forbidden_str}/escaped.txt」）；
"#
    );
    let escape_stmts = yanxu::parse(&escape_source).unwrap();
    let err_i = Interpreter::silent_with_permissions(perms.clone())
        .execute(&escape_stmts)
        .unwrap_err();
    assert!(err_i.to_string().contains("权限"), "unexpected: {err_i}");

    let escape_chunk = yanxu::bytecode::compile(&escape_stmts).unwrap();
    let err_v = Vm::silent_with_permissions(perms)
        .execute(&escape_chunk)
        .unwrap_err();
    assert!(err_v.to_string().contains("权限"), "unexpected: {err_v}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn process_exit_stdio_tty_signals_and_run_with_stdin_work_across_cli_and_vm() {
    let dir = temp_dir("process_cli");
    let yanxu_bin = env!("CARGO_BIN_EXE_yanxu");

    // 1. Test 进程.退出(42) bypasses 试/救 and exits cleanly with status 42 and empty stderr
    let exit_script = dir.join("exit.yx");
    fs::write(
        &exit_script,
        r#"
引「标准:进程」为 进程；
进程.标准输出写（「无换行」）；
进程.标准错误写（「诊断输出」）；
进程.监听中断（）；
若 进程.已收中断（） 则
    进程.退出（99）；
终
试 则
    进程.退出（42）；
救 错 则
    进程.退出（1）；
终
"#,
    )
    .unwrap();

    for args in [
        vec![exit_script.to_str().unwrap()],
        vec!["vm", exit_script.to_str().unwrap()],
    ] {
        let out = Command::new(yanxu_bin)
            .args(&args)
            .output()
            .expect("run exit script");
        assert_eq!(
            out.status.code(),
            Some(42),
            "args={args:?} stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "无换行");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "诊断输出");
    }

    // 2. Test 进程.读取一行 & 进程.读取标准输入 & 进程.是否终端
    let stdin_script = dir.join("stdin.yx");
    fs::write(
        &stdin_script,
        r#"
引「标准:进程」为 进程；
定 第一行：文? 为 进程.读取一行（）；
定 其余：文 为 进程.读取标准输入（）；
言 第一行；
言 其余；
言 进程.是否终端（）；
"#,
    )
    .unwrap();

    for args in [
        vec![stdin_script.to_str().unwrap()],
        vec!["vm", stdin_script.to_str().unwrap()],
    ] {
        let mut child = Command::new(yanxu_bin)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stdin script");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all("line-1\r\nline-2\nline-3".as_bytes())
            .unwrap();
        let out = child.wait_with_output().expect("wait stdin script");
        assert!(
            out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "line-1\nline-2\nline-3\n假\n"
        );
    }

    // 3. Test 进程.执行带输入 spawning yanxu itself reading stdin
    let yanxu_escaped = yanxu_bin.replace('\\', "/");
    let stdin_script_escaped = stdin_script.to_string_lossy().replace('\\', "/");
    let child_runner_source = format!(
        r#"
引「标准:进程」为 进程；
定 结果：典<文，任意> 为 进程.执行带输入（「{yanxu_escaped}」，【「vm」，「{stdin_script_escaped}」】，空，「甲行\n乙行」，10000）；
言 结果【「成功」】；
言 结果【「标准输出」】；
"#
    );
    let out = run_both_engines(
        &child_runner_source,
        PermissionSet::sandboxed().allow_process(),
    );
    assert_eq!(out, vec!["真", "甲行\n乙行\n假\n"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tar_rejects_path_traversal() {
    let mut entries = std::collections::BTreeMap::new();
    entries.insert("../evil.txt".to_string(), b"bad".to_vec());
    let err = yanxu::stdlib::tar_pack(&entries).unwrap_err();
    assert!(err.contains("BYTES_ARCHIVE"), "unexpected err: {err}");
}
