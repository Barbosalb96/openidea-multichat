//! Workspace context for the chat: a compact map of the project, the files a question refers to, and a character budget.
//!
//! Plain std, no disk access. The plugin runs as WASM, so the caller passes the project's root-relative paths (from
//! `Project::find_files`) and the file contents (from `Project::read_file`); this module only decides what to send.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Total characters of attached file content sent with one question (hard budget).
pub const MAX_CONTEXT_CHARS: usize = 50_000;
/// The project map is capped on its own so a huge tree cannot crowd out the files.
pub const MAX_TREE_CHARS: usize = 8_000;
pub const MAX_TREE_DEPTH: usize = 4;
/// Files bigger than this are never read into the context.
pub const MAX_FILE_BYTES: usize = 200 * 1024;
/// Most files a `@pasta/` mention may bring in.
pub const MAX_FOLDER_FILES: usize = 20;

/// Folders that are never part of the map or the context.
pub const IGNORED_DIRS: &[&str] = &[
    ".git", "target", "node_modules", ".idea", ".vscode", "dist", "build", "__pycache__", "vendor", ".next",
];

const BINARY_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "pdf", "zip", "gz", "tgz", "tar", "jar", "class", "wasm", "so",
    "dylib", "dll", "exe", "bin", "o", "a", "woff", "woff2", "ttf", "otf", "mp3", "mp4", "mov", "wav", "sqlite", "db",
];

const TRUNCATED_NOTE: &str = "[... truncado ...]";

/// True when a root-relative path lies inside an ignored folder.
pub fn is_ignored(rel: &str) -> bool {
    rel.split('/').any(|part| IGNORED_DIRS.contains(&part))
}

/// True for files whose content is not worth sending as text.
pub fn is_binary(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => BINARY_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()),
        _ => false,
    }
}

const SAFE_ENV_SUFFIXES: [&str; 4] = [".example", ".sample", ".dist", ".template"];

/// Files that usually hold passwords, tokens or private keys. They are never sent to a chat, never read for the model
/// and never changed by it, even when the question names them.
pub fn is_sensitive(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if name == ".env" {
        return true;
    }
    if name.starts_with(".env.") {
        return !SAFE_ENV_SUFFIXES.iter().any(|s| name.ends_with(s));
    }
    matches!(ext, "pem" | "key" | "p12" | "pfx" | "keystore" | "jks")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || matches!(name.as_str(), ".npmrc" | ".netrc" | ".pgpass" | ".htpasswd" | "secrets.json" | "secrets.yml" | "secrets.yaml" | "credentials" | "credentials.json")
        || (name.starts_with("service-account") && ext == "json")
}

// ---------------------------------------------------------------------------
// The project map

#[derive(Default)]
struct Node {
    dirs: BTreeMap<String, Node>,
    files: Vec<String>,
}

impl Node {
    fn count(&self) -> usize {
        self.files.len() + self.dirs.values().map(Node::count).sum::<usize>() + self.dirs.len()
    }
}

/// A compact tree of the project, from root-relative paths. Ignored folders are left out; a folder deeper than
/// `max_depth` is shown as a one-line count.
pub fn build_project_tree(paths: &[String], max_depth: usize) -> String {
    let mut root = Node::default();
    for path in paths {
        if path.is_empty() || is_ignored(path) {
            continue;
        }
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((file, dirs)) = parts.split_last() else { continue };
        let mut node = &mut root;
        for dir in dirs {
            node = node.dirs.entry((*dir).to_string()).or_default();
        }
        node.files.push((*file).to_string());
    }
    let mut out = String::new();
    render(&root, 0, max_depth.max(1), &mut out);
    cap_chars(&out, MAX_TREE_CHARS, "\n… (árvore truncada)")
}

fn render(node: &Node, depth: usize, max_depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth);
    for (name, child) in &node.dirs {
        let _ = writeln!(out, "{indent}{name}/");
        if depth + 1 < max_depth {
            render(child, depth + 1, max_depth, out);
        } else if child.count() > 0 {
            let _ = writeln!(out, "{indent}  … ({} itens)", child.count());
        }
    }
    let mut files = node.files.clone();
    files.sort();
    for file in files {
        let _ = writeln!(out, "{indent}{file}");
    }
}

// ---------------------------------------------------------------------------
// What the question refers to

/// The `@caminho/do/arquivo` and `@pasta/` mentions in a question, in the order they appear.
pub fn parse_mentions(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let preceded_by_word = i > 0 && chars[i - 1].is_alphanumeric();
        if chars[i] == '@' && !preceded_by_word {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && (chars[end].is_alphanumeric() || "_./-".contains(chars[end])) {
                end += 1;
            }
            let token: String = chars[start..end].iter().collect();
            let token = token.trim_end_matches('.').to_string();
            if !token.is_empty() && (token.contains('/') || token.contains('.')) && !out.contains(&token) {
                out.push(token);
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    out
}

/// Matches mentions to project paths. A mention is an exact path, a unique path ending in it, or a folder (`pasta/`).
/// Returns the files found and the mentions that matched nothing (or matched more than one file).
pub fn resolve_mentions(mentions: &[String], paths: &[String]) -> (Vec<String>, Vec<String>) {
    let mut files: Vec<String> = Vec::new();
    let mut unresolved = Vec::new();
    for mention in mentions {
        let key = mention.trim_start_matches("./");
        let found: Vec<String> = if key.ends_with('/') {
            paths.iter().filter(|p| p.starts_with(key) && !is_ignored(p) && !is_binary(p) && !is_sensitive(p)).take(MAX_FOLDER_FILES).cloned().collect()
        } else if let Some(exact) = paths.iter().find(|p| p.as_str() == key) {
            vec![exact.clone()].into_iter().filter(|p| !is_sensitive(p)).collect()
        } else {
            let suffix = format!("/{key}");
            let by_suffix: Vec<String> = paths.iter().filter(|p| p.ends_with(&suffix) && !is_sensitive(p)).cloned().collect();
            if by_suffix.len() == 1 { by_suffix } else { Vec::new() }
        };
        if found.is_empty() {
            unresolved.push(mention.clone());
        }
        for path in found {
            if !files.contains(&path) {
                files.push(path);
            }
        }
    }
    (files, unresolved)
}

/// Project files whose name, or a folder in their path, is a word of the question. Best matches first.
pub fn relevant_paths(question: &str, paths: &[String], limit: usize) -> Vec<String> {
    let mut words: Vec<String> = question
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect();
    words.sort();
    words.dedup();
    if words.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u32, &String)> = paths
        .iter()
        .filter(|p| !is_ignored(p) && !is_binary(p) && !is_sensitive(p))
        .filter_map(|p| {
            let name = p.rsplit('/').next().unwrap_or(p).to_lowercase();
            let stem = name.rsplit_once('.').map(|(s, _)| s.to_string()).unwrap_or_else(|| name.clone());
            let mut score = 0;
            // A word of four letters or more may name the start of a file ("provider" -> providers.rs).
            let names_file = words.iter().any(|w| *w == stem || *w == name || (w.chars().count() >= 4 && stem.starts_with(w.as_str())));
            if names_file {
                score += 2;
            }
            let folders = p.split('/').rev().skip(1);
            score += folders.filter(|f| words.contains(&f.to_lowercase())).count() as u32;
            (score > 0).then_some((score, p))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(b.1)));
    scored.into_iter().take(limit).map(|(_, p)| p.clone()).collect()
}

// ---------------------------------------------------------------------------
// Files named by an error

/// A place in a project file that an error message points to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceRef {
    pub path: String,
    pub line: Option<usize>,
}

/// The project files a pasted error or stack trace mentions, in the order they first appear, each with the first line
/// given for it. Works for PHP (`file.php:33`, `file.php(33)`), Python (`File "x.py", line 12`), JS/Rust/Java
/// (`file.js:10:5`) and anything else that writes a path followed by a line. Only real project files match, so
/// `vendor/` frames and unknown paths are ignored.
pub fn parse_trace_refs(text: &str, paths: &[String]) -> Vec<TraceRef> {
    let mut basenames: BTreeMap<&str, usize> = BTreeMap::new();
    for p in paths {
        *basenames.entry(p.rsplit('/').next().unwrap_or(p)).or_default() += 1;
    }
    let mut hits: Vec<(usize, TraceRef)> = Vec::new();
    for p in paths {
        if is_ignored(p) || is_binary(p) || is_sensitive(p) {
            continue;
        }
        let base = p.rsplit('/').next().unwrap_or(p);
        if p.contains('/') {
            find_refs(text, p, p, false, &mut hits);
        }
        // A bare name is only trusted when a line follows it and no other file shares the name.
        if basenames.get(base) == Some(&1) {
            find_refs(text, base, p, true, &mut hits);
        }
    }
    hits.sort_by_key(|(at, _)| *at);
    let mut out: Vec<TraceRef> = Vec::new();
    for (_, found) in hits {
        match out.iter_mut().find(|r| r.path == found.path) {
            Some(existing) => {
                if existing.line.is_none() {
                    existing.line = found.line;
                }
            }
            None => out.push(found),
        }
    }
    out
}

fn find_refs(text: &str, needle: &str, path: &str, need_line: bool, hits: &mut Vec<(usize, TraceRef)>) {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(offset) = text[from..].find(needle) {
        let at = from + offset;
        let end = at + needle.len();
        from = end;
        if text[..at].chars().next_back().is_some_and(is_word) || text[end..].chars().next().is_some_and(is_word) {
            continue;
        }
        let line = line_after(&text[end..]);
        if need_line && line.is_none() {
            continue;
        }
        hits.push((at, TraceRef { path: path.to_string(), line }));
    }
}

/// The line number written right after a file name: `:33`, `(33)` or `", line 33`.
fn line_after(rest: &str) -> Option<usize> {
    let digits_from = rest
        .strip_prefix(':')
        .or_else(|| rest.strip_prefix('('))
        .or_else(|| rest.strip_prefix("\", line "))
        .or_else(|| rest.strip_prefix("', line "))
        .or_else(|| rest.strip_prefix(", line "))?;
    let digits: String = digits_from.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok().filter(|n| *n > 0)
}

/// Files longer than this are cut to a window around the error line instead of being sent whole.
pub const WINDOW_FILE_LINES: usize = 300;
pub const WINDOW_RADIUS: usize = 60;

/// The lines around `line` in a long file, with the first and last line sent (1-based). `None` when the file is short
/// enough to send whole, or the line is not in it.
pub fn window_around(content: &str, line: usize) -> Option<(String, (usize, usize))> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() <= WINDOW_FILE_LINES || line == 0 || line > lines.len() {
        return None;
    }
    let start = line.saturating_sub(WINDOW_RADIUS).max(1);
    let end = (line + WINDOW_RADIUS).min(lines.len());
    Some((lines[start - 1..end].join("\n"), (start, end)))
}

// ---------------------------------------------------------------------------
// The budget

/// A file that may go into the context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: String,
    pub content: String,
    /// Lower goes first: 0 for the open file and the selection, 1 for `@` mentions, 2 for files that match the words.
    pub priority: u8,
    /// First and last line of a selection (1-based), when only part of the file was attached.
    pub lines: Option<(usize, usize)>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Budget {
    pub files: Vec<Candidate>,
    /// Paths left out because the budget ran out.
    pub dropped: Vec<String>,
}

/// Keeps the candidates within `max_chars` in all. Higher priority first; the file that crosses the limit is cut with a
/// visible note, and anything after it that does not fit a useful piece is dropped and listed.
pub fn fit_budget(mut candidates: Vec<Candidate>, max_chars: usize) -> Budget {
    candidates.sort_by_key(|c| c.priority);
    let mut left = max_chars;
    let mut files = Vec::new();
    let mut dropped = Vec::new();
    for mut candidate in candidates {
        let len = candidate.content.chars().count();
        if len <= left {
            left -= len;
            files.push(candidate);
        } else if left >= 2_000 {
            let keep = left - TRUNCATED_NOTE.chars().count() - 1;
            candidate.content = format!("{}\n{TRUNCATED_NOTE}", take_chars(&candidate.content, keep));
            left = 0;
            files.push(candidate);
        } else {
            dropped.push(candidate.path);
        }
    }
    Budget { files, dropped }
}

fn take_chars(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

fn cap_chars(text: &str, max: usize, note: &str) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{}{note}", take_chars(text, max))
}

// ---------------------------------------------------------------------------
// The message

/// Escapes what would break a double-quoted XML attribute.
pub fn escape_attr(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The question as the model reads it: the project map, the attached files, the files left out, and the request.
pub fn format_agent_prompt(tree: Option<&str>, files: &[Candidate], dropped: &[String], request: &str) -> String {
    let mut out = String::new();
    if let Some(tree) = tree {
        let _ = writeln!(out, "<project_tree>\n{}\n</project_tree>", tree.trim_end());
    }
    if !files.is_empty() {
        out.push_str("<attached_files>\n");
        for file in files {
            let lines = file.lines.map(|(a, b)| format!(" lines=\"{a}-{b}\"")).unwrap_or_default();
            let _ = writeln!(out, "<file path=\"{}\"{lines}>\n{}\n</file>", escape_attr(&file.path), file.content.trim_end_matches('\n'));
        }
        out.push_str("</attached_files>\n");
    }
    if !dropped.is_empty() {
        let _ = writeln!(out, "<omitted_files>{}</omitted_files>", escape_attr(&dropped.join(", ")));
    }
    let _ = write!(out, "<user_request>\n{}\n</user_request>", request.trim());
    out
}

// ---------------------------------------------------------------------------
// Follow-up messages in the same conversation

/// What was already sent in this conversation, so a follow-up sends only what changed.
#[derive(Default, Debug)]
pub struct ContextMemory {
    tree: Option<u64>,
    files: BTreeMap<String, u64>,
}

impl ContextMemory {
    /// The tree (only if it differs from the last one sent) and the files that are new or changed since then.
    pub fn delta(&mut self, tree: &str, files: &[Candidate]) -> (Option<String>, Vec<Candidate>) {
        let tree_hash = fnv1a(tree);
        let tree_out = (self.tree != Some(tree_hash)).then(|| tree.to_string());
        self.tree = Some(tree_hash);
        let mut changed = Vec::new();
        for file in files {
            let hash = fnv1a(&file.content);
            if self.files.get(&file.path) != Some(&hash) {
                changed.push(file.clone());
            }
            self.files.insert(file.path.clone(), hash);
        }
        (tree_out, changed)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// 64-bit FNV-1a: stable across runs, enough to notice that a text changed.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn candidate(path: &str, content: &str, priority: u8) -> Candidate {
        Candidate { path: path.into(), content: content.into(), priority, lines: None }
    }

    #[test]
    fn ignores_heavy_folders_and_binaries() {
        assert!(is_ignored("target/debug/x"));
        assert!(is_ignored("web/node_modules/a.js"));
        assert!(!is_ignored("src/target_utils.rs"));
        assert!(!is_ignored(".gitignore"));
        assert!(is_binary("assets/logo.PNG"));
        assert!(!is_binary("src/lib.rs"));
        assert!(!is_binary("Makefile"));
    }

    #[test]
    fn tree_lists_folders_first_and_skips_ignored() {
        let tree = build_project_tree(
            &paths(&["src/lib.rs", "src/providers.rs", "Cargo.toml", "target/x.o", "web/index.html"]),
            MAX_TREE_DEPTH,
        );
        assert_eq!(tree, "src/\n  lib.rs\n  providers.rs\nweb/\n  index.html\nCargo.toml\n");
    }

    #[test]
    fn tree_collapses_folders_past_the_depth() {
        let tree = build_project_tree(&paths(&["a/b/c/d/e/f.txt", "a/b/c/d/g.txt"]), 2);
        assert_eq!(tree, "a/\n  b/\n    … (5 itens)\n");
    }

    #[test]
    fn tree_is_capped() {
        let many: Vec<String> = (0..5000).map(|i| format!("pasta{i}/arquivo_com_nome_longo_{i}.rs")).collect();
        let tree = build_project_tree(&many, MAX_TREE_DEPTH);
        assert!(tree.chars().count() <= MAX_TREE_CHARS + 40);
        assert!(tree.ends_with("(árvore truncada)"));
    }

    #[test]
    fn mentions_need_a_path_shape() {
        let found = parse_mentions("veja @src/main.rs e @web/ mas não @README, nem user@gmail.com. Ok (@lib.rs).");
        assert_eq!(found, vec!["src/main.rs", "web/", "lib.rs"]);
    }

    #[test]
    fn mentions_resolve_exact_suffix_and_folder() {
        let all = paths(&["src/main.rs", "src/lib.rs", "web/index.html", "web/app.js", "target/x.rs"]);
        let (files, missing) = resolve_mentions(
            &paths(&["src/main.rs", "index.html", "web/", "nada.rs", "lib.rs"]),
            &all,
        );
        assert_eq!(files, paths(&["src/main.rs", "web/index.html", "web/app.js", "src/lib.rs"]));
        assert_eq!(missing, paths(&["nada.rs"]));
    }

    #[test]
    fn ambiguous_suffix_is_not_guessed() {
        let all = paths(&["a/mod.rs", "b/mod.rs"]);
        let (files, missing) = resolve_mentions(&paths(&["mod.rs"]), &all);
        assert!(files.is_empty());
        assert_eq!(missing, paths(&["mod.rs"]));
    }

    #[test]
    fn relevance_matches_names_and_folders() {
        let all = paths(&["src/providers.rs", "src/lib.rs", "web/index.html", "docs/guia.md"]);
        let hits = relevant_paths("por que o provider do gemini falha no parse?", &all, 5);
        assert_eq!(hits, paths(&["src/providers.rs"]));
        assert_eq!(relevant_paths("refatora o index", &all, 5), paths(&["web/index.html"]));
        assert!(relevant_paths("oi", &all, 5).is_empty());
    }

    #[test]
    fn budget_keeps_priority_and_cuts_the_crossing_file() {
        // Open file 40k, mention 5k: 5k left for the lowest-priority file, which must be cut, not dropped.
        let big = "x".repeat(40_000);
        let budget = fit_budget(
            vec![candidate("low.rs", &"y".repeat(9_000), 2), candidate("open.rs", &big, 0), candidate("mention.rs", &"z".repeat(5_000), 1)],
            MAX_CONTEXT_CHARS,
        );
        let names: Vec<&str> = budget.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(names, vec!["open.rs", "mention.rs", "low.rs"]);
        assert!(budget.dropped.is_empty());
        let low = budget.files.last().unwrap();
        assert!(low.content.ends_with(TRUNCATED_NOTE) || low.content.len() == 9_000);
        let total: usize = budget.files.iter().map(|f| f.content.chars().count()).sum();
        assert!(total <= MAX_CONTEXT_CHARS);
    }

    #[test]
    fn budget_drops_what_does_not_fit_and_says_so() {
        let budget = fit_budget(vec![candidate("a.rs", &"a".repeat(59_000), 0), candidate("b.rs", &"b".repeat(5_000), 1)], 60_000);
        assert_eq!(budget.files.len(), 1);
        assert_eq!(budget.dropped, vec!["b.rs".to_string()]);
    }

    #[test]
    fn truncated_file_says_so() {
        let budget = fit_budget(vec![candidate("a.rs", &"a".repeat(70_000), 0)], 60_000);
        assert!(budget.files[0].content.ends_with(TRUNCATED_NOTE));
        assert!(budget.files[0].content.chars().count() <= 60_000);
    }

    #[test]
    fn prompt_uses_the_xml_blocks() {
        let files = vec![Candidate { path: "src/main.rs".into(), content: "fn main() {}\n".into(), priority: 0, lines: Some((3, 9)) }];
        let prompt = format_agent_prompt(Some("src/\n  main.rs\n"), &files, &["old.rs".into()], "explique");
        assert_eq!(
            prompt,
            "<project_tree>\nsrc/\n  main.rs\n</project_tree>\n\
             <attached_files>\n<file path=\"src/main.rs\" lines=\"3-9\">\nfn main() {}\n</file>\n</attached_files>\n\
             <omitted_files>old.rs</omitted_files>\n\
             <user_request>\nexplique\n</user_request>"
        );
    }

    #[test]
    fn prompt_without_tree_or_files_is_just_the_request() {
        assert_eq!(format_agent_prompt(None, &[], &[], " oi "), "<user_request>\noi\n</user_request>");
    }

    #[test]
    fn follow_up_sends_only_what_changed() {
        let mut memory = ContextMemory::default();
        let a = candidate("a.rs", "one", 0);
        let b = candidate("b.rs", "two", 0);
        let (tree, changed) = memory.delta("t1", &[a.clone(), b.clone()]);
        assert_eq!(tree.as_deref(), Some("t1"));
        assert_eq!(changed.len(), 2);

        let (tree, changed) = memory.delta("t1", &[a.clone(), b.clone()]);
        assert!(tree.is_none());
        assert!(changed.is_empty());

        let b2 = candidate("b.rs", "two changed", 0);
        let (tree, changed) = memory.delta("t2", &[a, b2.clone()]);
        assert_eq!(tree.as_deref(), Some("t2"));
        assert_eq!(changed, vec![b2]);

        memory.reset();
        let (tree, changed) = memory.delta("t2", &[]);
        assert!(tree.is_some());
        assert!(changed.is_empty());
    }

    // The error pasted in the chat, shortened: PHP writes `file:line` first and `file(line)` in the trace.
    const PHP_TRACE: &str = "Fatal error: Uncaught PDOException: SQLSTATE[HY000] [2002] Connection refused in /Users/x/ES/src/Core/Database.php:33 \
        Stack trace: #0 /Users/x/ES/src/Core/Database.php(33): PDO->__construct('mysql:host=127....') \
        #1 /Users/x/ES/src/Core/Database.php(48): App\\Core\\Database::getConnection() \
        #2 /Users/x/ES/src/Models/User.php(23): App\\Core\\Database::table('users') \
        #3 /Users/x/ES/src/Controllers/HomeController.php(14): App\\Models\\User::all() \
        #4 /Users/x/ES/src/Core/Router.php(132): App\\Controllers\\HomeController->index() \
        #5 /Users/x/ES/vendor/laravel/x.php(9): foo() \
        #6 /Users/x/ES/public/index.php(12): App\\Core\\Router->dispatch('GET', '/')";

    fn php_project() -> Vec<String> {
        paths(&[
            "public/index.php", "src/Core/Database.php", "src/Core/Router.php", "src/Models/User.php",
            "src/Controllers/HomeController.php", "routes/web.php", "vendor/laravel/x.php", ".env",
        ])
    }

    #[test]
    fn a_stack_trace_names_the_files_and_lines_in_order() {
        let refs = parse_trace_refs(PHP_TRACE, &php_project());
        let got: Vec<(&str, Option<usize>)> = refs.iter().map(|r| (r.path.as_str(), r.line)).collect();
        assert_eq!(
            got,
            vec![
                ("src/Core/Database.php", Some(33)),
                ("src/Models/User.php", Some(23)),
                ("src/Controllers/HomeController.php", Some(14)),
                ("src/Core/Router.php", Some(132)),
                ("public/index.php", Some(12)),
            ]
        );
    }

    #[test]
    fn other_languages_write_the_line_differently() {
        let all = paths(&["app/main.py", "src/index.js", "src/lib.rs", "src/Main.java"]);
        let py = parse_trace_refs("File \"/p/app/main.py\", line 12, in run", &all);
        assert_eq!(py, vec![TraceRef { path: "app/main.py".into(), line: Some(12) }]);
        let js = parse_trace_refs("at start (/p/src/index.js:10:5)", &all);
        assert_eq!(js, vec![TraceRef { path: "src/index.js".into(), line: Some(10) }]);
        let rust = parse_trace_refs("  --> src/lib.rs:44:9", &all);
        assert_eq!(rust, vec![TraceRef { path: "src/lib.rs".into(), line: Some(44) }]);
        let java = parse_trace_refs("at Foo.bar(Main.java:42)", &all);
        assert_eq!(java, vec![TraceRef { path: "src/Main.java".into(), line: Some(42) }]);
    }

    #[test]
    fn trace_refs_do_not_guess() {
        let all = paths(&["a/index.php", "b/index.php", "src/User.php"]);
        // A bare name shared by two files is ambiguous; a name inside a longer word is not a match.
        assert!(parse_trace_refs("index.php:3 e MyUser.php:9", &all).is_empty());
        // A bare name with no line is only prose.
        assert!(parse_trace_refs("o arquivo User.php está errado", &all).is_empty());
        assert!(parse_trace_refs("sem referências", &all).is_empty());
    }

    #[test]
    fn a_long_file_is_cut_around_the_error_line() {
        let long: String = (1..=500).map(|n| format!("line {n}\n")).collect();
        let (text, (from, to)) = window_around(&long, 250).unwrap();
        assert_eq!((from, to), (190, 310));
        assert!(text.starts_with("line 190\n"));
        assert!(text.ends_with("line 310"));
        let (_, (from, to)) = window_around(&long, 5).unwrap();
        assert_eq!((from, to), (1, 65));
        // A short file is sent whole, and a line past the end is ignored.
        assert!(window_around("a\nb\nc", 2).is_none());
        assert!(window_around(&long, 900).is_none());
    }

    #[test]
    fn secrets_are_recognised() {
        for name in [".env", "app/.env", ".env.local", ".env.production", "keys/server.pem", "id_rsa", "ssh/id_ed25519.pub", ".npmrc", "config/secrets.yml", "service-account-prod.json", "a/cert.p12"] {
            assert!(is_sensitive(name), "{name} should be sensitive");
        }
        for name in [".env.example", ".env.sample", "src/Env.php", "environment.md", "composer.json", "src/Key.php", "README.md"] {
            assert!(!is_sensitive(name), "{name} should be allowed");
        }
    }

    #[test]
    fn secrets_never_reach_the_context() {
        let all = php_project();
        // Not by @mention, not by word match, not by an error that names them.
        let (files, unresolved) = resolve_mentions(&paths(&[".env", "src/Core/Database.php"]), &all);
        assert_eq!(files, paths(&["src/Core/Database.php"]));
        assert_eq!(unresolved, paths(&[".env"]));
        assert!(relevant_paths("o que tem no env?", &all, 5).is_empty());
        assert!(parse_trace_refs("erro em .env:3", &all).is_empty());
    }

    #[test]
    fn attribute_values_are_escaped() {
        assert_eq!(escape_attr("a\"b<c>&"), "a&quot;b&lt;c&gt;&amp;");
    }
}
