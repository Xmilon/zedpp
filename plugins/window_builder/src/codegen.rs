//! Builder tree → Rust source, laid out the way rustfmt lays out builder chains.

use crate::model::{Call, Element, Item, Node};

const INDENT: &str = "    ";
/// rustfmt's default `chain_width`.
const ONE_LINE: usize = 60;

/// Source for `node`; `indent` is the indentation of the line it starts on (the first line is
/// not indented, continuation lines are).
pub fn generate(node: &Node, indent: &str) -> String {
    generate_inner(node, indent).replace(crate::parse::STRING_NEWLINE, "\n").replace(crate::parse::OWN_LINE, "")
}

fn generate_inner(node: &Node, indent: &str) -> String {
    match node {
        Node::Code(code) => reindent(code, indent),
        Node::Element(element) => element_code(element, indent),
    }
}

fn reindent(text: &str, indent: &str) -> String {
    let mut lines = text.split('\n');
    let mut out = lines.next().unwrap_or_default().to_string();
    for line in lines {
        out.push('\n');
        if !line.is_empty() {
            out.push_str(indent);
        }
        out.push_str(line);
    }
    out
}

fn args_code(args: &[String], indent: &str) -> String {
    use crate::parse::OWN_LINE;
    if args.iter().any(|arg| arg.starts_with(OWN_LINE)) {
        let deeper = format!("{indent}{INDENT}");
        let mut out = String::new();
        for arg in args {
            out.push_str(&format!("\n{deeper}{},", reindent(arg.trim_start_matches(OWN_LINE), &deeper)));
        }
        out.push('\n');
        out.push_str(indent);
        return out;
    }
    args.iter().map(|arg| reindent(arg, indent)).collect::<Vec<_>>().join(", ")
}

/// Code text for display (markers removed, real newlines).
pub fn display(text: &str) -> String {
    text.trim_start_matches(crate::parse::OWN_LINE).replace(crate::parse::STRING_NEWLINE, "\n")
}

fn call_code(call: &Call, indent: &str) -> String {
    let turbofish = call.turbofish.as_deref().map(|ty| format!("::{ty}")).unwrap_or_default();
    format!(".{}{turbofish}({})", call.name, args_code(&call.args, indent))
}

fn element_code(element: &Element, indent: &str) -> String {
    let head = format!("{}({})", element.ctor, args_code(&element.args, indent));
    // One line when everything is short and single-line.
    let inline: Vec<String> = element
        .items
        .iter()
        .map(|item| match item {
            Item::Call(call) => call_code(call, indent),
            Item::Child(child) => format!(".child({})", generate_inner(child, indent)),
        })
        .collect();
    let one_line = format!("{head}{}", inline.concat());
    if !one_line.contains('\n') && (element.items.is_empty() || one_line.len() <= ONE_LINE) {
        return one_line;
    }
    let inner = format!("{indent}{INDENT}");
    let deeper = format!("{inner}{INDENT}");
    let mut out = head;
    for item in &element.items {
        out.push('\n');
        out.push_str(&inner);
        match item {
            Item::Call(call) => out.push_str(&call_code(call, &inner)),
            Item::Child(child) => {
                let short = generate_inner(child, &inner);
                if !short.contains('\n') && short.len() <= ONE_LINE {
                    out.push_str(&format!(".child({short})"));
                } else {
                    out.push_str(&format!(".child(\n{deeper}{},\n{inner})", generate_inner(child, &deeper)));
                }
            }
        }
    }
    out
}

/// Comparable form of Rust code: no whitespace, no comments, no trailing commas.
pub fn normalize(code: &str) -> String {
    let mut out = String::new();
    let mut chars = code.chars().peekable();
    let mut in_string = false;
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
            }
            '/' if chars.peek() == Some(&'/') => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            ch if ch.is_whitespace() => {}
            ')' | ']' | '}' if out.ends_with(',') => {
                out.pop();
                out.push(ch);
            }
            ch => out.push(ch),
        }
    }
    out
}
