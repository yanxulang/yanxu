use std::fs;
use std::path::PathBuf;
use std::process::Command;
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
        "yanxu_cli_runtime_test_{name}_{}_{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn sort_by_and_text_primitives_match_between_interpreter_and_vm() {
    let source = r#"
引「标准:文字」为 文字；

定 项目列 为 【
    {「名」：「乙」，「置顶」：假，「序」：2}，
    {「名」：「甲」，「置顶」：真，「序」：5}，
    {「名」：「丙」，「置顶」：假，「序」：1}
】；

法 取键（项） 则
    令 顶键 为 1；
    若 项【「置顶」】 则
        置 顶键 为 0；
    终
    归 （顶键，项【「序」】）；
终

定 已排 为 按排序（项目列，取键）；

逐 项 于 已排 则
    言 项【「名」】；
终

言 文字.包含（「言序静态博客」，「静态」）；
言 文字.包含（「言序静态博客」，「动态」）；
言 文字.查找（「言序静态博客」，「静态」）；
言 文字.查找（「言序静态博客」，「不存在」）；
言 文字.比较（「abc」，「abd」）；
言 文字.比较（「言序」，「言序」）；
言 文字.比较（「z」，「a」）；
"#;
    let statements = yanxu::parse(source).expect("parse");
    let mut interpreter = Interpreter::new();
    interpreter.execute(&statements).expect("interpreter run");

    let chunk = yanxu::bytecode::compile(&statements).expect("compile");
    let mut vm = Vm::new();
    vm.execute(&chunk).expect("vm run");

    let expected = vec!["甲", "丙", "乙", "真", "假", "2", "空", "-1", "0", "1"];
    assert_eq!(interpreter.output(), expected);
    assert_eq!(vm.output(), expected);
}

#[test]
fn file_snapshot_and_detect_changes_work_and_enforce_permissions() {
    let dir = temp_dir("watch");
    let watched = dir.join("content");
    let outside = dir.join("secret");
    fs::create_dir_all(&watched).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(watched.join("a.md"), "hello").unwrap();
    fs::write(outside.join("x.txt"), "top-secret").unwrap();

    let watched_str = watched.to_string_lossy().replace('\\', "/");
    let outside_str = outside.to_string_lossy().replace('\\', "/");

    let source = format!(
        r#"
引「标准:文件」为 文件；
定 初始 为 文件.快照（【「{watched_str}」】）；
言 长度（键列（初始））；
定 无变 为 文件.检测变更（【「{watched_str}」】，初始）；
言 无变【「变化」】；
文件.写入（「{watched_str}/b.md」，「world」）；
定 新增变 为 文件.检测变更（【「{watched_str}」】，初始）；
言 新增变【「变化」】；
言 长度（新增变【「新增」】）；
文件.删除（「{watched_str}/a.md」，假）；
定 删除变 为 文件.检测变更（【「{watched_str}」】，新增变【「快照」】）；
言 删除变【「变化」】；
言 长度（删除变【「删除」】）；
"#
    );

    // Run in interpreter with restricted file root
    let statements = yanxu::parse(&source).unwrap();
    let perms = PermissionSet::sandboxed().allow_file(&watched);
    let mut interpreter = Interpreter::with_permissions(perms.clone());
    interpreter.execute(&statements).expect("interpreter watch");
    assert_eq!(interpreter.output(), vec!["1", "假", "真", "1", "真", "1"]);

    // Recreate initial state and run in VM with identical permissions
    fs::write(watched.join("a.md"), "hello").unwrap();
    let _ = fs::remove_file(watched.join("b.md"));
    let chunk = yanxu::bytecode::compile(&statements).unwrap();
    let mut vm = Vm::with_permissions(perms.clone());
    vm.execute(&chunk).expect("vm watch");
    assert_eq!(vm.output(), vec!["1", "假", "真", "1", "真", "1"]);

    // Verify sandbox blocks watching paths outside allowed file roots
    let blocked_source = format!(
        r#"
引「标准:文件」为 文件；
文件.快照（【「{outside_str}」】）；
"#
    );
    let blocked_stmts = yanxu::parse(&blocked_source).unwrap();
    let mut blocked_interp = Interpreter::with_permissions(perms.clone());
    let err = blocked_interp.execute(&blocked_stmts).unwrap_err();
    assert!(err.to_string().contains("权限"), "unexpected err: {err}");

    let blocked_chunk = yanxu::bytecode::compile(&blocked_stmts).unwrap();
    let mut blocked_vm = Vm::with_permissions(perms);
    let vm_err = blocked_vm.execute(&blocked_chunk).unwrap_err();
    assert!(
        vm_err.to_string().contains("权限"),
        "unexpected vm err: {vm_err}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn permission_allow_all_files_intersects_strictly_and_blocks_other_capabilities() {
    let dir = temp_dir("perm_all_files");
    let sub = dir.join("sub");
    fs::create_dir_all(&sub).unwrap();

    let all_files = PermissionSet::sandboxed().allow_all_files();
    assert!(all_files.all_files_allowed());
    assert!(all_files.check_file(&dir).is_ok());
    assert!(all_files.check_file(&sub).is_ok());
    assert!(all_files.check_network("https://example.com").is_err());
    assert!(all_files.check_process().is_err());

    let narrow = PermissionSet::sandboxed().allow_file(&sub);
    let narrowed_a = all_files.intersect(&narrow);
    assert!(!narrowed_a.all_files_allowed());
    assert!(narrowed_a.check_file(&sub).is_ok());
    assert!(narrowed_a.check_file(&dir).is_err());

    let narrowed_b = narrow.intersect(&all_files);
    assert!(!narrowed_b.all_files_allowed());
    assert!(narrowed_b.check_file(&sub).is_ok());
    assert!(narrowed_b.check_file(&dir).is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn manifest_max_steps_and_wildcard_files_work_in_standalone_runtime() {
    let dir = temp_dir("standalone_app");
    let app_dir = dir.join("app");
    let outside_dir = dir.join("outside_workspace");
    fs::create_dir_all(app_dir.join("src")).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    fs::write(
        app_dir.join("言序.toml"),
        r#"[包]
格式 = 2
名称 = "budget-cli"
版本 = "0.1.0"
言序 = ">=1.2.1"
入口 = "src/主.yx"

[依赖]

[权限]
文件 = ["*"]
网络 = []
进程 = false

[构建]
目标 = "字节码"
最大步数 = 0
"#,
    )
    .unwrap();

    // Loop well beyond the default 1,000,000 VM step limit and write to a caller-supplied path outside cwd.
    fs::write(
        app_dir.join("src/主.yx"),
        r#"
引「标准:环境」为 环境；
引「标准:文件」为 文件；
令 计：数 为 0；
当 （计 小于 220000） 则
    置 计 为 （计 加 1）；
终
定 参数列：列<文> 为 环境.参数（）；
若 （长度（参数列） 大于 0） 则
    文件.写入（参数列【0】，「ok-from-standalone」）；
终
言 计；
"#,
    )
    .unwrap();

    let yanxu_bin = env!("CARGO_BIN_EXE_yanxu");
    let runtime_bin = env!("CARGO_BIN_EXE_yanxu-runtime");
    let out_bin = dir.join(format!("budget-cli{}", std::env::consts::EXE_SUFFIX));

    let compile = Command::new(yanxu_bin)
        .args([
            "compile",
            app_dir.to_str().unwrap(),
            "--release",
            "--standalone",
            "--runtime",
            runtime_bin,
            "-o",
            out_bin.to_str().unwrap(),
        ])
        .output()
        .expect("compile standalone");
    assert!(
        compile.status.success(),
        "compile failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );

    let target_file = outside_dir.join("result.txt");
    let run = Command::new(&out_bin)
        .arg(target_file.to_str().unwrap())
        .current_dir(&app_dir)
        .output()
        .expect("run standalone binary");
    assert!(
        run.status.success(),
        "standalone binary failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "220000");
    assert_eq!(
        fs::read_to_string(&target_file).unwrap(),
        "ok-from-standalone"
    );

    let _ = fs::remove_dir_all(&dir);
}
