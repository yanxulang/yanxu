use std::io::Write;
use std::process::{Command, Stdio};

fn type_errors(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse");
    match yanxu::type_checker::check(&statements) {
        Ok(()) => Vec::new(),
        Err(errors) => errors.into_iter().map(|error| error.message).collect(),
    }
}

#[test]
fn unknown_class_and_protocol_members_are_diagnosed() {
    let source = r#"
协 可描述 则
    法 描述（）：文；
终

类 用户 纳 可描述 则
    公 域 名称：文 为 「甲」；
    公 静 域 版本：数 为 1；
    公 法 描述（）：文 则
        归 此.名称；
    终
终

定 甲：用户 为 用户（）；
言 甲.名称；
言 甲.描述（）；
言 甲.拼写错误字段；
言 用户.不存在静态成员；

法 读协议（项：可描述）：文 则
    言 项.不存在协议方法（）；
    归 项.描述（）；
终
"#;
    let errors = type_errors(source);
    assert!(
        errors.iter().any(|msg| msg.contains("拼写错误字段")),
        "expected missing instance member error, got: {errors:?}"
    );
    assert!(
        errors.iter().any(|msg| msg.contains("不存在静态成员")),
        "expected missing static member error, got: {errors:?}"
    );
    assert!(
        errors.iter().any(|msg| msg.contains("不存在协议方法")),
        "expected missing protocol member error, got: {errors:?}"
    );
    assert_eq!(
        errors.len(),
        3,
        "valid member accesses must not error: {errors:?}"
    );
}

#[test]
fn index_slice_and_relational_comparison_types_are_checked() {
    let bad_index_list = type_errors("定 表：列<数> 为 【1，2】；言 表【「键」】；");
    assert!(
        bad_index_list.iter().any(|msg| msg.contains("下标")),
        "expected list index type error, got: {bad_index_list:?}"
    );

    let bad_index_map = type_errors("定 典值：典<文，数> 为 {「甲」：1}；言 典值【123】；");
    assert!(
        bad_index_map.iter().any(|msg| msg.contains("下标")),
        "expected map key type error, got: {bad_index_map:?}"
    );

    let bad_index_num = type_errors("定 值：数 为 1；言 值【0】；");
    assert!(
        bad_index_num.iter().any(|msg| msg.contains("不可对")),
        "expected non-indexable error, got: {bad_index_num:?}"
    );

    let bad_slice = type_errors("定 表：列<数> 为 【1，2】；言 表【「甲」：1】；");
    assert!(
        bad_slice.iter().any(|msg| msg.contains("切片起点")),
        "expected slice bound error, got: {bad_slice:?}"
    );

    let bad_slice_target = type_errors("定 值：数 为 1；言 值【0：1】；");
    assert!(
        bad_slice_target.iter().any(|msg| msg.contains("不可对")),
        "expected non-sliceable error, got: {bad_slice_target:?}"
    );

    let bad_cmp = type_errors("言 「甲」 小于 123；");
    assert!(
        bad_cmp.iter().any(|msg| msg.contains("比较左值")),
        "expected relational comparison error, got: {bad_cmp:?}"
    );

    // Valid cases pass with zero errors
    let ok = type_errors(
        r#"
定 表：列<数> 为 【1，2，3】；
定 典值：典<文，数> 为 {「甲」：1}；
定 串：文 为 「言序语言」；
言 表【0】；
言 典值【「甲」】；
言 串【1】；
言 表【0：2】；
言 串【1：3】；
言 1 小于 2 且 3 不小于 2；
"#,
    );
    assert!(ok.is_empty(), "valid index/slice/cmp errored: {ok:?}");
}

#[test]
fn protocol_verification_accepts_subtype_return_type() {
    let source = r#"
类 基类 则
    公 域 编号：数 为 0；
终

类 子类 承 基类 则
    公 域 标签：文 为 「子」；
终

协 工厂 则
    法 产出（）：基类；
终

类 子类工厂 纳 工厂 则
    公 法 产出（）：子类 则
        归 子类（）；
    终
终
"#;
    let errors = type_errors(source);
    assert!(
        errors.is_empty(),
        "covariant protocol return should succeed: {errors:?}"
    );
}

#[test]
fn package_protocol_accepts_json_over_stdin() {
    let yanxu_bin = env!("CARGO_BIN_EXE_yanxu");
    let mut child = Command::new(yanxu_bin)
        .args(["package", "protocol", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn yanxu package protocol --stdin");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"protocol_version":1,"operation":"handshake"}"#)
        .unwrap();
    let out = child.wait_with_output().expect("wait protocol stdin");
    assert!(
        out.status.success(),
        "protocol --stdin failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON response");
    assert_eq!(parsed["ok"], serde_json::Value::Bool(true));
    assert!(parsed["result"]["yanxu_version"].is_string());
}

#[test]
fn implicit_this_fields_pass_while_unknown_members_still_fail() {
    let source = r#"
类 人 则
    法 初始化（姓名：文，年岁：数）则
        置 此.姓名 为 姓名；
        置 此.年岁 为 年岁；
    终

    法 自述（）：文 则
        归 「吾名」 加 此.姓名；
    终
终

令 子：人 为 人（「言序」，2）；
言 子.自述（）；
言 子.年岁；
言 子.不存在字段；
"#;
    let errors = type_errors(source);
    assert_eq!(
        errors.len(),
        1,
        "only genuinely unknown member should fail: {errors:?}"
    );
    assert!(errors[0].contains("不存在字段"));
}

#[test]
fn short_circuit_logical_operators_narrow_rhs() {
    let source = r#"
法 比较可空（甲：数，乙：数?）：理 则
    定 守卫一：理 为 （乙 是 空） 或 （甲 小于 乙）；
    定 守卫二：理 为 （乙 是 数） 且 （甲 小于 乙）；
    归 守卫一 且 守卫二；
终
"#;
    let errors = type_errors(source);
    assert!(
        errors.is_empty(),
        "short-circuit And/Or should narrow RHS types: {errors:?}"
    );
}

#[test]
fn property_path_narrowing_works_and_invalidates_on_assignment() {
    let ok = type_errors(
        r#"
类 区间 则
    公 域 最小：数? 为 空；
    公 法 校验（值：数）：理 则
        若 （（此.最小 是 数） 且 （值 小于 此.最小）） 则
            归 假；
        终
        若 （此.最小 不等于 空） 则
            定 差：数 为 值 减 此.最小；
            置 此.最小 为 空；
            归 差 不小于 0；
        终
        归 真；
    终
终

法 外部读取（项：区间，值：数）：理 则
    若 （项.最小 是 数） 则
        归 值 大于 项.最小；
    终
    归 假；
终
"#,
    );
    assert!(
        ok.is_empty(),
        "property-path narrowing should accept valid uses and reassignment to declared nullable type: {ok:?}"
    );

    let invalidated = type_errors(
        r#"
类 区间 则
    公 域 最小：数? 为 空；
    公 法 改写后再比（值：数）：理 则
        若 （此.最小 是 数） 则
            置 此.最小 为 空；
            归 值 小于 此.最小；
        终
        归 假；
    终
终
"#,
    );
    assert!(
        invalidated.iter().any(|msg| msg.contains("比较右值")),
        "mutating narrowed field must invalidate narrowing: {invalidated:?}"
    );
}
