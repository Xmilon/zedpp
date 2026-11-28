use crate::codegen::{generate, normalize};
use crate::model::{Element, Item, Node};
use crate::parse::{find, parse_expression, parse_expression_at};
use crate::style::{CHOICES, SECTIONS, STYLE_METHODS};

const SAMPLE: &str = r#"
impl Render for Panel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = "x";
        v_flex()
            .size_full()
            // header
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .child(Label::new("Title").size(LabelSize::Small))
                    .child(Button::new("save", "Save").on_click(cx.listener(|this, _, _, cx| {
                        this.save(cx);
                    }))),
            )
            .children(self.items.iter().map(|item| Label::new(item.clone())))
            .when(self.open, |this| this.child(div().bg(cx.theme().colors().border)))
    }
}

fn helper() -> impl IntoElement {
    div().child("hello")
}

fn not_ui() -> usize { 3 }
"#;

#[test]
fn finds_editable_functions() {
    let found = find(SAMPLE);
    let labels: Vec<_> = found.iter().map(|found| found.label()).collect();
    assert_eq!(labels, vec!["Render for Panel · render", "fn helper"]);
    let Node::Element(root) = &found[0].root else { panic!() };
    assert_eq!(root.ctor, "v_flex");
    assert_eq!(found[0].comments, vec!["// header"]);
    assert_eq!(found[0].indent, "        ");
    // header row: h_flex with two children; `.children(...)` and `.when(...)` stay calls.
    let header = found[0].root.element(&[1]).unwrap();
    assert_eq!(header.ctor, "h_flex");
    assert_eq!(header.child_indices().len(), 2);
    assert!(root.calls().any(|call| call.name == "children"));
    assert!(root.calls().any(|call| call.name == "when"));
}

#[test]
fn regenerates_the_same_code() {
    for found in find(SAMPLE) {
        let code = generate(&found.root, &found.indent);
        assert_eq!(normalize(&code), normalize(&found.original), "\n{code}");
        // And the output parses back to the same tree.
        assert_eq!(parse_expression_at(&code, &found.indent), found.root);
    }
}

#[test]
fn edits_the_tree() {
    let mut root = parse_expression("v_flex().child(div()).child(Label::new(\"a\")).child(Label::new(\"b\"))");
    let paths = root.paths();
    assert_eq!(paths, vec![vec![], vec![0], vec![1], vec![2]]);
    // Move "b" before "a".
    let moved = root.move_node(&[2], &[], 1).unwrap();
    assert_eq!(moved, vec![1]);
    assert_eq!(normalize(&generate(&root, "")), normalize("v_flex().child(div()).child(Label::new(\"b\")).child(Label::new(\"a\"))"));
    // Move a label into the div, then refuse moving the div into its own child.
    let moved = root.move_node(&[2], &[0], 0).unwrap();
    assert_eq!(moved, vec![0, 0]);
    assert!(root.move_node(&[0], &[0, 0], 0).is_none());
    assert_eq!(normalize(&generate(&root, "")), normalize("v_flex().child(div().child(Label::new(\"a\"))).child(Label::new(\"b\"))"));
    let removed = root.remove(&[1]).unwrap();
    assert!(matches!(removed, Node::Element(Element { ref ctor, .. }) if ctor == "Label::new"));
    assert!(root.remove(&[]).is_none());
}

#[test]
fn style_families_only_offer_real_methods() {
    for (_, families) in SECTIONS {
        for family in *families {
            let values = family.values();
            assert!(!values.is_empty(), "{} has no methods", family.label);
            for value in values {
                assert!(STYLE_METHODS.contains(&format!("{}{value}", family.prefix).as_str()));
            }
        }
    }
    let mut element = Element::new("div", &[]).with(Item::Child(Node::Code("\"x\"".into())));
    let padding = &SECTIONS[0].1[0];
    padding.set(&mut element, Some("2"));
    padding.set(&mut element, Some("4"));
    assert_eq!(padding.current(&element).as_deref(), Some("4"));
    let direction = &CHOICES[0].1[1];
    direction.set(&mut element, Some("flex_col"));
    assert_eq!(generate(&Node::Element(element), ""), "div().p_4().flex_col().child(\"x\")");
    assert!(padding.values().starts_with(&["0", "px", "0p5", "1"]));
}

/// Every editable function in Zed's own source must survive parse → generate unchanged.
#[test]
fn round_trips_all_of_zed() {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
    let (mut functions, mut failures) = (0, Vec::new());
    for entry in walkdir::WalkDir::new(&crates).into_iter().flatten() {
        if entry.path().extension().is_none_or(|extension| extension != "rs") {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(entry.path()) else { continue };
        for found in find(&source) {
            functions += 1;
            let code = generate(&found.root, &found.indent);
            if normalize(&code) != normalize(&found.original) {
                let (a, b) = (normalize(&found.original), normalize(&code));
                let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                let around = |s: &str| s.chars().skip(at.saturating_sub(60)).take(120).collect::<String>();
                eprintln!("DIFF {}\n  src: {}\n  gen: {}", found.label(), around(&a), around(&b));
                failures.push(format!("{}: {}", entry.path().display(), found.label()));
            } else if parse_expression_at(&code, &found.indent) != found.root {
                let (a, b) = (format!("{:?}", found.root), format!("{:?}", parse_expression_at(&code, &found.indent)));
                let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                let around = |s: &str| s.chars().skip(at.saturating_sub(80)).take(160).collect::<String>();
                eprintln!("REPARSE {}\n  src: {}\n  gen: {}", found.label(), around(&a), around(&b));
                failures.push(format!("{} (reparse): {}", entry.path().display(), found.label()));
            }
        }
    }
    eprintln!("{functions} functions checked");
    assert!(functions > 1000, "only {functions} functions found");
    assert!(failures.is_empty(), "{} of {functions} failed, e.g.:\n{}", failures.len(), failures.iter().take(15).cloned().collect::<Vec<_>>().join("\n"));
}
