use super::*;
use std::process::Command;
use tempfile::TempDir;

fn tempdir() -> std::io::Result<TempDir> {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)
}

fn fixture(dir: &TempDir, name: &str, text: impl AsRef<[u8]>) -> std::path::PathBuf {
    let path = dir.path().join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn indexes_rust_signatures_with_ranges() {
    let dir = tempdir().unwrap();
    let path = fixture(
        &dir,
        "lib.rs",
        "pub trait Speak {\n    fn speak(&self);\n}\nstruct Bird;\nenum Color { Red }\nimpl Speak for Bird {\n    fn speak(&self) {\n        println!(\"hello\");\n    }\n}\n",
    );
    let index = code_index(&path, 0, 20).unwrap();
    let symbols = index["files"][0]["symbols"].as_array().unwrap();
    assert_eq!(symbols[0]["kind"], "trait");
    assert_eq!(symbols[0]["range"], "L1-L3");
    assert_eq!(symbols[1]["signature"], "fn speak(&self);");
    assert_eq!(symbols[2]["kind"], "struct");
    assert_eq!(symbols[3]["kind"], "enum");
    assert_eq!(symbols[4]["signature"], "impl Speak for Bird");
    assert_eq!(symbols[5]["range"], "L7-L9");
    assert_eq!(symbols[5]["signature"], "fn speak(&self)");
    let limited = code_index(&path, 0, 1).unwrap();
    assert_eq!(limited["files"][0]["symbols"].as_array().unwrap().len(), 1);
    assert_eq!(limited["truncated"], true);
}

#[test]
fn indexes_typescript_and_python_declarations() {
    let dir = tempdir().unwrap();
    let ts = fixture(
        &dir,
        "main.ts",
        "export interface Named { name: string; }\nexport class Thing {\n  run(n: number): number { return n + 1; }\n}\nexport const calculate = (x: number) => x * 2;\nexport { other } from './other';\nexport const version = 1;\n",
    );
    let py = fixture(
        &dir,
        "main.py",
        "class Thing:\n    def run(self, n):\n        return n + 1\n\ndef build():\n    return Thing()\n",
    );
    for (path, expected) in [
        (&ts, &["Named", "Thing", "run", "calculate"][..]),
        (&py, &["Thing", "run", "build"][..]),
    ] {
        let index = code_index(path, 0, 20).unwrap();
        let symbols = index["files"][0]["symbols"].as_array().unwrap();
        for (symbol, expected) in symbols.iter().zip(expected) {
            assert_eq!(symbol["name"], *expected);
        }
        assert!(symbols.len() >= expected.len());
    }
    let index = code_index(&ts, 0, 20).unwrap();
    assert_eq!(index["files"][0]["symbols"][1]["range"], "L2-L4");
    assert_eq!(index["files"][0]["symbols"][4]["kind"], "export");
    assert_eq!(index["files"][0]["symbols"][5]["name"], "version");
    assert!(
        index["files"][0]["symbols"][3]["signature"]
            .as_str()
            .unwrap()
            .starts_with("export const calculate")
    );
    let index = code_index(&py, 0, 20).unwrap();
    assert_eq!(index["files"][0]["symbols"][1]["range"], "L2-L3");
}

#[test]
fn indexes_javascript_go_bash_and_json() {
    let dir = tempdir().unwrap();
    for (file, code, name, kind) in [
        ("app.js", "export function run() {}", "run", "fn"),
        (
            "app.go",
            "package main\ntype Bird struct { Name string }\n",
            "Bird",
            "struct",
        ),
        ("app.sh", "start() { echo hello; }\n", "start", "fn"),
        (
            "app.json",
            "{\"feature\": {\"enabled\": true}}",
            "feature",
            "key",
        ),
    ] {
        let path = fixture(&dir, file, code);
        let index = code_index(&path, 0, 20).unwrap();
        assert_eq!(index["files"][0]["symbols"][0]["name"], name, "{index}");
        assert_eq!(index["files"][0]["symbols"][0]["kind"], kind);
    }
}

#[test]
fn directory_index_skips_generated_binary_and_ignored_files() {
    let dir = tempdir().unwrap();
    for file in [
        "lib.rs",
        "nested/mod.rs",
        "target/build.rs",
        "node_modules/app.js",
        "dist/app.js",
        "Cargo.lock",
        "nested/pnpm-lock.yaml",
        ".git/config",
        "ignored.rs",
    ] {
        fixture(&dir, file, "fn visible() {}\n");
    }
    fixture(&dir, "binary.rs", b"abc\0\xff");
    fixture(&dir, ".gitignore", "ignored.rs\n");
    fixture(&dir, "README.md", "# Heading\n\nProse.\n");
    let index = code_index(dir.path(), 4, 20).unwrap();
    let files = index["files"].as_array().unwrap();
    let mut paths = files
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [".gitignore", "README.md", "lib.rs", "nested/mod.rs"]
    );
    let readme = files
        .iter()
        .find(|file| file["path"] == "README.md")
        .unwrap();
    assert_eq!(readme["outline"], json!(["L1: # Heading"]));
    let shallow = code_index(dir.path(), 1, 20).unwrap();
    assert_eq!(shallow["files"].as_array().unwrap().len(), 3);
}

#[test]
fn slices_exact_symbols_and_inclusive_lines() {
    let dir = tempdir().unwrap();
    let path = fixture(
        &dir,
        "lib.rs",
        "fn before() {}\nfn bird() {\n    say();\n} fn after() {}\n",
    );
    let symbol = code_slice(&path, Some("bird"), None, None, 100).unwrap();
    assert_eq!(symbol["text"], "L2: fn bird() {\nL3:     say();\nL4: }");
    assert_eq!(symbol["range"], "L2-L4");
    let lines = code_slice(&path, None, Some(3), Some(4), 100).unwrap();
    assert_eq!(lines["text"], "L3:     say();\nL4: } fn after() {}");
    assert!(code_slice(&path, Some("bir"), None, None, 100).is_err());
    assert!(code_slice(&path, Some("bird"), Some(1), None, 100).is_err());
    assert!(code_slice(&path, None, Some(0), None, 100).is_err());
}

#[test]
fn slices_utf8_and_rejects_oversized_files() {
    let dir = tempdir().unwrap();
    let path = fixture(&dir, "notes.txt", "鳥羽\r\nnext\n");
    let sliced = code_slice(&path, None, Some(1), Some(1), 8).unwrap();
    assert_eq!(sliced["text"], "L1: 鳥");
    assert_eq!(sliced["truncated"], true);
    let path = fixture(&dir, "large.rs", vec![b'x'; MAX_FILE_BYTES + 1]);
    assert!(code_index(&path, 0, 100).unwrap_err().contains("2 MiB"));
}

#[test]
fn grep_groups_hits_with_nested_symbols_and_skips_generated_files() {
    let dir = tempdir().unwrap();
    fixture(
        &dir,
        "src/main.rs",
        "struct Bird {\n    needle: bool,\n}\nimpl Bird {\n    fn fly() {\n        let needle = 1;\n    }\n}\n",
    );
    fixture(&dir, "app.py", "class Bird:\n    needle = 3\n");
    for file in [
        "pnpm-lock.yaml",
        "Cargo.lock",
        "package-lock.json",
        "target/output.rs",
    ] {
        fixture(&dir, file, "needle");
    }
    fixture(&dir, "binary.txt", b"needle\0");
    fixture(&dir, "minified.js", format!("needle{}", "x".repeat(2_000)));
    let result = code_grep("nee.le", dir.path(), None, 20, 4096).unwrap();
    assert_eq!(result["hits"], 3);
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    let rust = files
        .iter()
        .find(|file| file["path"] == "src/main.rs")
        .unwrap();
    assert_eq!(rust["matches"][0]["symbol"], "struct Bird");
    assert_eq!(rust["matches"][1]["symbol"], "fn fly");
    assert_eq!(rust["matches"][1]["line"], 6);
    let leading_space = code_grep(r"^\s+fn fly", dir.path(), None, 20, 4096).unwrap();
    assert_eq!(leading_space["files"][0]["matches"][0]["symbol"], "fn fly");
    let py = files.iter().find(|file| file["path"] == "app.py").unwrap();
    assert_eq!(py["matches"][0]["symbol"], "class Bird");
    let limited = code_grep("needle", dir.path(), Some("**/*.rs"), 1, 4096).unwrap();
    assert_eq!(limited["files"][0]["path"], "src/main.rs");
    assert_eq!(limited["hits"], 1);
    assert_eq!(limited["truncated"], true);
    let by_name = code_grep("needle", dir.path(), Some("*.rs"), 10, 4096).unwrap();
    assert_eq!(by_name["hits"], 2);
    let limited = code_grep("needle", dir.path(), None, 10, 1).unwrap();
    assert_eq!(limited["hits"], 0);
    assert_eq!(limited["truncated"], true);
}

fn run_git(dir: &TempDir, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn diff_excludes_generated_files_and_counts_only_selected_changes() {
    let dir = tempdir().unwrap();
    run_git(&dir, &["init", "-q"]);
    let names = [
        "main.rs",
        "Cargo.lock",
        "nested/code.rs",
        "nested/pnpm-lock.yaml",
        "nested/app.min.js",
    ];
    for name in names {
        fixture(&dir, name, "before\n");
    }
    run_git(&dir, &["add", "."]);
    run_git(
        &dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "initial",
        ],
    );
    for name in names {
        fixture(&dir, name, "after 鳥\n");
    }
    let diff = code_diff(dir.path(), Some("HEAD"), None, 4096).unwrap();
    assert_eq!(diff["skipped_generated"], 3, "{diff}");
    assert!(
        diff["shortstat"]
            .as_str()
            .unwrap()
            .contains("2 files changed")
    );
    assert_eq!(diff["name_status"], "M\tmain.rs\nM\tnested/code.rs");
    let hunks = diff["hunks"].as_str().unwrap();
    assert!(hunks.contains("+after 鳥"));
    assert!(!hunks.contains("Cargo.lock"));
    let diff = code_diff(&dir.path().join("nested"), None, None, 4096).unwrap();
    assert_eq!(diff["name_status"], "M\tcode.rs");
    assert_eq!(diff["skipped_generated"], 2, "{diff}");
    fs::remove_file(dir.path().join("main.rs")).unwrap();
    let diff = code_diff_scoped(dir.path(), None, Some("main.rs"), 16, dir.path()).unwrap();
    assert_eq!(diff["name_status"], "D\tmain.rs");
    assert_eq!(diff["hunks"].as_str().unwrap().len(), 16);
    assert_eq!(diff["truncated"], true);
    assert_eq!(diff["skipped_generated"], 0);
    let path = dir.path().join("main.rs");
    let diff = code_diff_scoped(dir.path(), None, path.to_str(), 4096, dir.path()).unwrap();
    assert_eq!(diff["name_status"], "D\tmain.rs");
}

#[test]
fn diff_does_not_run_repo_clean_filters() {
    let dir = tempdir().unwrap();
    run_git(&dir, &["init", "-q"]);
    fixture(&dir, "main.rs", "before\n");
    run_git(&dir, &["add", "main.rs"]);
    fixture(&dir, ".gitattributes", "*.rs filter=custom\n");
    run_git(
        &dir,
        &["config", "filter.custom.clean", "touch filter-ran; cat"],
    );
    run_git(&dir, &["config", "filter.custom.required", "true"]);
    fixture(&dir, "main.rs", "after with a different length\n");
    let diff = code_diff(dir.path(), None, None, 4096).unwrap();
    assert!(diff["hunks"].as_str().unwrap().contains("+after"));
    assert!(!dir.path().join("filter-ran").exists());
}

#[test]
fn compaction_economics_match_reference_costs() {
    let mut input = CompactionEconInput {
        prefix: 10_000,
        replaced: 130_000,
        summary: 4_000,
        tail: 26_000,
        instruction: 500,
        summarizer_reuses_prefix: true,
        prices: Prices {
            input: 1.0,
            output: 5.0,
            cache_read: 0.1,
            cache_write: 1.25,
        },
        remaining_turns: None,
    };
    let result = compaction_econ(input);
    assert_eq!(result.one_time_cost, 69_000.0);
    assert_eq!(result.saving_per_turn, 12_600.0);
    assert_eq!(result.break_even_turns, Some(69_000.0 / 12_600.0));
    assert_eq!(result.worth_compacting, None);
    input.remaining_turns = result.break_even_turns;
    assert_eq!(compaction_econ(input).worth_compacting, Some(true));
    input.remaining_turns = Some(5.0);
    assert_eq!(compaction_econ(input).worth_compacting, Some(false));
    input.summarizer_reuses_prefix = false;
    input.prices.cache_write = 0.0;
    assert_eq!(compaction_econ(input).one_time_cost, 187_500.0);
    input.summary = input.replaced;
    let result = compaction_econ(input);
    assert_eq!(result.break_even_turns, None);
    assert_eq!(result.worth_compacting, Some(false));
}

#[test]
fn grep_keeps_short_lines_and_other_files_when_a_line_is_too_long() {
    let dir = tempdir().unwrap();
    fixture(
        &dir,
        "first.txt",
        format!("{}\nneedle\n", "字".repeat(2_001)),
    );
    fixture(&dir, "second.txt", "needle\n");
    let result = code_grep("needle", dir.path(), None, 10, 4096).unwrap();
    assert_eq!(result["truncated"], true);
    assert_eq!(result["hits"], 2);
    let first = result["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["path"] == "first.txt")
        .unwrap();
    assert_eq!(first["matches"][0]["line"], 2);
}

#[cfg(unix)]
#[test]
fn slice_rejects_symlink_files_and_symlink_directories() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let source = fixture(&dir, "plain.txt", "text\n");
    let link = root.join("link.txt");
    symlink(&source, &link).unwrap();
    assert!(code_slice(&link, None, None, None, 100).is_err());

    let outside = tempdir().unwrap();
    fixture(&outside, "plain.txt", "text\n");
    symlink(outside.path(), root.join("linked-dir")).unwrap();
    assert!(code_slice(&root.join("linked-dir/plain.txt"), None, None, None, 100).is_err());
}

#[test]
fn grep_caps_the_number_of_files_scanned() {
    let dir = tempdir().unwrap();
    for index in 0..2_001 {
        fixture(&dir, &format!("{index}.txt"), "short line\n");
    }
    let result = code_grep("missing", dir.path(), None, 10, 4096).unwrap();
    assert_eq!(result["hits"], 0);
    assert_eq!(result["truncated"], true);
}

#[test]
fn grep_counts_binary_reads_against_the_total_byte_budget() {
    let dir = tempdir().unwrap();
    for index in 0..17 {
        fs::File::create(dir.path().join(format!("{index}.bin")))
            .unwrap()
            .set_len(2 * 1024 * 1024)
            .unwrap();
    }
    let result = code_grep("missing", dir.path(), None, 10, 4096).unwrap();
    assert_eq!(result["hits"], 0);
    assert_eq!(result["truncated"], true);
}

#[test]
fn code_index_cache_hits_and_invalidates_on_content_change() {
    let dir = tempdir().unwrap();
    let file = fixture(&dir, "demo.rs", "pub fn alpha() {}\npub fn beta() {}\n");
    let first = code_index(&file, 1, 1).unwrap();
    assert_eq!(first["truncated"], true);
    assert_eq!(first["files"][0]["symbols"].as_array().unwrap().len(), 1);

    let second = code_index(&file, 1, 10).unwrap();
    assert_eq!(second["truncated"], false);
    assert_eq!(second["files"][0]["symbols"].as_array().unwrap().len(), 2);

    fs::write(&file, "pub fn gamma() {}\n").unwrap();
    let third = code_index(&file, 1, 10).unwrap();
    assert_eq!(third["files"][0]["symbols"][0]["name"], "gamma");
}

#[test]
fn cap_section_utf8_preserves_multibyte_boundaries_and_marks_truncation() {
    let (unchanged, truncated) = cap_section_utf8("hello world", 11);
    assert_eq!(unchanged, "hello world");
    assert!(!truncated);

    let jp = "あいうえおかきくけこ";
    let (capped, was_truncated) = cap_section_utf8(jp, 19);
    assert!(was_truncated);
    assert_eq!(capped, "あい\n[truncated]");
    assert!(capped.len() <= 19);

    let (exact_suffix, exact_truncated) = cap_section_utf8(jp, 12);
    assert!(exact_truncated);
    assert_eq!(exact_suffix, "\n[truncated]");
    assert!(exact_suffix.len() <= 12);

    let (tiny, tiny_truncated) = cap_section_utf8(jp, 5);
    assert!(tiny_truncated);
    assert_eq!(tiny, "あ");
    assert!(tiny.len() <= 5);

    let (zero, zero_truncated) = cap_section_utf8(jp, 0);
    assert!(zero_truncated);
    assert_eq!(zero, "");
    assert!(zero.is_empty());

    for max_bytes in 0..=jp.len() {
        let (out, is_truncated) = cap_section_utf8(jp, max_bytes);
        assert!(out.len() <= max_bytes, "max_bytes={max_bytes}, out={out:?}");
        assert_eq!(is_truncated, max_bytes < jp.len());
    }
}

#[test]
fn indexes_and_greps_japanese_comments_and_nested_definitions() {
    let dir = tempdir().unwrap();
    let rs = fixture(
        &dir,
        "nested.rs",
        "// 日本語コメント: 外側の構造体\nstruct Outer;\nimpl Outer {\n    /// メソッドの説明（日本語）\n    fn outer_method(&self) {\n        // ネスト関数内のコメント\n        fn inner_helper() {\n            let target_token = \"日本語テスト\";\n        }\n        inner_helper();\n    }\n}\n",
    );
    let ts = fixture(
        &dir,
        "nested.ts",
        "// 日本語クラス定義\nexport class Service {\n  // メソッドの日本語コメント\n  execute(label: string) {\n    const target_token = label;\n    return target_token;\n  }\n}\n",
    );
    let py = fixture(
        &dir,
        "nested.py",
        "# 日本語クラスコメント\nclass Worker:\n    def outer_task(self):\n        # ネスト関数\n        def inner_step():\n            target_token = \"日本語\"\n            return target_token\n        return inner_step()\n",
    );

    let rs_index = code_index(&rs, 0, 20).unwrap();
    let rs_names: Vec<&str> = rs_index["files"][0]["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(rs_names, ["Outer", "Outer", "outer_method", "inner_helper"]);

    let ts_index = code_index(&ts, 0, 20).unwrap();
    let ts_names: Vec<&str> = ts_index["files"][0]["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(ts_names, ["Service", "execute"]);

    let py_index = code_index(&py, 0, 20).unwrap();
    let py_names: Vec<&str> = py_index["files"][0]["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(py_names, ["Worker", "outer_task", "inner_step"]);

    let sliced = code_slice(&rs, Some("inner_helper"), None, None, 512).unwrap();
    assert!(sliced["text"].as_str().unwrap().contains("日本語テスト"));

    let grep = code_grep("target_token", dir.path(), None, 20, 8192).unwrap();
    let files = grep["files"].as_array().unwrap();
    let rs_hits = files.iter().find(|f| f["path"] == "nested.rs").unwrap()["matches"]
        .as_array()
        .unwrap();
    assert_eq!(rs_hits[0]["symbol"], "fn inner_helper");

    let ts_hits = files.iter().find(|f| f["path"] == "nested.ts").unwrap()["matches"]
        .as_array()
        .unwrap();
    assert_eq!(ts_hits[0]["symbol"], "method execute");

    let py_hits = files.iter().find(|f| f["path"] == "nested.py").unwrap()["matches"]
        .as_array()
        .unwrap();
    assert_eq!(py_hits[0]["symbol"], "fn inner_step");
}

#[test]
fn slice_and_diff_respect_max_bytes_utf8_boundaries() {
    let dir = tempdir().unwrap();
    let path = fixture(&dir, "utf8.rs", "// 🚀日本語コメント\nfn run() {}\n");
    for limit in [0, 1, 5, 7, 10, 13, 16] {
        let sliced = code_slice(&path, None, Some(1), Some(2), limit).unwrap();
        let text = sliced["text"].as_str().unwrap();
        assert!(text.len() <= limit, "limit={limit}, text={text:?}");
        assert!(!text.contains('\u{FFFD}'));
    }

    run_git(&dir, &["init", "-q"]);
    fixture(&dir, "jp.txt", "変更前\n");
    run_git(&dir, &["add", "jp.txt"]);
    run_git(
        &dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "init",
        ],
    );
    fixture(&dir, "jp.txt", "変更後：日本語マルチバイト🚀テスト文字列\n");

    let diff = code_diff(dir.path(), Some("HEAD"), Some("jp.txt"), 95).unwrap();
    let hunks = diff["hunks"].as_str().unwrap();
    assert!(hunks.len() <= 95);
    assert_eq!(diff["truncated"], true);
    assert!(!hunks.contains('\u{FFFD}'));
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escape_across_index_grep_and_scoped_diff() {
    use std::os::unix::fs::symlink;

    let workspace = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let secret = fixture(&outside, "secret.rs", "fn leaked_secret_marker() {}\n");

    let ws_root = workspace.path().canonicalize().unwrap();
    fixture(&workspace, "local.rs", "fn local_ok() {}\n");
    let link_file = ws_root.join("escape.rs");
    symlink(&secret, &link_file).unwrap();
    symlink(outside.path(), ws_root.join("escape-dir")).unwrap();

    // Direct code_index on a symlink file is rejected; directory index skips symlinked targets.
    assert!(code_index(&link_file, 0, 20).is_err());
    let idx = code_index(&ws_root, 4, 20).unwrap();
    let indexed_paths: Vec<&str> = idx["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(indexed_paths, ["local.rs"]);

    // code_grep must not traverse symlinks pointing outside the workspace.
    let grep = code_grep("leaked_secret_marker", &ws_root, None, 20, 4096).unwrap();
    assert_eq!(grep["hits"], 0);

    // code_diff_scoped rejects both symlink escape paths and parent directory traversal.
    run_git(&workspace, &["init", "-q"]);
    assert!(code_diff_scoped(&ws_root, None, Some("escape.rs"), 1024, &ws_root).is_err());
    assert!(code_diff_scoped(&ws_root, None, Some("../secret.rs"), 1024, &ws_root).is_err());
}
