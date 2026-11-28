//! Renders the builder tree with real GPUI elements, so the canvas looks like the running code.
//! Zero-argument styles go through the generated table (every GPUI style method works);
//! common argument forms (`w(px(..))`, `bg(color)`, ...) are interpreted; anything that needs
//! runtime state (`self`, closures, `.children(iter)`) shows as a dashed placeholder.

use std::str::FromStr as _;

use gpui::{AnyElement, DefiniteLength, Hsla, Length, MouseButton, Rems, Styled, div, px, relative, rems};
use theme::ActiveTheme as _;
use ui::{
    Button, ButtonCommon as _, ButtonStyle, Clickable as _, Color, Divider, Icon, IconButton, IconName, Label, LabelCommon as _,
    LabelSize, prelude::*,
};

use crate::codegen::display;
use crate::model::{Element, Item, Node, Path, truncate};
use crate::style::{apply_style, string_literal, theme_color, theme_color_name};
use crate::view::BuilderView;

pub struct PreviewContext<'a> {
    pub selected: &'a [usize],
    pub accent: Hsla,
}

#[derive(Clone, Copy)]
enum Len {
    Px(f32),
    Rems(f32),
    Relative(f32),
}

impl From<Len> for DefiniteLength {
    fn from(len: Len) -> Self {
        match len {
            Len::Px(value) => px(value).into(),
            Len::Rems(value) => rems(value).into(),
            Len::Relative(value) => relative(value),
        }
    }
}

impl From<Len> for Length {
    fn from(len: Len) -> Self {
        DefiniteLength::from(len).into()
    }
}

fn number(text: &str) -> Option<f32> {
    let text = text.trim().trim_end_matches("_f32").trim_end_matches("f32").trim_end_matches('.');
    text.replace('_', "").parse().ok()
}

fn length(arg: &str) -> Option<Len> {
    let arg: String = arg.chars().filter(|ch| !ch.is_whitespace()).collect();
    let inner = |prefix: &str| arg.strip_prefix(prefix)?.strip_suffix(')').and_then(number);
    if let Some(value) = inner("px(") {
        Some(Len::Px(value))
    } else if let Some(value) = inner("rems(") {
        Some(Len::Rems(value))
    } else if let Some(value) = inner("relative(") {
        Some(Len::Relative(value))
    } else {
        None
    }
}

/// Colors the preview can work out without running the code.
pub fn color(arg: &str, cx: &App) -> Option<Hsla> {
    let flat: String = arg.chars().filter(|ch| !ch.is_whitespace()).collect();
    if let Some(field) = theme_color_name(&flat) {
        return theme_color(&field, cx.theme().colors());
    }
    let hex = |prefix: &str| -> Option<u32> {
        let inner = flat.strip_prefix(prefix)?.strip_suffix(')')?;
        u32::from_str_radix(inner.trim_start_matches("0x").replace('_', "").as_str(), 16).ok()
    };
    if let Some(value) = hex("rgb(").or_else(|| hex("gpui::rgb(")) {
        return Some(gpui::rgb(value).into());
    }
    if let Some(value) = hex("rgba(").or_else(|| hex("gpui::rgba(")) {
        return Some(gpui::rgba(value).into());
    }
    let name = flat.trim_start_matches("gpui::").trim_end_matches("()");
    Some(match name {
        "red" => gpui::red(),
        "green" => gpui::green(),
        "blue" => gpui::blue(),
        "yellow" => gpui::yellow(),
        "black" => gpui::black(),
        "white" => gpui::white(),
        "transparent_black" => gpui::transparent_black(),
        _ => return None,
    })
}

fn label_size(arg: &str) -> Option<LabelSize> {
    Some(match arg.trim().trim_start_matches("LabelSize::") {
        "Default" => LabelSize::Default,
        "Large" => LabelSize::Large,
        "Small" => LabelSize::Small,
        "XSmall" => LabelSize::XSmall,
        _ => return None,
    })
}

pub static COLORS: &[&str] = &[
    "Default", "Muted", "Accent", "Error", "Warning", "Success", "Info", "Disabled", "Hidden", "Hint", "Placeholder", "Selected",
    "Created", "Deleted", "Modified", "Conflict", "Ignored",
];

fn text_color(arg: &str) -> Option<Color> {
    Some(match arg.trim().trim_start_matches("Color::") {
        "Default" => Color::Default,
        "Muted" => Color::Muted,
        "Accent" => Color::Accent,
        "Error" => Color::Error,
        "Warning" => Color::Warning,
        "Success" => Color::Success,
        "Info" => Color::Info,
        "Disabled" => Color::Disabled,
        "Hidden" => Color::Hidden,
        "Hint" => Color::Hint,
        "Placeholder" => Color::Placeholder,
        "Selected" => Color::Selected,
        "Created" => Color::Created,
        "Deleted" => Color::Deleted,
        "Modified" => Color::Modified,
        "Conflict" => Color::Conflict,
        "Ignored" => Color::Ignored,
        _ => return None,
    })
}

pub static BUTTON_STYLES: &[&str] = &["Filled", "Subtle", "Transparent", "Outlined", "OutlinedGhost"];

fn button_style(arg: &str) -> Option<ButtonStyle> {
    Some(match arg.trim().trim_start_matches("ButtonStyle::") {
        "Filled" => ButtonStyle::Filled,
        "Subtle" => ButtonStyle::Subtle,
        "Transparent" => ButtonStyle::Transparent,
        "Outlined" => ButtonStyle::Outlined,
        "OutlinedGhost" => ButtonStyle::OutlinedGhost,
        _ => return None,
    })
}

/// `IconName::ArrowLeft` → the icon.
pub fn icon(arg: &str) -> Option<IconName> {
    let name = arg.trim().trim_start_matches("IconName::");
    IconName::from_str(&to_snake(name)).ok()
}

pub fn to_snake(pascal: &str) -> String {
    let mut out = String::new();
    for (ix, ch) in pascal.chars().enumerate() {
        if ch.is_uppercase() {
            if ix > 0 {
                out.push('_');
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Text shown for a string-ish argument: the literal, or the expression in italics.
fn text_arg(arg: Option<&String>) -> (SharedString, bool) {
    match arg {
        Some(arg) => match string_literal(arg) {
            Some(text) => (text.into(), false),
            None => (display(arg).into(), true),
        },
        None => ("".into(), false),
    }
}

/// Applies an argument-taking style call; returns `None` when it is not a style.
fn apply_arg_call(name: &str, args: &[String], div: gpui::Div, cx: &App) -> Result<gpui::Div, gpui::Div> {
    let arg = args.first().map(|arg| display(arg)).unwrap_or_default();
    if let Some(len) = length(&arg) {
        let styled = match name {
            "w" => div.w(len),
            "h" => div.h(len),
            "size" => div.size(len),
            "min_w" => div.min_w(len),
            "max_w" => div.max_w(len),
            "min_h" => div.min_h(len),
            "max_h" => div.max_h(len),
            "gap" => div.gap(len),
            "gap_x" => div.gap_x(len),
            "gap_y" => div.gap_y(len),
            "p" => div.p(len),
            "px" => div.px(len),
            "py" => div.py(len),
            "pt" => div.pt(len),
            "pb" => div.pb(len),
            "pl" => div.pl(len),
            "pr" => div.pr(len),
            "m" => div.m(len),
            "mx" => div.mx(len),
            "my" => div.my(len),
            "mt" => div.mt(len),
            "mb" => div.mb(len),
            "ml" => div.ml(len),
            "mr" => div.mr(len),
            "top" => div.top(len),
            "bottom" => div.bottom(len),
            "left" => div.left(len),
            "right" => div.right(len),
            "rounded" => match len {
                Len::Px(value) => div.rounded(px(value)),
                Len::Rems(value) => div.rounded(Rems(value)),
                Len::Relative(_) => div,
            },
            _ => return Err(div),
        };
        return Ok(styled);
    }
    if let Some(color) = color(&arg, cx) {
        return Ok(match name {
            "bg" => div.bg(color),
            "text_color" => div.text_color(color),
            "border_color" => div.border_color(color),
            _ => return Err(div),
        });
    }
    match (name, number(&arg)) {
        ("opacity", Some(value)) => Ok(div.opacity(value)),
        _ => Err(div),
    }
}

fn placeholder(text: String, cx: &App) -> gpui::Div {
    div()
        .px_1()
        .border_1()
        .border_dashed()
        .border_color(cx.theme().colors().border_variant)
        .text_color(cx.theme().colors().text_muted)
        .text_xs()
        .italic()
        .child(truncate(&text, 48))
}

/// Calls that add runtime content: shown as chips so you know something renders there.
fn dynamic_chip(name: &str, args: &[String], cx: &App) -> Option<AnyElement> {
    matches!(name, "children" | "when" | "when_some" | "when_else" | "map" | "child_if" | "children_if")
        .then(|| placeholder(format!("{name}({})", args.iter().map(|arg| display(arg)).collect::<Vec<_>>().join(", ")), cx).into_any_element())
}

pub fn render_node(node: &Node, path: &mut Path, context: &PreviewContext, cx: &mut Context<BuilderView>) -> AnyElement {
    let selected = path.as_slice() == context.selected;
    let select_path = path.clone();
    let inner = match node {
        Node::Code(code) => match string_literal(code) {
            Some(text) => div().child(text),
            None => placeholder(display(code), cx),
        },
        Node::Element(element) => return render_element(element, path, selected, context, cx),
    };
    with_selection(inner, select_path, selected, false, context, cx)
}

fn with_selection(
    element: gpui::Div,
    path: Path,
    selected: bool,
    absolute: bool,
    context: &PreviewContext,
    cx: &mut Context<BuilderView>,
) -> AnyElement {
    element
        .when(!absolute, |element| element.relative())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.select(path.clone(), window, cx);
                cx.stop_propagation();
            }),
        )
        .when(selected, |element| {
            element.child(div().absolute().top_0().left_0().size_full().border_2().border_color(context.accent))
        })
        .into_any_element()
}

fn render_element(element: &Element, path: &mut Path, selected: bool, context: &PreviewContext, cx: &mut Context<BuilderView>) -> AnyElement {
    let absolute = element.calls().any(|call| call.name == "absolute");
    let select_path = path.clone();
    let base = match element.ctor.as_str() {
        "div" => Some(div()),
        "h_flex" | "h_group" | "h_group_sm" | "h_group_lg" | "h_group_xl" => Some(h_flex()),
        "v_flex" | "v_group" | "v_group_sm" | "v_group_lg" | "v_group_xl" => Some(v_flex()),
        _ => None,
    };
    let Some(mut container) = base else {
        let leaf = render_leaf(element, cx);
        let mut wrapper = div().child(leaf);
        // Children of an unknown component still show, under its placeholder.
        for (ix, item) in element.items.iter().enumerate() {
            if let Item::Child(child) = item {
                path.push(ix);
                wrapper = wrapper.child(render_node(child, path, context, cx));
                path.pop();
            }
        }
        return with_selection(wrapper, select_path, selected, absolute, context, cx);
    };
    for (ix, item) in element.items.iter().enumerate() {
        match item {
            Item::Call(call) if call.args.is_empty() => {
                container = apply_style(&call.name, container).unwrap_or_else(|div| div);
            }
            Item::Call(call) => {
                container = match apply_arg_call(&call.name, &call.args, container, cx) {
                    Ok(styled) => styled,
                    Err(div) => match dynamic_chip(&call.name, &call.args, cx) {
                        Some(chip) => div.child(chip),
                        None => div,
                    },
                };
            }
            Item::Child(child) => {
                path.push(ix);
                container = container.child(render_node(child, path, context, cx));
                path.pop();
            }
        }
    }
    with_selection(container, select_path, selected, absolute, context, cx)
}

/// Components that are not plain divs: built for real where possible.
fn render_leaf(element: &Element, cx: &App) -> AnyElement {
    let call = |name: &str| element.calls().rev().find(|call| call.name == name).and_then(|call| call.args.first()).map(|arg| display(arg));
    match element.ctor.as_str() {
        "Label::new" | "Headline::new" => {
            let (text, dynamic) = text_arg(element.args.first());
            let mut label = Label::new(text);
            if let Some(size) = call("size").and_then(|size| label_size(&size)) {
                label = label.size(size);
            }
            if let Some(color) = call("color").and_then(|color| text_color(&color)) {
                label = label.color(color);
            }
            if dynamic {
                label = label.italic().color(Color::Muted);
            }
            if element.ctor == "Headline::new" {
                return ui::Headline::new(label_text(element)).into_any_element();
            }
            label.into_any_element()
        }
        "Button::new" => {
            let (text, _) = text_arg(element.args.get(1));
            let mut button = Button::new("zedpp-builder-preview-button", text);
            if let Some(style) = call("style").and_then(|style| button_style(&style)) {
                button = button.style(style);
            }
            button.on_click(|_, _, _| {}).into_any_element()
        }
        "IconButton::new" => {
            let name = element.args.get(1).and_then(|arg| icon(arg)).unwrap_or(IconName::Circle);
            IconButton::new("zedpp-builder-preview-icon-button", name).into_any_element()
        }
        "Icon::new" => Icon::new(element.args.first().and_then(|arg| icon(arg)).unwrap_or(IconName::Circle)).into_any_element(),
        "Divider::horizontal" => Divider::horizontal().into_any_element(),
        "Divider::vertical" => Divider::vertical().into_any_element(),
        other => placeholder(format!("{other}({})", element.args.iter().map(|arg| display(arg)).collect::<Vec<_>>().join(", ")), cx)
            .into_any_element(),
    }
}

fn label_text(element: &Element) -> SharedString {
    text_arg(element.args.first()).0
}
