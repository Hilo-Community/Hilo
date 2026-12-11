//! Resolve edit anchors from Tree-sitter declarations and class bodies.

use context_engine::{SymbolKind, SyntaxTree};
use host_core::{ropey::Rope, Utf8ByteOffset, Utf8Span};

/// A resolved symbol: its block in the text and what the syntax tree says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolBlock {
    pub span_utf8: Utf8Span,
    /// Exact syntax range before line-oriented whitespace expansion.
    pub node_span_utf8: Utf8Span,
    /// `None` for a class member, which has no standalone SymbolKind.
    pub kind: Option<SymbolKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockLookup {
    Found(SymbolBlock),
    NotFound,
    /// Several top-level declarations have this name and nothing tells them apart.
    Ambiguous,
}

/// Keep indentation and the line ending for line-oriented edits, without
/// extending into a neighbouring declaration or a trailing comment.
fn edit_span(text: &str, span: Utf8Span) -> Utf8Span {
    let mut start = span.start.as_usize();
    let mut end = span.end.as_usize();
    let line = text[..start].rfind('\n').map_or(0, |i| i + 1);
    if text[line..start].trim().is_empty() {
        start = line;
    }
    if let Some((rest, _)) = text[end..].split_once('\n') {
        if rest.trim().is_empty() {
            end += rest.len() + 1;
        }
    }
    Utf8Span::new(
        Utf8ByteOffset::new(start as u32),
        Utf8ByteOffset::new(end as u32),
    )
}

/// Compatibility helper for callers with a TypeScript declaration offset.
/// Callers with an existing tree can use the declaration span directly.
#[must_use]
pub fn block_end(text: &str, start: usize) -> usize {
    let rope = Rope::from_str(text);
    let tree = super::compiler::parse(&rope, "buffer.ts");
    tree.symbols()
        .into_iter()
        .find_map(|symbol| {
            let span = edit_span(text, symbol.span_utf8);
            (span.start.as_usize() == start || symbol.span_utf8.start.as_usize() == start)
                .then_some(span.end.as_usize())
        })
        .unwrap_or(start)
}

pub fn resolve_symbol(rope: &Rope, tree: &SyntaxTree, fqn: &str, hint: Option<u32>) -> BlockLookup {
    let text = rope.to_string();
    let (head, member) = fqn
        .split_once('.')
        .map_or((fqn, None), |(head, member)| (head, Some(member)));
    let mut candidates = Vec::new();
    for symbol in tree.symbols().into_iter().filter(|s| s.name == head) {
        if let Some(member) = member {
            for span in tree.member_spans(symbol.span_utf8, member) {
                candidates.push(SymbolBlock {
                    span_utf8: edit_span(&text, span),
                    node_span_utf8: span,
                    kind: None,
                });
            }
        } else {
            candidates.push(SymbolBlock {
                span_utf8: edit_span(&text, symbol.span_utf8),
                node_span_utf8: symbol.span_utf8,
                kind: Some(symbol.kind),
            });
        }
    }
    if candidates.is_empty() {
        return BlockLookup::NotFound;
    }
    if candidates.len() > 1 {
        candidates.retain(|block| {
            hint.is_some_and(|byte| {
                block.span_utf8.start.as_u32() <= byte && byte < block.span_utf8.end.as_u32()
            })
        });
    }
    if candidates.len() == 1 {
        BlockLookup::Found(candidates.remove(0))
    } else {
        BlockLookup::Ambiguous
    }
}

pub fn enclosing_symbol(
    text: &str,
    tree: &SyntaxTree,
    start: usize,
    end: usize,
) -> Option<(String, Utf8Span)> {
    tree.symbols().into_iter().find_map(|symbol| {
        let span = edit_span(text, symbol.span_utf8);
        (span.start.as_usize() <= start && end <= span.end.as_usize())
            .then_some((symbol.name, span))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use context_engine::{IncrementalAstParser, RopeTextProvider, SupportedAstLanguage};

    fn tree(rope: &Rope) -> SyntaxTree {
        IncrementalAstParser::new().parse_with(
            SupportedAstLanguage::TypeScript,
            &RopeTextProvider::new(rope),
            None,
        )
    }

    fn block_text(source: &str, fqn: &str) -> String {
        let rope = Rope::from_str(source);
        match resolve_symbol(&rope, &tree(&rope), fqn, None) {
            BlockLookup::Found(block) => {
                source[block.span_utf8.start.as_usize()..block.span_utf8.end.as_usize()].to_string()
            }
            other => panic!("{fqn}: {other:?}"),
        }
    }

    #[test]
    fn a_function_block_ends_at_its_closing_brace_despite_braces_in_strings_and_comments() {
        let source = "import x from \"y\";\n\nexport function add(a: number, b: number): number {\n  const s = \"}\"; // }\n  /* } */\n  return a + b + `${\"}\"}`.length;\n}\n\nexport const after = 1;\n";
        assert_eq!(
            block_text(source, "add"),
            "export function add(a: number, b: number): number {\n  const s = \"}\"; // }\n  /* } */\n  return a + b + `${\"}\"}`.length;\n}\n"
        );
        assert_eq!(block_text(source, "after"), "export const after = 1;\n");
    }

    #[test]
    fn multi_line_signatures_and_continued_expressions_stay_in_one_block() {
        let source = "export function f(\n  a: number,\n): number {\n  return a;\n}\nexport const g = (a: number) =>\n  a * 2;\nconst h = 3;\n";
        assert_eq!(
            block_text(source, "f"),
            "export function f(\n  a: number,\n): number {\n  return a;\n}\n"
        );
        assert_eq!(
            block_text(source, "g"),
            "export const g = (a: number) =>\n  a * 2;\n"
        );
    }

    #[test]
    fn class_members_are_found_inside_their_class_only() {
        let source = "export class Money {\n  constructor(readonly cents: number) {}\n  add(other: Money): Money {\n    return new Money(this.cents + other.cents);\n  }\n  static zero(): Money {\n    return new Money(0);\n  }\n}\nfunction add() {}\n";
        assert_eq!(
            block_text(source, "Money.add"),
            "  add(other: Money): Money {\n    return new Money(this.cents + other.cents);\n  }\n"
        );
        assert_eq!(
            block_text(source, "Money.zero"),
            "  static zero(): Money {\n    return new Money(0);\n  }\n"
        );
        let rope = Rope::from_str(source);
        assert_eq!(
            resolve_symbol(&rope, &tree(&rope), "Money.missing", None),
            BlockLookup::NotFound
        );
    }

    #[test]
    fn same_line_declarations_and_regex_literals_do_not_move_anchors() {
        let code = "const braces = /[}]/; function real() { return /[{}]/; } const next = 1;";
        assert_eq!(
            block_text(code, "real"),
            "function real() { return /[{}]/; }"
        );
        let text = "/*\nfunction fake() {}\n*/\nconst value = 2;";
        let rope = Rope::from_str(text);
        assert_eq!(
            resolve_symbol(&rope, &tree(&rope), "fake", None),
            BlockLookup::NotFound
        );
    }

    #[test]
    fn duplicate_names_are_ambiguous_unless_the_hint_points_at_one() {
        let source = "function dup() {\n  return 1;\n}\nfunction dup() {\n  return 2;\n}\n";
        let rope = Rope::from_str(source);
        let tree = tree(&rope);
        assert_eq!(
            resolve_symbol(&rope, &tree, "dup", None),
            BlockLookup::Ambiguous
        );
        let second = source.rfind("function dup").unwrap() as u32;
        let BlockLookup::Found(block) = resolve_symbol(&rope, &tree, "dup", Some(second)) else {
            panic!()
        };
        assert_eq!(block.span_utf8.start.as_u32(), second);
    }
}
