//! What the verification tools report, as `DiagnosticEntry`s anchored on UTF-16 spans of the
//! exact text that was checked. Every conversion goes through `host-core`'s converter.

use std::path::Path;

use host_core::{
    line_col_to_utf16_clamped, ropey::Rope, utf16_to_line_col, utf8_span_to_utf16, DiagnosticEntry,
    DiagnosticSeverity, DiagnosticSource, LineCol, Utf16CodeUnitOffset, Utf16Span, Utf8ByteOffset,
    Utf8Span,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Longest message kept per diagnostic: tool output is data, and bounded.
const MAX_MESSAGE_CHARS: usize = 600;
/// Most diagnostics kept per tool run.
pub const MAX_ITEMS_PER_RUN: usize = 64;

/// The text of a checked file (as written in the worktree), by workspace-relative path.
pub type TextOf<'a> = &'a dyn Fn(&str) -> Option<Rope>;

/// `biome check --reporter=json` output. Biome spans are UTF-8 byte offsets.
#[must_use]
pub fn parse_biome(stdout: &str, text_of: TextOf<'_>) -> Vec<DiagnosticEntry> {
    let Ok(report) = serde_json::from_str::<Value>(stdout) else {
        return Vec::new();
    };
    let Some(diagnostics) = report["diagnostics"].as_array() else {
        return Vec::new();
    };
    diagnostics
        .iter()
        .take(MAX_ITEMS_PER_RUN)
        .map(|item| {
            let file = item["location"]["path"]["file"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let span = item["location"]["span"].as_array().and_then(|span| {
                Some(Utf8Span::new(
                    Utf8ByteOffset::new(span.first()?.as_u64()? as u32),
                    Utf8ByteOffset::new(span.get(1)?.as_u64()? as u32),
                ))
            });
            let (span_utf16, line_col) = match (span, text_of(&file)) {
                (Some(span), Some(rope)) => anchor_utf8(&rope, span),
                _ => (Utf16Span::default(), LineCol::default()),
            };
            DiagnosticEntry {
                file_path: file,
                span_utf16,
                line_col,
                source: DiagnosticSource::Biome,
                severity: severity(item["severity"].as_str().unwrap_or("error")),
                code: item["category"].as_str().unwrap_or("biome").to_string(),
                message: bounded(item["description"].as_str().unwrap_or_default()),
            }
        })
        .collect()
}

/// `tsc --noEmit --pretty false` output: `path(line,col): error TS1234: message`, 1-based, with
/// columns in UTF-16 code units (TypeScript indexes JavaScript strings).
#[must_use]
pub fn parse_tsc(output: &str, text_of: TextOf<'_>) -> Vec<DiagnosticEntry> {
    let mut items: Vec<DiagnosticEntry> = Vec::new();
    for line in output.lines() {
        if line.starts_with(' ') {
            if let Some(last) = items.last_mut() {
                last.message = bounded(&format!("{}\n{}", last.message, line.trim()));
            }
            continue;
        }
        let Some((location, rest)) = line.split_once("): ") else {
            continue;
        };
        let Some((file, position)) = location.rsplit_once('(') else {
            continue;
        };
        let Some((row, col)) = position.split_once(',') else {
            continue;
        };
        let (Ok(row), Ok(col)) = (row.parse::<u32>(), col.parse::<u32>()) else {
            continue;
        };
        let (kind, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let (code, message) = rest.split_once(": ").unwrap_or(("", rest));
        let line_col = LineCol::new(row.saturating_sub(1), col.saturating_sub(1));
        let start = text_of(file).map_or(Utf16CodeUnitOffset::ZERO, |rope| {
            line_col_to_utf16_clamped(&rope, line_col)
        });
        if items.len() == MAX_ITEMS_PER_RUN {
            break;
        }
        items.push(DiagnosticEntry {
            file_path: file.to_string(),
            span_utf16: Utf16Span::new(start, start),
            line_col,
            source: DiagnosticSource::Compiler,
            severity: severity(kind),
            code: code.to_string(),
            message: bounded(message),
        });
    }
    items
}

/// How a compiler counts the column it reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColumnUnit {
    /// UTF-8 bytes (GCC, Clang, Go, Swift).
    #[default]
    Utf8Bytes,
    /// Unicode scalar values (Python).
    Chars,
}

/// The output of a compiler or syntax checker, in the formats most of them share:
///
/// * `path:line[:col]: [error|warning|note:] message` (GCC, Clang, Go, Swift, Ruby, Lua, ...);
/// * `path: line N: message` (shells);
/// * `... in path on line N` (PHP).
///
/// Only lines naming one of `files` (workspace-relative, as the tool was given them, or
/// absolute ending with them) are read: anything else a tool prints is not a diagnostic.
/// 1-based lines and columns; `note:` lines are added to the diagnostic before them.
#[must_use]
pub fn parse_compiler_output(
    output: &str,
    files: &[&str],
    columns: ColumnUnit,
    code: &str,
    text_of: TextOf<'_>,
) -> Vec<DiagnosticEntry> {
    let mut items: Vec<DiagnosticEntry> = Vec::new();
    for line in output.lines().map(str::trim_end) {
        let Some(found) = files.iter().find_map(|file| locate(line, file)) else {
            continue;
        };
        let (word, message) = severity_word(found.message);
        if matches!(word, Some("note" | "remark")) {
            if let Some(last) = items.last_mut() {
                last.message = bounded(&format!("{}\n{}", last.message, message));
            }
            continue;
        }
        if items.len() == MAX_ITEMS_PER_RUN {
            break;
        }
        let severity = match word {
            Some("warning") => DiagnosticSeverity::Warning,
            _ => DiagnosticSeverity::Error,
        };
        let (span_utf16, line_col) = match text_of(found.file) {
            Some(rope) => anchor_line(&rope, found.row, found.col, columns),
            None => (
                Utf16Span::default(),
                LineCol::new(
                    found.row.saturating_sub(1),
                    found.col.unwrap_or(1).saturating_sub(1),
                ),
            ),
        };
        items.push(DiagnosticEntry {
            file_path: found.file.to_string(),
            span_utf16,
            line_col,
            source: DiagnosticSource::Compiler,
            severity,
            code: code.to_string(),
            message: bounded(message),
        });
    }
    items
}

struct Located<'a> {
    file: &'a str,
    row: u32,
    col: Option<u32>,
    message: &'a str,
}

fn locate<'a>(line: &'a str, file: &'a str) -> Option<Located<'a>> {
    if file.is_empty() {
        return None;
    }
    // PHP: `PHP Parse error:  syntax error, unexpected '}' in a.php on line 3`.
    if let Some(at) = line.find(&format!(" in {file} on line ")) {
        let row = leading_number(&line[at + file.len() + 13..])?.0;
        let message = line[..at].split_once(": ").map_or(&line[..at], |(_, m)| m);
        return Some(Located {
            file,
            row,
            col: None,
            message: message.trim(),
        });
    }
    // The path as given, after a tool prefix (`luac: a.lua:3:`), or absolute (`/w/a.swift:3:`).
    let mut search = 0;
    while let Some(found) = line[search..].find(file) {
        let start = search + found;
        search = start + 1;
        // What precedes it in its word: nothing, or the directories of an absolute (or `./`)
        // spelling of the same path; never part of another name (`xa.cpp` is not `a.cpp`).
        let word_start = line[..start].rfind(' ').map_or(0, |space| space + 1);
        let prefix = &line[word_start..start];
        if !(prefix.is_empty()
            || (prefix.ends_with('/') && (prefix.starts_with('/') || prefix.starts_with('.'))))
        {
            continue;
        }
        let rest = &line[start + file.len()..];
        // Shells: `a.sh: line 3: syntax error near unexpected token`.
        if let Some(after) = rest.strip_prefix(": line ") {
            let (row, after) = leading_number(after)?;
            return Some(Located {
                file,
                row,
                col: None,
                message: after.strip_prefix(':').unwrap_or(after).trim(),
            });
        }
        let Some(after) = rest.strip_prefix(':') else {
            continue;
        };
        let Some((row, after)) = leading_number(after) else {
            continue;
        };
        let Some(after) = after.strip_prefix(':') else {
            continue;
        };
        let (col, after) = match leading_number(after) {
            Some((col, tail)) if tail.starts_with(':') => (Some(col), &tail[1..]),
            _ => (None, after),
        };
        return Some(Located {
            file,
            row,
            col,
            message: after.trim(),
        });
    }
    None
}

fn leading_number(text: &str) -> Option<(u32, &str)> {
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    let number = text[..digits].parse().ok()?;
    Some((number, &text[digits..]))
}

/// `error: x` → (`error`, `x`). Words that are not a severity stay in the message.
fn severity_word(message: &str) -> (Option<&'static str>, &str) {
    for (prefix, word) in [
        ("fatal error:", "error"),
        ("error:", "error"),
        ("warning:", "warning"),
        ("note:", "note"),
        ("remark:", "remark"),
    ] {
        if let Some(rest) = message.strip_prefix(prefix) {
            return (Some(word), rest.trim());
        }
    }
    (None, message)
}

/// A 1-based line and column, in `unit`, as a point of the checked text. Columns past the end
/// of the line stay on it.
fn anchor_line(rope: &Rope, row: u32, col: Option<u32>, unit: ColumnUnit) -> (Utf16Span, LineCol) {
    let line = (row.saturating_sub(1) as usize).min(rope.len_lines().saturating_sub(1));
    let line_start = rope.line_to_byte(line);
    let line_end = line_start + rope.line(line).len_bytes();
    let column = col.unwrap_or(1).saturating_sub(1) as usize;
    let byte = match unit {
        ColumnUnit::Utf8Bytes => line_start + column,
        ColumnUnit::Chars => {
            let first = rope.line_to_char(line);
            let last = first + rope.line(line).len_chars();
            rope.char_to_byte((first + column).min(last))
        }
    }
    .min(line_end);
    // A byte column inside a character points at that character.
    let byte = rope.char_to_byte(rope.byte_to_char(byte));
    let at = Utf8ByteOffset::new(byte as u32);
    anchor_utf8(rope, Utf8Span::new(at, at))
}

/// `vitest run --reporter=json` output: one entry per failed test, and per test file that
/// could not run at all. Paths in the report are absolute inside `workspace`.
#[must_use]
pub fn parse_vitest(stdout: &str, workspace: &Path) -> Vec<DiagnosticEntry> {
    let Some(report) = vitest_report(stdout) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for file in report["testResults"].as_array().into_iter().flatten() {
        let path = relative(file["name"].as_str().unwrap_or_default(), workspace);
        let mut failed_tests = 0;
        for test in file["assertionResults"].as_array().into_iter().flatten() {
            if test["status"] != "failed" {
                continue;
            }
            failed_tests += 1;
            let failure = test["failureMessages"]
                .as_array()
                .and_then(|messages| messages.first())
                .and_then(Value::as_str)
                .unwrap_or_default();
            items.push(test_failure(
                &path,
                &format!(
                    "{}: {}",
                    test["fullName"].as_str().unwrap_or_default(),
                    first_lines(failure, 6)
                ),
            ));
        }
        if file["status"] == "failed" && failed_tests == 0 {
            items.push(test_failure(
                &path,
                &first_lines(file["message"].as_str().unwrap_or("test file failed"), 8),
            ));
        }
    }
    items.truncate(MAX_ITEMS_PER_RUN);
    items
}

/// A successful exit proves coverage only when tests passed and every requested file ran.
pub(super) fn require_vitest_coverage(
    stdout: &str,
    workspace: &Path,
    required: &[String],
) -> Result<(), DiagnosticEntry> {
    let Some(report) = vitest_report(stdout) else {
        return Err(test_failure(
            "",
            "Vitest did not provide a readable test report.",
        ));
    };
    match (
        report["numTotalTests"].as_u64(),
        report["numPassedTests"].as_u64(),
    ) {
        (Some(0), _) => return Err(test_failure("", "Vitest did not execute any tests.")),
        (Some(total), Some(passed)) if total == passed && report["numFailedTests"] == 0 => {}
        _ => {
            return Err(test_failure(
                "",
                "Vitest did not report that all required tests ran and passed.",
            ))
        }
    }

    let mut passed_files = std::collections::BTreeSet::new();
    for file in report["testResults"].as_array().into_iter().flatten() {
        if file["assertionResults"]
            .as_array()
            .is_some_and(|tests| tests.iter().any(|test| test["status"] == "passed"))
        {
            if let Some(path) = file["name"].as_str() {
                passed_files.insert(relative(path, workspace));
            }
        }
    }
    for test in required {
        if !passed_files.contains(test) {
            return Err(test_failure(
                test,
                "Vitest did not run the required test file.",
            ));
        }
    }
    if passed_files.is_empty() {
        return Err(test_failure(
            "",
            "Vitest did not report any passing test files.",
        ));
    }
    Ok(())
}

fn vitest_report(stdout: &str) -> Option<Value> {
    // The report is the JSON object on stdout; tests may print around it.
    let start = stdout.find("{\"numTotalTestSuites\"")?;
    serde_json::Deserializer::from_str(&stdout[start..])
        .into_iter::<Value>()
        .next()?
        .ok()
}

fn test_failure(path: &str, message: &str) -> DiagnosticEntry {
    DiagnosticEntry {
        file_path: path.to_string(),
        span_utf16: Utf16Span::default(),
        line_col: LineCol::default(),
        source: DiagnosticSource::TestRunner,
        severity: DiagnosticSeverity::Error,
        code: "test-failed".into(),
        message: bounded(message),
    }
}

fn relative(path: &str, workspace: &Path) -> String {
    let path = Path::new(path);
    let canonical = workspace.canonicalize().ok();
    path.strip_prefix(workspace)
        .ok()
        .or_else(|| {
            canonical
                .as_deref()
                .and_then(|root| path.strip_prefix(root).ok())
        })
        .map_or_else(
            || path.to_string_lossy().into_owned(),
            |relative| relative.to_string_lossy().replace('\\', "/"),
        )
}

fn anchor_utf8(rope: &Rope, span: Utf8Span) -> (Utf16Span, LineCol) {
    let len = rope.len_bytes() as u32;
    let clamp = |offset: Utf8ByteOffset| Utf8ByteOffset::new(offset.as_u32().min(len));
    let span = Utf8Span::new(clamp(span.start), clamp(span.end));
    match utf8_span_to_utf16(rope, span) {
        Ok(span_utf16) => (
            span_utf16,
            utf16_to_line_col(rope, span_utf16.start).unwrap_or_default(),
        ),
        Err(_) => (Utf16Span::default(), LineCol::default()),
    }
}

fn severity(text: &str) -> DiagnosticSeverity {
    match text {
        "error" | "fatal" => DiagnosticSeverity::Error,
        "warning" => DiagnosticSeverity::Warning,
        _ => DiagnosticSeverity::Information,
    }
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines().take(count).collect::<Vec<_>>().join("\n")
}

fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_MESSAGE_CHARS {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn biome_byte_spans_become_utf16_spans_of_the_checked_text() {
        let text = "const é𝄞 = 1; let x = 2;\n";
        let start = text.find("let").unwrap();
        let report = format!(
            r#"{{"diagnostics":[{{"category":"lint/style/useConst","severity":"error","description":"Use const.","location":{{"path":{{"file":"src/a.ts"}},"span":[{start},{}]}}}}]}}"#,
            start + 3
        );
        let rope = Rope::from_str(text);
        let items = parse_biome(&report, &|path| (path == "src/a.ts").then(|| rope.clone()));
        assert_eq!(items.len(), 1);
        let item = &items[0];
        // `é` is 2 bytes / 1 unit, `𝄞` 4 bytes / 2 units: 3 bytes more than units before `let`.
        assert_eq!(item.span_utf16.start.as_u32(), start as u32 - 3);
        assert_eq!(item.span_utf16.len_code_units(), 3);
        assert_eq!(item.line_col, LineCol::new(0, start as u32 - 3));
        assert_eq!(item.code, "lint/style/useConst");
        assert_eq!(item.severity, DiagnosticSeverity::Error);
    }

    #[test]
    fn tsc_lines_keep_their_continuations_and_utf16_columns() {
        let text = "// 𝄞\nconst a: number = \"x\";\n";
        let rope = Rope::from_str(text);
        let output = "src/a.ts(2,7): error TS2322: Type 'string' is not assignable to type 'number'.\n  Details here.\nnot a diagnostic\n";
        let items = parse_tsc(output, &|_| Some(rope.clone()));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].code, "TS2322");
        assert_eq!(items[0].line_col, LineCol::new(1, 6));
        // Line 2 starts after "// 𝄞\n": 3 + 2 + 1 = 6 UTF-16 units.
        assert_eq!(items[0].span_utf16.start.as_u32(), 6 + 6);
        assert!(items[0].message.ends_with("Details here."));
    }

    #[test]
    fn vitest_failures_name_the_test_and_its_message() {
        let report = r#"noise {"numTotalTestSuites":1,"numTotalTests":2,"numFailedTests":1,"testResults":[{"name":"/w/src/money.test.ts","status":"failed","message":"","assertionResults":[{"fullName":"adds","status":"failed","failureMessages":["AssertionError: expected 4 to be 3\n    at stack"]},{"fullName":"ok","status":"passed","failureMessages":[]}]},{"name":"/w/src/broken.test.ts","status":"failed","message":"SyntaxError: Unexpected token","assertionResults":[]}]} trailing"#;
        let items = parse_vitest(report, Path::new("/w"));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file_path, "src/money.test.ts");
        assert!(items[0]
            .message
            .starts_with("adds: AssertionError: expected 4 to be 3"));
        assert_eq!(items[1].message, "SyntaxError: Unexpected token");
    }

    #[test]
    fn compiler_lines_of_every_common_format_land_on_their_line() {
        let cpp = Rope::from_str("int main() {\n  int é = 1\n}\n");
        let text_of = |path: &str| (path == "src/a.cpp").then(|| cpp.clone());
        let output = "src/a.cpp: In function 'int main()':\n\
                      src/a.cpp:2:12: error: expected ';' at end of declaration\n\
                      src/a.cpp:1:1: note: to match this\n\
                      src/a.cpp:2:7: warning: unused variable 'é'\n\
                      1 error generated.\n";
        let items = parse_compiler_output(
            output,
            &["src/a.cpp"],
            ColumnUnit::Utf8Bytes,
            "C++",
            &text_of,
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].severity, DiagnosticSeverity::Error);
        assert_eq!(
            items[0].message,
            "expected ';' at end of declaration\nto match this"
        );
        // Byte 12 of `  int é = 1` is past `é` (2 bytes): UTF-16 column 10.
        assert_eq!(items[0].line_col, LineCol::new(1, 10));
        assert_eq!(items[1].severity, DiagnosticSeverity::Warning);
        assert_eq!(items[1].code, "C++");

        let none = |_: &str| None;
        let shell = parse_compiler_output(
            "run.sh: line 4: syntax error near unexpected token `fi'\n",
            &["run.sh"],
            ColumnUnit::Utf8Bytes,
            "Shell",
            &none,
        );
        assert_eq!(shell[0].line_col, LineCol::new(3, 0));
        let php = parse_compiler_output(
            "PHP Parse error:  syntax error, unexpected token \"}\" in web/a.php on line 7\nErrors parsing web/a.php\n",
            &["web/a.php"],
            ColumnUnit::Utf8Bytes,
            "PHP",
            &none,
        );
        assert_eq!(php.len(), 1);
        assert_eq!(php[0].line_col, LineCol::new(6, 0));
        assert_eq!(php[0].message, "syntax error, unexpected token \"}\"");
        let swift = parse_compiler_output(
            "/tmp/w/App/main.swift:3:5: error: expected expression\nluac: lib/x.lua:9: '=' expected near 'end'\n",
            &["App/main.swift", "lib/x.lua"],
            ColumnUnit::Utf8Bytes,
            "Swift",
            &none,
        );
        assert_eq!(swift.len(), 2);
        assert_eq!(swift[0].file_path, "App/main.swift");
        assert_eq!(swift[1].line_col, LineCol::new(8, 0));
        assert_eq!(swift[1].severity, DiagnosticSeverity::Error);
        // Another file with the same ending is not this one.
        assert!(parse_compiler_output(
            "xa.cpp:1:1: error: x\n",
            &["a.cpp"],
            ColumnUnit::Utf8Bytes,
            "C++",
            &none
        )
        .is_empty());
    }

    #[test]
    fn python_columns_count_characters() {
        let rope = Rope::from_str("x = '𝄞' +\n");
        let items = parse_compiler_output(
            "a.py:1:10: error: SyntaxError: invalid syntax\n",
            &["a.py"],
            ColumnUnit::Chars,
            "Python",
            &|_| Some(rope.clone()),
        );
        // 9 characters before, `𝄞` counting 2 UTF-16 units.
        assert_eq!(items[0].line_col, LineCol::new(0, 10));
    }
}
