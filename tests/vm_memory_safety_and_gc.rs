use yanxu::interpreter::Interpreter;
use yanxu::vm::Vm;

fn run_vm_output(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse");
    let chunk = yanxu::bytecode::compile(&statements).expect("compile");
    let mut vm = Vm::silent();
    vm.execute(&chunk).expect("vm execute");
    vm.output().to_vec()
}

fn run_interp_output(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse");
    let mut interp = Interpreter::silent();
    interp.execute(&statements).expect("interpreter execute");
    interp.output().to_vec()
}

#[test]
fn cyclic_list_and_map_display_safely_in_vm_and_interpreter() {
    let source = r#"
令 甲：列 为 【1】；
追加（甲，甲）；
言 甲；

令 乙：典 为 {「名」：「环」}；
置 乙【「自」】 为 乙；
言 乙；

令 共享：列 为 【9】；
令 菱形：列 为 【共享，共享】；
言 菱形；
"#;
    let vm_out = run_vm_output(source);
    let interp_out = run_interp_output(source);
    assert_eq!(vm_out, interp_out);
    assert_eq!(vm_out[0], "【1，【<循环引用>】】");
    assert_eq!(vm_out[1], "{名：环，自：{<循环引用>}}");
    // Shared non-cyclic diamond reference must still expand normally
    assert_eq!(vm_out[2], "【【9】，【9】】");
}

#[test]
fn vm_values_equal_handles_error_protocol_native_and_bound_method() {
    let source = r#"
协 可言 则
    法 说（）：文；
终

类 器 纳 可言 则
    公 法 说（）：文 则
        归 「好」；
    终
终

定 物：器 为 器（）；
定 甲法：法 为 物.说；
定 乙法：法 为 物.说；
言 甲法 等于 甲法；
言 甲法 等于 乙法；
言 可言 等于 可言；
言 长度 等于 长度；

试 则
    抛 「炸」；
救 错 则
    言 错 等于 错；
终
"#;
    let vm_out = run_vm_output(source);
    let interp_out = run_interp_output(source);
    assert_eq!(vm_out, vec!["真", "真", "真", "真", "真"]);
    assert_eq!(interp_out[2], "真");
    assert_eq!(interp_out[3], "真");
    assert_eq!(interp_out[4], "真");
}

#[test]
fn automatic_gc_reclaims_cyclic_graphs_in_long_loop() {
    let source = r#"
类 节点 则
    公 域 邻：任意 为 空；
    公 域 回调：任意 为 空；
终

令 次数：数 为 0；
当 次数 小于 2500 则
    令 表：列 为 【】；
    追加（表，表）；
    令 典值：典 为 {}；
    置 典值【「环」】 为 典值；
    令 甲：节点 为 节点（）；
    令 乙：节点 为 节点（）；
    置 甲.邻 为 乙；
    置 乙.邻 为 甲；
    法 闭（）：节点 则
        归 甲；
    终
    置 甲.回调 为 闭；
    置 次数 为 次数 加 1；
终
言 次数；
"#;
    let statements = yanxu::parse(source).expect("parse");
    let chunk = yanxu::bytecode::compile(&statements).expect("compile");
    let mut vm = Vm::silent();
    vm.execute(&chunk).expect("vm execute");
    assert_eq!(vm.output(), &["2500"]);
    // Automatic GC must have already fired during the loop (2500 * 4+ allocs > 4096 threshold)
    // and collected unreachable cyclic environments/containers.
    let stats = vm.gc_stats();
    assert!(
        stats.collected_environments > 0,
        "expected automatic GC to collect cyclic environments during loop, stats={stats:?}"
    );
}
