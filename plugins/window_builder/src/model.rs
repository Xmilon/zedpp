//! The builder's document: a GPUI element expression as a tree.
//!
//! `div().p_2().child(Label::new("Hi")).children(items)` becomes an [`Element`] with ctor `div`,
//! then items in source order: a style call, a child element, an opaque `children(...)`.
//! Anything that is not a plain builder chain (loops, `if`, helper calls, closures) is kept as
//! [`Node::Code`]: shown as a locked box, written back byte-for-byte.

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Element(Element),
    /// Verbatim source; continuation lines are dedented (see `parse::capture`).
    Code(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    /// `div`, `h_flex`, `Label::new`, `Button::new`, `MyView::new`, ...
    pub ctor: String,
    pub args: Vec<String>,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// `.name::<T>(args)`: style, event handler, anything else.
    Call(Call),
    /// `.child(node)`.
    Child(Node),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub name: String,
    pub turbofish: Option<String>,
    pub args: Vec<String>,
}

impl Call {
    pub fn new(name: &str, args: &[&str]) -> Self {
        Self { name: name.into(), turbofish: None, args: args.iter().map(|arg| arg.to_string()).collect() }
    }
}

/// Path to a node: each step is an index into the parent's `items` (a `Child`).
pub type Path = Vec<usize>;

impl Element {
    pub fn new(ctor: &str, args: &[&str]) -> Self {
        Self { ctor: ctor.into(), args: args.iter().map(|arg| arg.to_string()).collect(), items: Vec::new() }
    }

    pub fn with(mut self, item: Item) -> Self {
        self.items.push(item);
        self
    }

    pub fn calls(&self) -> impl DoubleEndedIterator<Item = &Call> {
        self.items.iter().filter_map(|item| match item {
            Item::Call(call) => Some(call),
            Item::Child(_) => None,
        })
    }

    /// Indices (into `items`) of the children.
    pub fn child_indices(&self) -> Vec<usize> {
        self.items.iter().enumerate().filter(|(_, item)| matches!(item, Item::Child(_))).map(|(ix, _)| ix).collect()
    }

    /// Can hold children: anything with `.child(...)` already, or a known container.
    pub fn is_container(&self) -> bool {
        matches!(self.ctor.as_str(), "div" | "h_flex" | "v_flex" | "h_group" | "v_group" | "h_group_sm" | "v_group_sm"
            | "h_group_lg" | "v_group_lg" | "h_group_xl" | "v_group_xl")
            || self.items.iter().any(|item| matches!(item, Item::Child(_)))
    }

    /// Short label for the tree: `v_flex`, `Label "Hello"`, `Button "Save"`.
    pub fn title(&self) -> String {
        let short = self.ctor.trim_end_matches("::new");
        match self.args.iter().find(|arg| arg.starts_with('"')) {
            Some(text) if self.ctor != "div" => format!("{short} {}", truncate(text, 28)),
            _ => short.to_string(),
        }
    }
}

pub fn truncate(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!("{}…", flat.chars().take(max).collect::<String>())
    }
}

impl Node {
    pub fn get(&self, path: &[usize]) -> Option<&Node> {
        let Some((first, rest)) = path.split_first() else { return Some(self) };
        match self {
            Node::Element(element) => match element.items.get(*first)? {
                Item::Child(child) => child.get(rest),
                Item::Call(_) => None,
            },
            Node::Code(_) => None,
        }
    }

    pub fn get_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        let Some((first, rest)) = path.split_first() else { return Some(self) };
        match self {
            Node::Element(element) => match element.items.get_mut(*first)? {
                Item::Child(child) => child.get_mut(rest),
                Item::Call(_) => None,
            },
            Node::Code(_) => None,
        }
    }

    pub fn element(&self, path: &[usize]) -> Option<&Element> {
        match self.get(path)? {
            Node::Element(element) => Some(element),
            Node::Code(_) => None,
        }
    }

    pub fn element_mut(&mut self, path: &[usize]) -> Option<&mut Element> {
        match self.get_mut(path)? {
            Node::Element(element) => Some(element),
            Node::Code(_) => None,
        }
    }

    /// Removes the node at `path` (not the root) and returns it.
    pub fn remove(&mut self, path: &[usize]) -> Option<Node> {
        let (last, parent) = path.split_last()?;
        let parent = self.element_mut(parent)?;
        match parent.items.get(*last)? {
            Item::Child(_) => match parent.items.remove(*last) {
                Item::Child(node) => Some(node),
                Item::Call(_) => None,
            },
            Item::Call(_) => None,
        }
    }

    /// Inserts `node` as the `position`-th child of the element at `parent` (after the calls
    /// before that child, so styles stay with their element). Returns the new node's path.
    pub fn insert_child(&mut self, parent: &[usize], position: usize, node: Node) -> Option<Path> {
        let element = self.element_mut(parent)?;
        let children = element.child_indices();
        let item_ix = match children.get(position) {
            Some(ix) => *ix,
            None => element.items.len(),
        };
        element.items.insert(item_ix, Item::Child(node));
        let mut path = parent.to_vec();
        path.push(item_ix);
        Some(path)
    }

    /// Moves the node at `from` to be the `position`-th child of `to_parent`.
    /// Refuses to move a node into itself. Returns the new path.
    pub fn move_node(&mut self, from: &[usize], to_parent: &[usize], position: usize) -> Option<Path> {
        if from.is_empty() || to_parent.starts_with(from) {
            return None;
        }
        // The target path shifts when an earlier sibling (or an ancestor's earlier sibling) is removed.
        let mut target = to_parent.to_vec();
        let (from_last, from_parent) = from.split_last()?;
        let mut position = position;
        if target.len() > from_parent.len() && target.starts_with(from_parent) && target[from_parent.len()] > *from_last {
            target[from_parent.len()] -= 1;
        }
        if target == from_parent {
            let element = self.element(from_parent)?;
            let child_position = element.child_indices().iter().position(|ix| ix == from_last)?;
            if child_position < position {
                position -= 1;
            }
        }
        let node = self.remove(from)?;
        self.insert_child(&target, position, node)
    }

    /// Number of children of the element at `path` (0 for code).
    pub fn child_count(&self, path: &[usize]) -> usize {
        self.element(path).map_or(0, |element| element.child_indices().len())
    }

    /// Position of the node at `path` among its parent's children.
    pub fn position_in_parent(&self, path: &[usize]) -> Option<usize> {
        let (last, parent) = path.split_last()?;
        self.element(parent)?.child_indices().iter().position(|ix| ix == last)
    }

    /// Every node path, depth first (root first).
    pub fn paths(&self) -> Vec<Path> {
        fn walk(node: &Node, path: &mut Path, out: &mut Vec<Path>) {
            out.push(path.clone());
            if let Node::Element(element) = node {
                for ix in element.child_indices() {
                    path.push(ix);
                    if let Item::Child(child) = &element.items[ix] {
                        walk(child, path, out);
                    }
                    path.pop();
                }
            }
        }
        let mut out = Vec::new();
        walk(self, &mut Vec::new(), &mut out);
        out
    }
}

/// Element ids (`Button::new("save", ..)`) must stay unique: give copies a fresh suffix.
pub fn rename_ids(node: &mut Node, taken: &mut Vec<String>) {
    if let Node::Element(element) = node {
        let takes_id = matches!(element.ctor.as_str(), "Button::new" | "IconButton::new" | "Checkbox::new" | "Switch::new" | "ToggleButton::new");
        if takes_id && let Some(first) = element.args.first_mut() && first.starts_with('"') && first.ends_with('"') {
            let base = first.trim_matches('"').to_string();
            let mut n = 2;
            let mut candidate = format!("{base}-{n}");
            while taken.contains(&candidate) {
                n += 1;
                candidate = format!("{base}-{n}");
            }
            *first = format!("\"{candidate}\"");
            taken.push(candidate);
        }
        for item in &mut element.items {
            if let Item::Child(child) = item {
                rename_ids(child, taken);
            }
        }
    }
}

/// All string-literal ids used in the tree.
pub fn ids(node: &Node, out: &mut Vec<String>) {
    if let Node::Element(element) = node {
        if let Some(first) = element.args.first().filter(|arg| arg.starts_with('"')) {
            out.push(first.trim_matches('"').to_string());
        }
        for item in &element.items {
            if let Item::Child(child) = item {
                ids(child, out);
            }
        }
    }
}
