//! Symbols, AST nodes, the incremental `SyntaxTree` and its parser (`LOT-007`).

use super::*;

/// Categories of symbols extracted from the syntax tree (`LOT-007`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SymbolKind {
    Function,
    ReactComponent,
    Class,
    Interface,
    TypeAlias,
    ConstOrVariable,
    CssSelector,
    JsonKey,
}

impl SymbolKind {
    #[must_use]
    pub const fn sexp_tag(self) -> &'static str {
        match self {
            Self::Function => "function_declaration",
            Self::ReactComponent => "react_component_declaration",
            Self::Class => "class_declaration",
            Self::Interface => "interface_declaration",
            Self::TypeAlias => "type_alias_declaration",
            Self::ConstOrVariable => "lexical_declaration",
            Self::CssSelector => "rule_set",
            Self::JsonKey => "pair",
        }
    }
}

/// AST node kinds inside a `SyntaxTree` (`LOT-007`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AstNodeKind {
    SymbolDeclaration {
        name: String,
        kind: SymbolKind,
        exported: bool,
        referenced_identifiers: Vec<String>,
    },
    ImportStatement {
        imported_symbols: Vec<String>,
        source_specifier: String,
    },
    ExportStatement {
        exported_symbols: Vec<String>,
        reexport_source: Option<String>,
    },
    Statement,
    CommentOrBlank,
    /// Isolated syntax error node (`ERROR` in Tree-sitter) preserving all surrounding valid symbols.
    Error {
        reason: String,
    },
}

/// A projected syntax node inside a `SyntaxTree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AstNode {
    pub kind: AstNodeKind,
    pub span_utf8: Utf8Span,
    pub start_point: Point,
    pub end_point: Point,
    pub node_blake3_hash: String,
}

/// Extracted symbol summary with byte/line ranges and `blake3` node hash (`LOT-007`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub exported: bool,
    pub span_utf8: Utf8Span,
    pub start_point: Point,
    pub end_point: Point,
    pub node_blake3_hash: String,
    pub referenced_identifiers: Vec<String>,
}

/// Extracted `import` statement edge from a parsed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportDeclaration {
    pub imported_symbols: Vec<String>,
    pub source_specifier: String,
    pub span_utf8: Utf8Span,
}

use std::sync::{Arc, OnceLock};
use tree_sitter::{Parser, Tree};

/// A native syntax tree and an O(1) snapshot of the rope it parsed. Materialize
/// the search index only when a consumer asks for it, never during an edit.
#[derive(Debug, Clone)]
pub struct SyntaxTree {
    pub language: SupportedAstLanguage,
    tree: Tree,
    source: Rope,
    projection: OnceLock<Arc<extract::Projection>>,
    edited: bool,
}

impl SyntaxTree {
    pub(super) fn projection(&self) -> &extract::Projection {
        assert!(
            !self.edited,
            "reparse the edited tree before reading its index"
        );
        self.projection.get_or_init(|| {
            Arc::new(extract::project(
                self.tree.root_node(),
                &self.source,
                self.language,
            ))
        })
    }

    #[must_use]
    pub fn nodes(&self) -> &[AstNode] {
        &self.projection().nodes
    }

    #[must_use]
    pub fn has_error(&self) -> bool {
        self.tree.root_node().has_error()
    }

    #[must_use]
    pub fn error_count(&self) -> usize {
        self.nodes()
            .iter()
            .filter(|n| matches!(n.kind, AstNodeKind::Error { .. }))
            .count()
    }

    /// Edit coordinates refer to the document immediately before this edit.
    pub fn edit(&mut self, edit: &InputEdit) {
        self.tree.edit(&tree_sitter::InputEdit {
            start_byte: edit.start_byte.as_usize(),
            old_end_byte: edit.old_end_byte.as_usize(),
            new_end_byte: edit.new_end_byte.as_usize(),
            start_position: edit.start_position.into(),
            old_end_position: edit.old_end_position.into(),
            new_end_position: edit.new_end_position.into(),
        });
        self.edited = true;
        self.projection.take();
    }

    #[must_use]
    pub fn to_sexp(&self) -> String {
        self.tree.root_node().to_sexp()
    }

    /// Direct class members only. Duplicates are retained for ambiguity checks.
    #[must_use]
    pub fn member_spans(&self, class: Utf8Span, name: &str) -> Vec<Utf8Span> {
        self.projection()
            .members
            .iter()
            .filter_map(|(owner, key, span)| (*owner == class && key == name).then_some(*span))
            .collect()
    }

    /// Extract all symbols from the syntax tree with their byte/line ranges and `blake3` hashes.
    #[must_use]
    pub fn symbols(&self) -> Vec<ExtractedSymbol> {
        self.nodes()
            .iter()
            .filter_map(|node| match &node.kind {
                AstNodeKind::SymbolDeclaration {
                    name,
                    kind,
                    exported,
                    referenced_identifiers,
                } => Some(ExtractedSymbol {
                    name: name.clone(),
                    kind: *kind,
                    exported: *exported,
                    span_utf8: node.span_utf8,
                    start_point: node.start_point,
                    end_point: node.end_point,
                    node_blake3_hash: node.node_blake3_hash.clone(),
                    referenced_identifiers: referenced_identifiers.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Extract all import statements from the syntax tree.
    #[must_use]
    pub fn imports(&self) -> Vec<ImportDeclaration> {
        self.nodes()
            .iter()
            .filter_map(|node| match &node.kind {
                AstNodeKind::ImportStatement {
                    imported_symbols,
                    source_specifier,
                }
                | AstNodeKind::ExportStatement {
                    exported_symbols: imported_symbols,
                    reexport_source: Some(source_specifier),
                } => Some(ImportDeclaration {
                    imported_symbols: imported_symbols.clone(),
                    source_specifier: source_specifier.clone(),
                    span_utf8: node.span_utf8,
                }),
                _ => None,
            })
            .collect()
    }

    #[must_use]
    pub fn all_referenced_identifiers(&self, _rope: &Rope) -> BTreeSet<String> {
        self.projection().references.clone()
    }
}

#[derive(Default)]
pub struct IncrementalAstParser {
    parser: Parser,
    language: Option<SupportedAstLanguage>,
    last_reparse_line_count: usize,
}

impl std::fmt::Debug for IncrementalAstParser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncrementalAstParser")
            .field("language", &self.language)
            .finish_non_exhaustive()
    }
}

impl IncrementalAstParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Rows with structural changes since the previous parse. A rename can
    /// leave the syntax unchanged while still invalidating the symbol index.
    #[must_use]
    pub const fn last_reparse_line_count(&self) -> usize {
        self.last_reparse_line_count
    }

    pub fn parse_with(
        &mut self,
        language: SupportedAstLanguage,
        provider: &RopeTextProvider<'_>,
        old_tree: Option<&SyntaxTree>,
    ) -> SyntaxTree {
        if self.language != Some(language) {
            let grammar = match language {
                SupportedAstLanguage::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
                SupportedAstLanguage::Tsx => tree_sitter_typescript::LANGUAGE_TSX,
                SupportedAstLanguage::JavaScript => tree_sitter_javascript::LANGUAGE,
                SupportedAstLanguage::Json => tree_sitter_json::LANGUAGE,
                SupportedAstLanguage::Css => tree_sitter_css::LANGUAGE,
            };
            self.parser
                .set_language(&grammar.into())
                .expect("bundled Tree-sitter grammar ABI");
            self.language = Some(language);
        }
        let old = old_tree
            .filter(|tree| tree.language == language && tree.edited)
            .map(|tree| &tree.tree);
        let tree = self
            .parser
            .parse_with_options(&mut |offset, _| provider.bytes_at(offset), old, None)
            .expect("a grammar is set and parsing has no cancellation callback");
        self.last_reparse_line_count = old.map_or_else(
            || provider.rope().len_lines(),
            |before| {
                before
                    .changed_ranges(&tree)
                    .map(|range| range.end_point.row - range.start_point.row + 1)
                    .sum()
            },
        );
        SyntaxTree {
            language,
            tree,
            source: provider.rope().clone(),
            projection: OnceLock::new(),
            edited: false,
        }
    }
}
