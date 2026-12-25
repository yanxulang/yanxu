use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize)]
struct CorpusEntry {
    name: String,
    source: String,
}

#[derive(Deserialize)]
struct DifferentialCorpus {
    accept: Vec<CorpusEntry>,
    reject: Vec<CorpusEntry>,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn parse_syntax(name: &str, source: &str) -> Result<(), String> {
    let tokens = yanxu::lexer::scan_named(source, name).map_err(|e| e.to_string())?;
    yanxu::parser::parse(tokens)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn core_parser_matches_tree_sitter_differential_accept_and_reject_corpus() {
    let corpus_path = repo_root().join("tree-sitter-yanxu/test/differential_corpus.json");
    let raw = fs::read_to_string(&corpus_path).expect("读取 tree-sitter 差分语料");
    let corpus: DifferentialCorpus = serde_json::from_str(&raw).expect("解析 tree-sitter 差分语料");
    assert!(corpus.accept.len() >= 6);
    assert!(corpus.reject.len() >= 10);

    for entry in &corpus.accept {
        if let Err(err) = parse_syntax(&entry.name, &entry.source) {
            panic!("核心解析器应接受正向差分语料「{}」：{err}", entry.name);
        }
    }
    for entry in &corpus.reject {
        if parse_syntax(&entry.name, &entry.source).is_ok() {
            panic!("核心解析器应拒绝负向差分语料「{}」", entry.name);
        }
    }
}

#[test]
fn core_parser_accepts_every_tree_sitter_language_corpus_fixture() {
    let corpus_path = repo_root().join("tree-sitter-yanxu/test/corpus/language.txt");
    let text = fs::read_to_string(&corpus_path).expect("读取 language.txt");
    let mut blocks = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("====") && i + 2 < lines.len() && lines[i + 2].starts_with("====") {
            let title = lines[i + 1].trim().to_owned();
            i += 3;
            let mut source = String::new();
            while i < lines.len() && lines[i].trim() != "---" {
                source.push_str(lines[i]);
                source.push('\n');
                i += 1;
            }
            blocks.push((title, source));
        } else {
            i += 1;
        }
    }
    assert!(blocks.len() >= 6, "应解析出全部 language.txt 语料块");
    for (title, source) in blocks {
        if let Err(err) = parse_syntax(&title, &source) {
            panic!("核心解析器应接受 tree-sitter 语料块「{title}」：{err}");
        }
    }
}

#[test]
fn tree_sitter_highlights_scope_take_contextually_to_member_imports() {
    let highlights_path = repo_root().join("tree-sitter-yanxu/queries/highlights.scm");
    let highlights = fs::read_to_string(&highlights_path).expect("读取 highlights.scm");
    assert!(
        highlights.contains("(member_import_statement\n  \"取\" @keyword)")
            && highlights.contains("(public_member_import_statement\n  \"取\" @keyword)"),
        "highlights.scm 必须仅在具名成员导入语句中将“取”标记为 @keyword"
    );
}
