use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    ops::Range,
    path::Path,
};

use crate::WorkspaceGuard;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditRequest {
    pub search: String,
    pub replace: String,
    pub expected_blake3: Option<String>,
    pub allow_multiple: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditMatchStage {
    Exact,
    NormalizedWhitespaceAndQuotes,
    IndentShifted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditApplied {
    pub new_content: String,
    pub new_blake3: String,
    pub stage: EditMatchStage,
    pub replaced_count: usize,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EditError {
    StaleFile { expected: String, actual: String },
    EmptySearch,
    AmbiguousMatch { count: usize },
    NotFound { closest: Option<ClosestMatch> },
    PathOutsideWorkspace(String),
    Io(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClosestMatch {
    pub start_line: usize,
    pub end_line: usize,
    pub similarity: f64,
    pub snippet: String,
}

struct Line<'a> {
    span: Range<usize>,
    raw: &'a str,
    normalized: String,
}

fn lines(content: &str) -> Vec<Line<'_>> {
    let mut start = 0;
    content
        .split_inclusive('\n')
        .map(|raw| {
            let line = Line {
                span: start..start + raw.len(),
                raw,
                normalized: normalize(raw.trim_end_matches(['\r', '\n'])),
            };
            start += raw.len();
            line
        })
        .collect()
}

fn normalize(line: &str) -> String {
    line.trim_end_matches([' ', '\t'])
        .chars()
        .map(|character| match character {
            '“' | '”' => '"',
            '‘' | '’' => '\'',
            '—' | '–' => '-',
            other => other,
        })
        .collect()
}

fn common_indent<'a>(lines: impl Iterator<Item = &'a str>) -> &'a str {
    lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| &line[..line.len() - line.trim_start_matches([' ', '\t']).len()])
        .reduce(|left, right| {
            let count = left
                .bytes()
                .zip(right.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            &left[..count]
        })
        .unwrap_or("")
}

fn adjusted_replacement(replacement: &str, target_indent: &str) -> String {
    let indent = common_indent(replacement.lines());
    let mut adjusted = String::new();
    for line in replacement.split_inclusive('\n') {
        if !line.trim().is_empty() {
            adjusted.push_str(target_indent);
        }
        adjusted.push_str(line.strip_prefix(indent).unwrap_or(line));
    }
    adjusted
}

struct Match<'a> {
    span: Range<usize>,
    indent: &'a str,
}

fn window_span(window: &[Line<'_>], has_final_newline: bool) -> Range<usize> {
    let first = &window[0];
    let last = &window[window.len() - 1];
    let end = if has_final_newline {
        last.span.end
    } else {
        last.span.start + last.raw.trim_end_matches(['\r', '\n']).len()
    };
    first.span.start..end
}

fn recovered_matches<'a>(
    source: &'a [Line<'_>],
    search: &[Line<'_>],
    has_final_newline: bool,
    shifted: bool,
) -> Vec<Match<'a>> {
    let search_indent = common_indent(search.iter().map(|line| line.normalized.as_str()));
    source
        .windows(search.len())
        .filter_map(|window| {
            if has_final_newline && !window.last()?.raw.ends_with('\n') {
                return None;
            }
            let indent = common_indent(window.iter().map(|line| line.normalized.as_str()));
            let equal = window.iter().zip(search).all(|(actual, expected)| {
                let actual = actual.normalized.as_str();
                let expected = expected.normalized.as_str();
                if shifted {
                    actual.strip_prefix(indent).unwrap_or(actual)
                        == expected.strip_prefix(search_indent).unwrap_or(expected)
                } else {
                    actual == expected
                }
            });
            equal.then(|| Match {
                span: window_span(window, has_final_newline),
                indent,
            })
        })
        .collect()
}

fn bigrams(text: &str) -> HashMap<(char, char), usize> {
    let mut counts = HashMap::new();
    for pair in text.chars().zip(text.chars().skip(1)) {
        *counts.entry(pair).or_default() += 1;
    }
    counts
}

fn diagnostic(content: &str, source: &[Line<'_>], search: &[Line<'_>]) -> Option<ClosestMatch> {
    let expected = search
        .iter()
        .map(|line| line.normalized.trim_start())
        .collect::<Vec<_>>()
        .join("\n");
    let expected_len = expected.chars().count().saturating_sub(1);
    let expected = bigrams(&expected);
    let mut best: Option<ClosestMatch> = None;
    for (index, window) in source.windows(search.len()).enumerate() {
        let actual = window
            .iter()
            .map(|line| line.normalized.trim_start())
            .collect::<Vec<_>>()
            .join("\n");
        let denominator = expected_len + actual.chars().count().saturating_sub(1);
        if denominator == 0 {
            continue;
        }
        let shared: usize = bigrams(&actual)
            .iter()
            .map(|(pair, count)| count.min(expected.get(pair).unwrap_or(&0)))
            .sum();
        let similarity = 2.0 * shared as f64 / denominator as f64;
        if similarity >= 0.60
            && best
                .as_ref()
                .is_none_or(|best| similarity > best.similarity)
        {
            best = Some(ClosestMatch {
                start_line: index + 1,
                end_line: index + window.len(),
                similarity,
                snippet: content[window_span(window, false)].to_owned(),
            });
        }
    }
    best
}

pub fn apply_edit(content: &str, req: &EditRequest) -> Result<EditApplied, EditError> {
    if let Some(expected) = &req.expected_blake3 {
        let actual = blake3::hash(content.as_bytes()).to_hex().to_string();
        if *expected != actual {
            return Err(EditError::StaleFile {
                expected: expected.clone(),
                actual,
            });
        }
    }
    if req.search.is_empty() {
        return Err(EditError::EmptySearch);
    }

    let mut stage = EditMatchStage::Exact;
    let mut matches: Vec<_> = content
        .match_indices(req.search.as_str())
        .map(|(start, search)| Match {
            span: start..start + search.len(),
            indent: "",
        })
        .collect();
    let source;
    if matches.is_empty() {
        source = lines(content);
        let search = lines(&req.search);
        let final_newline = req.search.ends_with('\n');
        stage = EditMatchStage::NormalizedWhitespaceAndQuotes;
        matches = recovered_matches(&source, &search, final_newline, false);
        if matches.is_empty() {
            stage = EditMatchStage::IndentShifted;
            matches = recovered_matches(&source, &search, final_newline, true);
        }
        if matches.is_empty() {
            return Err(EditError::NotFound {
                closest: diagnostic(content, &source, &search),
            });
        }
    }
    if matches.len() > 1 && !req.allow_multiple {
        return Err(EditError::AmbiguousMatch {
            count: matches.len(),
        });
    }

    let line_at = |offset| {
        content.as_bytes()[..offset]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count()
            + 1
    };
    let mut new_content = String::new();
    let mut last_end = 0;
    let mut start_line = 0;
    let mut replaced_count = 0;
    for matched in matches {
        if matched.span.start < last_end {
            continue;
        }
        if replaced_count == 0 {
            start_line = line_at(matched.span.start);
        }
        new_content.push_str(&content[last_end..matched.span.start]);
        if stage == EditMatchStage::IndentShifted {
            new_content.push_str(&adjusted_replacement(&req.replace, matched.indent));
        } else {
            new_content.push_str(&req.replace);
        }
        last_end = matched.span.end;
        replaced_count += 1;
    }
    let end_line = line_at(last_end.saturating_sub(1));
    new_content.push_str(&content[last_end..]);
    Ok(EditApplied {
        new_blake3: blake3::hash(new_content.as_bytes()).to_hex().to_string(),
        new_content,
        stage,
        replaced_count,
        start_line,
        end_line,
    })
}

pub fn apply_edit_to_file(
    guard: &WorkspaceGuard,
    path: impl AsRef<Path>,
    req: &EditRequest,
) -> Result<EditApplied, EditError> {
    let io = |error: std::io::Error| EditError::Io(error.to_string());
    let requested = path.as_ref();
    let path = guard
        .resolve_confined(requested)
        .map_err(EditError::PathOutsideWorkspace)?;
    let parent = path
        .parent()
        .ok_or_else(|| EditError::Io("path has no parent".into()))?;
    let metadata = fs::metadata(&path).map_err(io)?;
    if !metadata.is_file() {
        return Err(EditError::Io("edit target must be a regular file".into()));
    }
    let mut content = String::new();
    fs::File::open(&path)
        .and_then(|mut file| file.read_to_string(&mut content))
        .map_err(io)?;
    let applied = apply_edit(&content, req)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(io)?;
    temporary
        .write_all(applied.new_content.as_bytes())
        .map_err(io)?;
    temporary
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(io)?;
    temporary.as_file().sync_all().map_err(io)?;
    let verified = guard
        .resolve_confined(requested)
        .map_err(EditError::PathOutsideWorkspace)?;
    if verified != path {
        return Err(EditError::Io(
            "edit target changed before replacement".into(),
        ));
    }
    let actual = fs::read(&path).map_err(io)?;
    if content.as_bytes() != actual {
        return Err(EditError::StaleFile {
            expected: blake3::hash(content.as_bytes()).to_hex().to_string(),
            actual: blake3::hash(&actual).to_hex().to_string(),
        });
    }
    temporary.persist(path).map_err(|error| io(error.error))?;
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(search: &str, replace: &str) -> EditRequest {
        EditRequest {
            search: search.into(),
            replace: replace.into(),
            expected_blake3: None,
            allow_multiple: false,
        }
    }

    #[test]
    fn edits_exact_match_and_reports_original_lines_and_hash() {
        let applied = apply_edit("先\nabc\ndef\n後", &edit("bc\nde", "X")).unwrap();
        assert_eq!(applied.stage, EditMatchStage::Exact);
        assert_eq!(applied.new_content, "先\naXf\n後");
        assert_eq!(
            (applied.start_line, applied.end_line, applied.replaced_count),
            (2, 3, 1)
        );
        assert_eq!(
            applied.new_blake3,
            blake3::hash(applied.new_content.as_bytes())
                .to_hex()
                .as_str()
        );
    }

    #[test]
    fn recovers_trailing_space_smart_punctuation_and_crlf() {
        let content = "先\r\nlet x = “a—b”;  \r\nlet y = ‘c’;\t\r\n後";
        let applied =
            apply_edit(content, &edit("let x = \"a-b\";\nlet y = 'c';", "changed")).unwrap();
        assert_eq!(applied.stage, EditMatchStage::NormalizedWhitespaceAndQuotes);
        assert_eq!(applied.new_content, "先\r\nchanged\r\n後");
        assert_eq!((applied.start_line, applied.end_line), (2, 3));
    }

    #[test]
    fn shifts_multiline_replacement_to_target_indent() {
        let applied = apply_edit(
            "before\n    if ready {\n        run();\n    }\nafter",
            &edit(
                "if ready {\n    run();\n}",
                "  if ready {\n      stop();\n  }",
            ),
        )
        .unwrap();
        assert_eq!(applied.stage, EditMatchStage::IndentShifted);
        assert_eq!(
            applied.new_content,
            "before\n    if ready {\n        stop();\n    }\nafter"
        );
    }

    #[test]
    fn rejects_multiple_matches_unless_requested_and_prioritizes_exact() {
        let mut request = edit("a", "b");
        assert_eq!(
            apply_edit("a\na", &request),
            Err(EditError::AmbiguousMatch { count: 2 })
        );
        request.allow_multiple = true;
        let result = apply_edit("a\na", &request).unwrap();
        assert_eq!(
            (result.new_content.as_str(), result.replaced_count),
            ("b\nb", 2)
        );
        let result =
            apply_edit("let x = “a”;\nlet x = \"a\";", &edit("let x = \"a\";", "b")).unwrap();
        assert_eq!(result.new_content, "let x = “a”;\nb");
    }

    #[test]
    fn rejects_stale_hash_and_empty_search() {
        let mut request = edit("a", "b");
        request.expected_blake3 = Some("stale".into());
        assert_eq!(
            apply_edit("a", &request),
            Err(EditError::StaleFile {
                expected: "stale".into(),
                actual: blake3::hash(b"a").to_hex().to_string()
            })
        );
        assert_eq!(apply_edit("a", &edit("", "b")), Err(EditError::EmptySearch));
    }

    #[test]
    fn similar_window_is_only_a_diagnostic() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test");
        let content = "before\nlet count = 10;\nafter\n";
        fs::write(&path, content).unwrap();
        let guard = WorkspaceGuard::new(root.path()).unwrap();
        let error =
            apply_edit_to_file(&guard, &path, &edit("let count = 11;", "replaced")).unwrap_err();
        let EditError::NotFound {
            closest: Some(closest),
        } = error
        else {
            panic!("{error:?}")
        };
        assert_eq!(
            (
                closest.start_line,
                closest.end_line,
                closest.snippet.as_str()
            ),
            (2, 2, "let count = 10;")
        );
        assert!(closest.similarity >= 0.60);
        assert_eq!(fs::read_to_string(path).unwrap(), content);
    }

    #[test]
    fn publishes_whole_file_by_replacing_the_directory_entry() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("test");
        let old_link = root.path().join("old");
        fs::write(&path, "before").unwrap();
        fs::hard_link(&path, &old_link).unwrap();
        let guard = WorkspaceGuard::new(root.path()).unwrap();
        let mut request = edit("before", "after");
        request.expected_blake3 = Some(blake3::hash(b"before").to_hex().to_string());
        let applied = apply_edit_to_file(&guard, &path, &request).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), applied.new_content);
        assert_eq!(fs::read_to_string(old_link).unwrap(), "before");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }
}
