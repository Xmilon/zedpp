//! Minecraft mod tools (IntelliJ Minecraft Development plugin style): new-mod skeleton, mixin
//! config check, go to mixin target, access widener / transformer check, manifest check.
//! All checks are pure functions returning `Vec<Problem>`; the workspace glue is at the bottom.
//!
//! Template versions were copied, not invented:
//! - NeoForge: `~/IdeaProjects/Crafty-Wizard-1.21.1NF` (moddev 2.0.141, neo 21.1.233, MC 1.21.1,
//!   parchment 2024.11.17, loader range [1,), wrapper Gradle 9.2.1).
//! - Fabric: `~/IdeaProjects/CyberCraft-Fabric` (loom 1.17.21, loader 0.20.1, fabric api
//!   0.116.17+1.21.1, MC 1.21.1, wrapper Gradle 9.5.0).

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use editor::{ContextMenuExtensions, Editor};
use gpui::{Action, App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel, WeakEntity, actions};
use ui::prelude::*;
use workspace::notifications::NotificationId;
use workspace::{ModalView, OpenOptions, Toast, Workspace};

use crate::contributions::FileContext;

actions!(
    zedpp_minecraft,
    [
        /// Creates a minimal NeoForge or Fabric mod skeleton in a new folder of the project.
        NewMod,
        /// Checks every *.mixins.json against the Java classes annotated with @Mixin.
        CheckMixins,
        /// Opens the source of the class targeted by the @Mixin of the current file.
        GoToMixinTarget,
        /// Validates the active *.accesswidener / accesstransformer.cfg (or all of them in the project).
        CheckAccessFile,
        /// Validates fabric.mod.json / neoforge.mods.toml (the active one, or all in the project).
        CheckManifest
    ]
);

// ---------------------------------------------------------------------------------------------
// Problems and file walking
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Problem {
    path: PathBuf,
    line: Option<usize>,
    message: String,
}

impl Problem {
    fn new(path: &Path, line: Option<usize>, message: impl Into<String>) -> Self {
        Self { path: path.to_path_buf(), line, message: message.into() }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{}: {}", self.path.display(), line, self.message),
            None => write!(f, "{}: {}", self.path.display(), self.message),
        }
    }
}

const SKIP_DIRS: &[&str] = &["build", ".git", ".gradle", "node_modules", "run", "target", "out", ".idea"];

/// Files under `root` (not following symlinks) accepted by `accept`; optionally skips build output.
fn find_files(root: &Path, max_depth: usize, skip_build_dirs: bool, accept: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, skip: bool, accept: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if depth > 0 && !(skip && SKIP_DIRS.contains(&name.as_str())) {
                    walk(&path, depth - 1, skip, accept, out);
                }
            } else if kind.is_file() && accept(&path) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, max_depth, skip_build_dirs, accept, &mut out);
    out
}

/// 1-based number of the first line containing `needle`.
fn find_line(text: &str, needle: &str) -> Option<usize> {
    text.lines().position(|line| line.contains(needle)).map(|ix| ix + 1)
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

// ---------------------------------------------------------------------------------------------
// Mixin config check
// ---------------------------------------------------------------------------------------------

/// Line of the first real `@Mixin` annotation (not `@MixinExtras`, not in a comment).
fn first_mixin_line(java: &str) -> Option<usize> {
    java.lines().enumerate().find_map(|(ix, line)| {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('*') || trimmed.starts_with("/*") {
            return None;
        }
        let at = line.find("@Mixin")?;
        let next = line[at + "@Mixin".len()..].chars().next();
        (!next.is_some_and(is_ident_char)).then_some(ix + 1)
    })
}

/// Problems of one mixins.json plus its package folder. Adds the Java files it lists to `listed`.
fn check_mixin_config(
    config: &Path,
    text: &str,
    java_dir: &Path,
    listed: &mut HashSet<PathBuf>,
) -> (Vec<Problem>, Option<PathBuf>) {
    let mut problems = Vec::new();
    let value: serde_json::Value = match serde_json_lenient::from_str(text) {
        Ok(value) => value,
        Err(error) => return (vec![Problem::new(config, None, format!("invalid JSON: {error}"))], None),
    };
    let Some(package) = value.get("package").and_then(|package| package.as_str()) else {
        return (vec![Problem::new(config, None, "missing \"package\"")], None);
    };
    let package_dir = java_dir.join(package.replace('.', "/"));
    for key in ["mixins", "client", "server"] {
        let Some(entries) = value.get(key).and_then(|entries| entries.as_array()) else { continue };
        for entry in entries.iter().filter_map(|entry| entry.as_str()) {
            let file = package_dir.join(format!("{}.java", entry.replace('.', "/")));
            if file.is_file() {
                listed.insert(file);
            } else {
                problems.push(Problem::new(
                    config,
                    find_line(text, &format!("\"{entry}\"")),
                    format!("mixin \"{entry}\" ({key}) not found: expected {}", file.display()),
                ));
            }
        }
    }
    (problems, Some(package_dir))
}

fn check_mixins(root: &Path) -> Vec<Problem> {
    let configs = find_files(root, 12, true, &|path| file_name(path).ends_with(".mixins.json"));
    if configs.is_empty() {
        return vec![Problem::new(root, None, "no *.mixins.json found under src/*/resources")];
    }
    let mut problems = Vec::new();
    let mut listed = HashSet::new();
    let mut package_dirs = BTreeSet::new();
    for config in &configs {
        let Some(resources) = config.ancestors().find(|dir| file_name(dir) == "resources") else {
            problems.push(Problem::new(config, None, "not under a src/*/resources folder, skipped"));
            continue;
        };
        let java_dir = resources.parent().unwrap_or(resources).join("java");
        let Ok(text) = std::fs::read_to_string(config) else {
            problems.push(Problem::new(config, None, "cannot read file"));
            continue;
        };
        let (found, package_dir) = check_mixin_config(config, &text, &java_dir, &mut listed);
        problems.extend(found);
        package_dirs.extend(package_dir);
    }
    for package_dir in package_dirs {
        for file in find_files(&package_dir, 12, false, &|path| path.extension().is_some_and(|ext| ext == "java")) {
            let Ok(text) = std::fs::read_to_string(&file) else { continue };
            if let Some(line) = first_mixin_line(&text)
                && !listed.contains(&file)
            {
                problems.push(Problem::new(&file, Some(line), "@Mixin class is not listed in any *.mixins.json"));
            }
        }
    }
    problems
}

// ---------------------------------------------------------------------------------------------
// Go to mixin target
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum MixinTarget {
    /// `Foo.class` as written (maybe simple or qualified).
    Class(String),
    /// `targets = "a.b.Foo"` / `"a/b/Foo"` / `"La/b/Foo;"`.
    Named(String),
}

/// Targets of the first `@Mixin(...)` in the file.
fn parse_mixin_targets(java: &str) -> Vec<MixinTarget> {
    let mut search = 0;
    let args = loop {
        let Some(found) = java[search..].find("@Mixin") else { return Vec::new() };
        let start = search + found + "@Mixin".len();
        search = start;
        let rest = java[start..].trim_start();
        if !rest.starts_with('(') {
            continue;
        }
        let open = java.len() - rest.len();
        let (mut depth, mut in_string, mut end) = (0usize, false, None);
        for (offset, c) in java[open..].char_indices() {
            match c {
                '"' => in_string = !in_string,
                '(' if !in_string => depth += 1,
                ')' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        match end {
            Some(end) => break &java[open + 1..end],
            None => return Vec::new(),
        }
    };
    let mut targets = Vec::new();
    for (ix, _) in args.match_indices(".class") {
        let name: String = args[..ix]
            .chars()
            .rev()
            .take_while(|c| is_ident_char(*c) || *c == '.')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if !name.is_empty() {
            targets.push(MixinTarget::Class(name));
        }
    }
    if let Some(at) = args.find("targets") {
        let mut parts = args[at..].split('"');
        parts.next();
        // odd parts are inside quotes
        targets.extend(parts.step_by(2).filter(|part| !part.is_empty()).map(|part| MixinTarget::Named(part.to_string())));
    }
    targets
}

/// Possible fully qualified dotted names of a target, resolved through the file's imports.
fn target_candidates(target: &MixinTarget, java: &str) -> Vec<String> {
    match target {
        MixinTarget::Named(name) => {
            let name = name.strip_prefix('L').and_then(|name| name.strip_suffix(';')).unwrap_or(name);
            vec![name.replace('/', ".")]
        }
        MixinTarget::Class(name) => {
            let first = name.split('.').next().unwrap_or_default();
            if first.chars().next().is_some_and(|c| c.is_lowercase()) {
                return vec![name.clone()];
            }
            let mut candidates = Vec::new();
            let mut wildcards = Vec::new();
            let mut package = None;
            for line in java.lines() {
                let line = line.trim();
                if let Some(import) = line.strip_prefix("import ").filter(|import| !import.starts_with("static ")) {
                    let import = import.trim_end_matches(';').trim();
                    if let Some(prefix) = import.strip_suffix(".*") {
                        wildcards.push(format!("{prefix}.{name}"));
                    } else if import.rsplit('.').next() == Some(first) {
                        candidates.push(format!("{import}{}", &name[first.len()..]));
                    }
                } else if let Some(declared) = line.strip_prefix("package ") {
                    package = Some(declared.trim_end_matches(';').trim().to_string());
                }
            }
            if let Some(package) = package {
                candidates.push(format!("{package}.{name}"));
            }
            candidates.extend(wildcards);
            candidates.push(format!("java.lang.{name}"));
            candidates
        }
    }
}

/// `net.minecraft.world.Outer.Inner` / `...Outer$Inner` -> `net/minecraft/world/Outer.java`.
fn source_rel_path(qualified: &str) -> String {
    let qualified = qualified.split('$').next().unwrap_or(qualified);
    let mut segments = Vec::new();
    for segment in qualified.split('.') {
        segments.push(segment);
        if segment.chars().next().is_some_and(|c| c.is_uppercase()) {
            break;
        }
    }
    format!("{}.java", segments.join("/"))
}

enum SourceLookup {
    Found(PathBuf),
    NotFound,
}

/// Blocking: project sources, then `*-sources.jar` in `<root>/build` and `~/.gradle/caches`.
fn find_target_source(root: &Path, candidates: &[String]) -> SourceLookup {
    let rels: Vec<String> = candidates.iter().map(|candidate| source_rel_path(candidate)).collect();
    for rel in &rels {
        let found = find_files(root, 14, true, &|path| path.ends_with(rel));
        if let Some(path) = found.into_iter().next() {
            return SourceLookup::Found(path);
        }
    }
    let mut jars = find_files(&root.join("build"), 8, false, &is_sources_jar);
    if let Some(home) = std::env::var_os("HOME") {
        jars.extend(find_files(&Path::new(&home).join(".gradle/caches"), 10, false, &is_sources_jar));
    }
    jars.sort_by_key(|jar| {
        let text = jar.to_string_lossy().to_lowercase();
        !["minecraft", "neoform", "neoforge"].iter().any(|word| text.contains(word))
    });
    let temp = std::env::temp_dir().join("zedpp-mc-sources");
    for jar in jars {
        for rel in &rels {
            // shortcut: spawns one unzip per jar x candidate, fine for tens of jars, index jars if slow
            let Ok(output) = std::process::Command::new("unzip").arg("-p").arg(&jar).arg(rel).output() else {
                continue;
            };
            if output.status.success() && !output.stdout.is_empty() {
                let target = temp.join(rel);
                let written = target
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|_| std::fs::write(&target, &output.stdout));
                if written.is_ok() {
                    return SourceLookup::Found(target);
                }
            }
        }
    }
    SourceLookup::NotFound
}

fn is_sources_jar(path: &Path) -> bool {
    file_name(path).ends_with("-sources.jar")
}

// ---------------------------------------------------------------------------------------------
// Access widener / access transformer check
// ---------------------------------------------------------------------------------------------

/// One JVM type descriptor at `i`; returns the index after it.
fn parse_type(b: &[u8], mut i: usize) -> Option<usize> {
    while b.get(i) == Some(&b'[') {
        i += 1;
    }
    match b.get(i)? {
        b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => Some(i + 1),
        b'L' => {
            let end = i + b[i..].iter().position(|c| *c == b';')?;
            (end > i + 1).then_some(end + 1)
        }
        _ => None,
    }
}

fn field_desc_ok(desc: &str) -> bool {
    parse_type(desc.as_bytes(), 0) == Some(desc.len())
}

fn method_desc_ok(desc: &str) -> bool {
    let b = desc.as_bytes();
    if b.first() != Some(&b'(') {
        return false;
    }
    let mut i = 1;
    while b.get(i) != Some(&b')') {
        match parse_type(b, i) {
            Some(next) => i = next,
            None => return false,
        }
    }
    i += 1;
    &desc[i..] == "V" || parse_type(b, i) == Some(desc.len())
}

fn strip_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or_default().trim()
}

fn check_access_widener(path: &Path, text: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut lines = text.lines().enumerate();
    let header = lines.next().map(|(_, line)| strip_comment(line)).unwrap_or_default();
    let parts: Vec<&str> = header.split_whitespace().collect();
    let version = parts.get(1).copied();
    if parts.len() != 3 || parts[0] != "accessWidener" || !matches!(version, Some("v1" | "v2")) {
        problems.push(Problem::new(
            path,
            Some(1),
            "bad header, expected `accessWidener v1|v2 <namespace>` on the first line",
        ));
    }
    for (ix, line) in lines {
        let line_number = ix + 1;
        let line = strip_comment(line);
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let mut bad = |message: String| problems.push(Problem::new(path, Some(line_number), message));
        let (transitive, access) = match tokens[0].strip_prefix("transitive-") {
            Some(access) => (true, access),
            None => (false, tokens[0]),
        };
        if !matches!(access, "accessible" | "extendable" | "mutable") {
            bad(format!(
                "unknown access `{}`, expected accessible|transitive-accessible|extendable|mutable",
                tokens[0]
            ));
            continue;
        }
        if transitive && version == Some("v1") {
            bad("transitive-* needs `accessWidener v2`".into());
        }
        let Some(kind) = tokens.get(1).copied() else {
            bad("missing class|method|field".into());
            continue;
        };
        let (expected, valid) = match kind {
            "class" => (3, access != "mutable"),
            "method" => (5, access != "mutable"),
            "field" => (5, access != "extendable"),
            other => {
                bad(format!("unknown target kind `{other}`, expected class|method|field"));
                continue;
            }
        };
        if !valid {
            bad(format!("`{access}` cannot be applied to a {kind}"));
        }
        if tokens.len() != expected {
            bad(match kind {
                "class" => format!("a class line needs `{access} class <owner>`, got {} fields", tokens.len()),
                _ => format!("a {kind} line needs `{access} {kind} <owner> <name> <desc>`, got {} fields", tokens.len()),
            });
            continue;
        }
        if tokens[2].contains('.') || tokens[2].contains(';') {
            bad(format!("owner `{}` must use slashes, e.g. net/minecraft/Foo", tokens[2]));
        }
        if kind == "method" && !method_desc_ok(tokens[4]) {
            bad(format!("bad method descriptor `{}`", tokens[4]));
        } else if kind == "field" && !field_desc_ok(tokens[4]) {
            bad(format!("bad field descriptor `{}`", tokens[4]));
        }
    }
    problems
}

fn check_access_transformer(path: &Path, text: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (ix, line) in text.lines().enumerate() {
        let line_number = ix + 1;
        let line = strip_comment(line);
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let mut bad = |message: String| problems.push(Problem::new(path, Some(line_number), message));
        let modifier = tokens[0].trim_end_matches("+f").trim_end_matches("-f");
        if !matches!(modifier, "public" | "private" | "protected" | "default") {
            bad(format!("unknown modifier `{}`, expected public|private|protected|default[-f|+f]", tokens[0]));
            continue;
        }
        if tokens.len() < 2 || tokens.len() > 3 {
            bad(format!("expected `<modifier> <class> [member]`, got {} fields", tokens.len()));
            continue;
        }
        let class = tokens[1];
        let class_ok = class.split('.').all(|part| !part.is_empty() && part.chars().all(is_ident_char))
            && !class.starts_with(|c: char| c.is_ascii_digit());
        if !class_ok {
            bad(format!("bad class `{class}`, use dots and $ for inner classes: net.minecraft.Foo$Bar"));
        }
        if let Some(member) = tokens.get(2) {
            let (name, descriptor) = match member.find('(') {
                Some(at) => (&member[..at], Some(&member[at..])),
                None => (*member, None),
            };
            let name_ok = name == "*"
                || (name == "<init>" && descriptor.is_some())
                || (!name.is_empty() && name.chars().all(is_ident_char) && !name.starts_with(|c: char| c.is_ascii_digit()));
            if !name_ok {
                bad(format!("bad member name `{name}`"));
            }
            if let Some(descriptor) = descriptor
                && !(name == "*" && descriptor == "()")
                && !method_desc_ok(descriptor)
            {
                bad(format!("bad method descriptor `{descriptor}`"));
            }
        }
    }
    problems
}

fn is_access_file(path: &Path) -> bool {
    let name = file_name(path);
    name.ends_with(".accesswidener") || name == "accesstransformer.cfg"
}

fn check_access_file(path: &Path, text: &str) -> Vec<Problem> {
    if file_name(path) == "accesstransformer.cfg" {
        check_access_transformer(path, text)
    } else {
        check_access_widener(path, text)
    }
}

// ---------------------------------------------------------------------------------------------
// Manifest check
// ---------------------------------------------------------------------------------------------

fn valid_mod_id(id: &str, allow_dash: bool) -> bool {
    let mut chars = id.chars();
    (2..=64).contains(&id.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || (allow_dash && c == '-'))
}

/// `<module>` for `<module>/src/...`.
fn module_root(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|dir| file_name(dir) == "src").and_then(|src| src.parent()).map(Path::to_path_buf)
}

fn resources_dir(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| file_name(dir) == "resources")
        .map(Path::to_path_buf)
        .or_else(|| module_root(path).map(|module| module.join("src/main/resources")))
}

fn class_source_exists(module: &Path, class: &str) -> bool {
    let rel = class.replace('.', "/");
    let Ok(sets) = std::fs::read_dir(module.join("src")) else { return false };
    sets.flatten().any(|set| {
        ["java", "kotlin"]
            .iter()
            .any(|lang| ["java", "kt"].iter().any(|ext| set.path().join(lang).join(format!("{rel}.{ext}")).is_file()))
    })
}

fn check_fabric_manifest(path: &Path, text: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut add = |needle: &str, message: String| problems.push(Problem::new(path, find_line(text, needle), message));
    let value: serde_json::Value = match serde_json_lenient::from_str(text) {
        Ok(value) => value,
        Err(error) => return vec![Problem::new(path, None, format!("invalid JSON: {error}"))],
    };
    if !value.is_object() {
        return vec![Problem::new(path, Some(1), "top level must be a JSON object")];
    }
    if !value.get("schemaVersion").is_some_and(|version| version.is_number()) {
        add("{", "missing or non-numeric \"schemaVersion\"".into());
    }
    match value.get("id").and_then(|id| id.as_str()) {
        None => add("{", "missing \"id\"".into()),
        Some(id) if !valid_mod_id(id, true) => {
            add("\"id\"", format!("id `{id}` does not match ^[a-z][a-z0-9-_]{{1,63}}$"))
        }
        Some(_) => {}
    }
    if !value.get("version").and_then(|version| version.as_str()).is_some_and(|version| !version.is_empty()) {
        add("{", "missing \"version\"".into());
    }
    let module = module_root(path);
    let resources = resources_dir(path);
    if let Some(module) = &module
        && let Some(entrypoints) = value.get("entrypoints").and_then(|entrypoints| entrypoints.as_object())
    {
        for (kind, entries) in entrypoints {
            for entry in entries.as_array().into_iter().flatten() {
                let entry = entry.as_str().or_else(|| entry.get("value").and_then(|value| value.as_str()));
                let Some(entry) = entry else { continue };
                let class = entry.split("::").next().unwrap_or(entry);
                if !class_source_exists(module, class) {
                    add(
                        &format!("\"{entry}\""),
                        format!("entrypoint \"{kind}\": no source file for class `{class}` under src/*/java"),
                    );
                }
            }
        }
    }
    if let Some(resources) = &resources {
        let mut files = Vec::new();
        for entry in value.get("mixins").and_then(|mixins| mixins.as_array()).into_iter().flatten() {
            let name = entry.as_str().or_else(|| entry.get("config").and_then(|config| config.as_str()));
            files.extend(name.map(|name| ("mixin config", name)));
        }
        files.extend(value.get("accessWidener").and_then(|name| name.as_str()).map(|name| ("accessWidener", name)));
        for (what, name) in files {
            if !resources.join(name).is_file() {
                add(&format!("\"{name}\""), format!("{what} `{name}` not found in {}", resources.display()));
            }
        }
    }
    problems
}

struct TomlEntry {
    line: usize,
    table: String,
    block: usize,
    key: String,
    value: String,
}

/// Just enough TOML: tables, `[[arrays]]`, `key = value` lines, multi-line strings skipped.
/// shortcut: no real TOML parser (not a dependency), arrays and inline tables stay raw text, upgrade by adding `toml`.
fn parse_toml_lite(text: &str) -> (Vec<(String, usize, usize)>, Vec<TomlEntry>) {
    let (mut headers, mut entries) = (Vec::new(), Vec::new());
    let (mut table, mut block, mut multiline) = (String::new(), 0, None::<&str>);
    for (ix, raw) in text.lines().enumerate() {
        if let Some(delim) = multiline {
            if raw.contains(delim) {
                multiline = None;
            }
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            block += 1;
            table = line.split('#').next().unwrap_or_default().trim().trim_matches(['[', ']']).trim().to_string();
            headers.push((table.clone(), block, ix + 1));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let mut parsed = None;
        for delim in ["'''", "\"\"\""] {
            if let Some(rest) = value.strip_prefix(delim) {
                if !rest.contains(delim) {
                    multiline = Some(delim);
                }
                parsed = Some(rest.split(delim).next().unwrap_or_default().to_string());
            }
        }
        let parsed = parsed.unwrap_or_else(|| match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split(quote).next().unwrap_or_default().to_string(),
            _ => value.split('#').next().unwrap_or_default().trim().to_string(),
        });
        entries.push(TomlEntry { line: ix + 1, table: table.clone(), block, key: key.trim().to_string(), value: parsed });
    }
    (headers, entries)
}

fn check_neoforge_manifest(path: &Path, text: &str) -> Vec<Problem> {
    let mut problems = Vec::new();
    let (headers, entries) = parse_toml_lite(text);
    let get = |table: &str, block: usize, key: &str| {
        entries.iter().find(|entry| entry.table == table && entry.block == block && entry.key == key)
    };
    for key in ["modLoader", "loaderVersion"] {
        if !get("", 0, key).is_some_and(|entry| !entry.value.is_empty()) {
            problems.push(Problem::new(path, Some(1), format!("missing top-level `{key}`")));
        }
    }
    let mods: Vec<_> = headers.iter().filter(|(table, ..)| table == "mods").collect();
    if mods.is_empty() {
        problems.push(Problem::new(path, None, "no [[mods]] table"));
    }
    for (_, block, line) in mods {
        match get("mods", *block, "modId") {
            None => problems.push(Problem::new(path, Some(*line), "[[mods]] is missing `modId`")),
            Some(id) if !id.value.contains("${") && !valid_mod_id(&id.value, false) => problems.push(Problem::new(
                path,
                Some(id.line),
                format!("modId `{}` does not match ^[a-z][a-z0-9_]{{1,63}}$", id.value),
            )),
            Some(_) => {}
        }
        if !get("mods", *block, "version").is_some_and(|entry| !entry.value.is_empty()) {
            problems.push(Problem::new(path, Some(*line), "[[mods]] is missing `version`"));
        }
    }
    if let Some(resources) = resources_dir(path) {
        for entry in entries.iter().filter(|entry| entry.table == "mixins" && entry.key == "config") {
            if !entry.value.contains("${") && !resources.join(&entry.value).is_file() {
                problems.push(Problem::new(
                    path,
                    Some(entry.line),
                    format!("mixin config `{}` not found in {}", entry.value, resources.display()),
                ));
            }
        }
    }
    problems
}

fn is_manifest(path: &Path) -> bool {
    matches!(file_name(path).as_str(), "fabric.mod.json" | "neoforge.mods.toml")
}

fn check_manifest(path: &Path, text: &str) -> Vec<Problem> {
    if file_name(path) == "fabric.mod.json" {
        check_fabric_manifest(path, text)
    } else {
        check_neoforge_manifest(path, text)
    }
}

/// Runs `check` on every file under `root` accepted by `accept`, reading from disk.
fn check_all(root: &Path, accept: fn(&Path) -> bool, check: fn(&Path, &str) -> Vec<Problem>) -> Vec<Problem> {
    let files = find_files(root, 12, true, &accept);
    if files.is_empty() {
        return vec![Problem::new(root, None, "no matching file found in the project")];
    }
    files
        .iter()
        .flat_map(|file| match std::fs::read_to_string(file) {
            Ok(text) => check(file, &text),
            Err(_) => vec![Problem::new(file, None, "cannot read file")],
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// New mod templates
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Loader {
    NeoForge,
    Fabric,
}

impl Loader {
    fn label(self) -> &'static str {
        match self {
            Loader::NeoForge => "NeoForge",
            Loader::Fabric => "Fabric",
        }
    }
}

fn valid_package(package: &str) -> bool {
    !package.is_empty()
        && package.split('.').all(|part| {
            part.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

fn title_words(id: &str) -> Vec<String> {
    id.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| part[..1].to_uppercase() + &part[1..])
        .collect()
}

fn fill(template: &str, values: &[(&str, &str)]) -> String {
    values.iter().fold(template.to_string(), |text, (key, value)| text.replace(key, value))
}

/// (relative path, contents) of every file of the skeleton; the main class is the first entry.
fn new_mod_files(loader: Loader, id: &str, package: &str) -> Vec<(String, String)> {
    let class = title_words(id).concat();
    let name = title_words(id).join(" ");
    let readme = README.replace("@LOADER@", loader.label());
    let values = [("@ID@", id), ("@PKG@", package), ("@CLASS@", class.as_str()), ("@NAME@", name.as_str())];
    let f = |template: &str| fill(template, &values);
    let main = format!("src/main/java/{}/{class}.java", package.replace('.', "/"));
    let lang = format!("src/main/resources/assets/{id}/lang/en_us.json");
    let mixins = format!("src/main/resources/{id}.mixins.json");
    match loader {
        Loader::NeoForge => vec![
            (main, f(NEO_MAIN)),
            ("build.gradle".into(), f(NEO_BUILD)),
            ("settings.gradle".into(), f(NEO_SETTINGS)),
            ("gradle.properties".into(), f(NEO_PROPERTIES)),
            ("src/main/templates/META-INF/neoforge.mods.toml".into(), f(NEO_TOML)),
            (lang, f(LANG)),
            (mixins, f(MIXINS)),
            ("README.md".into(), f(&readme)),
        ],
        Loader::Fabric => vec![
            (main, f(FABRIC_MAIN)),
            ("build.gradle".into(), f(FABRIC_BUILD)),
            ("settings.gradle".into(), f(FABRIC_SETTINGS)),
            ("gradle.properties".into(), f(FABRIC_PROPERTIES)),
            ("src/main/resources/fabric.mod.json".into(), f(FABRIC_JSON)),
            (lang, f(LANG)),
            (mixins, f(MIXINS)),
            ("README.md".into(), f(&readme)),
        ],
    }
}

/// Writes the skeleton to `<root>/<id>/`; refuses an existing non-empty folder. Returns the main class path.
fn write_new_mod(root: &Path, loader: Loader, id: &str, package: &str) -> anyhow::Result<PathBuf> {
    let dir = root.join(id);
    if dir.exists() && std::fs::read_dir(&dir)?.next().is_some() {
        anyhow::bail!("{} already exists and is not empty", dir.display());
    }
    let files = new_mod_files(loader, id, package);
    for (rel, content) in &files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, content)?;
    }
    Ok(dir.join(&files[0].0))
}

const LANG: &str = "{\n  \"itemGroup.@ID@\": \"@NAME@\"\n}\n";

const MIXINS: &str = r##"{
  "required": true,
  "minVersion": "0.8",
  "package": "@PKG@.mixin",
  "compatibilityLevel": "JAVA_21",
  "mixins": [],
  "client": [],
  "injectors": {
    "defaultRequire": 1
  }
}
"##;

const README: &str = r##"# @NAME@

Minimal @LOADER@ mod skeleton generated by Zed++ (mod id `@ID@`, package `@PKG@`).

The Gradle wrapper is not included because creating it needs a download: copy `gradlew`, `gradlew.bat` and `gradle/wrapper/` from an existing mod, or run `gradle wrapper`.
Then `./gradlew runClient` starts the game and `./gradlew build` builds the jar.
"##;

const NEO_SETTINGS: &str = r##"pluginManagement {
    repositories {
        gradlePluginPortal()
    }
}

plugins {
    id 'org.gradle.toolchains.foojay-resolver-convention' version '1.0.0'
}
"##;

const NEO_PROPERTIES: &str = r##"org.gradle.jvmargs=-Xmx1G
org.gradle.daemon=true
org.gradle.parallel=true
org.gradle.caching=true
org.gradle.configuration-cache=true

parchment_minecraft_version=1.21.1
parchment_mappings_version=2024.11.17
minecraft_version=1.21.1
minecraft_version_range=[1.21.1]
neo_version=21.1.233
loader_version_range=[1,)

mod_id=@ID@
mod_name=@NAME@
mod_license=All Rights Reserved
mod_version=1.0.0
mod_group_id=@PKG@
"##;

const NEO_BUILD: &str = r##"plugins {
    id 'java-library'
    id 'net.neoforged.moddev' version '2.0.141'
    id 'idea'
}

version = mod_version
group = mod_group_id

base {
    archivesName = mod_id
}

sourceSets.main.resources {
    srcDir('src/generated/resources')
    exclude("src/generated/**/.cache")
}

// Mojang ships Java 21 to end users in 1.21.1, so mods should target Java 21.
java.toolchain.languageVersion = JavaLanguageVersion.of(21)

neoForge {
    version = project.neo_version

    parchment {
        mappingsVersion = project.parchment_mappings_version
        minecraftVersion = project.parchment_minecraft_version
    }

    runs {
        client {
            client()
            systemProperty 'neoforge.enabledGameTestNamespaces', project.mod_id
        }

        server {
            server()
            programArgument '--nogui'
            systemProperty 'neoforge.enabledGameTestNamespaces', project.mod_id
        }

        data {
            data()
            programArguments.addAll '--mod', project.mod_id, '--all', '--output', file('src/generated/resources/').getAbsolutePath(), '--existing', file('src/main/resources/').getAbsolutePath()
        }

        configureEach {
            systemProperty 'forge.logging.markers', 'REGISTRIES'
            logLevel = org.slf4j.event.Level.DEBUG
        }
    }

    mods {
        "${mod_id}" {
            sourceSet(sourceSets.main)
        }
    }
}

configurations {
    runtimeClasspath.extendsFrom localRuntime
}

dependencies {
}

// Expands ${...} properties in src/main/templates (neoforge.mods.toml).
var generateModMetadata = tasks.register("generateModMetadata", ProcessResources) {
    var replaceProperties = [
            minecraft_version      : minecraft_version,
            minecraft_version_range: minecraft_version_range,
            neo_version            : neo_version,
            loader_version_range   : loader_version_range,
            mod_id                 : mod_id,
            mod_name               : mod_name,
            mod_license            : mod_license,
            mod_version            : mod_version,
    ]
    inputs.properties replaceProperties
    expand replaceProperties
    from "src/main/templates"
    into "build/generated/sources/modMetadata"
}
sourceSets.main.resources.srcDir generateModMetadata
neoForge.ideSyncTask generateModMetadata

tasks.withType(JavaCompile).configureEach {
    options.encoding = 'UTF-8'
}
"##;

const NEO_TOML: &str = r##"modLoader="javafml"
loaderVersion="${loader_version_range}"
license="${mod_license}"

[[mods]]
modId="${mod_id}"
version="${mod_version}"
displayName="${mod_name}"
description='''A new NeoForge mod.'''

[[mixins]]
config="${mod_id}.mixins.json"

[[dependencies.${mod_id}]]
modId="neoforge"
type="required"
versionRange="[${neo_version},)"
ordering="NONE"
side="BOTH"

[[dependencies.${mod_id}]]
modId="minecraft"
type="required"
versionRange="${minecraft_version_range}"
ordering="NONE"
side="BOTH"
"##;

const NEO_MAIN: &str = r##"package @PKG@;

import org.slf4j.Logger;

import com.mojang.logging.LogUtils;

import net.neoforged.bus.api.IEventBus;
import net.neoforged.fml.ModContainer;
import net.neoforged.fml.common.Mod;

@Mod(@CLASS@.MODID)
public class @CLASS@ {
    public static final String MODID = "@ID@";
    public static final Logger LOGGER = LogUtils.getLogger();

    public @CLASS@(IEventBus modEventBus, ModContainer modContainer) {
        LOGGER.info("@NAME@ loaded");
    }
}
"##;

const FABRIC_SETTINGS: &str = r##"pluginManagement {
    repositories {
        maven { name = 'Fabric'; url = 'https://maven.fabricmc.net/' }
        mavenCentral()
        gradlePluginPortal()
    }
}
"##;

const FABRIC_PROPERTIES: &str = r##"org.gradle.jvmargs=-Xmx3G
org.gradle.parallel=true
minecraft_version=1.21.1
loader_version=0.20.1
loom_version=1.17.21
fabric_version=0.116.17+1.21.1
mod_version=1.0.0
maven_group=@PKG@
archives_base_name=@ID@
"##;

const FABRIC_BUILD: &str = r##"plugins {
    id 'fabric-loom' version "${loom_version}"
}

version = project.mod_version
group = project.maven_group
base { archivesName = project.archives_base_name }

repositories {
    mavenCentral()
}

dependencies {
    minecraft "com.mojang:minecraft:${minecraft_version}"
    mappings loom.officialMojangMappings()
    modImplementation "net.fabricmc:fabric-loader:${loader_version}"
    modImplementation "net.fabricmc.fabric-api:fabric-api:${fabric_version}"
}

processResources {
    inputs.property 'version', project.version
    filesMatching('fabric.mod.json') { expand(version: project.version) }
}

tasks.withType(JavaCompile).configureEach {
    options.release = 21
    options.encoding = 'UTF-8'
}

java { withSourcesJar(); toolchain.languageVersion = JavaLanguageVersion.of(21) }
"##;

const FABRIC_JSON: &str = r##"{
  "schemaVersion": 1,
  "id": "@ID@",
  "version": "${version}",
  "name": "@NAME@",
  "description": "A new Fabric mod.",
  "authors": [],
  "license": "All-Rights-Reserved",
  "environment": "*",
  "entrypoints": {
    "main": [
      "@PKG@.@CLASS@"
    ]
  },
  "mixins": [
    "@ID@.mixins.json"
  ],
  "depends": {
    "fabricloader": ">=0.20.1",
    "minecraft": "~1.21.1",
    "java": ">=21",
    "fabric-api": ">=0.116.17+1.21.1"
  }
}
"##;

const FABRIC_MAIN: &str = r##"package @PKG@;

import net.fabricmc.api.ModInitializer;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

public final class @CLASS@ implements ModInitializer {
    public static final String MOD_ID = "@ID@";
    public static final Logger LOGGER = LoggerFactory.getLogger(MOD_ID);

    @Override
    public void onInitialize() {
        LOGGER.info("@NAME@ loaded");
    }
}
"##;

// ---------------------------------------------------------------------------------------------
// UI glue
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Step {
    ModId,
    Package,
}

/// Single-line text modal that asks for the mod id, then the package, then writes the skeleton.
struct NewModModal {
    workspace: WeakEntity<Workspace>,
    root: PathBuf,
    loader: Loader,
    step: Step,
    mod_id: String,
    error: Option<String>,
    editor: Entity<Editor>,
}

impl ModalView for NewModModal {}
impl EventEmitter<DismissEvent> for NewModModal {}

impl Focusable for NewModModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl NewModModal {
    fn new(
        workspace: WeakEntity<Workspace>,
        root: PathBuf,
        loader: Loader,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("my_mod", window, cx);
            editor
        });
        Self { workspace, root, loader, step: Step::ModId, mod_id: String::new(), error: None, editor }
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).text(cx).trim().to_string();
        match self.step {
            Step::ModId => {
                if !valid_mod_id(&text, self.loader == Loader::Fabric) {
                    let allowed = if self.loader == Loader::Fabric { "a-z 0-9 _ -" } else { "a-z 0-9 _" };
                    self.error = Some(format!("Mod id: 2-64 chars, starts with a-z, then {allowed}"));
                } else if self.root.join(&text).exists() {
                    self.error = Some(format!("Folder {text} already exists in the project"));
                } else {
                    self.error = None;
                    self.step = Step::Package;
                    let package = format!("com.example.{}", text.replace('-', "_"));
                    self.editor.update(cx, |editor, cx| editor.set_text(package, window, cx));
                    self.mod_id = text;
                }
                cx.notify();
            }
            Step::Package => {
                if !valid_package(&text) {
                    self.error = Some("Package: lowercase dotted name, e.g. com.example.my_mod".into());
                    cx.notify();
                    return;
                }
                let result = write_new_mod(&self.root, self.loader, &self.mod_id, &text);
                cx.emit(DismissEvent);
                let workspace = self.workspace.clone();
                // Deferred: do not touch the workspace while it is running this modal's action.
                cx.spawn_in(window, async move |_, cx| {
                    workspace
                        .update_in(cx, |workspace, window, cx| match result {
                            Ok(main_class) => workspace
                                .open_abs_path(main_class, OpenOptions::default(), window, cx)
                                .detach_and_log_err(cx),
                            Err(error) => toast(workspace, format!("New mod failed: {error:#}"), cx),
                        })
                        .ok();
                })
                .detach();
            }
        }
    }
}

impl Render for NewModModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prompt = match self.step {
            Step::ModId => format!("New {} mod: mod id", self.loader.label()),
            Step::Package => format!("New {} mod: Java package", self.loader.label()),
        };
        let (hint, color) = match &self.error {
            Some(error) => (error.clone(), Color::Error),
            None => ("Enter to continue, Escape to cancel".to_string(), Color::Muted),
        };
        v_flex()
            .w(rems(28.))
            .elevation_2(cx)
            .key_context("ZedppNewMod")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .child(div().px_2().pt_2().child(Label::new(prompt)))
            .child(div().px_2().py_1().child(self.editor.clone()))
            .child(div().px_2().pb_2().child(Label::new(hint).color(color)))
    }
}

fn toast(workspace: &mut Workspace, message: impl Into<String>, cx: &mut Context<Workspace>) {
    struct McToast;
    workspace.show_toast(Toast::new(NotificationId::unique::<McToast>(), message.into()).autohide(), cx);
}

fn active_path(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let path = workspace.active_item(cx)?.project_path(cx)?;
    workspace.project().read(cx).absolute_path(&path, cx)
}

/// Active file and its text (unsaved edits included when it is an editor).
fn active_file(workspace: &Workspace, cx: &App) -> Option<(PathBuf, String)> {
    let path = active_path(workspace, cx)?;
    let text = match workspace.active_item_as::<Editor>(cx) {
        Some(editor) => editor.read(cx).buffer().read(cx).snapshot(cx).text(),
        None => std::fs::read_to_string(&path).ok()?,
    };
    Some((path, text))
}

fn project_root(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    FileContext::from_workspace(workspace, cx).root
}

/// Runs `job` off the UI thread, then shows its problems.
fn run_check(
    workspace: &mut Workspace,
    title: &'static str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    job: impl FnOnce(PathBuf) -> Vec<Problem> + Send + 'static,
) {
    let Some(root) = project_root(workspace, cx) else {
        toast(workspace, "Open a project folder first.", cx);
        return;
    };
    let task = cx.background_spawn(async move { job(root) });
    cx.spawn_in(window, async move |workspace, cx| {
        let problems = task.await;
        workspace.update_in(cx, |workspace, window, cx| show_report(workspace, title, &problems, window, cx)).ok();
    })
    .detach();
}

/// Toast with the count; with problems, also opens the report as a file in the temp folder.
// shortcut: report is a temp file, not an untitled buffer, switch to a scratch buffer when one is easy to create
fn show_report(
    workspace: &mut Workspace,
    title: &str,
    problems: &[Problem],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if problems.is_empty() {
        toast(workspace, format!("{title}: no problems found"), cx);
        return;
    }
    toast(workspace, format!("{title}: {} problem(s), report opened", problems.len()), cx);
    let lines: Vec<String> = problems.iter().map(|problem| problem.to_string()).collect();
    let report = format!("{title}: {} problem(s)\n\n{}\n", problems.len(), lines.join("\n"));
    let path = std::env::temp_dir()
        .join("zedpp-mc-reports")
        .join(format!("{}.txt", title.to_lowercase().replace(' ', "-")));
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| std::fs::write(&path, report));
    match written {
        Ok(()) => workspace.open_abs_path(path, OpenOptions::default(), window, cx).detach_and_log_err(cx),
        Err(error) => toast(workspace, format!("Could not write the report: {error}"), cx),
    }
}

fn java_text_with_mixin(editor: &Editor, cx: &App) -> bool {
    crate::editor_extension(editor, cx).as_deref() == Some("java")
        && editor
            .buffer()
            .read(cx)
            .as_singleton()
            .is_some_and(|buffer| first_mixin_line(&buffer.read(cx).text()).is_some())
}

pub fn init(cx: &mut App) {
    cx.default_global::<ContextMenuExtensions>().0.push(Box::new(|editor, cx| {
        let mut items: Vec<(SharedString, Box<dyn Action>)> = Vec::new();
        if java_text_with_mixin(editor, cx) {
            items.push(("Go to Mixin Target".into(), Box::new(GoToMixinTarget)));
        }
        let is_access = editor
            .buffer()
            .read(cx)
            .as_singleton()
            .and_then(|buffer| buffer.read(cx).file().map(|file| is_access_file(Path::new(file.file_name(cx)))))
            .unwrap_or(false);
        if is_access {
            items.push(("Check access file".into(), Box::new(CheckAccessFile)));
        }
        items
    }));
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|workspace, _: &NewMod, window, cx| {
            let Some(root) = project_root(workspace, cx) else {
                toast(workspace, "Open a project folder first.", cx);
                return;
            };
            let answer = window.prompt(
                PromptLevel::Info,
                "New Minecraft mod",
                Some("Choose the mod loader. The skeleton is created in a new folder of the project."),
                &["NeoForge", "Fabric", "Cancel"],
                cx,
            );
            let handle = cx.entity().downgrade();
            cx.spawn_in(window, async move |workspace, cx| {
                let loader = match answer.await.ok() {
                    Some(0) => Loader::NeoForge,
                    Some(1) => Loader::Fabric,
                    _ => return,
                };
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        workspace.toggle_modal(window, cx, move |window, cx| {
                            NewModModal::new(handle, root, loader, window, cx)
                        });
                    })
                    .ok();
            })
            .detach();
        });
        workspace.register_action(|workspace, _: &CheckMixins, window, cx| {
            run_check(workspace, "Mixin check", window, cx, |root| check_mixins(&root));
        });
        workspace.register_action(|workspace, _: &CheckAccessFile, window, cx| {
            let active = active_file(workspace, cx).filter(|(path, _)| is_access_file(path));
            run_check(workspace, "Access file check", window, cx, move |root| match active {
                Some((path, text)) => check_access_file(&path, &text),
                None => check_all(&root, is_access_file, check_access_file),
            });
        });
        workspace.register_action(|workspace, _: &CheckManifest, window, cx| {
            let active = active_file(workspace, cx).filter(|(path, _)| is_manifest(path));
            run_check(workspace, "Manifest check", window, cx, move |root| match active {
                Some((path, text)) => check_manifest(&path, &text),
                None => check_all(&root, is_manifest, check_manifest),
            });
        });
        workspace.register_action(|workspace, _: &GoToMixinTarget, window, cx| {
            let Some((_, text)) = active_file(workspace, cx) else {
                toast(workspace, "Open a Java file with @Mixin first.", cx);
                return;
            };
            let targets = parse_mixin_targets(&text);
            if targets.is_empty() {
                toast(workspace, "No @Mixin target found in this file.", cx);
                return;
            }
            let Some(root) = project_root(workspace, cx) else {
                toast(workspace, "Open a project folder first.", cx);
                return;
            };
            let candidates: Vec<String> = targets.iter().flat_map(|target| target_candidates(target, &text)).collect();
            let shown = candidates.first().cloned().unwrap_or_default();
            let task = cx.background_spawn(async move { find_target_source(&root, &candidates) });
            cx.spawn_in(window, async move |workspace, cx| {
                let lookup = task.await;
                workspace
                    .update_in(cx, |workspace, window, cx| match lookup {
                        SourceLookup::Found(path) => {
                            workspace.open_abs_path(path, OpenOptions::default(), window, cx).detach_and_log_err(cx)
                        }
                        SourceLookup::NotFound => toast(
                            workspace,
                            format!(
                                "Source of {shown} not found. Generate Minecraft sources first (\"Minecraft (Fabric): generate sources\"; NeoForge does this on import)."
                            ),
                            cx,
                        ),
                    })
                    .ok();
            })
            .detach();
        });
    })
    .detach();
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zedpp-mc-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn mixin_check_good_and_bad() {
        let root = temp("mixins");
        put(
            &root,
            "src/main/resources/m.mixins.json",
            r#"{"package":"a.mixin","mixins":["GoodMixin"],"client":["client.CMixin","MissingMixin"]}"#,
        );
        put(&root, "src/main/java/a/mixin/GoodMixin.java", "@Mixin(Foo.class)\nclass GoodMixin {}");
        put(&root, "src/main/java/a/mixin/client/CMixin.java", "@Mixin(Foo.class) class CMixin {}");
        put(&root, "src/main/java/a/mixin/Unlisted.java", "package a.mixin;\n\n@Mixin(targets = \"x\")\nclass Unlisted {}");
        put(&root, "src/main/java/a/mixin/Helper.java", "// @Mixin in a comment\n@MixinExtras class Helper {}");
        let problems = check_mixins(&root);
        assert_eq!(problems.len(), 2, "{problems:#?}");
        assert!(problems[0].message.contains("MissingMixin") && problems[0].line == Some(1));
        assert!(problems[1].path.ends_with("Unlisted.java") && problems[1].line == Some(3));
        put(
            &root,
            "src/main/resources/m.mixins.json",
            r#"{"package":"a.mixin","mixins":["GoodMixin","Unlisted"],"client":["client.CMixin"]}"#,
        );
        assert!(check_mixins(&root).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(check_mixins(&root).len(), 1);
    }

    #[test]
    fn mixin_targets_and_resolution() {
        let java = "package a.mixin;\nimport net.minecraft.world.entity.LivingEntity;\nimport net.minecraft.world.*;\n@Mixin(LivingEntity.class)\nclass M {}";
        let targets = parse_mixin_targets(java);
        assert_eq!(targets, vec![MixinTarget::Class("LivingEntity".into())]);
        let candidates = target_candidates(&targets[0], java);
        assert_eq!(candidates[0], "net.minecraft.world.entity.LivingEntity");
        assert!(candidates.contains(&"net.minecraft.world.LivingEntity".to_string()));
        assert_eq!(source_rel_path(&candidates[0]), "net/minecraft/world/entity/LivingEntity.java");

        let named = parse_mixin_targets("@Mixin(targets = {\"net/minecraft/A$B\", \"Lnet/x/C;\"}, remap = false)\nclass M {}");
        assert_eq!(named, vec![MixinTarget::Named("net/minecraft/A$B".into()), MixinTarget::Named("Lnet/x/C;".into())]);
        assert_eq!(target_candidates(&named[1], ""), vec!["net.x.C"]);
        assert_eq!(source_rel_path("net.minecraft.A$B"), "net/minecraft/A.java");
        assert_eq!(source_rel_path("net.minecraft.Outer.Inner"), "net/minecraft/Outer.java");

        let qualified = parse_mixin_targets("@Mixin(value = {net.a.B.class, C.class})");
        assert_eq!(qualified.len(), 2);
        assert_eq!(target_candidates(&qualified[0], ""), vec!["net.a.B"]);
        assert!(parse_mixin_targets("class Plain {}").is_empty());
    }

    #[test]
    fn finds_source_in_project() {
        let root = temp("source");
        put(&root, "src/main/java/net/x/Foo.java", "class Foo {}");
        let found = find_target_source(&root, &["net.x.Foo".to_string()]);
        assert!(matches!(found, SourceLookup::Found(path) if path.ends_with("net/x/Foo.java")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn access_widener() {
        let p = Path::new("a.accesswidener");
        let good = "accessWidener v2 named\n# comment\naccessible class net/minecraft/Foo\ntransitive-accessible field net/minecraft/Foo bar I # trailing\nextendable method net/minecraft/Foo run (ILjava/lang/String;[J)V\nmutable field net/minecraft/Foo f [Ljava/lang/String;\n";
        assert!(check_access_widener(p, good).is_empty(), "{:?}", check_access_widener(p, good));
        let bad = "accessWidener v3 named\naccessible class\nmutable class net/Foo\nexplode field net/Foo a I\naccessible field net.minecraft.Foo bar I\naccessible method net/Foo m (I)\naccessible field net/Foo f Lnet/Foo\nextendable field net/Foo f I\n";
        let lines: Vec<_> = check_access_widener(p, bad).iter().filter_map(|problem| problem.line).collect();
        assert_eq!(lines, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(check_access_widener(p, "accessWidener v1 named\ntransitive-accessible class a/B\n").len(), 1);
        assert_eq!(check_access_widener(p, "accessible class a/B\n")[0].line, Some(1));
    }

    #[test]
    fn access_transformer() {
        let p = Path::new("accesstransformer.cfg");
        let good = "# comment\npublic net.minecraft.world.Foo\npublic-f net.minecraft.world.Foo bar\ndefault+f net.minecraft.world.Foo$Inner baz\nprotected net.minecraft.world.Foo m(ILjava/lang/String;)V\npublic net.minecraft.world.Foo <init>()V\npublic net.minecraft.world.Foo *\n";
        assert!(check_access_transformer(p, good).is_empty(), "{:?}", check_access_transformer(p, good));
        let bad = "open net.Foo\npublic\npublic net/minecraft/Foo\npublic net.Foo bar baz\npublic net.Foo m(I\npublic net.Foo 1bad\n";
        let lines: Vec<_> = check_access_transformer(p, bad).iter().filter_map(|problem| problem.line).collect();
        assert_eq!(lines, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn fabric_manifest() {
        let root = temp("fabric");
        let manifest = root.join("src/main/resources/fabric.mod.json");
        put(&root, "src/main/java/a/Main.java", "class Main {}");
        put(&root, "src/main/resources/a.mixins.json", "{}");
        let good = r#"{"schemaVersion":1,"id":"my-mod","version":"1.0","entrypoints":{"main":["a.Main","a.Main::init"]},"mixins":["a.mixins.json"]}"#;
        assert!(check_fabric_manifest(&manifest, good).is_empty(), "{:?}", check_fabric_manifest(&manifest, good));
        let bad = "{\n\"id\":\"My Mod\",\n\"entrypoints\":{\"main\":[\"a.Nope\"]},\n\"mixins\":[\"gone.mixins.json\"],\n\"accessWidener\":\"x.accesswidener\"\n}";
        let messages: Vec<_> = check_fabric_manifest(&manifest, bad).into_iter().map(|problem| problem.message).collect();
        assert_eq!(messages.len(), 6, "{messages:#?}");
        assert!(check_fabric_manifest(&manifest, "{ nope")[0].message.contains("invalid JSON"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn neoforge_manifest() {
        let root = temp("neo");
        let manifest = root.join("src/main/resources/META-INF/neoforge.mods.toml");
        put(&root, "src/main/resources/m.mixins.json", "{}");
        let good = "modLoader=\"javafml\"\nloaderVersion=\"[1,)\" # c\n[[mods]]\nmodId=\"my_mod\"\nversion=\"1\"\ndescription='''\nmodId=\"ignored\n'''\n[[mixins]]\nconfig=\"m.mixins.json\"\n";
        assert!(check_neoforge_manifest(&manifest, good).is_empty(), "{:?}", check_neoforge_manifest(&manifest, good));
        let bad = "modLoader=\"javafml\"\n[[mods]]\nmodId=\"My-Mod\"\n[[mods]]\nversion=\"1\"\n[[mixins]]\nconfig=\"missing.json\"\n";
        let lines: Vec<_> = check_neoforge_manifest(&manifest, bad).iter().map(|problem| problem.line).collect();
        assert_eq!(lines, vec![Some(1), Some(3), Some(2), Some(4), Some(7)]);
        assert_eq!(check_neoforge_manifest(&manifest, "").len(), 3);
        // the generated template (with ${...} placeholders) is accepted
        let template = new_mod_files(Loader::NeoForge, "my_mod", "com.example.my_mod");
        let toml = template.iter().find(|(rel, _)| rel.ends_with("neoforge.mods.toml")).unwrap();
        assert!(check_neoforge_manifest(&manifest, &toml.1).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn new_mod_skeleton_passes_own_checks() {
        for (loader, id) in [(Loader::NeoForge, "my_mod"), (Loader::Fabric, "my-mod")] {
            let root = temp(&format!("new-{}", loader.label()));
            let main = write_new_mod(&root, loader, id, "com.example.my_mod").unwrap();
            assert!(main.ends_with("com/example/my_mod/MyMod.java"));
            assert!(std::fs::read_to_string(&main).unwrap().contains(&format!("\"{id}\"")));
            let mod_dir = root.join(id);
            assert!(mod_dir.join("build.gradle").is_file() && mod_dir.join("README.md").is_file());
            assert!(!mod_dir.join("gradlew").exists());
            assert_eq!(check_mixins(&mod_dir), Vec::<Problem>::new());
            assert_eq!(check_all(&mod_dir, is_manifest, check_manifest), Vec::<Problem>::new());
            assert!(write_new_mod(&root, loader, id, "com.example.my_mod").is_err());
            std::fs::remove_dir_all(&root).unwrap();
        }
        assert!(valid_package("com.example.x1") && !valid_package("Com.example") && !valid_package("a..b") && !valid_package(""));
        assert!(valid_mod_id("my-mod", true) && !valid_mod_id("my-mod", false) && !valid_mod_id("a", true) && !valid_mod_id("1ab", true));
        assert_eq!(title_words("my-cool_mod").concat(), "MyCoolMod");
    }
}
