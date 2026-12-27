use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use yanxu::application;
use yanxu::vm::Vm;

fn check_source(source: &str) -> Result<(), String> {
    let statements = yanxu::parse_named(source, "<文句>").map_err(|e| e.to_string())?;
    yanxu::resolver::resolve(&statements).map_err(|e| e.to_string())?;
    yanxu::type_checker::check(&statements).map_err(|errs| {
        errs.into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    Ok(())
}

fn run_capture(source: &str) -> Result<Vec<String>, String> {
    let statements = yanxu::parse_named(source, "<文句>").map_err(|e| e.to_string())?;
    let chunk = yanxu::bytecode::compile(&statements).map_err(|e| e.to_string())?;
    let mut vm = Vm::silent();
    vm.execute(&chunk).map_err(|e| e.to_string())?;
    Ok(vm.output().to_vec())
}

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn lossless_int64_arithmetic_floor_div_bitwise_and_overflow_codes() {
    let source = r#"
// 超过 2^53 的无损 64 位整数运算
定 界：整 为 9007199254740992；
定 加一：整 为 界 加 1；
定 极巨：整 为 9223372036854775807；
定 极小：整 为 -9223372036854775808；
定 十六极小：整 为 -0x8000_0000_0000_0000；

言 加一；
言 加一 不等于 界；
言 极小 等于 十六极小；
言 9007199254740995 整除 2；
言 9007199254740995 % 2；
言 5 整除 2；
言 -5 整除 2；
言 5 除 2；

// 原生 64 位位运算与移位（不再受 32 位截断）
定 高位：整 为 1 << 60；
言 高位；
言 高位 >>> 60；
言 (-1) >>> 1 等于 极巨；
言 ~0；

// 六类整数溢出均抛出稳定错误码 INT_OVERFLOW
令 错码列：列<文> 为 【】；
试 则 定 溢：整 为 极巨 加 1；言 溢； 救 错 则 追加（错码列，错.代码）；终
试 则 定 溢：整 为 极小 减 1；言 溢； 救 错 则 追加（错码列，错.代码）；终
试 则 定 溢：整 为 极巨 乘 2；言 溢； 救 错 则 追加（错码列，错.代码）；终
试 则 定 溢：整 为 -极小；言 溢； 救 错 则 追加（错码列，错.代码）；终
试 则 定 溢：整 为 极小 整除 -1；言 溢； 救 错 则 追加（错码列，错.代码）；终
试 则 定 溢：整 为 极小 % -1；言 溢； 救 错 则 追加（错码列，错.代码）；终
言 长度（错码列）；
逐 码 于 错码列 则
    言 码；
终
"#;
    check_source(source).expect("int64 arithmetic should check");
    let out = run_capture(source).expect("int64 arithmetic should run");
    assert_eq!(
        out,
        vec![
            "9007199254740993",
            "真",
            "真",
            "4503599627370497",
            "1",
            "2",
            "-2",
            "2.5",
            "1152921504606846976",
            "1",
            "真",
            "-1",
            "6",
            "INT_OVERFLOW",
            "INT_OVERFLOW",
            "INT_OVERFLOW",
            "INT_OVERFLOW",
            "INT_OVERFLOW",
            "INT_OVERFLOW",
        ]
    );

    // 除零与非法大十六进制字面量校验
    assert!(
        run_capture("言 10 整除 0；")
            .unwrap_err()
            .contains("不可除以零")
    );
    assert!(yanxu::lexer::scan_named("定 越：整 为 0xFFFF_FFFF_FFFF_FFFF；", "越.yx").is_err());
}

#[test]
fn dual_numeric_types_narrowing_and_strict_assignment_rules() {
    let source = r#"
引「标准:文字」为 文字库；

法 判数（值：数）：文 则
    若 值 是 整 则
        // 此处收窄为 整，可直接参与 整除 与 位运算
        定 商：整 为 值 整除 2；
        归 「整:」 加 文字库.从数（商）；
    否则
        // 数 = 整|浮，排除 整 后自动收窄为 浮
        定 浮值：浮 为 值；
        归 「浮:」 加 文字库.从数（浮值）；
    终
终

法 判浮（值：数）：文 则
    若 值 是 浮 则
        归 「浮」；
    否则
        定 整值：整 为 值；
        归 「整:」 加 文字库.从数（整值 加 1）；
    终
终

定 数一：数 为 42；
定 数二：数 为 3.5；
定 混和：浮 为 1 加 0.5；
定 长：整 为 长度（【1，2，3】）；
言 类型（42）；
言 类型（3.5）；
言 类型（长）；
言 42 是 整；
言 42 是 浮；
言 42 是 数；
言 3.5 是 浮；
言 3.5 是 数；
言 判数（数一）；
言 判数（数二）；
言 判浮（9007199254740992）；
言 判浮（1.25）；
言 混和；

// 整数范围迭代器支持接近 i64::MAX 的区间且不溢出
令 尾列：列<整> 为 【】；
逐 项 于 范围（9223372036854775805，9223372036854775807） 则
    若 项 是 整 则
        追加（尾列，项）；
    终
终
言 长度（尾列）；
言 尾列【0】；
言 尾列【1】；
"#;
    check_source(source).expect("dual numeric types should check");
    let out = run_capture(source).expect("dual numeric types should run");
    assert_eq!(
        out,
        vec![
            "整",
            "浮",
            "整",
            "真",
            "假",
            "真",
            "真",
            "真",
            "整:21",
            "浮:3.5",
            "整:9007199254740993",
            "浮",
            "1.5",
            "2",
            "9223372036854775805",
            "9223372036854775806",
        ]
    );

    // 严格类型防线：浮不可静默转整，整不可静默转浮，纯浮不可参与整除或位运算，整不可用 /=
    for bad in [
        "定 甲：整 为 3.14；",
        "定 乙：浮 为 42；",
        "定 丙：数 为 1；定 丁：整 为 丙；",
        "定 丙：数 为 1.0；定 丁：浮 为 丙；",
        "定 误：整 为 5 除 2；",
        "令 计：整 为 10；计 /= 2；",
        "令 计：整 为 10；计 += 0.5；",
        "言 1.5 整除 2；",
        "言 1.5 & 1；",
        "言 ~1.5；",
    ] {
        assert!(
            check_source(bad).is_err(),
            "expected static type error for `{bad}`"
        );
    }
}

#[test]
fn exact_cross_numeric_comparison_sorting_and_bijective_map_keys() {
    let source = r#"
定 大整：整 为 9007199254740993；
定 邻浮：浮 为 9007199254740992.0；
定 极巨：整 为 9223372036854775807；
定 超界浮：浮 为 9223372036854775808.0；

// 精确跨类型比较，永不因强转 f64 产生假相等
言 42 等于 42.0；
言 0 等于 -0.0；
言 大整 等于 邻浮；
言 大整 大于 邻浮；
言 邻浮 小于 大整；
言 极巨 小于 超界浮；
言 超界浮 大于 极巨；

// 跨过 HASH_THRESHOLD(16) 后字典键保持精确双射
令 典表：典<数，文> 为 {}；
逐 序 于 范围（0，20） 则
    置 典表【序】 为 「初」；
终
置 典表【42】 为 「四十二」；
置 典表【42.0】 为 「同键更新」；
置 典表【9007199254740992】 为 「偶」；
置 典表【9007199254740993】 为 「奇」；
言 典表【42】；
言 典表【42.0】；
言 典表【9007199254740992】；
言 典表【9007199254740993】；

// 混合 整/浮 排序按真实数值大小
定 排后：列<数> 为 排序（【3，1.5，2，-9007199254740993，-9007199254740992.0】）；
言 排后【0】；
言 排后【1】；
言 排后【2】；
言 排后【3】；
言 排后【4】；
"#;
    check_source(source).expect("cross-numeric comparison should check");
    let out = run_capture(source).expect("cross-numeric comparison should run");
    assert_eq!(
        out,
        vec![
            "真",
            "真",
            "假",
            "真",
            "真",
            "真",
            "真",
            "同键更新",
            "同键更新",
            "偶",
            "奇",
            "-9007199254740993",
            "-9007199254740992",
            "1.5",
            "2",
            "3",
        ]
    );
}

#[test]
fn explicit_conversions_lossless_json_stdlib_formatter_and_yxb_archive() {
    let source = r#"
引「标准:JSON」为 JSON；
引「标准:文字」为 文字库；
引「标准:整64」为 整64；

// 转整 与 转浮
定 甲：整 为 转整（3.9）；
定 乙：整 为 转整（-3.9）；
定 丙：整 为 转整（「9007199254740993」）；
定 丁：整 为 转整（「-9223372036854775808」）；
定 戊：整 为 转整（「0x1_0000_0000」）；
定 己：整 为 转整（真）；
定 庚：浮 为 转浮（42）；
定 辛：浮 为 转浮（「3.25」）；

言 甲；
言 乙；
言 丙；
言 丁；
言 戊；
言 己；
言 类型（庚）；
言 庚 等于 42.0；
言 辛；

// 转换错误码
试 则 言 转整（1e30）； 救 错 则 言 错.代码；终
试 则 言 转整（「非数」）； 救 错 则 言 错.代码；终

// JSON 64 位整数无损往返（不再变成 .0 或截断）
定 载荷：典<文，任意> 为 JSON.解析（「{"id":9007199254740993,"min":-9223372036854775808,"ratio":1.5}」）；
言 类型（载荷【「id」】）；
言 载荷【「id」】；
言 载荷【「min」】；
言 类型（载荷【「ratio」】）；
言 JSON.序列化（【9007199254740993，1.5，0】）；

// 文字.从数 / 文字.转数 / 整64.从数 无损直通 64 位整数
言 文字库.从数（9007199254740993）；
言 类型（文字库.转数（「9007199254740993」））；
言 整64.从数（9007199254740993）；
"#;
    check_source(source).expect("conversions and json should check");
    let out = run_capture(source).expect("conversions and json should run");
    assert_eq!(
        out,
        vec![
            "3",
            "-3",
            "9007199254740993",
            "-9223372036854775808",
            "4294967296",
            "1",
            "浮",
            "真",
            "3.25",
            "INT_OVERFLOW",
            "INT_PARSE",
            "整",
            "9007199254740993",
            "-9223372036854775808",
            "浮",
            "[9007199254740993,1.5,0]",
            "9007199254740993",
            "整",
            "9007199254740993",
        ]
    );

    // 格式化器保留 1.0 为浮、1 为整、-9223372036854775808 为整，且幂等可复查
    let fmt_src = "定 浮一：浮 为 1.0；\n定 整一：整 为 1；\n定 极小：整 为 -9223372036854775808；\n言 9007199254740995 整除 2；\n";
    let formatted = yanxu::formatter::format_source(fmt_src).expect("format should succeed");
    assert!(
        formatted.contains("1.0"),
        "float literal must keep .0:\n{formatted}"
    );
    assert!(
        formatted.contains("整一：整 为 1；"),
        "int literal must stay int:\n{formatted}"
    );
    assert!(
        formatted.contains("-9223372036854775808"),
        "i64::MIN must round-trip:\n{formatted}"
    );
    assert!(
        formatted.contains("整除"),
        "FloorDiv must format as 整除:\n{formatted}"
    );
    check_source(&formatted).expect("formatted M8 D2 code must type-check");
    assert_eq!(
        yanxu::formatter::format_source(&formatted).unwrap(),
        formatted
    );

    // 紧凑二进制 YXB 归档无损编解码 Constant::Int 与 Instruction::FloorDiv
    let root = temp_dir("yanxu-m8-d2-yxb");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"m8-d2-yxb\"\n版本 = \"0.1.0\"\n入口 = \"src/主.yx\"\n",
    )
    .unwrap();
    let yxb_source = r#"
定 极小：整 为 -9223372036854775808；
定 商：整 为 9007199254740995 整除 2；
言 极小；
言 商；
"#;
    fs::write(root.join("src/主.yx"), yxb_source).unwrap();
    let archive =
        application::compile_application(&root, "release").expect("compile project to YXB");
    let bytes = application::serialize(&archive).expect("serialize YXB");
    let decoded = application::deserialize(&bytes).expect("decode YXB");
    let mut vm = Vm::silent();
    vm.execute_application(&decoded).expect("run decoded YXB");
    assert_eq!(vm.output(), &["-9223372036854775808", "4503599627370497"]);
    let _ = fs::remove_dir_all(&root);
}
