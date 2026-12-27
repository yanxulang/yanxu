use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "yanxu_ide_dap_test_{name}_{}_{}",
        std::process::id(),
        unique
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn framed(messages: &[Value]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        let body = serde_json::to_vec(message).unwrap();
        write!(bytes, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        bytes.extend(body);
    }
    bytes
}

fn parse_framed(mut bytes: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
            break;
        };
        let header = std::str::from_utf8(&bytes[..pos]).unwrap();
        let len: usize = header
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let body_start = pos + 4;
        let body_end = body_start + len;
        out.push(serde_json::from_slice(&bytes[body_start..body_end]).unwrap());
        bytes = &bytes[body_end..];
    }
    out
}

#[test]
fn parser_error_recovery_and_semantic_index_survive_incomplete_edits() {
    let broken = r#"公 法 有效甲（入：数）：数 则
    归 入 加 1；
终
令 半截 为
公 类 有效类 则
    公 域 名：文 为 「言序」；
终
"#;
    let tokens = yanxu::lexer::scan_named(broken, "编辑中.yx").unwrap();
    let (stmts, errors) = yanxu::parser::parse_recovering(tokens);
    assert!(!errors.is_empty(), "broken statement should report error");
    assert!(
        stmts.len() >= 2,
        "should recover valid declarations before and after broken line: {stmts:?}"
    );

    let index = yanxu::semantic::SemanticIndex::build_recovering(broken, "编辑中.yx").unwrap();
    assert!(
        index.symbols().iter().any(|s| s.name == "有效甲"),
        "missing 有效甲"
    );
    assert!(
        index.symbols().iter().any(|s| s.name == "有效类"),
        "missing 有效类"
    );

    let diags = yanxu::lsp::diagnostics(broken, "编辑中.yx");
    assert!(!diags.is_empty(), "diagnostics should report parse errors");
}

#[test]
fn lsp_supports_incremental_sync_watched_files_code_actions_and_semantic_tokens() {
    let root = temp_dir("lsp");
    let file = root.join("示例.yx");
    let initial = "引「标准:csv」为 表格；\n定 值：数 为 42\n";
    fs::write(&file, initial).unwrap();
    let uri = url::Url::from_file_path(&file).unwrap().to_string();

    let yanxu = env!("CARGO_BIN_EXE_yanxu");
    let mut child = Command::new(yanxu)
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let messages = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"rootUri":url::Url::from_file_path(&root).unwrap().to_string()}}),
        json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri,"languageId":"yanxu","version":1,"text":initial}}}),
        // Code actions should suggest replacing 标准:csv -> 标准:CSV AND inserting missing semicolon
        json!({"jsonrpc":"2.0","id":2,"method":"textDocument/codeAction","params":{"textDocument":{"uri":uri},"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":0}},"context":{"diagnostics":[]}}}),
        // Incremental edit: insert missing semicolon at end of line 1
        json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":2},"contentChanges":[{"range":{"start":{"line":1,"character":11},"end":{"line":1,"character":11}},"text":"；"}]}}),
        // Semantic tokens on updated valid document
        json!({"jsonrpc":"2.0","id":3,"method":"textDocument/semanticTokens/full","params":{"textDocument":{"uri":uri}}}),
        // Watched files notification should be accepted and re-publish diagnostics without error
        json!({"jsonrpc":"2.0","method":"workspace/didChangeWatchedFiles","params":{"changes":[{"uri":uri,"type":2}]}}),
        json!({"jsonrpc":"2.0","id":4,"method":"shutdown","params":null}),
        json!({"jsonrpc":"2.0","method":"exit"}),
    ];

    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(&framed(&messages)).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let responses = parse_framed(&output.stdout);
    let init = responses.iter().find(|m| m["id"] == 1).unwrap();
    assert_eq!(
        init["result"]["capabilities"]["textDocumentSync"]["change"],
        2
    );
    assert_eq!(init["result"]["capabilities"]["codeActionProvider"], true);
    assert_eq!(
        init["result"]["capabilities"]["semanticTokensProvider"]["full"],
        true
    );

    let actions = responses.iter().find(|m| m["id"] == 2).unwrap()["result"]
        .as_array()
        .unwrap();
    assert!(
        actions
            .iter()
            .any(|a| a["title"].as_str().unwrap_or("").contains("标准:CSV")),
        "missing deprecation quickfix: {actions:?}"
    );
    assert!(
        actions
            .iter()
            .any(|a| a["title"].as_str().unwrap_or("").contains("分号")),
        "missing semicolon quickfix: {actions:?}"
    );

    let tokens = responses.iter().find(|m| m["id"] == 3).unwrap()["result"]["data"]
        .as_array()
        .unwrap();
    assert!(
        !tokens.is_empty() && tokens.len() % 5 == 0,
        "semantic tokens data must be non-empty multiples of 5: {tokens:?}"
    );

    // After incremental semicolon insertion, diagnostics should no longer contain parse error
    let diag_notifs: Vec<&Value> = responses
        .iter()
        .filter(|m| m["method"] == "textDocument/publishDiagnostics")
        .collect();
    let last_diags = diag_notifs.last().unwrap()["params"]["diagnostics"]
        .as_array()
        .unwrap();
    assert!(
        !last_diags
            .iter()
            .any(|d| d["message"].as_str().unwrap_or("").contains("语句末尾须有")),
        "incremental semicolon edit should have cleared parse error: {last_diags:?}"
    );

    fs::remove_dir_all(root).ok();
}

#[test]
fn dap_supports_expression_evaluation_container_expansion_streaming_stdout_and_args() {
    let root = temp_dir("dap");
    let program = root.join("调试对象.yx");
    fs::write(
        &program,
        r#"引「标准:环境」为 环境；
类 点 则
    公 域 横：数 为 3；
    公 域 纵：数 为 4；
终
定 表：列<数> 为 【10，20，30】；
定 映射：典<文，数> 为 {「甲」：7}；
定 坐标：点 为 点（）；
言 「第一行」；
言 长度（环境.参数（））；
"#,
    )
    .unwrap();

    let yanxu = env!("CARGO_BIN_EXE_yanxu");
    let mut child = Command::new(yanxu)
        .arg("dap")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let messages = vec![
        json!({"seq":1,"type":"request","command":"initialize","arguments":{}}),
        json!({"seq":2,"type":"request","command":"launch","arguments":{"program":program,"args":["一","二"]}}),
        json!({"seq":3,"type":"request","command":"setBreakpoints","arguments":{"source":{"path":program},"breakpoints":[{"line":10}]}}),
        json!({"seq":4,"type":"request","command":"configurationDone","arguments":{}}),
        json!({"seq":5,"type":"request","command":"variables","arguments":{"variablesReference":1}}),
        json!({"seq":6,"type":"request","command":"evaluate","arguments":{"expression":"坐标.横 加 坐标.纵","frameId":1}}),
        json!({"seq":7,"type":"request","command":"evaluate","arguments":{"expression":"长度（表） 乘 映射【「甲」】","frameId":1}}),
        // Variables ref 10000+ allocated during seq 5 variables response (in alphabetical order: 坐标, 映射, 表)
        json!({"seq":8,"type":"request","command":"variables","arguments":{"variablesReference":10000}}),
        json!({"seq":9,"type":"request","command":"variables","arguments":{"variablesReference":10001}}),
        json!({"seq":10,"type":"request","command":"variables","arguments":{"variablesReference":10002}}),
        json!({"seq":11,"type":"request","command":"continue","arguments":{"threadId":1}}),
        json!({"seq":12,"type":"request","command":"disconnect","arguments":{}}),
    ];

    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(&framed(&messages)).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let events = parse_framed(&output.stdout);
    // Streaming stdout: "第一行\n" must appear BEFORE the stopped event at line 10!
    let first_stdout_idx = events
        .iter()
        .position(|m| {
            m["type"] == "event" && m["event"] == "output" && m["body"]["output"] == "第一行\n"
        })
        .expect("missing streamed stdout");
    let stopped_idx = events
        .iter()
        .position(|m| m["type"] == "event" && m["event"] == "stopped")
        .expect("missing stopped event");
    assert!(
        first_stdout_idx < stopped_idx,
        "stdout should stream before breakpoint pause: {events:?}"
    );

    let eval_point = events
        .iter()
        .find(|m| m["type"] == "response" && m["request_seq"] == 6)
        .unwrap();
    assert_eq!(eval_point["body"]["result"], "7", "{eval_point}");

    let eval_expr = events
        .iter()
        .find(|m| m["type"] == "response" && m["request_seq"] == 7)
        .unwrap();
    assert_eq!(eval_expr["body"]["result"], "21", "{eval_expr}");

    // Expanded containers must include instance fields, map entries, and list items
    let vars_resp = events
        .iter()
        .find(|m| m["type"] == "response" && m["request_seq"] == 5)
        .unwrap();
    let var_list = vars_resp["body"]["variables"].as_array().unwrap();
    let mut ref_by_name = std::collections::HashMap::new();
    for item in var_list {
        if let (Some(name), Some(vref)) =
            (item["name"].as_str(), item["variablesReference"].as_u64())
        {
            ref_by_name.insert(name.to_owned(), vref);
        }
    }
    assert!(ref_by_name["表"] >= 10000);
    assert!(ref_by_name["映射"] >= 10000);
    assert!(ref_by_name["坐标"] >= 10000);

    let expanded_all: Vec<&Value> = [8u64, 9, 10]
        .iter()
        .flat_map(|seq| {
            events
                .iter()
                .find(|m| m["type"] == "response" && m["request_seq"] == *seq)
                .unwrap()["body"]["variables"]
                .as_array()
                .unwrap()
                .iter()
        })
        .collect();
    assert!(
        expanded_all
            .iter()
            .any(|v| v["name"] == "横" && v["value"] == "3")
    );
    assert!(
        expanded_all
            .iter()
            .any(|v| v["name"] == "[0]" && v["value"] == "10")
    );
    assert!(
        expanded_all
            .iter()
            .any(|v| v["name"] == "甲" && v["value"] == "7")
    );

    // Args passed via launch.arguments.args must reach 标准:环境.参数()
    assert!(events.iter().any(|m| {
        m["type"] == "event" && m["event"] == "output" && m["body"]["output"] == "2\n"
    }));

    fs::remove_dir_all(root).ok();
}

#[test]
fn function_level_vm_test_runner_and_assert_throws_work() {
    let root = temp_dir("functest");
    fs::write(
        root.join("套件.yx"),
        r#"引「标准:测试」为 测试；

法 会炸（） 则
    抛 「预期BOOM」；
终

法 不炸（） 则
    归 1；
终

法 测试_加法（） 则
    测试.相等（1 加 2，3）；
终

法 测试_抛错匹配（） 则
    定 讯息：文 为 测试.断言抛错（会炸，「BOOM」）；
    测试.断言（长度（讯息） 大于 0，「须返回错误讯息」）；
终

法 test_assert_throws_fails_when_no_error（） 则
    测试.断言抛错（不炸，「不会发生」）；
终
"#,
    )
    .unwrap();

    // 1. 全量运行应发现 3 个独立测试函数（2 成 1 败）
    let all = yanxu::testing::run(&root).unwrap();
    assert_eq!(all.len(), 3, "{all:#?}");
    assert_eq!(all.iter().filter(|r| r.passed).count(), 2, "{all:#?}");
    assert_eq!(all.iter().filter(|r| !r.passed).count(), 1, "{all:#?}");
    assert!(
        all.iter()
            .any(|r| r.path.to_string_lossy().ends_with("::测试_抛错匹配") && r.passed)
    );
    assert!(all.iter().any(|r| {
        r.path
            .to_string_lossy()
            .ends_with("::test_assert_throws_fails_when_no_error")
            && !r.passed
            && r.detail.contains("调用未抛出错误")
    }));

    // 2. 按函数名过滤
    let options = yanxu::testing::TestOptions {
        filter: Some("测试_抛错匹配".into()),
        jobs: 1,
        timeout: std::time::Duration::from_secs(5),
    };
    let filtered = yanxu::testing::run_with_options(&root, &options).unwrap();
    assert_eq!(filtered.len(), 1);
    assert!(filtered[0].passed);

    // 3. 断言抛错在树解释器与 VM 保持一致
    let script = r#"引「标准:测试」为 测试；
法 炸（） 则
    抛 「同步炸」；
终
言 测试.断言抛错（炸，「同步」）；
"#;
    let stmts = yanxu::parse(script).unwrap();
    let mut interp = yanxu::interpreter::Interpreter::silent();
    interp.execute(&stmts).unwrap();
    let chunk = yanxu::bytecode::compile(&stmts).unwrap();
    let mut vm = yanxu::vm::Vm::silent();
    vm.execute(&chunk).unwrap();
    assert_eq!(interp.output(), vm.output());
    assert_eq!(vm.output(), ["同步炸"]);

    fs::remove_dir_all(root).ok();
}

#[test]
fn repl_handles_protocol_multiline_and_updated_builtins() {
    assert!(yanxu::repl::needs_more_input(
        "协 可序列化 则\n    法 编码（）：文；"
    ));
    assert!(!yanxu::repl::needs_more_input(
        "协 可序列化 则\n    法 编码（）：文；\n终"
    ));
    let comps = yanxu::repl::completions("按", &[]);
    assert!(comps.iter().any(|c| c == "按排序"), "{comps:?}");
}
