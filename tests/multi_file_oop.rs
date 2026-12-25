use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use yanxu::bytecode;
use yanxu::docgen;
use yanxu::formatter;
use yanxu::interpreter::Interpreter;
use yanxu::resolver;
use yanxu::type_checker;
use yanxu::vm::Vm;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "yanxu-multi-file-oop-{label}-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(root: &Path, relative: &str, content: &str) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, content).unwrap();
    path
}

fn run_tree_and_vm(entry: &Path) -> (Vec<String>, Vec<String>) {
    let source = fs::read_to_string(entry).unwrap();
    let statements = yanxu::parse_named(&source, entry.display().to_string()).unwrap();
    let directory = entry.parent().unwrap();

    let mut interpreter = Interpreter::silent();
    interpreter
        .execute_in_directory(&statements, directory)
        .unwrap();

    let chunk = bytecode::compile(&statements).unwrap();
    let mut vm = Vm::silent();
    vm.execute_in_directory(&chunk, directory).unwrap();

    (interpreter.take_output(), vm.take_output())
}

#[test]
fn parses_formats_and_keeps_qu_contextual() {
    let source = r#"
引「控件/按钮.yx」取 按钮，复选框 作 勾选框；
公 引「控件/基类.yx」取 控件；
类 容器 则
    法 取（值：数）：数 则
        定 取：数 为 值 加 1；
        归 取；
    终
终
"#;
    let statements = yanxu::parse(source).unwrap();
    resolver::resolve(&statements).unwrap();

    let (path, members) = statements[0].import_members().expect("named import");
    assert_eq!(path, "控件/按钮.yx");
    assert_eq!(members.len(), 2);
    assert_eq!(members[0].name, "按钮");
    assert_eq!(members[0].alias, "按钮");
    assert_eq!(members[1].name, "复选框");
    assert_eq!(members[1].alias, "勾选框");
    assert!(!statements[0].public);
    assert!(statements[1].public);

    let formatted = formatter::format(&statements);
    assert!(formatted.contains("引「控件/按钮.yx」取 按钮，复选框 为 勾选框；"));
    assert!(formatted.contains("公 引「控件/基类.yx」取 控件；"));
    let reparsed = yanxu::parse(&formatted).unwrap();
    assert_eq!(formatter::format(&reparsed), formatted);

    // Non-top-level public member import is rejected.
    let nested = yanxu::parse("法 主（）则 公 引「a.yx」取 甲； 终");
    assert!(nested.is_err());

    // Duplicate local alias in member imports is rejected by resolver.
    assert!(yanxu::parse("引「a.yx」取 甲，乙 为 甲；").is_err());
}

#[test]
fn multi_file_oop_flat_facade_custom_and_inherited_initializers_match_all_engines() {
    let root = temp_dir("facade-parity");
    write_file(
        &root,
        "言序.toml",
        "[包]\n格式=2\n名称='界面演示'\n版本='0.1.0'\n言序='>=1.2.0'\n入口='src/应用.yx'\n[导出]\n默认='src/控件/索引.yx'\n",
    );
    write_file(
        &root,
        "src/控件/协议.yx",
        r#"
公 协 可渲染 则
    法 渲染（）：文；
终
"#,
    );
    write_file(
        &root,
        "src/控件/基类.yx",
        r#"
引「协议.yx」取 可渲染；

类 内部辅助 则
    公 法 秘（）：文 则
        归 「私」；
    终
终

公 类 控件 纳 可渲染 则
    公 域 标识：文 为 「」；

    法 初始化（标识：文）则
        置 此.标识 为 标识；
    终

    公 法 渲染（）：文 则
        归 「控件:」 加 此.标识；
    终
终
"#,
    );
    write_file(
        &root,
        "src/控件/按钮.yx",
        r#"
引「基类.yx」取 控件；

公 类 按钮 承 控件 则
    公 域 文案：文 为 「」；

    法 初始化（标识：文，文案：文）则
        父.初始化（标识）；
        置 此.文案 为 文案；
    终

    公 法 渲染（）：文 则
        归 父.渲染（） 加 「/按钮:」 加 此.文案；
    终
终
"#,
    );
    write_file(
        &root,
        "src/控件/图标按钮.yx",
        r#"
引「按钮.yx」取 按钮；

公 类 图标按钮 承 按钮 则
    公 法 渲染（）：文 则
        归 「图标+」 加 父.渲染（）；
    终
终
"#,
    );
    write_file(
        &root,
        "src/控件/索引.yx",
        r#"
/// 界面控件统一扁平导出入口
公 引「协议.yx」取 可渲染；
公 引「基类.yx」取 控件；
公 引「按钮.yx」取 按钮 为 经典按钮；
公 引「图标按钮.yx」取 图标按钮；
"#,
    );
    let entry = write_file(
        &root,
        "src/应用.yx",
        r#"
引「控件/索引.yx」为 界面；
引「控件/索引.yx」取 控件，经典按钮，图标按钮，可渲染；

定 普通按钮：界面.控件 为 界面.经典按钮（「ok」，「确定」）；
定 带图标：控件 为 图标按钮（「save」，「保存」）；
定 列表：列<可渲染> 为 【普通按钮，带图标】；

言 列表【0】.渲染（）；
言 列表【1】.渲染（）；
言 带图标 是 界面.控件；
言 带图标 是 控件；
言 带图标 是 界面.经典按钮；
言 带图标 是 经典按钮；
言 带图标 是 界面.可渲染；
言 带图标 是 可渲染；
言 界面.经典按钮 等于 经典按钮；
"#,
    );

    let expected = vec![
        "控件:ok/按钮:确定".to_owned(),
        "图标+控件:save/按钮:保存".to_owned(),
        "真".to_owned(),
        "真".to_owned(),
        "真".to_owned(),
        "真".to_owned(),
        "真".to_owned(),
        "真".to_owned(),
        "真".to_owned(),
    ];

    // 1. Static type checker (cold + warm incremental summary cache)
    let source = fs::read_to_string(&entry).unwrap();
    let statements = yanxu::parse_named(&source, entry.display().to_string()).unwrap();
    type_checker::check_in_directory(&statements, entry.parent().unwrap())
        .unwrap_or_else(|errors| panic!("cold check failed: {errors:#?}"));
    type_checker::check_in_directory(&statements, entry.parent().unwrap())
        .unwrap_or_else(|errors| panic!("warm check failed: {errors:#?}"));

    // 2. Unified diagnostic & lint pipeline
    let report = yanxu::diagnostic::check_path(&entry).unwrap();
    assert!(
        report.diagnostics.is_empty(),
        "expected zero diagnostics/warnings, got: {:#?}",
        report.diagnostics
    );

    // 3. Tree interpreter & Bytecode VM parity
    let (tree, vm) = run_tree_and_vm(&entry);
    assert_eq!(tree, expected);
    assert_eq!(vm, expected);

    // 4. Docgen Markdown + JSON API manifest on the flat facade
    let facade = root.join("src/控件/索引.yx");
    let facade_source = fs::read_to_string(&facade).unwrap();
    let facade_stmts = yanxu::parse_named(&facade_source, facade.display().to_string()).unwrap();
    let md =
        docgen::markdown_in_directory("索引", &facade_stmts, facade.parent().unwrap()).unwrap();
    assert!(
        md.contains("## 类 `经典按钮`"),
        "markdown missing inlined alias class:\n{md}"
    );
    assert!(
        md.contains("### 法 `渲染`"),
        "markdown missing inlined class methods:\n{md}"
    );
    assert!(
        md.contains("`图标按钮`"),
        "markdown missing re-export:\n{md}"
    );
    assert!(md.contains("公 引「按钮.yx」取 按钮 为 经典按钮；"));

    let manifest =
        docgen::api_manifest_in_directory("索引", &facade_stmts, facade.parent().unwrap()).unwrap();
    let decls = manifest["declarations"].as_array().unwrap();
    assert_eq!(decls.len(), 4);
    let classic = decls
        .iter()
        .find(|d| d["name"] == "经典按钮")
        .expect("classic button re-export in manifest");
    assert_eq!(classic["kind"], "class");
    assert_eq!(classic["declaration_kind"], "class");
    assert_eq!(classic["reexported"], true);
    assert_eq!(classic["source_name"], "按钮");
    assert!(
        classic["methods"]
            .as_array()
            .is_some_and(|methods| methods.iter().any(|m| m["name"] == "渲染")),
        "re-exported class missing methods in manifest: {classic}"
    );
    assert!(classic["type_id"].is_object());
    assert_ne!(classic["original_module"], classic["owner_module"]);

    // 5. Source-independent YXB binary compilation & execution
    let runtime = env!("CARGO_BIN_EXE_yanxu");
    let archive = root.join("界面演示.yxb");
    let compile = Command::new(runtime)
        .args(["compile", root.to_str().unwrap(), "-o"])
        .arg(&archive)
        .arg("--release")
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "yxb compile failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    fs::remove_dir_all(root.join("src")).unwrap();
    let run = Command::new(runtime)
        .args(["run", archive.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "yxb run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let yxb_lines: Vec<String> = String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(yxb_lines, expected);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_private_member_imports_and_bad_constructor_or_override_signatures() {
    let root = temp_dir("negatives");
    write_file(
        &root,
        "基类.yx",
        r#"
类 内部类 则
    公 域 值：数 为 1；
终

公 类 基类 则
    公 域 名：文 为 「」；

    法 初始化（名：文）则
        置 此.名 为 名；
    终

    公 法 问候（对象：文）：文 则
        归 此.名 加 对象；
    终
终

公 类 继承构 承 基类 则
    公 法 标识（）：文 则
        归 此.名；
    终
终

公 类 扩构 承 基类 则
    公 域 码：数 为 0；

    法 初始化（名：文，码：数）则
        父.初始化（名）；
        置 此.码 为 码；
    终
终
"#,
    );

    // 1. Importing non-public member fails across type checker, tree interpreter, and VM.
    let bad_private = write_file(
        &root,
        "私导.yx",
        "引「基类.yx」取 内部类；\n言 内部类（）；\n",
    );
    let priv_src = fs::read_to_string(&bad_private).unwrap();
    let priv_stmts = yanxu::parse_named(&priv_src, bad_private.display().to_string()).unwrap();
    assert!(type_checker::check_in_directory(&priv_stmts, &root).is_err());

    let mut interpreter = Interpreter::silent();
    assert!(
        interpreter
            .execute_in_directory(&priv_stmts, &root)
            .is_err()
    );

    let chunk = bytecode::compile(&priv_stmts).unwrap();
    let mut vm = Vm::silent();
    assert!(vm.execute_in_directory(&chunk, &root).is_err());

    // 2. Inherited constructor rejects wrong arity (expects 1 arg from 基类.初始化).
    let bad_inherited = write_file(
        &root,
        "错继承构.yx",
        "引「基类.yx」取 继承构；\n定 实 为 继承构（）；\n",
    );
    let src = fs::read_to_string(&bad_inherited).unwrap();
    let stmts = yanxu::parse_named(&src, bad_inherited.display().to_string()).unwrap();
    assert!(type_checker::check_in_directory(&stmts, &root).is_err());

    // 3. Subclass with custom constructor rejects parent's old arity (expects 2 args).
    let bad_custom = write_file(
        &root,
        "错扩构.yx",
        "引「基类.yx」取 扩构；\n定 实 为 扩构（「只有一参」）；\n",
    );
    let src = fs::read_to_string(&bad_custom).unwrap();
    let stmts = yanxu::parse_named(&src, bad_custom.display().to_string()).unwrap();
    assert!(type_checker::check_in_directory(&stmts, &root).is_err());

    // 4. Overriding a non-initializer method with mismatched signature is STILL rejected.
    let bad_override = write_file(
        &root,
        "错覆写.yx",
        r#"
引「基类.yx」取 基类；

类 坏子 承 基类 则
    公 法 问候（对象：数）：文 则
        归 「坏」；
    终
终
"#,
    );
    let src = fs::read_to_string(&bad_override).unwrap();
    let stmts = yanxu::parse_named(&src, bad_override.display().to_string()).unwrap();
    let errors = type_checker::check_in_directory(&stmts, &root).unwrap_err();
    assert!(
        errors.iter().any(|e| e.message.contains("覆写法“问候”")),
        "expected override error, got: {errors:#?}"
    );

    // 5. Namespace import still forbids bare class name without explicit 取.
    let bad_bare = write_file(
        &root,
        "禁裸写.yx",
        "引「基类.yx」为 基础；\n定 实：基类 为 基础.基类（「甲」）；\n",
    );
    let src = fs::read_to_string(&bad_bare).unwrap();
    let stmts = yanxu::parse_named(&src, bad_bare.display().to_string()).unwrap();
    let errors = type_checker::check_in_directory(&stmts, &root).unwrap_err();
    assert!(
        errors.iter().any(|e| e.message.contains("不可裸写")),
        "expected bare imported type error, got: {errors:#?}"
    );

    let _ = fs::remove_dir_all(&root);
}
