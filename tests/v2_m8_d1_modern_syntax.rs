use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn check_source(source: &str) -> Result<(), String> {
    let statements = yanxu::parse(source).map_err(|e| e.to_string())?;
    yanxu::type_checker::check(&statements).map_err(|errors| {
        errors
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn run_capture(source: &str) -> Result<Vec<String>, String> {
    let mut vm = yanxu::vm::Vm::silent();
    yanxu::run_with(&mut vm, source).map_err(|e| e.to_string())?;
    Ok(vm.output().to_vec())
}

fn temp_dir(label: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu-m8-d1-{label}-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn break_and_continue_work_in_while_for_nested_fast_slots_and_closures() {
    let source = r#"
// 顶层（环境模式）：当 与 逐 循环的跳出与继续
令 和：数 为 0；
令 步：数 为 0；
当 步 小于 10 则
    步 += 1；
    若 步 % 2 等于 0 则
        继续；
    终
    若 步 大于 7 则
        跳出；
    终
    和 += 步；
终
言 和；

// 嵌套逐循环：内层跳出不得破坏外层遍器
令 积：数 为 0；
逐 外 于 【1，2，3】 则
    逐 内 于 【10，20，30，40】 则
        若 内 等于 20 则
            继续；
        终
        若 内 等于 40 则
            跳出；
        终
        积 += 外 乘 内；
    终
终
言 积；

// 函数内（fast-slots 模式）
法 查首奇（表：列<数>）：数 则
    令 总：数 为 0；
    逐 项 于 表 则
        若 项 % 2 等于 0 则
            继续；
        终
        总 += 项；
        若 总 不小于 10 则
            跳出；
        终
    终
    归 总；
终
言 查首奇（【2，4，3，6，5，8，7，9】）；

// 含闭包函数（环境模式）
法 造计（上限：数）：法（）：数 则
    令 累：数 为 0；
    法 跑（）：数 则
        令 甲：数 为 0；
        当 甲 小于 上限 则
            甲 += 1；
            若 甲 % 3 等于 0 则
                继续；
            终
            累 += 甲；
            若 累 大于 10 则
                跳出；
            终
        终
        归 累；
    终
    归 跑；
终
定 跑者 为 造计（20）；
言 跑者（）；
"#;
    check_source(source).expect("static check should pass");
    let out = run_capture(source).expect("vm run should pass");
    // 1+3+5+7 = 16
    // (1+2+3)*(10+30) = 6*40 = 240
    // 3+5+7 = 15 (>= 10, breaks before 9)
    // 1+2+4+5 = 12 (> 10, breaks)
    assert_eq!(out, vec!["16", "240", "15", "12"]);
}

#[test]
fn break_and_continue_are_rejected_outside_loops_and_across_functions() {
    assert!(check_source("跳出；").is_err());
    assert!(check_source("继续；").is_err());
    let nested_fn = r#"
当 真 则
    法 内（）则
        跳出；
    终
    跳出；
终
"#;
    let err = check_source(nested_fn).unwrap_err().to_string();
    assert!(err.contains("跳出"), "unexpected error: {err}");
}

#[test]
fn else_if_chains_flow_narrowing_and_legacy_nested_else_if_coexist() {
    let source = r#"
引「标准:文字」为 文字库；

法 分级（分：数）：文 则
    若 分 不小于 90 则
        归 「优」；
    否则若 分 不小于 80 则
        归 「良」；
    或若 分 不小于 60 则
        归 「及格」；
    否则
        归 「不及格」；
    终
终

法 述值（值：数|文|空）：文 则
    若 值 是 空 则
        归 「无」；
    否则若 值 是 数 则
        归 「数：」 加 文字库.从数（值 加 1）；
    否则
        归 「文：」 加 值；
    终
终

// 保护性提前继续收窄非空类型
法 汇总非空（项列：列<数?>）：数 则
    令 合：数 为 0；
    逐 项 于 项列 则
        若 项 等于 空 则
            继续；
        终
        合 += 项；
    终
    归 合；
终

// 既有 1.x 嵌套 否则/若 语法仍 100% 兼容
法 旧分支（甲：数）：文 则
    若 甲 等于 1 则
        归 「一」；
    否则
        若 甲 等于 2 则
            归 「二」；
        否则
            归 「他」；
        终
    终
终

言 分级（95）；
言 分级（84）；
言 分级（60）；
言 分级（42）；
言 述值（空）；
言 述值（41）；
言 述值（「言序」）；
言 汇总非空（【1，空，2，空，3】）；
言 旧分支（2）；
"#;
    check_source(source).expect("else-if and narrowing should check");
    let out = run_capture(source).expect("else-if should run");
    assert_eq!(
        out,
        vec![
            "优",
            "良",
            "及格",
            "不及格",
            "无",
            "数：42",
            "文：言序",
            "6",
            "二"
        ]
    );
}

#[test]
fn try_catch_finally_and_try_finally_cover_all_abrupt_completion_paths() {
    let source = r#"
引「标准:文字」为 文字库；
令 迹：列<文> 为 【】；

// 1. 正常执行 -> 终了
试 则
    追加（迹，「正常-试」）；
终了 则
    追加（迹，「正常-终了」）；
终

// 2. 抛出被救 -> 终了
试 则
    追加（迹，「救-试」）；
    抛「爆」；
救 错 则
    追加（迹，「救-」 加 错.消息）；
终了 则
    追加（迹，「救-终了」）；
终

// 3. 无救仅终了，错误向外传播给外层救
试 则
    试 则
        追加（迹，「透传-试」）；
        抛「外传错」；
    终了 则
        追加（迹，「透传-终了」）；
    终
救 外错 则
    追加（迹，「透传-外救-」 加 外错.消息）；
终

// 4. 归前先执行嵌套终了（内先外后）
法 试归（）：数 则
    试 则
        试 则
            追加（迹，「归-内试」）；
            归 42；
        终了 则
            追加（迹，「归-内终了」）；
        终
    终了 则
        追加（迹，「归-外终了」）；
    终
终
言 试归（）；

// 5. 终了内显式归覆盖原归值与异常
法 覆归（）：数 则
    试 则
        抛「会被覆」；
    终了 则
        归 99；
    终
终
言 覆归（）；

// 6. 逐/当循环中经终了跳出与继续
逐 项 于 【1，2，3】 则
    试 则
        若 项 等于 1 则
            继续；
        终
        若 项 等于 2 则
            跳出；
        终
        追加（迹，「不应到3」）；
    终了 则
        追加（迹，「循环终了-」 加 文字库.从数（项））；
    终
终

// 7. 终了内有独立循环且跳出，不应抹掉外层待归值
法 终了内循环（）：数 则
    试 则
        归 7；
    终了 则
        令 计：数 为 0；
        当 真 则
            计 += 1；
            若 计 等于 2 则
                跳出；
            终
        终
        追加（迹，「内循环完-」 加 文字库.从数（计））；
    终
终
言 终了内循环（）；

// 8. 终了内跳出外层循环覆盖抛出异常
令 外次：数 为 0；
当 外次 小于 5 则
    外次 += 1；
    试 则
        抛「压制」；
    终了 则
        追加（迹，「外跳压制」）；
        跳出；
    终
终

// 9. 异步纤程并候跨终了清理
引「标准:任务」为 任务库；
异 法 异清（名：文）：文 则
    试 则
        任务库.休眠（1）；
        归 名 加 「:成」；
    终了 则
        追加（迹，「异终了-」 加 名）；
    终
终
定 并果：列<文> 为 并候（【异清（「甲」），异清（「乙」）】）；
言 并果【0】 加 「/」 加 并果【1】；

言 长度（迹）；
逐 步 于 迹 则
    言 步；
终
"#;
    check_source(source).expect("try/finally should check");
    let out = run_capture(source).expect("try/finally should run");
    assert_eq!(out[0], "42");
    assert_eq!(out[1], "99");
    assert_eq!(out[2], "7");
    assert_eq!(out[3], "甲:成/乙:成");
    let trace = &out[5..];
    assert!(trace.contains(&"正常-试".to_string()));
    assert!(trace.contains(&"正常-终了".to_string()));
    assert!(trace.contains(&"救-试".to_string()));
    assert!(trace.contains(&"救-爆".to_string()));
    assert!(trace.contains(&"救-终了".to_string()));
    assert!(trace.contains(&"透传-试".to_string()));
    assert!(trace.contains(&"透传-终了".to_string()));
    assert!(trace.contains(&"透传-外救-外传错".to_string()));
    let inner_pos = trace.iter().position(|s| s == "归-内终了").unwrap();
    let outer_pos = trace.iter().position(|s| s == "归-外终了").unwrap();
    assert!(inner_pos < outer_pos, "inner finally must run before outer");
    assert!(trace.contains(&"循环终了-1".to_string()));
    assert!(trace.contains(&"循环终了-2".to_string()));
    assert!(!trace.contains(&"不应到3".to_string()));
    assert!(trace.contains(&"内循环完-2".to_string()));
    assert!(trace.contains(&"外跳压制".to_string()));
    assert!(trace.contains(&"异终了-甲".to_string()));
    assert!(trace.contains(&"异终了-乙".to_string()));

    // Missing both 救 and 终了 is rejected at parse time
    assert!(yanxu::parse_named("试 则 言 1；终", "坏试.yx").is_err());
}

#[test]
fn modulo_bitwise_shifts_precedence_and_nested_generics() {
    let source = r#"
// 嵌套泛型 >> 与 >>> 与位移运算符共存
定 嵌套：列<列<列<数>>> 为 【【【1】】】；
言 嵌套【0】【0】【0】；

// 进制与分隔符及科学计数法字面量
定 十六：数 为 0xff；
定 大十六：数 为 0X01_00；
定 二进：数 为 0b1010_0101；
定 八进：数 为 0o755；
定 百万：数 为 1_000_000；
定 小数：数 为 1.5e-3；
定 科学：数 为 2.5E+2；
言 十六；
言 大十六；
言 二进；
言 八进；
言 百万；
言 小数；
言 科学；

// 取模与位运算及优先级（标志 & 掩码 不等于 0 无需括号！）
定 标志：数 为 0b1101；
若 标志 & 0b0100 不等于 0 则
    言 「命中」；
终
言 10 % 3；
言 -10 % 3；
言 5.5 % 2；
言 0b1100 & 0b1010；
言 0b1100 | 0b1010；
言 0b1100 ^ 0b1010；
言 ~0；
言 1 << 3 加 1；
言 -8 >> 1；
言 -1 >>> 1；

// 词法边界：无空格相邻位/模运算不被吞并入标识符
定 甲：数 为 17；
定 乙：数 为 5；
言 甲%乙；
言 甲&乙；
言 甲^乙；
言 ~0 & 0xff；
"#;
    check_source(source).expect("bitwise and literals should check");
    let out = run_capture(source).expect("bitwise and literals should run");
    assert_eq!(
        out,
        vec![
            "1",
            "255",
            "256",
            "165",
            "493",
            "1000000",
            "0.0015",
            "250",
            "命中",
            "1",
            "-1",
            "1.5",
            "8",
            "14",
            "6",
            "-1",
            "16",
            "-4",
            "9223372036854775807",
            "2",
            "1",
            "20",
            "255"
        ]
    );

    // Modulo by zero and invalid bit shift errors (64-bit shift accepts 0..=63, rejects 64)
    assert!(
        run_capture("言 10 % 0；")
            .unwrap_err()
            .to_string()
            .contains("不可对零取模")
    );
    assert!(
        run_capture("言 1 << 64；")
            .unwrap_err()
            .to_string()
            .contains("BIT_SHIFT")
    );
    assert!(
        run_capture("言 1.5 & 1；")
            .unwrap_err()
            .to_string()
            .contains("BIT_ARGUMENT")
    );

    // Invalid numeric literals are rejected at lex time
    for bad in [
        "言 0x；",
        "言 0x_1；",
        "言 0x1_；",
        "言 0x1g；",
        "言 0b12；",
        "言 0o78；",
        "言 1__0；",
        "言 1_；",
        "言 1.2_；",
        "言 1e；",
        "言 1e+；",
        "言 1e_2；",
        "言 1e999；",
    ] {
        assert!(
            yanxu::lexer::scan_named(bad, "坏数.yx").is_err(),
            "expected lex error for `{bad}`"
        );
    }
}

#[test]
fn compound_assignment_evaluates_target_once_and_enforces_types() {
    let source = r#"
令 计：整 为 10；
计 += 5；
计 -= 3；
计 *= 2；
置 计 为 计 整除 4；
计 %= 4；
计 |= 0b1010；
计 &= 0b1110；
计 ^= 0b0100；
计 <<= 2；
计 >>= 1；
计 >>>= 1；
言 计；

令 浮计：数 为 24；
浮计 /= 4；
言 浮计；

令 串：文 为 「言」；
串 += 「序」；
言 串；

// 证明属性和下标复合赋值仅求值左值一次
类 盒 则
    公 域 值：数 为 10；
终
定 盒例：盒 为 盒（）；
令 调次：数 为 0；
法 取盒（）：盒 则
    调次 += 1；
    归 盒例；
终
取盒（）.值 += 5；
言 盒例.值；
言 调次；

令 表：列<数> 为 【100，200】；
令 索次：数 为 0；
法 取索（）：数 则
    索次 += 1；
    归 1；
终
表【取索（）】 *= 3；
言 表【1】；
言 索次；
"#;
    check_source(source).expect("compound assignment should check");
    let out = run_capture(source).expect("compound assignment should run");
    // 10 -> 15 -> 12 -> 24 -> 6 -> 2 -> 2|10=10 -> 10&14=10 -> 10^4=14 -> 56 -> 28 -> 14
    assert_eq!(out, vec!["14", "6", "言序", "15", "1", "600", "1"]);

    // Immutable constant and type mismatches rejected statically
    assert!(check_source("定 常：数 为 1；常 += 2；").is_err());
    assert!(check_source("令 串：文 为 「a」；串 -= 1；").is_err());
    assert!(check_source("令 数甲：数 为 1；数甲 += 「a」；").is_err());
}

#[test]
fn formatter_lint_and_yxb_binary_archive_support_all_m8_d1_features() {
    let source = r#"法 演练（上限：数）：数 则
    令 合计：数 为 0；
    令 索引：数 为 0；
    当 索引 小于 上限 则
        索引 += 1；
        若 索引 % 2 等于 0 则
            继续；
        否则若 （索引 & 0x0f） 等于 7 则
            跳出；
        否则
            合计 += （索引 << 1） ^ ~0 & 0xff；
        终
    终
    试 则
        合计 %= 1000；
    终了 则
        合计 += 1；
    终
    归 合计；
终
言 演练（20）；
"#;
    let formatted_once = yanxu::formatter::format_source(source).expect("first format");
    let formatted_twice = yanxu::formatter::format_source(&formatted_once).expect("second format");
    assert_eq!(
        formatted_once, formatted_twice,
        "formatter must be idempotent"
    );
    assert!(formatted_once.contains("否则若 "));
    assert!(formatted_once.contains("终了 则"));
    assert!(formatted_once.contains("跳出；"));
    assert!(formatted_once.contains("继续；"));
    assert!(formatted_once.contains("索引 += 1；"));

    let expected_out = run_capture(source).expect("run original");
    let formatted_out = run_capture(&formatted_once).expect("run formatted");
    assert_eq!(expected_out, formatted_out);

    // Lint: no false warnings on compound assignment; detects unreachable after break and const elif
    let parsed = yanxu::parse_named(&formatted_once, "演练.yx").unwrap();
    let warnings = yanxu::lint::analyze(&parsed);
    assert!(
        warnings.is_empty(),
        "clean compound-assigned code should have 0 lint warnings: {warnings:?}"
    );

    let lint_probe = yanxu::parse_named(
        "当 真 则\n    若 假 则\n        跳出；\n        言 1；\n    否则若 真 则\n        继续；\n    终\n终\n",
        "检查.yx",
    )
    .unwrap();
    let probe_warnings = yanxu::lint::analyze(&lint_probe);
    assert!(
        probe_warnings
            .iter()
            .any(|w| w.code == yanxu::lint::CODE_UNREACHABLE_STATEMENT)
    );
    assert!(
        probe_warnings
            .iter()
            .filter(|w| w.code == yanxu::lint::CODE_CONSTANT_CONDITION)
            .count()
            >= 2
    );

    // Compact binary YXB archive round-trip covering all new opcodes
    let root = temp_dir("yxb");
    fs::write(
        root.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"m8-d1-yxb\"\n版本 = \"0.1.0\"\n入口 = \"src/主.yx\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/主.yx"), source).unwrap();
    let archive = yanxu::application::compile_application(&root, "release").expect("compile YXB");
    let bytes = yanxu::application::serialize(&archive).expect("serialize YXB binary");
    let decoded = yanxu::application::deserialize(&bytes).expect("deserialize YXB binary");
    let mut vm = yanxu::vm::Vm::silent();
    vm.execute_application(&decoded).expect("run YXB");
    assert_eq!(vm.output(), expected_out.as_slice());
    fs::remove_dir_all(&root).ok();
}
