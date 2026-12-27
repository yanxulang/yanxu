use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use yanxu::bytecode;
use yanxu::formatter;
use yanxu::lint;
use yanxu::semantic::SemanticIndex;
use yanxu::type_checker;
use yanxu::vm::Vm;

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

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu-m8-d3a-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn lambda_expressions_closures_and_bidirectional_inference() {
    let source = r#"
定 相加：法（整，整）：整 为 法（甲，乙）=> 甲 加 乙；
定 柯里 为 法（基：整）=> 法（偏：整）=> 基 加 偏；
定 立调：整 为 （法（甲：整）=> 甲 乘 3）（7）；

定 数列：列<整> 为 【1，2，3，4，5】；
定 翻倍：列<整> 为 排序（映射（数列，法（项）=> 项 乘 2））；
定 偶数：列<整> 为 排序（筛选（数列，法（项）=> 项 % 2 等于 0））；
定 总和：整 为 折叠（数列，0，法（累，项）=> 累 加 项）；
定 按长：列<文> 为 按排序（【「ccc」，「a」，「bb」】，法（文值）=> 长度（文值））；
定 （找到，首个） 为 寻找（数列，法（项）=> 项 大于 3）；

法 造计数器（初：整）：法（）：整 则
    令 计：整 为 初；
    归 法（）：整 则
        置 计 为 计 加 1；
        归 计；
    终；
终
定 计数 为 造计数器（10）；

定 异步加 为 异 法（甲：整）=> 甲 加 1；
定 块推 为 法（值：整）则
    若 值 大于 0 则
        归 值 乘 10；
    终
    归 0；
终；

言 相加（4，5）；
言 柯里（10）（32）；
言 立调；
言 翻倍；
言 偶数；
言 总和；
言 按长；
言 找到；
言 首个；
言 计数（）；
言 计数（）；
言 候 异步加（41）；
言 块推（3）；
言 块推（-1）；
"#;
    assert_eq!(
        run(source),
        vec![
            "9",
            "42",
            "21",
            "【2，4，6，8，10】",
            "【2，4】",
            "15",
            "【a，bb，ccc】",
            "真",
            "4",
            "11",
            "12",
            "42",
            "30",
            "0",
        ]
    );

    // Bidirectional inference catches invalid operations on inferred parameter type.
    let bad = r#"定 坏 为 映射（【「一」，「二」】，法（甲）=> 甲 整除 2）；"#;
    let stmts = yanxu::parse(bad).unwrap();
    let errs = type_checker::check(&stmts).unwrap_err();
    assert!(
        !errs.is_empty(),
        "expected static error for string floor-div"
    );
}

#[test]
fn explicit_string_interpolation_nesting_escaping_and_compat() {
    let source = r#"
定 名：文 为 「言序」；
定 计数：整 为 3；
定 表 为 {「键」：42}；
定 普通：文 为 「{不插值} {{保持原样}}」；
定 插值一：文 为 插「欢迎 {名}，共 {计数 乘 2} 项！」；
定 插值二：文 为 插「转义花括号：{{键={表【「键」】}}}」；
定 嵌套：文 为 插「外层[{插「内层={（法（甲：整）=> 甲 加 1）（9）}」}]」；
定 双引：文 为 插"ascii:{计数}"；
定 弯引：文 为 插“弯引:{名}”；
定 纯文：文 为 插「无占位」；
定 空插：文 为 插「」；
言 普通；
言 插值一；
言 插值二；
言 嵌套；
言 双引；
言 弯引；
言 纯文；
言 长度（空插）；
"#;
    assert_eq!(
        run(source),
        vec![
            "{不插值} {{保持原样}}",
            "欢迎 言序，共 6 项！",
            "转义花括号：{键=42}",
            "外层[内层=10]",
            "ascii:3",
            "弯引:言序",
            "无占位",
            "0",
        ]
    );

    // Lex/parse rejections for malformed interpolation.
    assert!(yanxu::parse("定 错 为 插「{}」；").is_err());
    assert!(yanxu::parse("定 错 为 插「单右括号 }」；").is_err());
    assert!(yanxu::parse("定 错 为 插「未闭合 {1」；").is_err());
    assert!(yanxu::parse("定 错 为 插「{1 2}」；").is_err());
}

#[test]
fn default_and_variadic_parameters_across_functions_methods_ctors_async_and_lambdas() {
    let source = r#"
法 连接（地址：文，端口：整 为 8080，超时：整 为 端口 加 1000，...选项：文）：文 则
    归 插「{地址}:{端口}@{超时}#{长度（选项）}」；
终

法 可空默认（名：文? 为 「默认」）：文 则
    若 名 是 文 则
        归 名；
    终
    归 「收到空」；
终

协 可记 则
    法 记（...项：文）：整；
终

类 配置 纳 可记 则
    公 域 摘要：文；
    法 初始化（名：文，重试：整 为 3，...标签：文）则
        置 此.摘要 为 插「{名}/{重试}/{长度（标签）}」；
    终
    公 法 记（...项：文）：整 则
        归 长度（项）；
    终
终

异 法 异步默认（基：整，增：整 为 10，...余：整）：整 则
    令 和：整 为 基 加 增；
    逐 项 于 余 则
        和 += 项；
    终
    归 和；
终

定 匿默 为 法（甲：整，乙：整 为 5，...余：整）：整 则
    归 甲 加 乙 加 长度（余）；
终；

定 兼回调：法（整）：整 为 法（甲：整，乙：整 为 100）=> 甲 加 乙；

定 配一 为 配置（「服务」）；
定 配二 为 配置（「服务」，5，「甲」，「乙」）；
定 记器：可记 为 配一；

言 连接（「local」）；
言 连接（「local」，9000）；
言 连接（「local」，9000，250）；
言 连接（「local」，9000，250，「tls」，「keepalive」）；
言 可空默认（）；
言 可空默认（空）；
言 可空默认（「自定义」）；
言 配一.摘要；
言 配二.摘要；
言 记器.记（）；
言 记器.记（「一」，「二」，「三」）；
言 候 异步默认（1）；
言 候 异步默认（1，2，3，4）；
言 匿默（10）；
言 匿默（10，20，1，2）；
言 兼回调（7）；
"#;
    assert_eq!(
        run(source),
        vec![
            "local:8080@9080#0",
            "local:9000@10000#0",
            "local:9000@250#0",
            "local:9000@250#2",
            "默认",
            "收到空",
            "自定义",
            "服务/3/0",
            "服务/5/2",
            "0",
            "3",
            "11",
            "10",
            "15",
            "32",
            "107",
        ]
    );

    // Parse & type rejections for invalid parameter layouts and calls.
    assert!(yanxu::parse("法 错（甲：整 为 1，乙：整）则 终").is_err());
    assert!(yanxu::parse("法 错（...甲：整，乙：整）则 终").is_err());
    assert!(yanxu::parse("法 错（...甲：整 为 1）则 终").is_err());
    assert!(yanxu::parse("协 错 则 法 记（甲：整 为 1）；终").is_err());

    let bad_variadic_arg =
        yanxu::parse("法 记（...项：整）：整 则 归 长度（项）；终 记（1，「错」）；").unwrap();
    assert!(type_checker::check(&bad_variadic_arg).is_err());

    let bad_min_arity =
        yanxu::parse("法 增（甲：整，乙：整 为 1）：整 则 归 甲 加 乙；终 增（）；").unwrap();
    assert!(type_checker::check(&bad_min_arity).is_err());

    let bad_forward_ref =
        yanxu::parse("法 错（甲：整 为 乙，乙：整 为 1）：整 则 归 甲；终").unwrap();
    assert!(type_checker::check(&bad_forward_ref).is_err());
}

#[test]
fn tuple_and_list_destructuring_static_runtime_and_error_catching() {
    let source = r#"
定 （甲：整，乙：文） 为 （10，「言」）；
定 （独，） 为 （99，）；
定 （首，_，末） 为 （1，2，3）；
令 （可甲，可乙） 为 （5，6）；
置 可甲 为 可甲 加 可乙；

定 【头，次，...余】 为 【10，20，30，40，50】；
定 【最前，...中间，最后】 为 【1，2，3，4】；
定 【仅首，..._】 为 【7，8，9】；
定 【】 为 【】；
定 （标签，【项一，...项余】） 为 （「嵌套」，【100，200，300】）；

// Runtime length mismatch on dynamic list is catchable via 试/救
法 给动态（）：任意 则 归 【1】；终
令 捕获：文 为 「未触发」；
试 则
    定 【一，二】 为 给动态（）；
    言 一；
救 误值 则
    置 捕获 为 误值.消息；
终

言 甲；
言 乙；
言 独；
言 首 加 末；
言 可甲；
言 头；
言 次；
言 余；
言 最前；
言 中间；
言 最后；
言 仅首；
言 插「{标签}:{项一}:{项余}」；
言 捕获；
"#;
    let out = run(source);
    assert_eq!(
        &out[..13],
        &[
            "10",
            "言",
            "99",
            "4",
            "11",
            "10",
            "20",
            "【30，40，50】",
            "1",
            "【2，3】",
            "4",
            "7",
            "嵌套:100:【200，300】",
        ]
    );
    assert!(out[13].contains("解构列须含 2 项"), "got: {}", out[13]);

    // Parse & static checks.
    assert!(yanxu::parse("定 （甲，甲） 为 （1，2）；").is_err());
    assert!(yanxu::parse("定 【...甲，...乙】 为 【1，2】；").is_err());
    assert!(yanxu::parse("定 （） 为 （1，2）；").is_err());

    let bad_tuple_len = yanxu::parse("定 （甲，乙） 为 （1，2，3）；").unwrap();
    assert!(type_checker::check(&bad_tuple_len).is_err());

    let bad_non_list = yanxu::parse("定 【甲，乙】 为 42；").unwrap();
    assert!(type_checker::check(&bad_non_list).is_err());

    let bad_const_mut = yanxu::parse("定 （甲，乙） 为 （1，2）；置 甲 为 3；").unwrap();
    assert!(type_checker::check(&bad_const_mut).is_err());
}

#[test]
fn formatter_yxb_binary_lint_and_semantic_roundtrip_for_m8_d3a() {
    let source = r#"// 现代语法综合测试
公 法 汇总（标题：文，基数：整 为 10，...数值：整）：文 则
    定 缩放：法（整）：整 为 法（项）=> 项 乘 2；
    定 总：整 为 折叠（映射（数值，缩放），基数，法（累，项）=> 累 加 项）；
    定 （首，_） 为 （标题，总）；
    定 【头，...余】 为 【总，基数，0】；
    归 插「{首}:{{头={头}，余长={长度（余）}}}」；
终
言 汇总（「演示」，5，1，2，3）；
"#;
    // 1. Formatter idempotency & comment preservation.
    let formatted_once = formatter::format_source(source).expect("format once");
    let formatted_twice = formatter::format_source(&formatted_once).expect("format twice");
    assert_eq!(formatted_once, formatted_twice);
    assert!(formatted_once.contains("// 现代语法综合测试"));

    // 2. Lint has zero false positives.
    let statements = yanxu::parse(&formatted_once).expect("reparse formatted");
    let warnings = lint::analyze(&statements);
    assert!(
        warnings.is_empty(),
        "unexpected lint warnings: {warnings:?}"
    );

    // 3. Semantic index builds cleanly and indexes destructured symbols & params.
    let index = SemanticIndex::build(&formatted_once, "m8_d3a.yx").expect("semantic index");
    let symbol_names: Vec<&str> = index.symbols().iter().map(|s| s.name.as_str()).collect();
    assert!(symbol_names.contains(&"汇总"));
    assert!(symbol_names.contains(&"首"));
    assert!(symbol_names.contains(&"头"));
    assert!(symbol_names.contains(&"余"));

    // 4. Compact YXB binary archive round-trip execution + cross-module export check.
    let root = temp_dir("yxb");
    fs::write(
        root.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"m8-d3a-yxb\"\n版本 = \"0.1.0\"\n入口 = \"src/主.yx\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/工具.yx"),
        r#"公 定 （版本名，默认端口） 为 （「v2」，8080）；
公 法 拼接（前缀：文，分隔：文 为 「-」，...段：文）：文 则
    令 结：文 为 前缀；
    逐 项 于 段 则
        置 结 为 插「{结}{分隔}{项}」；
    终
    归 结；
终
"#,
    )
    .unwrap();
    let app_main = format!(
        "引「工具.yx」取 版本名，默认端口，拼接；\n{formatted_once}\n言 插「{{版本名}}:{{默认端口}}|{{拼接（「根」)}}|{{拼接（「根」，「/」，「甲」，「乙」)}}」；\n"
    );
    fs::write(root.join("src/主.yx"), &app_main).unwrap();

    let archive = yanxu::application::compile_application(&root, "release").expect("compile YXB");
    let bytes = yanxu::application::serialize(&archive).expect("serialize YXB binary");
    let decoded = yanxu::application::deserialize(&bytes).expect("deserialize YXB binary");
    let mut vm = Vm::silent();
    vm.execute_application(&decoded).expect("run decoded YXB");
    assert_eq!(
        vm.output(),
        &[
            "演示:{头=17，余长=2}".to_string(),
            "v2:8080|根|根/甲/乙".to_string(),
        ]
    );
    fs::remove_dir_all(&root).ok();
}
