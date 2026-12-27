use yanxu::interpreter::Interpreter;
use yanxu::vm::Vm;

fn run_both(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse");
    let chunk = yanxu::bytecode::compile(&statements).expect("compile");
    let mut vm = Vm::silent();
    vm.execute(&chunk).expect("vm execute");
    let mut interp = Interpreter::silent();
    interp.execute(&statements).expect("interp execute");
    assert_eq!(vm.output(), interp.output(), "VM and Interpreter diverged");
    vm.output().to_vec()
}

#[test]
fn fast_slots_try_catch_and_super_match_interpreter_with_zero_env_allocs() {
    let source = r#"
类 基类 则
    公 域 基值：数 为 10；
    公 法 算（甲：数）：数 则
        归 此.基值 加 甲；
    终
终

类 子类 承 基类 则
    公 法 算（甲：数）：数 则
        令 结果：数 为 0；
        试 则
            若 甲 小于 0 则
                抛 「负值」；
            终
            置 结果 为 父.算（甲）；
        救 错 则
            试 则
                若 错.消息 等于 「负值」 则
                    抛 「二次负值」；
                终
            救 内错 则
                置 结果 为 0 减 1；
            终
        终
        归 结果；
    终
终

定 物：子类 为 子类（）；
令 合计：数 为 0；
令 轮：数 为 0；
当 轮 小于 50 则
    置 合计 为 合计 加 物.算（轮）；
    置 合计 为 合计 加 物.算（0 减 1）；
    置 轮 为 轮 加 1；
终
言 合计；
"#;
    let out = run_both(source);
    // sum_{i=0..49} (10 + i - 1) = 50*9 + 49*50/2 = 450 + 1225 = 1675
    assert_eq!(out, vec!["1675"]);

    // Verify fast-slot execution allocated ZERO new heap environments during the 100 method calls!
    let statements = yanxu::parse(source).expect("parse");
    let chunk = yanxu::bytecode::compile(&statements).expect("compile");
    let mut vm = Vm::silent();
    vm.execute(&chunk).expect("vm execute");
    assert!(
        vm.gc_stats().allocated_environments <= 6,
        "expected fast slots to avoid per-call heap environments across try/catch and super, got {:?}",
        vm.gc_stats()
    );
}

#[test]
fn utf8_and_ascii_local_indexing_slicing_and_cache_invalidation_match_interpreter() {
    let source = r#"
法 扫描检验（基串：文，重复：数）：文 则
    令 长串：文 为 「」；
    令 轮：数 为 0；
    当 轮 小于 重复 则
        置 长串 为 长串 加 基串；
        置 轮 为 轮 加 1；
    终
    定 总长：数 为 长度（长串）；
    令 命中：数 为 0；
    令 位：数 为 0；
    当 位 小于 总长 则
        定 字符：文 为 长串【位】；
        若 字符 等于 「序」 则
            置 命中 为 命中 加 1；
        终
        置 位 为 位 加 1；
    终
    定 起：数 为 63；
    定 止：数 为 68；
    定 片段一：文 为 长串【起：止】；
    定 首字：文 为 长串【0】；
    // Mutating the same local slot must invalidate the UTF-8 stride cache immediately!
    置 长串 为 「甲乙丙丁戊己庚辛」 加 长串；
    定 片段二：文 为 长串【0：4】；
    定 新首：文 为 长串【0】；
    归 首字 加 「|」 加 片段一 加 「|」 加 片段二 加 「|」 加 新首 加 「|」 加 JSON.序列化（命中）；
终

引「标准:JSON」为 JSON；
言 扫描检验（「言序编程世界测试」，20）；
言 扫描检验（「abcdefgh12345678」，20）；
"#;
    let out = run_both(source);
    assert_eq!(out[0], "言|试言序编程|甲乙丙丁|甲|20.0");
    assert_eq!(out[1], "a|8abcd|甲乙丙丁|甲|0.0");
}

#[test]
fn utf8_slice_edge_cases_and_bounds_match_interpreter() {
    let source = r#"
法 试切片（串：文，起：数，止：数）：文 则
    试 则
        归 串【起：止】；
    救 错 则
        归 「ERR」；
    终
终

定 中：文 为 「天地玄黄宇宙洪荒」；
言 试切片（中，0，0）；
言 试切片（中，0，8）；
言 试切片（中，8，8）；
言 中【2：】；
言 中【：3】；
言 中【：】；
言 试切片（中，5，3）；
言 试切片（中，0，9）；
言 试切片（中，9，9）；
"#;
    let out = run_both(source);
    assert_eq!(
        out,
        vec![
            "",
            "天地玄黄宇宙洪荒",
            "",
            "玄黄宇宙洪荒",
            "天地玄",
            "天地玄黄宇宙洪荒",
            "ERR",
            "ERR",
            "ERR",
        ]
    );
}
