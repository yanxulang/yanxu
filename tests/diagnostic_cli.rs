use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn yanxu_bin() -> &'static str {
    env!("CARGO_BIN_EXE_yanxu")
}

fn temp_dir(name: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("yanxu-diag-cli-{name}-{unique}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn assert_matches_diagnostic_schema(report: &Value) {
    let schema_text = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("schemas/diagnostic-report-v1.json"),
    )
    .unwrap();
    let schema: Value = serde_json::from_str(&schema_text).unwrap();
    assert_eq!(
        report["schema"].as_str(),
        schema["properties"]["schema"]["const"].as_str()
    );
    assert_eq!(
        report["schema_version"].as_u64(),
        schema["properties"]["schema_version"]["const"].as_u64()
    );
    assert!(report["target"].is_string());
    assert!(report["files_checked"].is_u64());

    let summary = report["summary"].as_object().unwrap();
    assert_eq!(summary.len(), 4);
    assert!(summary["errors"].is_u64());
    assert!(summary["warnings"].is_u64());
    assert!(summary["notes"].is_u64());
    assert!(summary["passed"].is_boolean());

    let allowed_categories = schema["properties"]["diagnostics"]["items"]["properties"]["category"]
        ["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();
    let allowed_severities = schema["properties"]["diagnostics"]["items"]["properties"]["severity"]
        ["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>();

    for item in report["diagnostics"].as_array().unwrap() {
        let obj = item.as_object().unwrap();
        assert!(obj["code"].is_string());
        assert!(allowed_categories.contains(&obj["category"].as_str().unwrap()));
        assert!(allowed_severities.contains(&obj["severity"].as_str().unwrap()));
        assert!(obj["file"].is_string());
        assert!(obj["line"].as_u64().unwrap() >= 1);
        assert!(obj["column"].as_u64().unwrap() >= 1);
        assert!(obj["end_line"].as_u64().unwrap() >= 1);
        assert!(obj["end_column"].as_u64().unwrap() >= 1);
        assert!(obj["message"].is_string());
        if let Some(hint) = obj.get("hint") {
            assert!(hint.is_string());
        }
        assert!(
            obj["help_url"]
                .as_str()
                .unwrap()
                .starts_with("https://docs.yanxu.dev/diagnostics/")
        );
    }
}

#[test]
fn project_check_on_official_examples_succeeds_with_valid_json_report() {
    let examples_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples");
    let output = Command::new(yanxu_bin())
        .args(["查", examples_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_matches_diagnostic_schema(&report);
    assert_eq!(report["summary"]["passed"], true);
    assert_eq!(report["summary"]["errors"], 0);
    assert!(report["files_checked"].as_u64().unwrap() >= 16);
}

#[test]
fn cli_check_supports_single_file_project_dir_non_breaking_lint_and_error_codes() {
    let root = temp_dir("suite");
    fs::create_dir_all(root.join("src")).unwrap();
    let warn_file = root.join("src/warn.yx");
    fs::write(
        &warn_file,
        concat!(
            "引「标准:csv」为 表；\n",
            "法 演示（输入：数）：数 则\n",
            "    令 常量候补 为 输入 加 1；\n",
            "    定 未用值 为 0；\n",
            "    若 真 则\n",
            "        归 常量候补；\n",
            "    终\n",
            "    归 常量候补；\n",
            "    言 999；\n",
            "终\n",
        ),
    )
    .unwrap();

    // 1. Single-file human check preserves legacy success stdout line while printing warnings to stderr.
    let single = Command::new(yanxu_bin())
        .args(["查", warn_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(single.status.success());
    let stdout = String::from_utf8_lossy(&single.stdout);
    let stderr = String::from_utf8_lossy(&single.stderr);
    assert!(stdout.contains("类型检查通过："), "{stdout}");
    assert!(stderr.contains("[YXD001]"), "{stderr}");
    assert!(stderr.contains("[YXW001]"), "{stderr}");
    assert!(stderr.contains("[YXW002]"), "{stderr}");
    assert!(stderr.contains("[YXW003]"), "{stderr}");
    assert!(stderr.contains("[YXW005]"), "{stderr}");

    // 2. Project-level check in --json mode with warnings only still passes (exit 0).
    let dir_ok = Command::new(yanxu_bin())
        .args(["check", "--json"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(dir_ok.status.success());
    let report: Value = serde_json::from_slice(&dir_ok.stdout).unwrap();
    assert_matches_diagnostic_schema(&report);
    assert_eq!(report["files_checked"], 1);
    assert_eq!(report["summary"]["passed"], true);
    assert_eq!(report["summary"]["errors"], 0);
    assert!(report["summary"]["warnings"].as_u64().unwrap() >= 4);

    // 3. Adding files with lex/parse/name/type errors reports all codes across the project and exits 1.
    fs::write(root.join("src/lex_err.yx"), "定 坏 为「未闭合\n").unwrap();
    fs::write(root.join("src/parse_err.yx"), "定 缺值；\n").unwrap();
    fs::write(root.join("src/name_err.yx"), "定 甲 为 1；定 甲 为 2；\n").unwrap();
    fs::write(root.join("src/type_err.yx"), "定 错：数 为「文」；\n").unwrap();

    let dir_err = Command::new(yanxu_bin())
        .args(["查", "--json", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!dir_err.status.success());
    let err_report: Value = serde_json::from_slice(&dir_err.stdout).unwrap();
    assert_matches_diagnostic_schema(&err_report);
    assert_eq!(err_report["files_checked"], 5);
    assert_eq!(err_report["summary"]["passed"], false);
    assert_eq!(err_report["summary"]["errors"], 4);
    let codes = err_report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["code"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(codes.contains(&"YXE101"), "{err_report}");
    assert!(codes.contains(&"YXE202"), "{err_report}");
    assert!(codes.contains(&"YXE301"), "{err_report}");
    assert!(codes.contains(&"YXE402"), "{err_report}");

    fs::remove_dir_all(root).unwrap();
}
