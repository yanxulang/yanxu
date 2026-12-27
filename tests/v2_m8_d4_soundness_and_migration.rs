use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use yanxu::bytecode;
use yanxu::diagnostic::classify_type_error;
use yanxu::type_checker;
use yanxu::vm::Vm;

fn yanxu_bin() -> &'static str {
    env!("CARGO_BIN_EXE_yanxu")
}

fn run(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).unwrap_or_else(|err| panic!("parse failed: {err}"));
    yanxu::resolver::resolve(&statements).unwrap_or_else(|err| panic!("resolve failed: {err}"));
    type_checker::check(&statements).unwrap_or_else(|errs| panic!("typecheck failed: {errs:?}"));
    let chunk =
        bytecode::compile(&statements).unwrap_or_else(|err| panic!("compile failed: {err}"));
    let mut vm = Vm::silent();
    vm.execute(&chunk)
        .unwrap_or_else(|err| panic!("vm failed: {err}"));
    vm.output().to_vec()
}

fn check_errs(source: &str) -> Vec<(String, &'static str)> {
    let statements = yanxu::parse(source).unwrap_or_else(|err| panic!("parse failed: {err}"));
    let errs = type_checker::check(&statements).expect_err("expected static typecheck errors");
    errs.into_iter()
        .map(|err| {
            let (code, _) = classify_type_error(&err);
            (err.message, code)
        })
        .collect()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu-m8-d4-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn mutable_container_invariance_rejects_unsound_aliasing_and_allows_fresh_literals() {
    // 1. Subclass list cannot alias superclass mutable list.
    let errs = check_errs(
        r#"
类 动物 则 公 域 名：文 为 「兽」；终
类 狗 承 动物 则 终
定 狗群：列<狗> 为 【狗（）】；
定 动物群：列<动物> 为 狗群；
"#,
    );
    assert!(
        errs.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 for 列<狗> -> 列<动物>, got: {errs:?}"
    );

    // 2. Mutable list of 整 cannot alias mutable list of 数 (otherwise pushing 浮 corrupts it).
    let errs = check_errs(
        r#"
定 整列：列<整> 为 【1，2】；
定 数列：列<数> 为 整列；
"#,
    );
    assert!(
        errs.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 for 列<整> -> 列<数>, got: {errs:?}"
    );

    // 3. Mutable list of 文 cannot alias mutable list of 文?.
    let errs = check_errs(
        r#"
定 文列：列<文> 为 【「甲」】；
定 可空列：列<文?> 为 文列；
"#,
    );
    assert!(
        errs.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 for 列<文> -> 列<文?>, got: {errs:?}"
    );

    // 4. Mutable map is invariant in both key and value positions.
    let errs_val = check_errs(
        r#"
类 动物 则 终
类 狗 承 动物 则 终
定 狗表：典<文，狗> 为 {「旺」：狗（）}；
定 动物表：典<文，动物> 为 狗表；
"#,
    );
    assert!(
        errs_val.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 for 典<文，狗> -> 典<文，动物>, got: {errs_val:?}"
    );

    let errs_key = check_errs(
        r#"
定 整表：典<整，文> 为 {1：「一」}；
定 数表：典<数，文> 为 整表；
"#,
    );
    assert!(
        errs_key.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 for 典<整，文> -> 典<数，文>, got: {errs_key:?}"
    );

    // 5. Mutating builtin returning alias (`追加`) still enforces invariance on existing list.
    let errs_push = check_errs(
        r#"
定 整列：列<整> 为 【1，2】；
定 数列：列<数> 为 追加（整列，3）；
"#,
    );
    assert!(
        errs_push.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 for 追加(整列, 3) -> 列<数>, got: {errs_push:?}"
    );

    // 6. Fresh container literals infer element/value target types cleanly under invariance.
    let ok_source = r#"
类 动物 则
    公 域 名：文 为 「兽」；
    公 法 叫（）：文 则 归 此.名；终
终
类 狗 承 动物 则
    法 初始化（）则 置 此.名 为 「狗」；终
终
类 猫 承 动物 则
    法 初始化（）则 置 此.名 为 「猫」；终
终

定 动物群：列<动物> 为 【狗（），猫（）】；
定 数列：列<数> 为 【1，2，3】；
定 表：典<文，动物> 为 {「甲」：狗（），「乙」：猫（）}；
追加（数列，4.5）；
言 动物群【0】.叫（）；
言 动物群【1】.叫（）；
言 长度（数列）；
言 表【「甲」】.叫（）；
"#;
    assert_eq!(run(ok_source), vec!["狗", "猫", "4", "狗"]);
}

#[test]
fn readonly_list_and_iterable_provide_covariant_readonly_views_and_reject_mutation() {
    let source = r#"
引「标准:统计」为 统计；

类 动物 则
    公 域 名：文 为 「兽」；
    公 法 叫（）：文 则 归 此.名；终
终
类 狗 承 动物 则
    法 初始化（名：文）则 置 此.名 为 名；终
终

法 首名（视图：只读列<动物>）：文 则
    定 切片：只读列<动物> 为 视图【0：1】；
    定 【头，...余】 为 视图；
    归 插「{头.叫（）}/{切片【0】.叫（）}/{长度（余）}」；
终

法 拼名（流：可遍<动物>）：文 则
    令 出：文 为 「」；
    逐 项 于 流 则
        置 出 为 插「{出}{项.叫（）};」；
    终
    归 出；
终

定 狗群：列<狗> 为 【狗（「大黄」），狗（「小白」）】；
定 视图：只读列<动物> 为 狗群；
定 整列：列<整> 为 【2，4，6】；

言 首名（狗群）；
言 首名（视图）；
言 拼名（狗群）；
言 拼名（视图）；
言 统计.平均（整列）；
言 狗群 是 只读列<动物>；
言 狗群 是 可遍<动物>；
言 视图 是 只读列；
"#;
    assert_eq!(
        run(source),
        vec![
            "大黄/大黄/1",
            "大黄/大黄/1",
            "大黄;小白;",
            "大黄;小白;",
            "4",
            "真",
            "真",
            "真",
        ]
    );

    // Reject index write on 只读列 with YXE403.
    let errs_set = check_errs(
        r#"
定 视图：只读列<整> 为 【1，2】；
置 视图【0】 为 9；
"#,
    );
    assert!(
        errs_set
            .iter()
            .any(|(msg, code)| *code == "YXE403" && msg.contains("只读列")),
        "expected YXE403 for index write on 只读列, got: {errs_set:?}"
    );

    // Reject compound index write on 只读列 with YXE403.
    let errs_cset = check_errs(
        r#"
定 视图：只读列<整> 为 【1，2】；
视图【0】 += 1；
"#,
    );
    assert!(
        errs_cset
            .iter()
            .any(|(msg, code)| *code == "YXE403" && msg.contains("只读列")),
        "expected YXE403 for compound index write on 只读列, got: {errs_cset:?}"
    );

    // Reject mutating builtins (`追加`, `弹出`) and widening back to mutable `列`.
    assert!(!check_errs("定 视图：只读列<整> 为 【1】；追加（视图，2）；").is_empty());
    assert!(!check_errs("定 视图：只读列<整> 为 【1】；弹出（视图）；").is_empty());
    assert!(!check_errs("定 视图：只读列<整> 为 【1】；定 变：列<整> 为 视图；").is_empty());
}

#[test]
fn bidirectional_inference_for_empty_nested_containers_lambdas_and_reassignments() {
    let source = r#"
类 动物 则 公 域 名：文 为 「兽」；终
类 狗 承 动物 则 法 初始化（）则 置 此.名 为 「狗」；终 终

令 名单：列<文> 为 【】；
追加（名单，「言序」）；
置 名单 为 【】；
追加（名单，「二点零」）；

令 索引：典<文，整> 为 {}；
置 索引【「甲」】 为 42；
置 索引 为 {}；
置 索引【「乙」】 为 99；

定 可空列：列<整>? 为 【】；
定 可空表：典<文，整>? 为 {}；
定 嵌套：列<列<动物>> 为 【【狗（）】，【】】；
定 变换集：列<法（整）：整> 为 【法（甲）=> 甲 加 1，法（乙）=> 乙 乘 2】；
定 组合：元<列<文>，法（整）：整> 为 （【】，法（项）=> 项 加 10）；
定 补后：列<数> 为 追加（【】，1）；

言 名单【0】；
言 索引【「乙」】；
言 长度（嵌套）；
言 变换集【0】（41）；
言 变换集【1】（21）；
言 组合【1】（32）；
言 补后【0】；
言 可空列 是 列；
言 可空表 是 典；
"#;
    assert_eq!(
        run(source),
        vec!["二点零", "99", "2", "42", "42", "42", "1", "真", "真"]
    );

    // Empty container retains inferred concrete type (does NOT degrade to 任意).
    let errs_list = check_errs(
        r#"
定 名单：列<文> 为 【】；
追加（名单，123）；
"#,
    );
    assert!(
        errs_list.iter().any(|(_, code)| *code == "YXE402"),
        "expected YXE402 when pushing 整 into inferred empty 列<文>, got: {errs_list:?}"
    );

    let errs_map = check_errs(
        r#"
定 表：典<文，整> 为 {}；
置 表【「键」】 为 「不是整」；
"#,
    );
    assert!(
        errs_map
            .iter()
            .any(|(msg, _)| msg.contains("应为 整，实为 文")),
        "expected type error when assigning 文 into inferred empty 典<文，整>, got: {errs_map:?}"
    );
}

#[test]
fn bare_container_annotations_rejected_while_runtime_type_tests_remain_valid() {
    for (bad, needle) in [
        ("定 表：列 为 【1】；", "yanxu 迁移"),
        ("定 典值：典 为 {「甲」：1}；", "yanxu 迁移"),
        ("法 函（入：列）：整 则 归 长度（入）；终", "裸容器类型“列”"),
        ("法 函（入：典）：整 则 归 长度（入）；终", "裸容器类型“典”"),
        ("定 错：只读列 为 【1】；", "只读列"),
        ("定 错：可遍 为 【1】；", "可遍"),
        ("定 错：列<整，文> 为 【1】；", "需要 1 个类型实参"),
        ("定 错：典<文> 为 {}；", "需要 2 个类型实参"),
    ] {
        let errs = check_errs(bad);
        assert!(
            errs.iter().any(|(msg, _)| msg.contains(needle)),
            "expected error containing {needle:?} for `{bad}`, got: {errs:?}"
        );
    }

    // Runtime tag checks & pattern narrowing with bare 列 / 典 remain 100% valid.
    let ok = r#"
法 判（值：任意）：文 则
    若 值 是 列 则
        归 「列值」；
    否则若 值 是 典 则
        归 「典值」；
    终
    归 匹 值 则
        案 _：列 => 「列」；
        案 _：典 => 「典」；
        案 _ => 「其他」；
    终；
终
言 判（【1，2】）；
言 判（{「甲」：1}）；
言 判（42）；
"#;
    assert_eq!(run(ok), vec!["列值", "典值", "其他"]);
}

#[test]
fn yanxu_migrate_cli_handles_project_directory_diff_json_write_and_idempotency() {
    let root = temp_dir("migrate-cli");
    let sub = root.join("子目录");
    let ignored = root.join("target");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&ignored).unwrap();

    // Ignored build directory should never be scanned or modified.
    let ignored_file = ignored.join("忽略.yx");
    fs::write(&ignored_file, "定 略：列 为 【1】；\n").unwrap();

    let main_file = root.join("主.yx");
    fs::write(
        &main_file,
        r#"// 顶层注释保留
引「标准:csv」为 表格；
引「标准:整64」为 整64；
引「标准:位运算」为 位运算；

定 姓名：列 为 【「子路」，「颜回」】；
令 分数：典 为 {「子路」：95，「颜回」：88}；
法 汇总（输入：列）：典 则
    归 {「数」：长度（输入）}；
终

若 分数【「子路」】 大于 90 则
    言 「优」；
否则
    若 分数【「子路」】 大于 60 则
        言 「良」；
    否则
        言 「中」；
    终
终

定 是列：理 为 姓名 是 列；
言 是列；
言 汇总（姓名）【「数」】；
"#,
    )
    .unwrap();

    let sub_file = sub.join("辅助.yx");
    fs::write(
        &sub_file,
        "公 定 空表：列 为 【】；\n公 定 配置：典 为 {}；\n",
    )
    .unwrap();

    // 1. `--检查` fails with exit code 1 when auto-fixable items exist.
    let check_before = Command::new(yanxu_bin())
        .args(["迁移", "--检查", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!check_before.status.success());

    // 2. `--差异` succeeds and prints human-readable unified diff.
    let diff_out = Command::new(yanxu_bin())
        .args(["迁移", "--差异", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(diff_out.status.success());
    let diff_stdout = String::from_utf8_lossy(&diff_out.stdout);
    assert!(diff_stdout.contains("YXD001"), "{diff_stdout}");
    assert!(diff_stdout.contains("YXM002"), "{diff_stdout}");
    assert!(diff_stdout.contains("YXM003"), "{diff_stdout}");
    assert!(diff_stdout.contains("YXM004"), "{diff_stdout}");
    assert!(diff_stdout.contains("YXM005"), "{diff_stdout}");
    assert!(diff_stdout.contains("+定 姓名：列<文>"), "{diff_stdout}");
    assert!(diff_stdout.contains("+否则若 分数"), "{diff_stdout}");

    // 3. `--检查 --json` returns structured JSON schema v2.
    let json_before = Command::new(yanxu_bin())
        .args(["迁移", "--检查", "--json", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!json_before.status.success());
    let parsed: serde_json::Value =
        serde_json::from_slice(&json_before.stdout).expect("valid migration json");
    assert_eq!(parsed["schema_version"], 2);
    assert_eq!(parsed["files_scanned"], 2);
    assert_eq!(parsed["files_changed"], 2);
    assert!(parsed["auto_fixable"].as_u64().unwrap() >= 7);
    assert_eq!(parsed["advisories"], 2);

    // 4. `--写` applies all auto-fixes cleanly.
    let write_out = Command::new(yanxu_bin())
        .args(["迁移", "--写", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        write_out.status.success(),
        "migrate --写 failed: {}",
        String::from_utf8_lossy(&write_out.stderr)
    );

    // Ignored target/ file was NOT touched.
    assert_eq!(
        fs::read_to_string(&ignored_file).unwrap(),
        "定 略：列 为 【1】；\n"
    );

    // 5. Re-running `--检查` after `--写` passes with exit code 0 (idempotent; advisories don't fail).
    let check_after = Command::new(yanxu_bin())
        .args(["迁移", "--检查", "--json", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        check_after.status.success(),
        "expected idempotent check pass: {}",
        String::from_utf8_lossy(&check_after.stdout)
    );
    let parsed_after: serde_json::Value =
        serde_json::from_slice(&check_after.stdout).expect("valid json after migrate");
    assert_eq!(parsed_after["files_changed"], 0);
    assert_eq!(parsed_after["auto_fixable"], 0);
    assert_eq!(parsed_after["advisories"], 2);

    // 6. Migrated files now pass strict V2 typecheck and execute cleanly!
    let check_cmd = Command::new(yanxu_bin())
        .args(["查", main_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        check_cmd.status.success(),
        "migrated file failed yanxu 查:\n{}\n{}",
        String::from_utf8_lossy(&check_cmd.stdout),
        String::from_utf8_lossy(&check_cmd.stderr)
    );
    let run_cmd = Command::new(yanxu_bin())
        .args([main_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(run_cmd.status.success());
    assert_eq!(String::from_utf8_lossy(&run_cmd.stdout).trim(), "优\n真\n2");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn yanxu_migrate_compat_15_and_for_loop_nested_map_regression() {
    let root = temp_dir("migrate-compat15");
    let file = root.join("库.yx");
    fs::write(
        &file,
        r#"定 数值：列 为 【1，2，3】；
定 嵌套配置：典 为 {「类型」：「据」，「属性」：{「名」：{「类型」：「文」，「最短」：1}，「龄」：{「最小」：0}}}；
令 动态表：典 为 {「状态」：200}；
置 动态表【「消息」】 为 「正常」；
逐 项：典 于 【{「键」：「甲」}】 则
    言 项【「键」】；
终
若 动态表【「状态」】 等于 200 则
    言 「成」；
否则
    若 动态表【「状态」】 等于 404 则
        言 「无」；
    终
终
"#,
    )
    .unwrap();

    let write_out = Command::new(yanxu_bin())
        .args(["迁移", "--兼容1.5", "--写", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        write_out.status.success(),
        "migrate --兼容1.5 --写 failed: {}",
        String::from_utf8_lossy(&write_out.stderr)
    );
    let content = fs::read_to_string(&file).unwrap();
    assert!(
        content.contains("定 数值：列<数> 为 【1，2，3】；"),
        "{content}"
    );
    assert!(
        content.contains("定 嵌套配置：典<文，任意> 为"),
        "{content}"
    );
    assert!(content.contains("令 动态表：典<文，任意> 为"), "{content}");
    assert!(content.contains("逐 项：典<文，任意> 于"), "{content}");
    assert!(
        !content.contains("否则若"),
        "compat-15 must preserve 否则/若: {content}"
    );

    // Passes strict V2 typecheck and executes cleanly.
    let check_cmd = Command::new(yanxu_bin())
        .args(["查", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        check_cmd.status.success(),
        "compat-15 migrated file failed yanxu 查:\n{}\n{}",
        String::from_utf8_lossy(&check_cmd.stdout),
        String::from_utf8_lossy(&check_cmd.stderr)
    );
    let run_cmd = Command::new(yanxu_bin())
        .args([file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(run_cmd.status.success());
    assert_eq!(String::from_utf8_lossy(&run_cmd.stdout).trim(), "甲\n成");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cross_module_readonly_list_summary_cache_v5_and_yxb_roundtrip() {
    let root = temp_dir("cross-readonly");
    let cache_dir = root.join("cache");
    let src_dir = root.join("src");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&src_dir).unwrap();

    fs::write(
        root.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"m8-d4-cross\"\n版本 = \"0.1.0\"\n入口 = \"src/主.yx\"\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("动物园.yx"),
        r#"公 类 动物 则
    公 域 名：文 为 「兽」；
    公 法 叫（）：文 则 归 此.名；终
终
公 类 狗 承 动物 则
    法 初始化（名：文）则 置 此.名 为 名；终
终
公 法 汇报（名单：只读列<动物>）：文 则
    归 插「共{长度（名单）}只:{名单【0】.叫（）}」；
终
公 法 计数（流：可遍<动物>）：整 则
    令 计：整 为 0；
    逐 _ 于 流 则 计 += 1；终
    归 计；
终
"#,
    )
    .unwrap();
    let main_path = src_dir.join("主.yx");
    fs::write(
        &main_path,
        r#"引「动物园.yx」取 狗，汇报，计数；
定 狗群：列<狗> 为 【狗（「阿黄」），狗（「来福」）】；
言 汇报（狗群）；
言 计数（狗群）；
"#,
    )
    .unwrap();

    // 1. Cold & warm cross-process check exercising summary_cache schema v5 for 只读列 & 可遍.
    for pass in ["cold", "warm"] {
        let out = Command::new(yanxu_bin())
            .args(["check", main_path.to_str().unwrap()])
            .env("YANXU_CACHE", &cache_dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{pass} check failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. YXB binary compile -> serialize -> deserialize -> execute round-trip.
    let archive = yanxu::application::compile_application(&root, "release").expect("compile YXB");
    let bytes = yanxu::application::serialize(&archive).expect("serialize YXB");
    let decoded = yanxu::application::deserialize(&bytes).expect("deserialize YXB");
    let mut vm = Vm::silent();
    vm.execute_application(&decoded)
        .expect("execute decoded YXB");
    assert_eq!(vm.output(), &["共2只:阿黄".to_string(), "2".to_string()]);

    let _ = fs::remove_dir_all(&root);
}
