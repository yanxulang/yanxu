use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use yanxu::bytecode;
use yanxu::docgen;
use yanxu::formatter;
use yanxu::lint;
use yanxu::lsp;
use yanxu::repl;
use yanxu::semantic::{SemanticIndex, SymbolKind};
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

fn check_err(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).unwrap_or_else(|err| panic!("parse failed: {err}"));
    if let Err(err) = yanxu::resolver::resolve(&statements) {
        return vec![err.to_string()];
    }
    let errs = type_checker::check(&statements).expect_err("expected typecheck error");
    errs.into_iter().map(|err| err.message).collect()
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu-m8-d3b-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn adt_enums_unit_payload_methods_async_equality_hash_and_type_tests() {
    let source = r#"
枚 颜色 则
    红；
    绿；
    蓝；
终

枚 形状 则
    点；
    圆（浮）；
    矩（宽：浮，高：浮）；

    私 法 倍率（）：浮 则
        归 1.0；
    终

    公 法 面积（）：浮 则
        归 匹 此 则
            案 .点 => 0.0；
            案 .圆（半径） => 3.0 乘 半径 乘 半径 乘 此.倍率（）；
            案 .矩（宽，高） => 宽 乘 高 乘 此.倍率（）；
        终；
    终

    公 异 法 异步摘要（前缀：文）：文 则
        归 插「{前缀}:{此.面积（）}」；
    终

    公 静 法 单位圆（）：形状 则
        归 形状.圆（1.0）；
    终
终

枚 包<甲> 则
    有（甲）；
    无；
终

定 色一：颜色 为 颜色.红；
定 色二：颜色 为 颜色.红；
定 色三：颜色 为 颜色.蓝；

定 表：典<颜色，文> 为 {颜色.红：「赤」，颜色.绿：「翠」}；
定 状表：典<形状，文> 为 {形状.点：「零」，形状.圆（2.0）：「圆二」}；

定 单位：形状 为 形状.单位圆（）；
定 矩形：形状 为 形状.矩（3.0，4.0）；

令 批量：列<包<整>> 为 【】；
逐 项 于 映射（【1，2，3】，包.有） 则
    追加（批量，项）；
终
定 首包：包<整> 为 批量【0】；

// Dynamic arity & type mismatch on enum variant constructor is catchable via 试/救
法 取动态构造（）：任意 则
    归 形状.圆；
终
令 错一：文 为 「无」；
试 则
    定 坏 为 取动态构造（）（1.0，2.0）；
    言 坏；
救 误值 则
    置 错一 为 误值.消息；
终
令 错二：文 为 「无」；
试 则
    定 坏 为 取动态构造（）（「不是浮」）；
    言 坏；
救 误值 则
    置 错二 为 误值.消息；
终

言 色一 == 色二；
言 色一 != 色三；
言 色一 是 颜色；
言 颜色 是 枚；
言 表【颜色.红】；
言 状表【形状.圆（2.0）】；
言 单位 == 形状.圆（1.0）；
言 单位 != 形状.圆（2.0）；
言 单位.面积（）；
言 矩形.面积（）；
言 候 矩形.异步摘要（「面积」）；
言 首包 == 包.有（1）；
言 长度（批量）；
言 错一 != 「无」；
言 错二 != 「无」；
"#;
    assert_eq!(
        run(source),
        vec![
            "真",
            "真",
            "真",
            "真",
            "赤",
            "圆二",
            "真",
            "真",
            "3",
            "12",
            "面积:12",
            "真",
            "3",
            "真",
            "真",
        ]
    );
}

#[test]
fn pattern_matching_statements_expressions_guards_nesting_and_loop_hygiene() {
    let source = r#"
枚 结果<值，误> 则
    成（值）；
    败（误）；
终

法 分类（项：结果<整，整>）：文 则
    归 匹 项 则
        案 结果.成（数） 若 数 大于 10 => 插「大:{数}」；
        案 .成（0） | .成（-1） => 「零或负一」；
        案 .成（-9223372036854775808） => 「最小整数」；
        案 成（数） 则
            定 翻：整 为 数 乘 2；
            插「普:{翻}」；
        终
        案 .败（码） => 插「败:{码}」；
    终；
终

法 合并或模式（项：结果<整，整>）：整 则
    归 匹 项 则
        案 .成（数） | .败（数） => 数 加 1；
    终；
终

法 动态分派（值：任意）：文 则
    令 出：文 为 「默认」；
    匹 值 则
        案 （0，0） => 置 出 为 「原点」；
        案 （单，） => 置 出 为 插「单:{单}」；
        案 （甲，（乙，丙）） => 置 出 为 插「嵌:{甲},{乙},{丙}」；
        案 【】 => 置 出 为 「空列」；
        案 【头，...中，尾】 => 置 出 为 插「列:{头}:{长度（中）}:{尾}」；
        案 文值：文 => 置 出 为 插「文:{长度（文值）}」；
        案 _：整 => 置 出 为 「整型」；
        案 1.5 => 置 出 为 「一点五」；
        案 真 => 置 出 为 「真值」；
        案 空 => 置 出 为 「空值」；
        案 _ 则
            置 出 为 「兜底」；
        终
    终
    归 出；
终

法 循环控制（数列：列<整>）：整 则
    令 总：整 为 0；
    逐 项 于 数列 则
        匹 项 则
            案 0 => 继续；
            案 99 => 跳出；
            案 -7 => 归 -700；
            案 值 则
                总 += 值；
            终
        终
    终
    归 总；
终

// Runtime [MATCH_EXHAUSTED] tested below via unchecked VM execution

言 分类（结果.成（20））；
言 分类（结果.成（0））；
言 分类（结果.成（-1））；
言 分类（结果.成（-9223372036854775807 减 1））；
言 分类（结果.成（5））；
言 分类（结果.败（404））；
言 合并或模式（结果.成（9））；
言 合并或模式（结果.败（19））；
言 动态分派（（0，0））；
言 动态分派（（88，））；
言 动态分派（（1，（2，3）））；
言 动态分派（【】）；
言 动态分派（【10，20，30，40】）；
言 动态分派（「言序语言」）；
言 动态分派（7）；
言 动态分派（1.5）；
言 动态分派（真）；
言 动态分派（空）；
言 动态分派（假）；
言 循环控制（【1，0，2，3，99，50】）；
言 循环控制（【1，-7，2】）；
"#;
    let out = run(source);
    assert_eq!(
        out,
        vec![
            "大:20",
            "零或负一",
            "零或负一",
            "最小整数",
            "普:10",
            "败:404",
            "10",
            "20",
            "原点",
            "单:88",
            "嵌:1,2,3",
            "空列",
            "列:10:2:40",
            "文:4",
            "整型",
            "一点五",
            "真值",
            "空值",
            "兜底",
            "6",
            "-700",
        ]
    );

    // Defense-in-depth: static typecheck rejects non-exhaustive expression match on 任意,
    // and direct bytecode execution raises a catchable [MATCH_EXHAUSTED] runtime error.
    let dynamic_exhausted = r#"
法 必炸（值：任意）：整 则
    归 匹 值 则
        案 1 => 10；
    终；
终
令 穷尽报错：文 为 「未触发」；
试 则
    言 必炸（2）；
救 误值 则
    置 穷尽报错 为 误值.消息；
终
言 穷尽报错；
"#;
    let errs = check_err(dynamic_exhausted);
    assert!(
        errs.iter().any(|m| m.contains("未穷尽")),
        "expected static non-exhaustive error on 任意, got: {errs:?}"
    );
    let stmts = yanxu::parse(dynamic_exhausted).expect("parse dynamic_exhausted");
    let chunk = bytecode::compile(&stmts).expect("compile dynamic_exhausted");
    let mut vm = Vm::silent();
    vm.execute(&chunk).expect("execute dynamic_exhausted");
    assert_eq!(vm.output().len(), 1);
    assert!(
        vm.output()[0].contains("MATCH_EXHAUSTED"),
        "expected MATCH_EXHAUSTED error, got: {}",
        vm.output()[0]
    );
}

#[test]
fn pattern_matching_static_exhaustiveness_and_validation_rejections() {
    // 1. Missing enum variant in expression match.
    let errs = check_err(
        r#"
枚 色 则 红；绿；蓝；终
法 名（项：色）：文 则
    归 匹 项 则
        案 .红 => 「红」；
        案 .绿 => 「绿」；
    终；
终
"#,
    );
    assert!(
        errs.iter().any(|m| m.contains("蓝")),
        "expected missing variant 蓝, got: {errs:?}"
    );

    // 2. Guarded arm does NOT satisfy exhaustiveness.
    let errs = check_err(
        r#"
枚 色 则 红；蓝；终
法 名（项：色，标：理）：文 则
    归 匹 项 则
        案 .红 => 「红」；
        案 .蓝 若 标 => 「蓝」；
    终；
终
"#,
    );
    assert!(
        errs.iter().any(|m| m.contains("蓝")),
        "guarded arm must not satisfy exhaustiveness: {errs:?}"
    );

    // 3. Missing boolean branch (`假`).
    let errs = check_err(
        r#"
法 判（标：理）：整 则
    归 匹 标 则
        案 真 => 1；
    终；
终
"#,
    );
    assert!(
        errs.iter().any(|m| m.contains("假")),
        "expected missing 假 branch, got: {errs:?}"
    );

    // 4. Non-exhaustive union / nullable match.
    let errs = check_err(
        r#"
法 拆（值：整?）：整 则
    归 匹 值 则
        案 数：整 => 数；
    终；
终
"#,
    );
    assert!(
        !errs.is_empty(),
        "expected non-exhaustive nullable error, got none"
    );

    // 5. Or-pattern binding mismatch rejected by parser.
    assert!(
        yanxu::parse(
            r#"
枚 选<甲> 则 有（甲）；无；终
法 错（项：选<整>）：整 则
    归 匹 项 则
        案 .有（甲） | .无 => 1；
    终；
终
"#,
        )
        .is_err()
    );

    assert!(
        yanxu::parse(
            r#"
枚 选<甲> 则 有（甲）；无；终
法 错（项：选<整>）：整 则
    归 匹 项 则
        案 .有（甲） | .有（乙） => 1；
    终；
终
"#,
        )
        .is_err()
    );

    // 6. Duplicate binding in tuple pattern rejected.
    assert!(
        yanxu::parse(
            r#"
法 错（项：（整，整））：整 则
    归 匹 项 则
        案 （甲，甲） => 甲；
    终；
终
"#,
        )
        .is_err()
    );

    // 7. Private enum method rejected externally.
    let errs = check_err(
        r#"
枚 秘 则
    项；
    私 法 隐藏（）：整 则 归 1；终
终
定 坏 为 秘.项.隐藏（）；
"#,
    );
    assert!(
        errs.iter()
            .any(|m| m.contains("私有") || m.contains("隐藏")),
        "expected private enum method error, got: {errs:?}"
    );

    // 8. Unknown variant & wrong arity rejected.
    let errs_unknown = check_err(
        r#"
枚 色 则 红；终
定 坏 为 色.紫；
"#,
    );
    assert!(!errs_unknown.is_empty());

    let errs_arity = check_err(
        r#"
枚 选<甲> 则 有（甲）；无；终
定 坏 为 选.有（1，2）；
"#,
    );
    assert!(!errs_arity.is_empty());
}

#[test]
fn user_defined_generics_functions_classes_enums_protocols_and_bounds() {
    let source = r#"
协 可名 则
    法 名称（）：文；
终

协 可标 则
    法 标记（）：整；
终

协 容器<甲> 则
    法 取出（）：甲；
终

法 恒等<甲>（项：甲）：甲 则
    归 项；
终

法 交换<甲，乙>（甲值：甲，乙值：乙）：元<乙，甲> 则
    归 （乙值，甲值）；
终

法 变换<甲，乙>（项：甲，函：法（甲）：乙）：乙 则
    归 函（项）；
终

法 展示<甲：可名 + 可标>（项：甲）：文 则
    归 插「{项.名称（）}#{项.标记（）}」；
终

类 盒<甲> 纳 容器<甲> 则
    公 域 值：甲；
    法 初始化（值：甲）则
        置 此.值 为 值；
    终
    公 法 取出（）：甲 则
        归 此.值；
    终
    公 法 映射<乙>（函：法（甲）：乙）：盒<乙> 则
        归 盒<乙>（函（此.值））；
    终
终

类 标签盒<甲> 承 盒<甲> 纳 可名，可标 则
    公 域 标名：文；
    公 域 编号：整；
    法 初始化（值：甲，标名：文，编号：整）则
        父.初始化（值）；
        置 此.标名 为 标名；
        置 此.编号 为 编号；
    终
    公 法 名称（）：文 则
        归 此.标名；
    终
    公 法 标记（）：整 则
        归 此.编号；
    终
终

枚 结果<值，误> 则
    成（值）；
    败（误）；
    公 法 映射<新值>（函：法（值）：新值）：结果<新值，误> 则
        归 匹 此 则
            案 .成（项） => 结果.成（函（项））；
            案 .败（错） => 结果.败（错）；
        终；
    终
终

法 拆盒<甲>（盒值：盒<甲>）：甲 则
    归 盒值.取出（）；
终

定 数一：整 为 恒等（42）；
定 数二：整 为 恒等<整>（99）；
定 整数恒等：法（整）：整 为 恒等；
定 （文值，整值） 为 交换（7，「七」）；
定 变后：文 为 变换（21，法（数）=> 插「双倍={数 乘 2}」）；
定 比较真：理 为 数一 < 数二；

定 整数盒：盒<整> 为 盒<整>（10）；
定 容器口：容器<整> 为 整数盒；
定 文本盒：盒<文> 为 整数盒.映射（法（数）=> 插「盒:{数}」）；

定 带标：标签盒<整> 为 标签盒<整>（5，「主盒」，101）；
定 显式结果：结果<整，文> 为 结果<整，文>.成（6）；
定 映射结果：结果<文，文> 为 显式结果.映射（法（数）=> 插「成:{数 乘 7}」）；
定 拆结果：文 为 匹 映射结果 则
    案 .成（文项） => 文项；
    案 .败（错项） => 错项；
终；

言 数一；
言 数二；
言 整数恒等（77）；
言 拆盒（整数盒）；
言 插「{文值}:{整值}」；
言 变后；
言 比较真；
言 容器口.取出（）；
言 文本盒.取出（）；
言 展示（带标）；
言 展示<标签盒<整>>（带标）；
言 拆结果；
"#;
    assert_eq!(
        run(source),
        vec![
            "42",
            "99",
            "77",
            "10",
            "七:7",
            "双倍=42",
            "真",
            "10",
            "盒:10",
            "主盒#101",
            "主盒#101",
            "成:42",
        ]
    );

    // Static rejection: protocol bound violation.
    let errs_bound = check_err(
        r#"
协 可名 则 法 名称（）：文；终
法 展示<甲：可名>（项：甲）：文 则 归 项.名称（）；终
定 坏 为 展示（123）；
"#,
    );
    assert!(
        errs_bound
            .iter()
            .any(|m| m.contains("可名") || m.contains("约束")),
        "expected protocol bound failure, got: {errs_bound:?}"
    );

    // Static rejection: rigid type parameter cannot be treated as concrete `整`.
    let errs_rigid = check_err(
        r#"
法 坏加<甲>（项：甲）：甲 则
    归 项 加 1；
终
"#,
    );
    assert!(
        !errs_rigid.is_empty(),
        "expected rigid type parameter error"
    );

    // Static rejection: generic type arity mismatch.
    let errs_arity = check_err(
        r#"
类 盒<甲> 则 公 域 值：甲；法 初始化（值：甲）则 置 此.值 为 值；终 终
定 坏：盒<整，文> 为 盒<整>（1）；
"#,
    );
    assert!(!errs_arity.is_empty(), "expected generic type arity error");
}

#[test]
fn cross_module_generics_enums_summary_cache_and_yxb_binary_roundtrip() {
    let root = temp_dir("cross-module");
    let cache_dir = root.join("cache");
    let src_dir = root.join("src");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&src_dir).unwrap();

    fs::write(
        root.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"m8-d3b-cross\"\n版本 = \"0.1.0\"\n入口 = \"src/主.yx\"\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("代数.yx"),
        r#"公 协 可名 则
    法 名称（）：文；
终

公 枚 结果<值，误> 则
    成（值）；
    败（误）；
    公 法 解包或（备选：值）：值 则
        归 匹 此 则
            案 .成（项） => 项；
            案 .败（_） => 备选；
        终；
    终
终

公 类 词条<甲> 纳 可名 则
    公 域 键：文；
    公 域 值：甲；
    法 初始化（键：文，值：甲）则
        置 此.键 为 键；
        置 此.值 为 值；
    终
    公 法 名称（）：文 则
        归 此.键；
    终
终

公 法 展示<甲：可名>（项：甲）：文 则
    归 插「<{项.名称（）}>」；
终
"#,
    )
    .unwrap();
    let main_path = src_dir.join("主.yx");
    fs::write(
        &main_path,
        r#"引「代数.yx」为 代数；
引「代数.yx」取 结果，词条，展示；

定 甲：代数.结果<整，文> 为 代数.结果<整，文>.成（7）；
定 乙：结果<整，文> 为 结果.败（「缺省」）；
定 条：词条<整> 为 词条<整>（「核心」，99）；

定 文本：文 为 匹 甲 则
    案 代数.结果.成（数） => 插「跨模:{数}」；
    案 代数.结果.败（错） => 错；
终；

言 文本；
言 乙.解包或（-1）；
言 展示（条）；
言 条 是 词条；
言 甲 是 代数.结果；
"#,
    )
    .unwrap();

    // 1. Cold & warm `yanxu check` verifying summary_cache schema v4 round-trip.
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

    // 2. Compact YXB binary archive compile -> serialize -> deserialize -> execute.
    let archive = yanxu::application::compile_application(&root, "release").expect("compile YXB");
    let bytes = yanxu::application::serialize(&archive).expect("serialize YXB");
    let decoded = yanxu::application::deserialize(&bytes).expect("deserialize YXB");
    let mut vm = Vm::silent();
    vm.execute_application(&decoded)
        .expect("execute decoded YXB");
    assert_eq!(
        vm.output(),
        &[
            "跨模:7".to_string(),
            "-1".to_string(),
            "<核心>".to_string(),
            "真".to_string(),
            "真".to_string(),
        ]
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn toolchain_formatter_lint_semantic_docgen_lsp_and_repl_for_m8_d3b() {
    let source = r#"// D3b 工具链端到端测试
公 协 可名 则
    法 名称（）：文；
终

公 枚 状态<值> 则
    就绪（值）；
    空闲；

    公 法 描述（）：文 则
        归 匹 此 则
            案 .就绪（项） => 插「就绪:{项}」；
            案 .空闲 => 「空闲」；
        终；
    终
终

公 法 标示<甲：可名>（项：甲）：文 则
    归 项.名称（）；
终

定 初态：状态<整> 为 状态<整>.就绪（42）；
匹 初态 则
    案 .就绪（数） 若 数 大于 0 => 言 插「正:{数}」；
    案 _ => 言 「非正」；
终
"#;

    // 1. Formatter idempotency & comment preservation.
    let formatted_once = formatter::format_source(source).expect("format once");
    let formatted_twice = formatter::format_source(&formatted_once).expect("format twice");
    assert_eq!(formatted_once, formatted_twice);
    assert!(formatted_once.contains("// D3b 工具链端到端测试"));
    assert!(formatted_once.contains("公 枚 状态<值> 则"));
    assert!(formatted_once.contains("状态<整>.就绪（42）"));

    // 2. Lint has zero false positives.
    let stmts = yanxu::parse(&formatted_once).expect("reparse formatted");
    let warnings = lint::analyze(&stmts);
    assert!(
        warnings.is_empty(),
        "unexpected lint warnings: {warnings:?}"
    );

    // 3. Semantic index captures Enum and EnumVariant symbols.
    let index = SemanticIndex::build(&formatted_once, "d3b.yx").expect("semantic index");
    assert!(
        index
            .symbols()
            .iter()
            .any(|sym| sym.name == "状态" && sym.kind == SymbolKind::Enum)
    );
    assert!(
        index
            .symbols()
            .iter()
            .any(|sym| sym.name == "就绪" && sym.kind == SymbolKind::EnumVariant)
    );
    assert!(
        index
            .symbols()
            .iter()
            .any(|sym| sym.name == "空闲" && sym.kind == SymbolKind::EnumVariant)
    );

    // 4. Docgen renders generic enum & generic function in Markdown and JSON manifest.
    let md = docgen::markdown("示例", &stmts);
    assert!(md.contains("状态"), "docgen markdown missing enum: {md}");
    assert!(md.contains("就绪"), "docgen markdown missing variant: {md}");
    assert!(
        md.contains("标示"),
        "docgen markdown missing generic fn: {md}"
    );
    let manifest = docgen::api_manifest("示例", &stmts);
    let manifest_json = manifest.to_string();
    assert!(
        manifest_json.contains("状态") && manifest_json.contains("就绪"),
        "docgen manifest missing enum metadata: {manifest_json}"
    );

    // 5. LSP diagnostics: 0 on valid code, non-empty on non-exhaustive match.
    assert!(
        lsp::diagnostics(&formatted_once, "d3b.yx").is_empty(),
        "expected 0 LSP diagnostics on valid D3b code"
    );
    let bad_match = "枚 二 则 甲；乙；终\n定 值 为 匹 二.甲 则 案 .甲 => 1；终；\n";
    let diags = lsp::diagnostics(bad_match, "bad.yx");
    assert!(
        !diags.is_empty(),
        "expected LSP diagnostic for non-exhaustive match"
    );

    // 6. REPL multi-line detection & keyword completions.
    assert!(repl::needs_more_input("枚 颜色 则\n    红；"));
    assert!(!repl::needs_more_input("枚 颜色 则\n    红；\n终"));
    assert!(repl::needs_more_input("匹 值 则\n    案 1 => 言 1；"));
    assert!(!repl::needs_more_input("匹 值 则\n    案 1 => 言 1；\n终"));
    assert!(repl::completions("枚", &[]).contains(&"枚".to_string()));
    assert!(repl::completions("匹", &[]).contains(&"匹".to_string()));
    assert!(repl::completions("案", &[]).contains(&"案".to_string()));
}
