//! Project native grammar nodes into the shared search and impact contracts.
use super::*;
use tree_sitter::Node;

#[derive(Debug, Default, Clone)]
pub(super) struct Projection {
    pub nodes: Vec<AstNode>,
    pub references: BTreeSet<String>,
    pub exports: BTreeSet<String>,
    pub members: Vec<(Utf8Span, String, Utf8Span)>,
}

fn text(rope: &Rope, node: Node<'_>) -> String {
    rope.byte_slice(node.byte_range()).to_string()
}

fn span(node: Node<'_>) -> Utf8Span {
    Utf8Span::new(
        Utf8ByteOffset::new(node.start_byte() as u32),
        Utf8ByteOffset::new(node.end_byte() as u32),
    )
}

fn entry(rope: &Rope, node: Node<'_>, kind: AstNodeKind) -> AstNode {
    let mut hash = blake3::Hasher::new();
    for chunk in rope.byte_slice(node.byte_range()).chunks() {
        hash.update(chunk.as_bytes());
    }
    AstNode {
        kind,
        span_utf8: span(node),
        start_point: node.start_position().into(),
        end_point: node.end_position().into(),
        node_blake3_hash: hash.finalize().to_hex().to_string(),
    }
}

// Use a cursor rather than recursive Rust calls on deeply nested input.
fn walk<'a>(root: Node<'a>, mut visit: impl FnMut(Node<'a>)) {
    let mut cursor = root.walk();
    loop {
        visit(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

fn references(rope: &Rope, node: Node<'_>) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    walk(node, |child| {
        if matches!(
            child.kind(),
            "identifier" | "type_identifier" | "shorthand_property_identifier"
        ) {
            names.insert(text(rope, child));
        }
    });
    names
}

fn module_statement(rope: &Rope, node: Node<'_>) -> AstNodeKind {
    let source = node
        .child_by_field_name("source")
        .map(|n| text(rope, n).trim_matches(['\'', '"']).to_owned());
    let mut names = Vec::new();
    let mut wildcard = false;
    walk(node, |part| match part.kind() {
        "import_specifier" | "export_specifier" => {
            if let Some(name) = part.child_by_field_name("name") {
                names.push(text(rope, name));
            }
        }
        "namespace_import" | "namespace_export" => wildcard = true,
        "identifier" if part.parent().is_some_and(|p| p.kind() == "import_clause") => {
            wildcard = true
        }
        _ => {}
    });
    // The local name of a default or namespace import does not identify a
    // declaration in the target. An empty set makes the edge file-wide.
    if wildcard {
        names.clear();
    }
    if node.kind() == "import_statement" {
        AstNodeKind::ImportStatement {
            imported_symbols: names,
            source_specifier: source.unwrap_or_default(),
        }
    } else {
        AstNodeKind::ExportStatement {
            exported_symbols: names,
            reexport_source: source,
        }
    }
}

impl Projection {
    fn declaration(
        &mut self,
        rope: &Rope,
        outer: Node<'_>,
        node: Node<'_>,
        language: SupportedAstLanguage,
    ) {
        let exported = outer.kind() == "export_statement";
        let kind = match node.kind() {
            "function_declaration" | "generator_function_declaration" | "function_signature" => {
                SymbolKind::Function
            }
            "abstract_class_declaration" | "class_declaration" => SymbolKind::Class,
            "interface_declaration" => SymbolKind::Interface,
            "type_alias_declaration" => SymbolKind::TypeAlias,
            "lexical_declaration" | "variable_declaration" => {
                let mut cursor = node.walk();
                let bindings: Vec<_> = node
                    .named_children(&mut cursor)
                    .filter(|n| n.kind() == "variable_declarator")
                    .collect();
                for binding in &bindings {
                    let owner = if bindings.len() == 1 { outer } else { *binding };
                    let kind = match binding.child_by_field_name("value").map(|v| v.kind()) {
                        Some("arrow_function" | "function_expression" | "generator_function") => {
                            SymbolKind::Function
                        }
                        _ => SymbolKind::ConstOrVariable,
                    };
                    self.symbol(rope, owner, *binding, kind, exported, language);
                }
                return;
            }
            _ => {
                self.references.extend(references(rope, outer));
                self.nodes.push(entry(rope, outer, AstNodeKind::Statement));
                return;
            }
        };
        self.symbol(rope, outer, node, kind, exported, language);
        if kind == SymbolKind::Class {
            if let Some(body) = node.child_by_field_name("body") {
                let mut cursor = body.walk();
                for member in body.named_children(&mut cursor) {
                    if let Some(name) = member
                        .child_by_field_name("name")
                        .or_else(|| member.child_by_field_name("property"))
                    {
                        self.members
                            .push((span(outer), text(rope, name), span(member)));
                    }
                }
            }
        }
    }

    fn symbol(
        &mut self,
        rope: &Rope,
        outer: Node<'_>,
        node: Node<'_>,
        mut kind: SymbolKind,
        exported: bool,
        language: SupportedAstLanguage,
    ) {
        let Some(id) = node
            .child_by_field_name("name")
            .filter(|id| matches!(id.kind(), "identifier" | "type_identifier"))
        else {
            self.nodes.push(entry(rope, outer, AstNodeKind::Statement));
            return;
        };
        let name = text(rope, id);
        if kind == SymbolKind::Function
            && language == SupportedAstLanguage::Tsx
            && name.starts_with(char::is_uppercase)
        {
            kind = SymbolKind::ReactComponent;
        }
        let mut refs = references(rope, node);
        refs.remove(&name);
        self.references.extend(refs.iter().cloned());
        self.nodes.push(entry(
            rope,
            outer,
            AstNodeKind::SymbolDeclaration {
                name,
                kind,
                exported,
                referenced_identifiers: refs.into_iter().collect(),
            },
        ));
    }
}

pub(super) fn project(root: Node<'_>, rope: &Rope, language: SupportedAstLanguage) -> Projection {
    let mut out = Projection::default();
    if matches!(
        language,
        SupportedAstLanguage::Json | SupportedAstLanguage::Css
    ) {
        walk(root, |node| {
            let (kind, name) = match node.kind() {
                "pair" => (SymbolKind::JsonKey, node.child_by_field_name("key")),
                "rule_set" => (SymbolKind::CssSelector, node.named_child(0)),
                _ => return,
            };
            if let Some(key) = name {
                let raw = text(rope, key);
                let name = if kind == SymbolKind::JsonKey {
                    serde_json::from_str(&raw).unwrap_or(raw)
                } else {
                    raw
                };
                out.nodes.push(entry(
                    rope,
                    node,
                    AstNodeKind::SymbolDeclaration {
                        name,
                        kind,
                        exported: false,
                        referenced_identifiers: Vec::new(),
                    },
                ));
            }
        });
    } else {
        let mut exported_locals = BTreeSet::new();
        let mut cursor = root.walk();
        for outer in root.named_children(&mut cursor) {
            if outer.is_error() {
                // Incomplete expressions can swallow a following export. Reparse
                // the suffix as a program, retaining the original coordinates.
                recover_suffix(&mut out, rope, outer, language);
                continue;
            }
            let mut node = outer;
            if outer.kind() == "export_statement" {
                if let Some(decl) = outer.child_by_field_name("declaration") {
                    node = decl;
                }
            }
            if node.kind() == "ambient_declaration" {
                if let Some(inner) = node.named_child(0) {
                    node = inner;
                }
            }
            match node.kind() {
                "import_statement" | "export_statement" => {
                    if node.kind() == "export_statement" {
                        walk(node, |part| {
                            if part.kind() == "export_specifier" {
                                if let Some(name) = part.child_by_field_name("name") {
                                    out.exports.insert(text(
                                        rope,
                                        part.child_by_field_name("alias").unwrap_or(name),
                                    ));
                                    if node.child_by_field_name("source").is_none() {
                                        exported_locals.insert(text(rope, name));
                                    }
                                }
                            }
                        });
                    }
                    out.nodes
                        .push(entry(rope, outer, module_statement(rope, node)))
                }
                "comment" => out
                    .nodes
                    .push(entry(rope, outer, AstNodeKind::CommentOrBlank)),
                _ => out.declaration(rope, outer, node, language),
            }
        }
        for entry in &mut out.nodes {
            if let AstNodeKind::SymbolDeclaration { name, exported, .. } = &mut entry.kind {
                *exported |= exported_locals.contains(name);
            }
        }
    }
    if root.has_error() {
        let mut error_end = 0;
        walk(root, |node| {
            // Nested ERRORs belong to the same recovery region.
            if node.start_byte() >= error_end && (node.is_error() || node.is_missing()) {
                error_end = node.end_byte();
                let reason = if node.is_missing() {
                    format!("Missing {}", node.kind())
                } else {
                    "Unexpected syntax".to_owned()
                };
                out.nodes
                    .push(entry(rope, node, AstNodeKind::Error { reason }));
            }
        });
        out.nodes.sort_by_key(|node| node.span_utf8.start.as_u32());
    }
    out
}

fn recover_suffix(
    out: &mut Projection,
    rope: &Rope,
    error: Node<'_>,
    language: SupportedAstLanguage,
) {
    let mut cursor = error.walk();
    let Some(start) = error.named_children(&mut cursor).find(|child| {
        child.start_position().row > error.start_position().row
            && child.start_position().column == 0
    }) else {
        return;
    };
    let mut parser = tree_sitter::Parser::new();
    let range = tree_sitter::Range {
        start_byte: start.start_byte(),
        start_point: start.start_position(),
        end_byte: error.end_byte(),
        end_point: error.end_position(),
    };
    if parser.set_language(&error.language()).is_err()
        || parser.set_included_ranges(&[range]).is_err()
    {
        return;
    }
    let provider = RopeTextProvider::new(rope);
    if let Some(tree) =
        parser.parse_with_options(&mut |offset, _| provider.bytes_at(offset), None, None)
    {
        if !tree.root_node().has_error() {
            let suffix = project(tree.root_node(), rope, language);
            out.nodes.extend(suffix.nodes);
            out.references.extend(suffix.references);
            out.members.extend(suffix.members);
            out.exports.extend(suffix.exports);
        }
    }
}
