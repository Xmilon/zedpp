//! What the inspector can edit, expressed as GPUI style calls. Every value offered comes from
//! the generated table of real GPUI methods, so edits always compile.

use crate::model::{Call, Element, Item};

include!(concat!(env!("OUT_DIR"), "/style_table.rs"));

pub fn is_style_method(name: &str) -> bool {
    STYLE_METHODS.binary_search(&name).is_ok() || STYLE_METHODS.contains(&name)
}

/// A scale of methods sharing a prefix: `p_0`, `p_1`, `p_2`, ... plus the arg form `p(..)`.
pub struct Family {
    pub label: &'static str,
    pub prefix: &'static str,
    /// Longer prefixes that belong to other families (`gap_x_` is not `gap_`).
    pub exclude: &'static [&'static str],
}

const fn family(label: &'static str, prefix: &'static str) -> Family {
    Family { label, prefix, exclude: &[] }
}

pub static SECTIONS: &[(&str, &[Family])] = &[
    (
        "Spacing",
        &[
            family("Padding", "p_"),
            family("Padding X", "px_"),
            family("Padding Y", "py_"),
            family("Padding top", "pt_"),
            family("Padding bottom", "pb_"),
            family("Padding left", "pl_"),
            family("Padding right", "pr_"),
            Family { label: "Gap", prefix: "gap_", exclude: &["gap_x_", "gap_y_"] },
            family("Gap X", "gap_x_"),
            family("Gap Y", "gap_y_"),
            family("Margin", "m_"),
            family("Margin X", "mx_"),
            family("Margin Y", "my_"),
            family("Margin top", "mt_"),
            family("Margin bottom", "mb_"),
            family("Margin left", "ml_"),
            family("Margin right", "mr_"),
        ],
    ),
    (
        "Size",
        &[
            family("Width", "w_"),
            family("Height", "h_"),
            family("Size", "size_"),
            family("Min width", "min_w_"),
            family("Max width", "max_w_"),
            family("Min height", "min_h_"),
            family("Max height", "max_h_"),
        ],
    ),
    (
        "Position",
        &[family("Top", "top_"), family("Bottom", "bottom_"), family("Left", "left_"), family("Right", "right_"), family("Inset", "inset_")],
    ),
    (
        "Border",
        &[
            Family {
                label: "Border width",
                prefix: "border_",
                exclude: &["border_t_", "border_b_", "border_l_", "border_r_", "border_x_", "border_y_", "border_color", "border_dashed"],
            },
            Family {
                label: "Corner radius",
                prefix: "rounded_",
                exclude: &["rounded_t_", "rounded_b_", "rounded_l_", "rounded_r_", "rounded_tl_", "rounded_tr_", "rounded_bl_", "rounded_br_"],
            },
        ],
    ),
];

/// Mutually exclusive single methods.
pub struct Choice {
    pub label: &'static str,
    pub options: &'static [&'static str],
}

pub static CHOICES: &[(&str, &[Choice])] = &[
    (
        "Layout",
        &[
            Choice { label: "Display", options: &["flex", "block", "grid", "hidden"] },
            Choice { label: "Direction", options: &["flex_row", "flex_col", "flex_row_reverse", "flex_col_reverse"] },
            Choice { label: "Align items", options: &["items_start", "items_center", "items_end", "items_baseline", "items_stretch"] },
            Choice {
                label: "Justify",
                options: &["justify_start", "justify_center", "justify_end", "justify_between", "justify_around", "justify_evenly"],
            },
            Choice { label: "Grow", options: &["flex_1", "flex_auto", "flex_initial", "flex_none", "flex_grow", "flex_shrink_0"] },
            Choice { label: "Wrap", options: &["flex_wrap", "flex_nowrap", "flex_wrap_reverse"] },
            Choice { label: "Position", options: &["relative", "absolute"] },
            Choice { label: "Overflow", options: &["overflow_hidden", "overflow_x_hidden", "overflow_y_hidden"] },
        ],
    ),
    (
        "Text",
        &[
            Choice { label: "Text size", options: &["text_xs", "text_sm", "text_base", "text_lg", "text_xl", "text_2xl", "text_3xl"] },
            Choice { label: "Align", options: &["text_left", "text_center", "text_right"] },
            Choice { label: "Overflow", options: &["truncate", "text_ellipsis", "whitespace_nowrap", "whitespace_normal"] },
            Choice { label: "Style", options: &["italic", "not_italic", "underline", "line_through"] },
        ],
    ),
    (
        "Effects",
        &[
            Choice {
                label: "Shadow",
                options: &["shadow_none", "shadow_2xs", "shadow_xs", "shadow_sm", "shadow_md", "shadow_lg", "shadow_xl", "shadow_2xl"],
            },
            Choice {
                label: "Cursor",
                options: &["cursor_default", "cursor_pointer", "cursor_text", "cursor_move", "cursor_not_allowed", "cursor_grab"],
            },
        ],
    ),
];

/// Color-valued calls.
pub static COLOR_PROPS: &[(&str, &str)] = &[("Background", "bg"), ("Text color", "text_color"), ("Border color", "border_color")];

impl Family {
    fn owns(&self, name: &str) -> bool {
        name.starts_with(self.prefix) && !self.exclude.iter().any(|other| name.starts_with(other))
    }

    /// The arg form of the family (`p` for `p_`), used for custom values like `.p(px(3.))`.
    pub fn arg_method(&self) -> &str {
        self.prefix.trim_end_matches('_')
    }

    /// Suffixes GPUI really has, smallest first (`0`, `px`, `0p5`, `1`, ..., `1_2`, `full`, `auto`).
    pub fn values(&self) -> Vec<&'static str> {
        let mut values: Vec<&'static str> = STYLE_METHODS
            .iter()
            .filter(|name| self.owns(name))
            .map(|name| &name[self.prefix.len()..])
            .collect();
        values.sort_by(|a, b| sort_key(a).partial_cmp(&sort_key(b)).unwrap_or(std::cmp::Ordering::Equal));
        values
    }

    pub fn current(&self, element: &Element) -> Option<String> {
        element.calls().rev().find_map(|call| {
            if call.args.is_empty() && self.owns(&call.name) {
                Some(call.name[self.prefix.len()..].to_string())
            } else if call.name == self.arg_method() {
                Some(format!("{}({})", call.name, call.args.join(", ")))
            } else {
                None
            }
        })
    }

    /// Sets the value (`Some("2")` → `.p_2()`), or removes it.
    pub fn set(&self, element: &mut Element, value: Option<&str>) {
        let arg = self.arg_method().to_string();
        element.items.retain(|item| match item {
            Item::Call(call) => !((call.args.is_empty() && self.owns(&call.name)) || call.name == arg),
            Item::Child(_) => true,
        });
        if let Some(value) = value {
            insert_call(element, Call::new(&format!("{}{value}", self.prefix), &[]));
        }
    }
}

/// Order for suffixes: `px` (1px) after 0, numbers by value (`0p5` = 0.5), fractions, then words.
fn sort_key(suffix: &str) -> f64 {
    if suffix == "px" {
        return 0.01;
    }
    if let Some((a, b)) = suffix.split_once('_')
        && let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>())
    {
        return 10_000. + a / b;
    }
    match suffix.replace('p', ".").parse::<f64>() {
        Ok(value) => value,
        Err(_) => 20_000.,
    }
}

impl Choice {
    pub fn available(&self) -> Vec<&'static str> {
        self.options.iter().copied().filter(|option| STYLE_METHODS.contains(option)).collect()
    }

    pub fn current(&self, element: &Element) -> Option<String> {
        element.calls().rev().find(|call| call.args.is_empty() && self.options.contains(&call.name.as_str())).map(|call| call.name.clone())
    }

    pub fn set(&self, element: &mut Element, value: Option<&str>) {
        element.items.retain(|item| match item {
            Item::Call(call) => !(call.args.is_empty() && self.options.contains(&call.name.as_str())),
            Item::Child(_) => true,
        });
        if let Some(value) = value {
            insert_call(element, Call::new(value, &[]));
        }
    }
}

/// New style calls go after the existing calls and before the first child.
pub fn insert_call(element: &mut Element, call: Call) {
    let at = element.items.iter().position(|item| matches!(item, Item::Child(_))).unwrap_or(element.items.len());
    element.items.insert(at, Item::Call(call));
}

/// Replaces every call named `name` with one call (or removes them).
pub fn set_call(element: &mut Element, name: &str, args: Option<Vec<String>>) {
    let at = element.items.iter().position(|item| matches!(item, Item::Call(call) if call.name == name));
    element.items.retain(|item| !matches!(item, Item::Call(call) if call.name == name));
    if let Some(args) = args {
        let call = Call { name: name.into(), turbofish: None, args };
        match at {
            Some(at) if at <= element.items.len() => element.items.insert(at, Item::Call(call)),
            _ => insert_call(element, call),
        }
    }
}

pub fn call_args<'a>(element: &'a Element, name: &str) -> Option<&'a [String]> {
    element.calls().rev().find(|call| call.name == name).map(|call| call.args.as_slice())
}

/// `cx.theme().colors().border` → `Some("border")`.
pub fn theme_color_name(expr: &str) -> Option<String> {
    let flat: String = expr.chars().filter(|ch| !ch.is_whitespace()).collect();
    let field = flat.rsplit_once("colors().").map(|(_, field)| field)?;
    THEME_COLORS.contains(&field).then(|| field.to_string())
}

pub fn theme_color_expr(field: &str) -> String {
    format!("cx.theme().colors().{field}")
}

/// Text of a string literal argument, if it is one.
pub fn string_literal(arg: &str) -> Option<String> {
    let inner = arg.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

pub fn to_literal(text: &str) -> String {
    format!("{text:?}")
}
