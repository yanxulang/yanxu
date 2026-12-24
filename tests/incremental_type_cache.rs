use std::fs;
use std::path::{Path, PathBuf};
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
    let dir = std::env::temp_dir().join(format!(
        "yanxu-incr-cache-{name}-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn collect_cache_json_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_cache_json_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            out.push(path);
        }
    }
}

#[test]
fn cross_process_type_summary_cache_persists_invalidates_and_recovers_from_corruption() {
    let root = temp_dir("cross-process");
    let cache_dir = root.join("cache");
    let src_dir = root.join("src");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::create_dir_all(&src_dir).unwrap();

    fs::write(
        root.join("言序.toml"),
        "[包]\n格式 = 2\n名称 = \"增量缓存测试\"\n版本 = \"1.0.0\"\n言序 = \">=1.1.15\"\n入口 = \"src/主.yx\"\n\n[依赖]\n",
    )
    .unwrap();
    fs::write(src_dir.join("叶.yx"), "公 法 取值（）：数 则 归 42；终\n").unwrap();
    fs::write(
        src_dir.join("中.yx"),
        "引「叶.yx」为 叶；\n公 定 缓存值：数 为 叶.取值（）；\n",
    )
    .unwrap();
    let main_path = src_dir.join("主.yx");
    fs::write(
        &main_path,
        "引「中.yx」为 中；\n定 结果：数 为 中.缓存值 加 1；\n言 结果；\n",
    )
    .unwrap();

    // 1. Cold check populates YANXU_CACHE/type-summary-v1/ across imported modules.
    let first = Command::new(yanxu_bin())
        .args(["check", main_path.to_str().unwrap()])
        .env("YANXU_CACHE", &cache_dir)
        .output()
        .unwrap();
    assert!(
        first.status.success(),
        "cold check failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let summary_root = cache_dir.join("type-summary-v1");
    let mut cached_files = Vec::new();
    collect_cache_json_files(&summary_root, &mut cached_files);
    assert_eq!(
        cached_files.len(),
        2,
        "expected cached summaries for 叶.yx and 中.yx, got: {cached_files:?}"
    );

    // 2. Warm check succeeds across a fresh process.
    let second = Command::new(yanxu_bin())
        .args(["check", main_path.to_str().unwrap()])
        .env("YANXU_CACHE", &cache_dir)
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "warm check failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );

    // 3. Corrupt every cache entry on disk -> fails closed and recovers transparently.
    for file in &cached_files {
        fs::write(file, b"corrupted-json-payload").unwrap();
    }
    let recovered = Command::new(yanxu_bin())
        .args(["check", main_path.to_str().unwrap()])
        .env("YANXU_CACHE", &cache_dir)
        .output()
        .unwrap();
    assert!(
        recovered.status.success(),
        "corrupt cache recovery failed: {}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    for file in &cached_files {
        let text = fs::read_to_string(file).unwrap();
        assert!(
            serde_json::from_str::<serde_json::Value>(&text).is_ok(),
            "expected cache entry to be rewritten cleanly: {}",
            file.display()
        );
    }

    // 4. Breaking leaf export type invalidates transitive cached summary and fails check.
    fs::write(
        src_dir.join("叶.yx"),
        "公 法 取值（）：文 则 归「错」；终\n",
    )
    .unwrap();
    let broken = Command::new(yanxu_bin())
        .args(["check", main_path.to_str().unwrap()])
        .env("YANXU_CACHE", &cache_dir)
        .output()
        .unwrap();
    assert!(
        !broken.status.success(),
        "expected check to fail after breaking leaf export type"
    );

    let _ = fs::remove_dir_all(&root);
}
