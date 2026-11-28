//! Rust source → builder tree, with tree-sitter (keeps exact byte ranges and comments, which
//! `syn` would need a workspace-wide proc-macro2 feature for).

use std::ops::Range;

use tree_sitter::{Node as TsNode, Parser};

use crate::model::{Call, Element, Item, Node};

/// A function whose last expression is a GPUI element chain: something the builder can edit.
#[derive(Clone, Debug)]
pub struct Found {
    /// `Render for Workspace`, `MyView`, or empty for free functions.
    pub owner: String,
    pub name: String,
    /// Byte range of the tail expression.
    pub range: Range<usize>,
    /// Whitespace at the start of the tail expression's line.
    pub indent: String,
    pub root: Node,
    /// Source text of the expression when it was read, to detect edits made since.
    pub original: String,
    /// Comments inside the expression, so the writer can keep the ones the tree drops.
    pub comments: Vec<String>,
}

impl Found {
    pub fn label(&self) -> String {
        if self.owner.is_empty() { format!("fn {}", self.name) } else { format!("{} · {}", self.owner, self.name) }
    }
}

fn parser() -> Parser {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into()).expect("tree-sitter-rust matches tree-sitter");
    parser
}

/// Every editable function in `source`, in file order.
pub fn find(source: &str) -> Vec<Found> {
    let Some(tree) = parser().parse(source, None) else { return Vec::new() };
    let mut found = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == "function_item"
            && let Some(item) = editable_function(node, source)
        {
            found.push(item);
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    found.sort_by_key(|item| item.range.start);
    found
}

fn editable_function(function: TsNode, source: &str) -> Option<Found> {
    // Only UI functions: `render*`, or ones returning an element type.
    let name = text(function.child_by_field_name("name")?, source);
    let returns = function.child_by_field_name("return_type").map(|ty| text(ty, source)).unwrap_or_default();
    let returns_ui = ["IntoElement", "AnyElement", "Element", "Div", "Stateful<", "impl RenderOnce", "AnyView"]
        .iter()
        .any(|ty| returns.contains(ty));
    if !returns_ui && !name.starts_with("render") {
        return None;
    }
    let body = function.child_by_field_name("body")?;
    let tail = tail_expression(body)?;
    let root = parse_expr(tail, source);
    if !matches!(root, Node::Element(_)) {
        return None;
    }
    let name = name.to_string();
    let owner = owner_of(function, source);
    let mut comments = Vec::new();
    collect_comments(tail, source, &mut comments);
    Some(Found {
        owner,
        name,
        range: tail.start_byte()..tail.end_byte(),
        indent: line_indent(source, tail.start_byte()),
        root,
        original: text(tail, source).to_string(),
        comments,
    })
}

/// The block's final expression (no trailing `;`).
fn tail_expression(block: TsNode) -> Option<TsNode> {
    let mut cursor = block.walk();
    let last = block
        .named_children(&mut cursor)
        .filter(|child| !is_comment(child))
        .last()?;
    let statement = last.kind().ends_with("_statement") || last.kind().ends_with("_item") || last.kind() == "let_declaration";
    (!statement).then_some(last)
}

fn owner_of(function: TsNode, source: &str) -> String {
    let mut node = function.parent();
    while let Some(current) = node {
        if current.kind() == "impl_item" {
            let ty = current.child_by_field_name("type").map(|ty| text(ty, source)).unwrap_or_default();
            return match current.child_by_field_name("trait") {
                Some(trait_name) => format!("{} for {ty}", text(trait_name, source)),
                None => ty.to_string(),
            };
        }
        node = current.parent();
    }
    String::new()
}

fn is_comment(node: &TsNode) -> bool {
    matches!(node.kind(), "line_comment" | "block_comment")
}

fn collect_comments(node: TsNode, source: &str, out: &mut Vec<String>) {
    if is_comment(&node) {
        out.push(text(node, source).trim_end().to_string());
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_comments(child, source, out);
    }
}

fn text<'a>(node: TsNode, source: &'a str) -> &'a str {
    &source[node.start_byte()..node.end_byte()]
}

/// Whitespace at the start of the line containing `offset`.
pub fn line_indent(source: &str, offset: usize) -> String {
    let line_start = source[..offset].rfind('\n').map_or(0, |ix| ix + 1);
    source[line_start..].chars().take_while(|ch| *ch == ' ' || *ch == '\t').collect()
}

/// Newlines inside string literals are stored as this character so re-indenting never
/// changes a string's contents; `codegen::generate` turns them back into `\n`.
pub const STRING_NEWLINE: char = '\u{E000}';
/// Starts an argument that was written on its own line, so the writer keeps that layout.
pub const OWN_LINE: char = '\u{E001}';

/// Node text with continuation lines dedented by the indentation of its first line, so it can
/// be re-indented wherever the writer puts it. Lines inside string literals are left alone.
fn capture(node: TsNode, source: &str) -> String {
    let base = line_indent(source, node.start_byte());
    let mut strings = Vec::new();
    collect_strings(node, &mut strings);
    let start = node.start_byte();
    let raw = text(node, source);
    let mut out = String::with_capacity(raw.len());
    let mut offset = start;
    for (ix, line) in raw.split('\n').enumerate() {
        let in_string = strings.iter().any(|range: &Range<usize>| range.start < offset && offset < range.end);
        if ix > 0 {
            out.push(if in_string { STRING_NEWLINE } else { '\n' });
        }
        if ix > 0 && !in_string {
            out.push_str(line.strip_prefix(base.as_str()).unwrap_or(line.trim_start()));
        } else {
            out.push_str(line);
        }
        offset += line.len() + 1;
    }
    out
}

fn collect_strings(node: TsNode, out: &mut Vec<Range<usize>>) {
    if matches!(node.kind(), "string_literal" | "raw_string_literal") {
        out.push(node.start_byte()..node.end_byte());
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_strings(child, out);
    }
}

fn arguments(arguments: TsNode, source: &str) -> Vec<String> {
    let mut cursor = arguments.walk();
    arguments
        .named_children(&mut cursor)
        .filter(|child| !is_comment(child))
        .map(|child| {
            let line_start = source[..child.start_byte()].rfind('\n').map_or(0, |ix| ix + 1);
            let own_line = source[line_start..child.start_byte()].trim().is_empty();
            let text = capture(child, source);
            if own_line { format!("{OWN_LINE}{text}") } else { text }
        })
        .collect()
}

/// Constructors that look like calls but are not elements.
const NOT_ELEMENTS: &[&str] = &["Some", "Ok", "Err", "Box::new", "Rc::new", "Arc::new", "String::from", "px", "rems", "relative"];

pub fn parse_expr(node: TsNode, source: &str) -> Node {
    let code = || Node::Code(capture(node, source));
    if node.kind() != "call_expression" {
        return code();
    }
    let (Some(function), Some(args)) = (node.child_by_field_name("function"), node.child_by_field_name("arguments")) else {
        return code();
    };
    let (receiver_call, turbofish) = match function.kind() {
        "field_expression" => (Some(function), None),
        "generic_function" => {
            let inner = function.child_by_field_name("function");
            match inner {
                Some(inner) if inner.kind() == "field_expression" => {
                    (Some(inner), function.child_by_field_name("type_arguments").map(|ty| text(ty, source).to_string()))
                }
                _ => (None, None),
            }
        }
        _ => (None, None),
    };
    match receiver_call {
        Some(field) => {
            let (Some(value), Some(name)) = (field.child_by_field_name("value"), field.child_by_field_name("field")) else {
                return code();
            };
            let Node::Element(mut element) = parse_expr(value, source) else { return code() };
            let name = text(name, source).to_string();
            let mut cursor = args.walk();
            let arg_nodes: Vec<TsNode> = args.named_children(&mut cursor).filter(|child| !is_comment(child)).collect();
            if name == "child" && turbofish.is_none() && arg_nodes.len() == 1 {
                element.items.push(Item::Child(parse_expr(arg_nodes[0], source)));
            } else {
                element.items.push(Item::Call(Call { name, turbofish, args: arguments(args, source) }));
            }
            Node::Element(element)
        }
        None if matches!(function.kind(), "identifier" | "scoped_identifier") => {
            let ctor = text(function, source).to_string();
            if NOT_ELEMENTS.contains(&ctor.as_str()) {
                return code();
            }
            Node::Element(Element { ctor, args: arguments(args, source), items: Vec::new() })
        }
        None => code(),
    }
}

/// Parses a standalone expression (used for pasted code and tests).
pub fn parse_expression(expr: &str) -> Node {
    parse_expression_at(expr, "")
}

/// Same, for code whose continuation lines are indented as if it started after `indent`.
pub fn parse_expression_at(expr: &str, indent: &str) -> Node {
    let source = format!("fn f() {{\n{indent}{expr}\n}}");
    let Some(tree) = parser().parse(&source, None) else { return Node::Code(expr.to_string()) };
    let function = tree.root_node().named_child(0);
    match function.and_then(|function| tail_expression(function.child_by_field_name("body")?)) {
        Some(tail) => parse_expr(tail, &source),
        None => Node::Code(expr.to_string()),
    }
}
