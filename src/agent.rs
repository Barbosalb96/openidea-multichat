//! The agent protocol for chat websites. The website has no function calling, so the answer carries XML `<action>` tags
//! that ask to read or change files. This module reads those tags, checks the paths, and works out the changes.
//!
//! Plain std and no disk access: the plugin reads and writes through the host. Nothing is written here; every change
//! comes back as a [`Change`] that the user has to accept.

use std::collections::HashMap;

use crate::context::{escape_attr, MAX_FILE_BYTES};
use crate::providers::{apply_hunks, fit_line_endings, minimal_hunks, parse_patches, plan_patches, Patch};

/// How many rounds of "read these files, then answer" one question may take before the plugin stops asking.
pub const MAX_ROUNDS: usize = 5;
/// Most actions taken from one answer; the rest are ignored and reported.
pub const MAX_ACTIONS: usize = 20;
/// Most files read in one round.
pub const MAX_READS_PER_ROUND: usize = 10;

pub const AGENT_SYSTEM_PROMPT: &str = "\
Você é um engenheiro de software sênior trabalhando no projeto aberto do usuário. Você não tem acesso direto aos arquivos: \
o que você sabe do projeto vem da <project_tree>, dos <attached_files> e dos <tool_result> que receber.

Quando precisar inspecionar ou alterar o código, use ações em XML. IMPORTANTE: escreva cada ação DENTRO de um bloco de código ```xml, \
porque a página do chat esconde tags XML que estejam fora de blocos de código e a ação se perde. Se o conteúdo de um arquivo tiver \
``` dentro, abra o bloco com mais crases (por exemplo ````xml) e feche com a mesma quantidade. Exemplos de ações:
- Ler um arquivo listado na <project_tree> que ainda não foi enviado: <action type=\"read_file\" path=\"caminho/arquivo.ext\" />
- Criar ou substituir um arquivo inteiro: <action type=\"write_file\" path=\"caminho/arquivo.ext\">conteúdo completo do arquivo</action>
- Fazer uma edição pontual: <action type=\"patch_file\" path=\"caminho/arquivo.ext\"><search>trecho exato copiado do arquivo</search><replace>novo trecho</replace></action>
  O trecho de <search> precisa aparecer exatamente uma vez no arquivo: inclua linhas suficientes para isso.

Regras:
- Caminhos sempre relativos à raiz do projeto. Nunca use caminho absoluto, '..' ou '~'.
- Antes de gerar código para um arquivo que já existe, LEIA o arquivo (read_file, se ele ainda não veio) e decida você mesmo em que ponto cada parte entra. \
Escreva um patch_file para cada alteração, com o trecho exato de <search> sendo as linhas onde o código entra (para acrescentar, repita as linhas vizinhas no \
<search> e no <replace>). Não peça ao usuário para escolher onde colocar nada: ele só vai aceitar ou rejeitar cada alteração.
- Em um arquivo que já existe, use SEMPRE patch_file e envie só o trecho que muda, com algumas linhas ao redor para ele ser único. \
Use write_file só para criar um arquivo novo ou quando o usuário pedir para reescrever o arquivo inteiro.
- Nunca abrevie o conteúdo de um write_file com \"...\" ou comentários como \"resto do código\": ele precisa estar completo.
- Não invente o conteúdo de um arquivo que você não recebeu. Se precisar dele, peça com read_file e espere o <tool_result>.
- Ao receber um <tool_result>, continue a resposta com base nele.
- Quando não precisar de ações, responda normalmente em texto e em blocos de código.
- Explique brevemente as alterações que propõe. O usuário decide se elas são aplicadas.
- Responda tudo aqui no chat, em texto e blocos de código. Não use Canvas e não diga que criou ou gravou um arquivo: você não grava nada no computador do usuário, só propõe. Inclua o conteúdo completo que propõe, para ele ler aqui.";

/// Sent with every message after the first. The full rules go only once per conversation, and a conversation that began
/// before the rules changed (or whose model drifted back to plain prose) would otherwise never learn the fenced format.
pub const AGENT_REMINDER: &str = "<agent_reminder>Para ler ou alterar arquivos do projeto, escreva a ação XML \
(read_file, write_file ou patch_file) DENTRO de um bloco de código ```xml: fora dele a página do chat esconde a tag e a ação se perde. \
Responda tudo aqui no chat. Em arquivo que já existe use patch_file, só com o trecho que muda. Não diga que vai ler ou criar um arquivo sem escrever a ação.</agent_reminder>";

/// An edit to a file: this exact text is replaced by that text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub search: String,
    pub replace: String,
}

/// One request from the answer. Paths are checked by [`validate_path`] before any use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Read { path: String },
    Write { path: String, content: String },
    Patch { path: String, edits: Vec<Edit> },
}

/// What one answer asked for, with the text the user should see (the answer without the action tags).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    /// An action was cut off (no closing tag): the answer ended, or was cut, in the middle of it.
    pub truncated: bool,
    pub actions: Vec<Action>,
    /// Actions that were malformed or refused, as short messages for the user.
    pub errors: Vec<String>,
    pub visible: String,
}

/// Reads the `<action>` tags of an answer. Unknown or broken tags are reported and left out; the rest of the text stays.
pub fn parse_actions(text: &str) -> Parsed {
    let normalized = normalize_shorthand(text);
    let unwrapped = unwrap_action_fences(&normalized);
    let text = unwrapped.as_str();
    let mut out = Parsed::default();
    let mut visible = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("<action") {
        let round = rest;
        let after_name = &rest[at + "<action".len()..];
        if !after_name.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/') {
            visible.push_str(&rest[..at + "<action".len()]);
            rest = after_name;
            continue;
        }
        visible.push_str(&rest[..at]);
        // An action that is cut off or refused is shown as the model wrote it: it must never vanish from the chat.
        let Some(tag_end) = after_name.find('>') else {
            out.errors.push("uma ação ficou cortada: falta o '>' da tag".into());
            out.truncated = true;
            visible.push_str(&fenced(&round[at..]));
            rest = "";
            break;
        };
        let head = after_name[..tag_end].trim_end();
        let self_closing = head.ends_with('/');
        let attrs = parse_attrs(head.trim_end_matches('/'));
        let after_tag = &after_name[tag_end + 1..];
        let attr = |name: &str| attrs.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
        let (body, next) = if self_closing {
            ("", after_tag)
        } else {
            match after_tag.find("</action>") {
                Some(end) => (&after_tag[..end], &after_tag[end + "</action>".len()..]),
                None => {
                    let what = format!("{} {}", attr("type").unwrap_or("?"), attr("path").unwrap_or("?"));
                    out.errors.push(format!("a resposta terminou antes de fechar a ação ({what}); o conteúdo pode estar incompleto"));
                    out.truncated = true;
                    visible.push_str(&fenced(&round[at..]));
                    rest = "";
                    break;
                }
            }
        };
        rest = next;
        let raw = &round[at..round.len() - next.len()];

        if out.actions.len() + out.errors.len() >= MAX_ACTIONS {
            out.errors.push(format!("mais de {MAX_ACTIONS} ações na resposta; as demais foram ignoradas"));
            break;
        }
        let kind = canonical_kind(attr("type").unwrap_or(""));
        let path = match validate_path(attr("path").unwrap_or("")) {
            Ok(path) => path,
            Err(message) => {
                out.errors.push(format!("ação '{kind}' recusada: {message}"));
                visible.push_str(&fenced(raw));
                continue;
            }
        };
        let action = match kind {
            "read_file" => Some(Action::Read { path }),
            "write_file" => Some(Action::Write { path, content: strip_fence(&strip_edge_newlines(body)) }),
            "patch_file" => match parse_edits(body) {
                Some(edits) if !edits.is_empty() => Some(Action::Patch { path, edits }),
                _ => {
                    out.errors.push(format!("ação patch_file em '{path}' sem <search> e <replace>"));
                    None
                }
            },
            other => {
                out.errors.push(format!("ação desconhecida: '{other}' (use read_file, write_file ou patch_file)"));
                None
            }
        };
        match action {
            Some(action) => {
                // The chat shows what the action says, in place, so nothing the answer contains is hidden.
                visible.push_str(&render_action(&action));
                out.actions.push(action);
            }
            None => visible.push_str(&fenced(raw)),
        }
    }
    visible.push_str(rest);
    out.visible = visible.trim().to_string();
    out
}

/// Models invent other names for the three actions. Each means one of them, so they are accepted as that one.
fn canonical_kind(kind: &str) -> &str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "read_file" | "read" | "open_file" | "view_file" | "cat_file" | "get_file" => "read_file",
        "write_file" | "create_file" | "update_file" | "replace_file" | "overwrite_file" | "save_file" | "new_file" => "write_file",
        "patch_file" | "edit_file" | "modify_file" | "replace_in_file" | "str_replace" | "apply_patch" => "patch_file",
        _ => kind,
    }
}

/// `text` in a code block, with a fence longer than any run of backticks inside it.
fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("\n\n{fence}agent-xml\n{}\n{fence}\n\n", text.trim())
}

const SHORTHAND_TAGS: [&str; 3] = ["read_file", "write_file", "patch_file"];

/// Where `needle` (a tag start such as `<read_file`) begins in `text`, when what follows ends the tag name.
fn find_tag_start(text: &str, needle: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(offset) = text[from..].find(needle) {
        let at = from + offset;
        let after = text[at + needle.len()..].chars().next();
        if after.is_some_and(|c| c.is_whitespace() || c == '>' || c == '/') {
            return Some(at);
        }
        from = at + needle.len();
    }
    None
}

/// Where a real `<action ...>` block ends, counting from its `<action`: at its `/>` when self-closing, else at its
/// `</action>`. A model that opened `<action type="write_file">` sometimes closes with `</write_file>`: that counts too,
/// and the second value is where that closing tag starts, so it can be rewritten to `</action>`.
fn action_block_extent(block: &str) -> (usize, Option<usize>) {
    let Some(gt) = block.find('>') else { return (block.len(), None) };
    if block[..gt].ends_with('/') {
        return (gt + 1, None);
    }
    if let Some(end) = block.find("</action>") {
        return (end + "</action>".len(), None);
    }
    let attrs = parse_attrs(block[..gt].trim_start_matches("<action"));
    if let Some((_, kind)) = attrs.iter().find(|(n, _)| n == "type") {
        let closing = format!("</{kind}>");
        if let Some(at) = block.find(&closing) {
            return (at + closing.len(), Some(at));
        }
    }
    (block.len(), None)
}

/// Models often drop the `<action type="...">` wrapper and write `<read_file path="..." />` or
/// `<write_file path="...">...</write_file>`. Both mean the same thing, so the short form is rewritten to the full one.
/// A real action is copied through untouched, because a file's own text may mention these tags.
pub fn normalize_shorthand(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut rest = text;
    loop {
        let action = find_tag_start(rest, "<action");
        let open = SHORTHAND_TAGS.iter().filter_map(|t| find_tag_start(rest, &format!("<{t}")).map(|i| (i, *t))).min_by_key(|(i, _)| *i);
        let close = SHORTHAND_TAGS.iter().filter_map(|t| rest.find(&format!("</{t}>")).map(|i| (i, *t))).min_by_key(|(i, _)| *i);
        let first_short = [open.map(|(i, _)| i), close.map(|(i, _)| i)].into_iter().flatten().min();
        match (action, first_short) {
            (Some(a), short) if short.is_none_or(|s| a < s) => {
                let (len, mismatched) = action_block_extent(&rest[a..]);
                let end = a + len;
                match mismatched {
                    Some(close_at) => {
                        out.push_str(&rest[..a + close_at]);
                        out.push_str("</action>");
                    }
                    None => out.push_str(&rest[..end]),
                }
                rest = &rest[end..];
            }
            (_, Some(short)) => {
                out.push_str(&rest[..short]);
                match (open, close) {
                    (Some((i, tag)), _) if i == short => {
                        out.push_str(&format!("<action type=\"{tag}\""));
                        rest = &rest[i + 1 + tag.len()..];
                    }
                    (_, Some((i, tag))) => {
                        out.push_str("</action>");
                        rest = &rest[i + tag.len() + 3..];
                    }
                    _ => unreachable!("a short tag was found"),
                }
            }
            _ => {
                out.push_str(rest);
                return out;
            }
        }
    }
}

/// The chat page hides XML tags that are not inside a code block, so the model is asked to write actions inside a
/// fenced block. This removes the fence around any block that holds an `<action`, leaving the tags themselves; other
/// code blocks are untouched. A fence closes only on a line with at least as many backticks as the one that opened it,
/// so a file that contains ``` can be written inside a longer fence. An unclosed fence is left as it is.
pub fn unwrap_action_fences(text: &str) -> String {
    fn fence_len(line: &str) -> usize {
        let t = line.trim_start();
        let n = t.chars().take_while(|c| *c == '`').count();
        if n >= 3 { n } else { 0 }
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let open = fence_len(lines[i]);
        if open == 0 {
            out.push(lines[i]);
            i += 1;
            continue;
        }
        let close = (i + 1..lines.len()).find(|&j| {
            let n = fence_len(lines[j]);
            n >= open && lines[j].trim_start().chars().skip(n).all(char::is_whitespace)
        });
        match close {
            Some(j) if lines[i + 1..j].iter().any(|l| l.contains("<action")) => {
                out.extend(&lines[i + 1..j]);
                i = j + 1;
            }
            Some(j) => {
                out.extend(&lines[i..=j]);
                i = j + 1;
            }
            None => {
                out.extend(&lines[i..]);
                break;
            }
        }
    }
    out.join("\n")
}

/// How an action appears in the chat: a read as a note, a write as its full content, a patch as the lines it removes
/// and adds. Shown in the answer itself, so the user reads everything there.
pub fn render_action(action: &Action) -> String {
    // The path rides on the fence ("agent-diff:src/a.php"), so the panel knows which proposal a preview belongs to and
    // can put Accept and Reject on it. A path with spaces or backticks would break the fence: then it is left out.
    let path = action.path();
    let tag = if path.chars().any(|c| c.is_whitespace() || c == '`') { String::new() } else { format!(":{path}") };
    match action {
        Action::Read { path } => format!("\n\n📂 Leitura solicitada: `{path}`\n\n"),
        Action::Write { path, content } => {
            format!("\n\n**Arquivo proposto: `{path}`**\n\n```agent-{}{tag}\n{}\n```\n\n", lang_of(path), content.trim_end_matches('\n'))
        }
        Action::Patch { path, edits } => {
            let mut out = format!("\n\n**Alteração proposta em `{path}`**\n\n```agent-diff{tag}\n");
            for edit in edits {
                for line in edit.search.lines() {
                    out.push_str(&format!("- {line}\n"));
                }
                for line in edit.replace.lines() {
                    out.push_str(&format!("+ {line}\n"));
                }
            }
            out.push_str("```\n\n");
            out
        }
    }
}

/// The fence language for a file, from its extension ("" when unknown).
fn lang_of(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext,
        _ => "",
    }
}

/// `name="value"` pairs of a tag. Values are taken as written: they cannot contain their own quote character.
fn parse_attrs(head: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = head.trim();
    while let Some(eq) = rest.find('=') {
        let name = rest[..eq].trim().to_string();
        let after = rest[eq + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
        let inner = &after[1..];
        let Some(close) = inner.find(quote) else { break };
        out.push((name, inner[..close].to_string()));
        rest = inner[close + 1..].trim_start();
    }
    out
}

/// The edits inside a patch_file body: `<search>`/`<replace>` pairs, or else the `<<<<<<< SEARCH` / `=======` /
/// `>>>>>>> REPLACE` blocks the chat's own code blocks use. A model that has seen both mixes them, and either is clear.
fn parse_edits(body: &str) -> Option<Vec<Edit>> {
    let tagged = parse_tag_edits(body).filter(|edits| !edits.is_empty());
    if tagged.is_some() {
        return tagged;
    }
    let marked: Vec<Edit> = parse_patches(body).into_iter().map(|p| Edit { search: p.search, replace: p.replace }).collect();
    (!marked.is_empty()).then_some(marked)
}

/// The `<search>`/`<replace>` pairs inside a patch_file body, in order. `None` when the pairs do not line up.
fn parse_tag_edits(body: &str) -> Option<Vec<Edit>> {
    let mut edits = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<search>") {
        let after = &rest[start + "<search>".len()..];
        let end = after.find("</search>")?;
        let search = strip_edge_newlines(&after[..end]);
        let after_search = &after[end + "</search>".len()..];
        let r_start = after_search.find("<replace>")?;
        let after_r = &after_search[r_start + "<replace>".len()..];
        let r_end = after_r.find("</replace>")?;
        let replace = strip_edge_newlines(&after_r[..r_end]);
        edits.push(Edit { search, replace });
        rest = &after_r[r_end + "</replace>".len()..];
    }
    Some(edits)
}

/// Removes the single newline a tag body usually starts and ends with, and nothing else.
fn strip_edge_newlines(text: &str) -> String {
    let text = text.strip_prefix('\n').unwrap_or(text);
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.to_string()
}

/// A body written inside a markdown fence keeps only the code.
fn strip_fence(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return text.to_string();
    }
    let mut lines: Vec<&str> = trimmed.lines().collect();
    lines.remove(0);
    if lines.last().is_some_and(|l| l.trim() == "```") {
        lines.pop();
    }
    let mut code = lines.join("\n");
    code.push('\n');
    code
}

/// A project-relative path that stays inside the project: no absolute paths, no `..`, no `.git`, no drive letters.
pub fn validate_path(raw: &str) -> Result<String, String> {
    let path = raw.trim().trim_matches('`').trim();
    let path = path.strip_prefix("./").unwrap_or(path);
    if path.is_empty() {
        return Err("o caminho está vazio".into());
    }
    if path.len() > 260 || path.contains('\0') {
        return Err("o caminho é longo ou inválido".into());
    }
    if path.starts_with('/') || path.starts_with('~') || path.contains('\\') || path.contains(':') {
        return Err(format!("'{path}' não é um caminho relativo ao projeto"));
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("'{path}' tem uma parte inválida"));
        }
        if part == ".git" {
            return Err("arquivos de .git não podem ser alterados".into());
        }
    }
    Ok(path.to_string())
}

/// Replaces each edit's `search` with its `replace`, in order. Every `search` must occur exactly once in the text as it
/// is at that step. Line endings follow the file: a CRLF file gets CRLF in the search and replace texts.
pub fn apply_edits(content: &str, edits: &[Edit]) -> Result<String, String> {
    // First by whole lines, forgiving trailing spaces and indentation (and re-indenting the new code): that is how a
    // model copies a few lines of a file. Then by exact text inside a line, for an edit that changes only part of one.
    let patches: Vec<Patch> = edits.iter().map(|e| Patch { search: e.search.clone(), replace: e.replace.clone() }).collect();
    match plan_patches(content, &patches) {
        Ok(mut hunks) => {
            fit_line_endings(content, &mut hunks);
            Ok(apply_hunks(content, &hunks))
        }
        Err(by_lines) => apply_edits_exact(content, edits).map_err(|_| by_lines),
    }
}

/// Each `search` must occur exactly once in the text as it is at that step, character for character.
fn apply_edits_exact(content: &str, edits: &[Edit]) -> Result<String, String> {
    let crlf = content.contains("\r\n");
    let mut text = content.to_string();
    for (i, edit) in edits.iter().enumerate() {
        let (search, replace) = if crlf && !edit.search.contains('\r') {
            (edit.search.replace('\n', "\r\n"), edit.replace.replace('\n', "\r\n"))
        } else {
            (edit.search.clone(), edit.replace.clone())
        };
        if search.is_empty() {
            return Err(format!("o trecho {} de <search> está vazio", i + 1));
        }
        match text.matches(search.as_str()).count() {
            0 => return Err(format!("o trecho {} não foi encontrado no arquivo", i + 1)),
            1 => text = text.replacen(search.as_str(), &replace, 1),
            n => return Err(format!("o trecho {} aparece {n} vezes; inclua mais linhas para ele ser único", i + 1)),
        }
    }
    Ok(text)
}

/// A change ready for the user to look at: the file now, and the file after the change.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Change {
    pub path: String,
    pub old: String,
    pub new: String,
    /// The file did not exist before.
    pub created: bool,
    /// Lines that appear in the new text and not in the old one, and the reverse (a multiset count).
    pub added: usize,
    pub removed: usize,
}

/// Works out the change for a write or patch action, given the file's current text (`None` if it does not exist).
pub fn plan_change(action: &Action, current: Option<&str>) -> Result<Change, String> {
    let (path, new, created) = match action {
        Action::Read { .. } => return Err("ler um arquivo não é uma alteração".into()),
        Action::Write { path, content } => {
            if content.len() > MAX_FILE_BYTES {
                return Err(format!("o conteúdo de {path} é grande demais para ser aplicado de uma vez"));
            }
            match current {
                None => (path.clone(), content.clone(), true),
                Some(old) => {
                    // A whole file for one that exists: refuse what is cut short, and keep every line that did not change.
                    if let Some(reason) = elision_problem(old, content) {
                        return Err(format!("{path}: {reason}"));
                    }
                    let hunks = minimal_hunks(old, content);
                    if hunks.is_empty() {
                        return Err(format!("{path}: o conteúdo proposto é igual ao que o arquivo já tem; nada a alterar"));
                    }
                    (path.clone(), apply_hunks(old, &hunks), false)
                }
            }
        }
        Action::Patch { path, edits } => {
            let Some(current) = current else {
                return Err(format!("{path} não existe; use write_file para criá-lo"));
            };
            (path.clone(), apply_edits(current, edits).map_err(|e| format!("{path}: {e}"))?, false)
        }
    };
    // What the file would hold must make sense for that file: a tree drawing, or non-JSON, never becomes composer.json.
    if let Some(reason) = crate::providers::hard_misfit(&path, &new) {
        return Err(format!("{path}: {reason}"));
    }
    let old = current.unwrap_or("").to_string();
    let (added, removed) = line_counts(&old, &new);
    Ok(Change { path, old, new, created, added, removed })
}

const ELISION_PHRASES: [&str; 18] = [
    "resto do código", "resto do codigo", "restante do código", "restante do codigo", "código existente", "codigo existente",
    "existing code", "rest of the code", "rest of the file", "rest of your code", "remaining code", "unchanged",
    "inalterado", "sem alterações", "sem alteracoes", "mantenha", "same as before", "omitido",
];

/// A comment's text with its marker taken off, and whether the line was a comment at all.
fn comment_body(line: &str) -> (&str, bool) {
    for lead in ["//", "/*", "<!--", "--", "#", "*"] {
        if let Some(rest) = line.strip_prefix(lead) {
            return (rest.trim_end_matches("*/").trim_end_matches("-->").trim(), true);
        }
    }
    (line, false)
}

fn is_elision_marker(trimmed: &str) -> bool {
    let (body, is_comment) = comment_body(trimmed);
    let body = body.to_lowercase();
    if matches!(body.as_str(), "..." | "…" | "[...]" | "(...)") {
        return true;
    }
    is_comment && ELISION_PHRASES.iter().any(|p| body.contains(p))
}

/// Why a whole new text for an existing file cannot be trusted: it has a "rest of the code" placeholder that the file
/// does not already have, or it keeps less than half of a file of 20 lines or more. Writing it would cut the file.
pub fn elision_problem(old: &str, new: &str) -> Option<String> {
    let in_old = |line: &str| old.lines().any(|l| l.trim() == line);
    for line in new.lines() {
        let trimmed = line.trim();
        if is_elision_marker(trimmed) && !in_old(trimmed) {
            return Some(format!(
                "o conteúdo veio abreviado (\"{trimmed}\") e cortaria o arquivo. Peça uma alteração com patch_file, só com o trecho que muda"
            ));
        }
    }
    let (old_lines, new_lines) = (old.lines().count(), new.lines().count());
    if old_lines >= 20 && new_lines * 2 < old_lines {
        return Some(format!(
            "o arquivo tem {old_lines} linhas e o novo conteúdo só {new_lines}: parece incompleto. Peça uma alteração com patch_file, só com o trecho que muda"
        ));
    }
    None
}

fn line_counts(old: &str, new: &str) -> (usize, usize) {
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for line in old.lines() {
        *counts.entry(line).or_insert(0) += 1;
    }
    let mut added = 0;
    for line in new.lines() {
        let entry = counts.entry(line).or_insert(0);
        if *entry > 0 {
            *entry -= 1;
        } else {
            added += 1;
        }
    }
    let removed = counts.values().filter(|v| **v > 0).map(|v| *v as usize).sum();
    (added, removed)
}

impl Action {
    /// The project-relative path the action is about.
    pub fn path(&self) -> &str {
        match self {
            Action::Read { path } | Action::Write { path, .. } | Action::Patch { path, .. } => path.as_str(),
        }
    }
}

/// Plans every change in order, each against the text the earlier ones leave. Several changes to one file become one
/// change (the original text, and the text after all of them), so accepting it is a single step and the second patch is
/// never judged against a file the first one already changed. `read` gives a file's current text, `None` if it is new.
/// A change that cannot be planned is an `Err` (the reason), and the others stay.
pub fn plan_all(actions: &[Action], mut read: impl FnMut(&str) -> Result<Option<String>, String>) -> Vec<Result<Change, String>> {
    let mut out: Vec<Result<Change, String>> = Vec::new();
    for action in actions {
        let path = action.path();
        let earlier = out.iter().position(|r| matches!(r, Ok(c) if c.path == path));
        let current = match earlier {
            Some(i) => Ok(out[i].as_ref().ok().map(|c| c.new.clone())),
            None => read(path),
        };
        let planned = current.and_then(|text| plan_change(action, text.as_deref()));
        match (earlier, planned) {
            (Some(i), Ok(next)) => {
                if let Ok(first) = &out[i] {
                    let (added, removed) = line_counts(&first.old, &next.new);
                    out[i] = Ok(Change { path: first.path.clone(), old: first.old.clone(), new: next.new, created: first.created, added, removed });
                }
            }
            (_, planned) => out.push(planned),
        }
    }
    out
}

/// What to do next with an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Read these files, send them back, and ask again in the same conversation.
    Read(Vec<String>),
    /// Propose these changes to the user.
    Propose(Vec<Action>),
    /// Nothing to do: the answer is the final one.
    Finished,
}

/// Reads come first: while the model is still asking for files (and rounds remain), changes are not proposed yet,
/// because they would be written without the content they depend on.
pub fn next_step(parsed: &Parsed, round: usize) -> Step {
    let reads: Vec<String> = parsed
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::Read { path } => Some(path.clone()),
            _ => None,
        })
        .take(MAX_READS_PER_ROUND)
        .collect();
    if !reads.is_empty() && round < MAX_ROUNDS {
        return Step::Read(reads);
    }
    let changes: Vec<Action> = parsed.actions.iter().filter(|a| !matches!(a, Action::Read { .. })).cloned().collect();
    if changes.is_empty() {
        Step::Finished
    } else {
        Step::Propose(changes)
    }
}

/// Sent once when the model says it will read or change a file but writes no action. It names the exact fix.
pub const AGENT_CORRECTION: &str = "Você disse que ia ler ou alterar arquivos, mas não escreveu a ação. \
Escreva agora só a ação XML (read_file, write_file ou patch_file) dentro de um bloco de código ```xml, sem mais texto.";

/// Sent once when an action was cut off before its closing tag, so its content cannot be trusted.
pub const AGENT_TRUNCATED: &str = "Sua resposta terminou antes de fechar a ação (faltou o </action>), então o conteúdo pode estar incompleto. \
Reenvie a ação inteira, com o conteúdo completo e o fechamento, dentro de um bloco ```xml. Se o arquivo for grande, use patch_file só com o trecho que muda.";

/// Does the end of this answer promise to read or change a file ("vou ler o composer.json")? Only the last 300
/// characters count, because that is where the model stops when the action it meant to write was lost. A phrase alone
/// is not enough: a file name or path has to be there too.
pub fn promised_action(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let tail: String = chars[chars.len().saturating_sub(300)..].iter().collect();
    let tail = tail.to_lowercase();
    const PHRASES: [&str; 21] = [
        "vou ler", "vou inspecionar", "vou verificar", "vou abrir", "vou analisar", "vou criar", "vou alterar", "vou editar",
        "vou atualizar", "vou gerar", "preciso ler", "preciso inspecionar", "preciso verificar", "preciso abrir",
        "primeiro ler", "i will read", "i'll read", "let me read", "let me inspect", "i need to read", "i need to inspect",
    ];
    PHRASES.iter().any(|p| tail.contains(p)) && has_path_token(&tail)
}

fn has_path_token(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || ",;:()`'\"".contains(c)).any(|word| {
        let word = word.trim_end_matches('.');
        if word.len() > 2 && word.contains('/') {
            return true;
        }
        word.rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()))
    })
}

/// What the plugin does with one finished answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Read these files and send them back.
    Read(Vec<String>),
    /// The answer promised an action and wrote none: ask once for the action itself.
    Correct,
    /// Propose these changes to the user.
    Propose(Vec<Action>),
    /// The answer is final as it is.
    Finish,
}

/// `next_step`, plus the one case it cannot see: a promise with no action. `corrected` says the correction was already
/// sent for this question, so a model that keeps answering in prose is shown as it is, not asked again.
pub fn decide(parsed: &Parsed, round: usize, corrected: bool) -> Decision {
    match next_step(parsed, round) {
        Step::Read(paths) => Decision::Read(paths),
        Step::Propose(actions) => Decision::Propose(actions),
        Step::Finished => {
            let nothing_found = parsed.actions.is_empty() && parsed.errors.is_empty();
            // Nothing usable came out: either the answer promised an action and wrote none, or it was cut in the middle of one.
            let asked_in_vain = (nothing_found && promised_action(&parsed.visible)) || (parsed.truncated && parsed.actions.is_empty());
            if asked_in_vain && !corrected && round < MAX_ROUNDS {
                Decision::Correct
            } else {
                Decision::Finish
            }
        }
    }
}

/// The message that carries the files back to the model.
pub fn tool_result(results: &[(String, Result<String, String>)]) -> String {
    let mut out = String::from("<tool_result>\n");
    for (path, result) in results {
        match result {
            Ok(content) => {
                let content = if content.len() > MAX_FILE_BYTES {
                    format!("{}\n[... truncado ...]", &content[..floor_char_boundary(content, MAX_FILE_BYTES)])
                } else {
                    content.clone()
                };
                out.push_str(&format!("<file path=\"{}\">\n{}\n</file>\n", escape_attr(path), content.trim_end_matches('\n')));
            }
            Err(message) => out.push_str(&format!("<error path=\"{}\">{}</error>\n", escape_attr(path), escape_attr(message))),
        }
    }
    out.push_str("</tool_result>\nContinue a resposta com base nisso. Se já tiver o que precisa, faça as alterações ou explique o resultado.");
    out
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut i = index.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(search: &str, replace: &str) -> Edit {
        Edit { search: search.into(), replace: replace.into() }
    }

    #[test]
    fn reads_a_self_closing_read() {
        let p = parse_actions("Vou ler.\n<action type=\"read_file\" path=\"src/lib.rs\" />\nDepois eu vejo.");
        assert_eq!(p.actions, vec![Action::Read { path: "src/lib.rs".into() }]);
        assert!(p.errors.is_empty());
        assert!(p.visible.contains("Vou ler."));
        assert!(p.visible.contains("📂 Leitura solicitada: `src/lib.rs`"));
        assert!(p.visible.contains("Depois eu vejo."));
        assert!(!p.visible.contains("<action"));
    }

    // What Gemini really wrote: the `<action type=...>` wrapper left out, inside a ```xml block.
    const SHORTHAND_READS: &str = "Vou ler esses arquivos primeiro.\n\n```xml\n\
        <read_file path=\"src/Controllers/HomeController.php\" />\n\
        <read_file path=\"src/Core/Controller.php\" />\n\
        <read_file path=\"routes/web.php\" />\n```\n";

    #[test]
    fn the_short_form_without_the_action_wrapper_is_understood() {
        let p = parse_actions(SHORTHAND_READS);
        assert_eq!(
            p.actions,
            vec![
                Action::Read { path: "src/Controllers/HomeController.php".into() },
                Action::Read { path: "src/Core/Controller.php".into() },
                Action::Read { path: "routes/web.php".into() },
            ]
        );
        assert!(p.errors.is_empty());
        assert!(!p.visible.contains("```") && !p.visible.contains("<read_file"));
        assert_eq!(decide(&p, 0, false), Decision::Read(vec![
            "src/Controllers/HomeController.php".into(), "src/Core/Controller.php".into(), "routes/web.php".into(),
        ]));
    }

    #[test]
    fn short_write_and_patch_forms_work_too() {
        let write = parse_actions("```xml\n<write_file path=\"a.php\">\n<?php\necho 1;\n</write_file>\n```");
        assert_eq!(write.actions, vec![Action::Write { path: "a.php".into(), content: "<?php\necho 1;".into() }]);
        let patch = parse_actions("<patch_file path=\"a.rs\"><search>let x = 1;</search><replace>let x = 2;</replace></patch_file>");
        assert_eq!(patch.actions, vec![Action::Patch { path: "a.rs".into(), edits: vec![edit("let x = 1;", "let x = 2;")] }]);
    }

    #[test]
    fn the_full_form_and_the_short_form_can_be_mixed() {
        let p = parse_actions("<action type=\"read_file\" path=\"a.rs\" />\n<read_file path=\"b.rs\" />");
        assert_eq!(p.actions, vec![Action::Read { path: "a.rs".into() }, Action::Read { path: "b.rs".into() }]);
    }

    #[test]
    fn a_real_action_keeps_text_that_mentions_the_short_tags() {
        // A file about this very protocol: its body must not be rewritten.
        let text = "<action type=\"write_file\" path=\"docs.md\">\nUse <read_file path=\"x\" /> para ler e </write_file> para fechar.\n</action>";
        let p = parse_actions(text);
        assert_eq!(p.actions.len(), 1);
        match &p.actions[0] {
            Action::Write { content, .. } => assert_eq!(content, "Use <read_file path=\"x\" /> para ler e </write_file> para fechar."),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn normalizing_plain_text_changes_nothing() {
        for text in ["Sem tags.", "Use <read_files> para listar.", "<action type=\"read_file\" path=\"a\" />", "um <read_file_extra x> dois"] {
            assert_eq!(normalize_shorthand(text), text, "{text}");
        }
    }

    #[test]
    fn actions_inside_a_fenced_block_are_found() {
        let p = parse_actions("Vou ler o composer.json.\n\n```xml\n<action type=\"read_file\" path=\"composer.json\" />\n```\n");
        assert_eq!(p.actions, vec![Action::Read { path: "composer.json".into() }]);
        assert!(!p.visible.contains("```"));
        assert!(p.visible.contains("Vou ler o composer.json."));
    }

    #[test]
    fn a_longer_fence_can_hold_a_file_that_contains_fences() {
        let text = "````xml\n<action type=\"write_file\" path=\"README.md\">\n# T\n\n```php\necho 1;\n```\n</action>\n````";
        let p = parse_actions(text);
        assert_eq!(p.actions, vec![Action::Write { path: "README.md".into(), content: "# T\n\n```php\necho 1;\n```".into() }]);
    }

    #[test]
    fn other_code_blocks_are_left_alone() {
        let text = "Exemplo:\n```php\necho 1;\n```\nfim";
        assert_eq!(unwrap_action_fences(text), text);
        assert_eq!(parse_actions(text).visible, text);
    }

    #[test]
    fn an_unclosed_fence_is_left_as_it_is() {
        let text = "```xml\n<action type=\"read_file\" path=\"a.rs\" />";
        assert_eq!(unwrap_action_fences(text), text);
    }

    // The answers Gemini really gave when the action was lost, taken from the chat.
    const LOST_1: &str = "Para avaliar o estado atual do projeto, dependências e autoloading antes de propor a estrutura MVC, vou ler o composer.json.";
    const LOST_2: &str = "Vou inspecionar composer.json e src/Models/User.php para alinhar o Query Builder à estrutura atual do projeto.";

    #[test]
    fn a_promise_to_read_a_file_is_noticed() {
        assert!(promised_action(LOST_1));
        assert!(promised_action(LOST_2));
        assert!(promised_action("Let me read src/main.rs first."));
    }

    #[test]
    fn ordinary_answers_are_not_promises() {
        assert!(!promised_action("Pronto, criei a estrutura. Veja o código acima em src/Models/User.php."));
        assert!(!promised_action("Vou criar uma abstração para você, é simples."));
        assert!(!promised_action("O composer.json está correto e o autoload funciona."));
        assert!(!promised_action(""));
    }

    #[test]
    fn only_the_end_of_a_long_answer_counts() {
        let long = format!("Vou ler o composer.json.{}", " texto qualquer.".repeat(40));
        assert!(!promised_action(&long));
    }

    #[test]
    fn a_lost_action_is_asked_for_once() {
        let lost = parse_actions(LOST_2);
        assert_eq!(decide(&lost, 0, false), Decision::Correct);
        // Already corrected for this question: show the answer as it is, never loop.
        assert_eq!(decide(&lost, 0, true), Decision::Finish);
        // No rounds left.
        assert_eq!(decide(&lost, MAX_ROUNDS, false), Decision::Finish);
    }

    #[test]
    fn a_well_formed_answer_is_never_corrected() {
        let read = parse_actions("Vou ler o composer.json.\n```xml\n<action type=\"read_file\" path=\"composer.json\" />\n```");
        assert_eq!(decide(&read, 0, false), Decision::Read(vec!["composer.json".into()]));
        let write = parse_actions("Vou criar o arquivo.\n```xml\n<action type=\"write_file\" path=\"a.php\"><?php</action>\n```");
        assert!(matches!(decide(&write, 0, false), Decision::Propose(_)));
        assert_eq!(decide(&parse_actions("Tudo certo."), 0, false), Decision::Finish);
    }

    #[test]
    fn a_broken_action_is_reported_not_corrected() {
        // The model did try: the error is shown, and asking again would not help.
        let broken = parse_actions("Vou ler o composer.json. <action type=\"read_file\" path=\"../x\" />");
        assert!(!broken.errors.is_empty());
        assert_eq!(decide(&broken, 0, false), Decision::Finish);
    }

    // What Gemini wrote inside a patch_file: the chat's SEARCH/REPLACE markers instead of <search> and <replace> tags.
    const MARKED_PATCH: &str = "```xml\n<action type=\"patch_file\" path=\"src/Core/Controller.php\">\n<<<<<<< SEARCH\n        $render($viewPath, $data);\n    }\n}\n=======\n        $render($viewPath, $data);\n    }\n\n    protected function redirect(string $url): never\n    {\n        header(\"Location: {$url}\");\n        exit;\n    }\n}\n>>>>>>> REPLACE\n</action>\n```";

    #[test]
    fn a_patch_written_with_search_replace_markers_is_understood() {
        let p = parse_actions(MARKED_PATCH);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.actions.len(), 1);
        let Action::Patch { path, edits } = &p.actions[0] else { panic!("{:?}", p.actions) };
        assert_eq!(path, "src/Core/Controller.php");
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].search, "        $render($viewPath, $data);\n    }\n}");
        assert!(edits[0].replace.contains("protected function redirect"));
    }

    #[test]
    fn the_marker_patch_lands_where_it_belongs() {
        let file = "<?php\n\nclass Controller\n{\n    protected function view(string $v, array $data = []): void\n    {\n        $render($viewPath, $data);\n    }\n}\n";
        let p = parse_actions(MARKED_PATCH);
        let change = plan_all(&p.actions, |_| Ok(Some(file.to_string()))).remove(0).unwrap();
        assert!(change.new.contains("$render($viewPath, $data);\n    }\n\n    protected function redirect(string $url): never"));
        assert!(change.new.starts_with("<?php\n\nclass Controller"));
        assert_eq!(change.removed, 0, "the old lines stay; only the new method is added");
        assert!(change.added >= 6);
    }

    #[test]
    fn several_marker_blocks_in_one_patch_each_count() {
        let body = "<action type=\"patch_file\" path=\"a.rs\">\n<<<<<<< SEARCH\none\n=======\nONE\n>>>>>>> REPLACE\n<<<<<<< SEARCH\ntwo\n=======\nTWO\n>>>>>>> REPLACE\n</action>";
        let p = parse_actions(body);
        let Action::Patch { edits, .. } = &p.actions[0] else { panic!() };
        assert_eq!(edits.len(), 2);
        assert_eq!(apply_edits("one\ntwo\n", edits).unwrap(), "ONE\nTWO\n");
    }

    #[test]
    fn a_patch_with_neither_format_is_still_refused_and_shown() {
        let p = parse_actions("<action type=\"patch_file\" path=\"a.rs\">\nfn novo() {}\n</action>");
        assert!(p.actions.is_empty());
        assert_eq!(p.errors.len(), 1);
        assert!(p.visible.contains("fn novo() {}"));
    }

    #[test]
    fn a_refused_action_stays_visible_in_the_chat() {
        // An unknown action type, a bad path and a patch without search/replace: each is reported and shown as written.
        let text = "Vou fazer:\n<action type=\"delete_file\" path=\"a.php\" />\n<action type=\"read_file\" path=\"/etc/passwd\" />\n<action type=\"patch_file\" path=\"b.php\">sem tags</action>\nFim.";
        let p = parse_actions(text);
        assert!(p.actions.is_empty());
        assert_eq!(p.errors.len(), 3, "{:?}", p.errors);
        assert!(p.visible.contains("delete_file") && p.visible.contains("/etc/passwd") && p.visible.contains("sem tags"));
        assert!(p.visible.starts_with("Vou fazer:") && p.visible.ends_with("Fim."));
    }

    #[test]
    fn an_action_cut_off_is_reported_shown_and_asked_for_again() {
        let text = "Vou adicionar os métodos:\n```xml\n<action type=\"write_file\" path=\"src/Core/Controller.php\">\n<?php\nclass Controller {";
        let p = parse_actions(text);
        assert!(p.actions.is_empty());
        assert!(p.truncated);
        assert_eq!(p.errors.len(), 1);
        assert!(p.errors[0].contains("terminou antes de fechar") && p.errors[0].contains("src/Core/Controller.php"));
        // What the model did write is not swallowed.
        assert!(p.visible.contains("class Controller {") && p.visible.starts_with("Vou adicionar os métodos:"));
        assert_eq!(decide(&p, 0, false), Decision::Correct);
        assert_eq!(decide(&p, 0, true), Decision::Finish);
        assert!(AGENT_TRUNCATED.contains("```xml") && !AGENT_TRUNCATED.contains("<action"));
    }

    #[test]
    fn a_cut_off_action_after_good_ones_keeps_the_good_ones() {
        let p = parse_actions("<action type=\"read_file\" path=\"a.rs\" />\n<action type=\"write_file\" path=\"b.rs\">fn main() {");
        assert_eq!(p.actions, vec![Action::Read { path: "a.rs".into() }]);
        assert!(p.truncated);
        assert_eq!(decide(&p, 0, false), Decision::Read(vec!["a.rs".into()]));
    }

    #[test]
    fn an_action_closed_with_the_tag_named_in_its_type_still_works() {
        let p = parse_actions("```xml\n<action type=\"write_file\" path=\"a.php\">\n<?php\necho 1;\n</write_file>\n```");
        assert_eq!(p.actions, vec![Action::Write { path: "a.php".into(), content: "<?php\necho 1;".into() }]);
        assert!(!p.truncated && p.errors.is_empty());
        let patch = parse_actions("<action type=\"patch_file\" path=\"a.rs\"><search>x</search><replace>y</replace></patch_file>");
        assert_eq!(patch.actions.len(), 1);
    }

    #[test]
    fn invented_action_names_are_taken_for_the_three_real_ones() {
        let p = parse_actions(
            "<action type=\"create_file\" path=\"a.php\">x</action>\n<action type=\"edit_file\" path=\"b.rs\"><search>1</search><replace>2</replace></action>\n<action type=\"open_file\" path=\"c.rs\" />",
        );
        assert_eq!(p.actions.len(), 3, "{:?}", p.errors);
        assert!(matches!(p.actions[0], Action::Write { .. }));
        assert!(matches!(p.actions[1], Action::Patch { .. }));
        assert!(matches!(p.actions[2], Action::Read { .. }));
    }

    #[test]
    fn a_refused_block_that_contains_backticks_is_fenced_safely() {
        let p = parse_actions("<action type=\"delete_file\" path=\"a.md\">\n```php\necho 1;\n```\n</action>");
        assert!(p.visible.starts_with("````agent-xml"), "{}", p.visible);
    }

    #[test]
    fn previews_are_marked_so_the_panel_never_offers_to_apply_them() {
        // A preview applied as code wrote a diff over a file: every block the plugin draws for an action is "agent-*".
        let p = parse_actions(
            "<action type=\"write_file\" path=\"a.php\">x</action><action type=\"patch_file\" path=\"b.php\"><search>1</search><replace>2</replace></action><action type=\"nope\" path=\"c\" />",
        );
        let fences: Vec<&str> = p.visible.lines().filter(|l| l.starts_with("```") && l.len() > 3).collect();
        assert_eq!(fences.len(), 3, "{}", p.visible);
        assert!(fences.iter().all(|f| f.trim_start_matches('`').starts_with("agent-")), "{fences:?}");
    }

    #[test]
    fn a_preview_carries_its_path_unless_the_path_would_break_the_fence() {
        let plain = render_action(&Action::Write { path: "src/Core/Controller.php".into(), content: "x".into() });
        assert!(plain.contains("```agent-php:src/Core/Controller.php\n"), "{plain}");
        let spaced = render_action(&Action::Write { path: "my docs/a.md".into(), content: "x".into() });
        assert!(spaced.contains("```agent-md\n"), "{spaced}");
    }

    #[test]
    fn the_correction_names_the_fence_and_holds_no_action() {
        assert!(AGENT_CORRECTION.contains("```xml"));
        assert!(!AGENT_CORRECTION.contains("<action"));
    }

    #[test]
    fn the_reminder_is_short_and_names_the_fence() {
        assert!(AGENT_REMINDER.contains("```xml"));
        assert!(AGENT_REMINDER.len() < 500);
        // It must not itself contain an action, or the model's echo of it would be read as one.
        assert!(!AGENT_REMINDER.contains("<action"));
    }

    #[test]
    fn the_prompt_asks_for_fenced_actions() {
        assert!(AGENT_SYSTEM_PROMPT.contains("```xml"));
    }

    #[test]
    fn a_write_appears_in_full_in_the_chat() {
        let p = parse_actions("Crio o arquivo:\n<action type=\"write_file\" path=\"src/Models/User.php\">\n<?php\nclass User {}\n</action>\nPronto.");
        assert!(p.visible.contains("**Arquivo proposto: `src/Models/User.php`**"));
        assert!(p.visible.contains("```agent-php:src/Models/User.php\n<?php\nclass User {}\n```"));
        assert!(p.visible.starts_with("Crio o arquivo:"));
        assert!(p.visible.ends_with("Pronto."));
    }

    #[test]
    fn a_patch_appears_as_removed_and_added_lines() {
        let p = parse_actions("<action type=\"patch_file\" path=\"a.rs\"><search>let x = 1;</search><replace>let x = 2;</replace></action>");
        assert!(p.visible.contains("```agent-diff:a.rs\n- let x = 1;\n+ let x = 2;\n```"));
    }

    #[test]
    fn reads_a_write_and_drops_one_edge_newline() {
        let p = parse_actions("<action type=\"write_file\" path=\"notes.md\">\n# Título\ncorpo\n</action>");
        assert_eq!(p.actions, vec![Action::Write { path: "notes.md".into(), content: "# Título\ncorpo".into() }]);
    }

    #[test]
    fn a_write_inside_a_fence_keeps_only_the_code() {
        let p = parse_actions("<action type=\"write_file\" path=\"a.py\">\n```python\nprint(1)\n```\n</action>");
        assert_eq!(p.actions, vec![Action::Write { path: "a.py".into(), content: "print(1)\n".into() }]);
    }

    #[test]
    fn reads_a_patch_with_several_edits() {
        let body = "<action type=\"patch_file\" path=\"src/a.rs\">\
            <search>let x = 1;</search><replace>let x = 2;</replace>\
            <search>\nfn f() {}\n</search><replace>fn g() {}</replace>\
            </action>";
        let p = parse_actions(body);
        assert_eq!(
            p.actions,
            vec![Action::Patch { path: "src/a.rs".into(), edits: vec![edit("let x = 1;", "let x = 2;"), edit("fn f() {}", "fn g() {}")] }]
        );
    }

    #[test]
    fn refuses_unsafe_paths_and_keeps_going() {
        let text = "<action type=\"read_file\" path=\"../../etc/passwd\" />\
                    <action type=\"write_file\" path=\"/Users/x/.zshrc\">x</action>\
                    <action type=\"write_file\" path=\".git/config\">x</action>\
                    <action type=\"read_file\" path=\"src/ok.rs\" />";
        let p = parse_actions(text);
        assert_eq!(p.actions, vec![Action::Read { path: "src/ok.rs".into() }]);
        assert_eq!(p.errors.len(), 3);
    }

    #[test]
    fn reports_unknown_and_broken_actions() {
        let p = parse_actions("<action type=\"delete_file\" path=\"a.rs\" /> <action type=\"patch_file\" path=\"a.rs\">sem tags</action>");
        assert!(p.actions.is_empty());
        assert_eq!(p.errors.len(), 2);
        let open = parse_actions("texto <action type=\"read_file\" path=\"a.rs\"");
        assert!(open.actions.is_empty());
        assert_eq!(open.errors.len(), 1);
    }

    #[test]
    fn text_that_mentions_the_tag_name_is_left_alone() {
        let p = parse_actions("Use <actions> para listar.");
        assert!(p.actions.is_empty());
        assert!(p.errors.is_empty());
        assert_eq!(p.visible, "Use <actions> para listar.");
    }

    #[test]
    fn paths_are_checked() {
        assert_eq!(validate_path("./src/main.rs"), Ok("src/main.rs".into()));
        assert_eq!(validate_path("`src/main.rs`"), Ok("src/main.rs".into()));
        for bad in ["", "/etc/hosts", "~/x", "a/../b", "a\\b", "C:/x", "a//b", ".git/HEAD", "a/./b"] {
            assert!(validate_path(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn edits_need_exactly_one_match() {
        assert_eq!(apply_edits("a\nb\nc\n", &[edit("b", "B")]), Ok("a\nB\nc\n".into()));
        assert!(apply_edits("a\nb\n", &[edit("z", "Z")]).unwrap_err().contains("could not find"));
        assert!(apply_edits("x\nx\n", &[edit("x", "y")]).unwrap_err().contains("2 places"));
        assert!(apply_edits("x\n", &[edit("", "y")]).is_err());
    }

    #[test]
    fn a_patch_survives_the_indentation_the_model_got_wrong() {
        // The model copied the lines without their indentation: the patch still lands, re-indented to the file.
        let file = "class A {\n    function f() {\n        foo();\n        bar();\n    }\n}\n";
        let out = apply_edits(file, &[edit("foo();\nbar();", "foo();\nbaz();")]).unwrap();
        assert_eq!(out, "class A {\n    function f() {\n        foo();\n        baz();\n    }\n}\n");
    }

    #[test]
    fn a_patch_survives_trailing_spaces() {
        assert_eq!(apply_edits("a  \nb\nc\n", &[edit("a\nb", "x\ny")]).unwrap(), "x\ny\nc\n");
    }

    #[test]
    fn a_patch_can_change_part_of_one_line() {
        assert_eq!(apply_edits("    $x = 1; // note\n", &[edit("$x = 1;", "$x = 2;")]).unwrap(), "    $x = 2; // note\n");
    }

    #[test]
    fn a_patch_keeps_crlf_in_what_it_inserts() {
        let out = apply_edits("um\r\ndois\r\ntres\r\n", &[edit("dois", "dois\noutro")]).unwrap();
        assert_eq!(out, "um\r\ndois\r\noutro\r\ntres\r\n");
    }

    #[test]
    fn a_whole_file_for_an_existing_one_changes_only_the_lines_that_differ() {
        let old = "<?php\n\nclass A {\n    public function f() {   \n        return 1;\n    }\n}\n";
        // Same file with spacing noise on most lines, and one real change.
        let new = "<?php\r\n\r\nclass A {\r\n    public function f() {\r\n        return 2;\r\n    }\r\n}\r\n";
        let change = plan_change(&Action::Write { path: "A.php".into(), content: new.into() }, Some(old)).unwrap();
        assert_eq!(change.new, "<?php\n\nclass A {\n    public function f() {   \n        return 2;\n    }\n}\n");
        assert_eq!((change.added, change.removed), (1, 1));
        assert!(!change.created);
    }

    fn patch(path: &str, search: &str, replace: &str) -> Action {
        Action::Patch { path: path.into(), edits: vec![edit(search, replace)] }
    }

    fn reader(files: &'static [(&'static str, &'static str)]) -> impl FnMut(&str) -> Result<Option<String>, String> {
        move |path| Ok(files.iter().find(|(p, _)| *p == path).map(|(_, text)| text.to_string()))
    }

    #[test]
    fn several_patches_to_one_file_become_one_change() {
        let file = "class C {\n    function a() {}\n}\n";
        let actions = [
            patch("C.php", "    function a() {}", "    function a() {}\n    function b() {}"),
            patch("C.php", "    function b() {}", "    function b() {}\n    function c() {}"),
        ];
        let planned = plan_all(&actions, reader(&[("C.php", "class C {\n    function a() {}\n}\n")]));
        assert_eq!(planned.len(), 1);
        let change = planned[0].as_ref().unwrap();
        // The second patch finds what the first one wrote, and the change still starts from the file as it is on disk.
        assert_eq!(change.old, file);
        assert_eq!(change.new, "class C {\n    function a() {}\n    function b() {}\n    function c() {}\n}\n");
        assert_eq!((change.added, change.removed), (2, 0));
    }

    #[test]
    fn changes_to_different_files_stay_separate_and_a_bad_one_does_not_stop_the_rest() {
        let actions = [
            patch("a.php", "one", "ONE"),
            patch("b.php", "two", "TWO"),
            patch("a.php", "nowhere", "x"),
            Action::Write { path: "n.php".into(), content: "<?php\n".into() },
        ];
        let planned = plan_all(&actions, reader(&[("a.php", "one\n"), ("b.php", "two\n")]));
        let ok: Vec<&Change> = planned.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(ok.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), vec!["a.php", "b.php", "n.php"]);
        assert_eq!(ok[0].new, "ONE\n");
        assert!(ok[2].created);
        assert_eq!(planned.iter().filter(|r| r.is_err()).count(), 1);
    }

    #[test]
    fn a_new_file_can_be_written_and_then_patched() {
        let actions = [Action::Write { path: "n.php".into(), content: "a\nb\n".into() }, patch("n.php", "b", "B")];
        let planned = plan_all(&actions, reader(&[]));
        assert_eq!(planned.len(), 1);
        let change = planned[0].as_ref().unwrap();
        assert!(change.created);
        assert_eq!((change.old.as_str(), change.new.as_str()), ("", "a\nB\n"));
    }

    #[test]
    fn an_unreadable_file_is_reported() {
        let planned = plan_all(&[patch("x.php", "a", "b")], |_| Err("sem permissão".to_string()));
        assert_eq!(planned, vec![Err("sem permissão".to_string())]);
    }

    #[test]
    fn the_prompt_tells_the_model_to_decide_the_placement_itself() {
        assert!(AGENT_SYSTEM_PROMPT.contains("decida você mesmo"));
        assert!(AGENT_SYSTEM_PROMPT.contains("aceitar ou rejeitar"));
    }

    #[test]
    fn a_whole_file_equal_to_the_file_is_not_a_change() {
        let err = plan_change(&Action::Write { path: "a.txt".into(), content: "a  \nb\n".into() }, Some("a\nb\n")).unwrap_err();
        assert!(err.contains("nada a alterar"));
    }

    #[test]
    fn a_whole_file_cut_short_is_refused() {
        let old: String = (1..=30).map(|n| format!("line {n};\n")).collect();
        for marker in ["// ... resto do código ...", "/* existing code */", "# rest of the file", "..."] {
            let new = format!("line 1;\n{marker}\nline 30;\n");
            let err = plan_change(&Action::Write { path: "a.php".into(), content: new }, Some(&old)).unwrap_err();
            assert!(err.contains("patch_file"), "{marker}: {err}");
        }
        // Few lines left of many: refused too, with the way out.
        let err = plan_change(&Action::Write { path: "a.php".into(), content: "line 1;\nline 2;\n".into() }, Some(&old)).unwrap_err();
        assert!(err.contains("30 linhas") && err.contains("patch_file"), "{err}");
    }

    #[test]
    fn a_placeholder_the_file_already_has_is_not_an_elision() {
        let old = "def f():\n    ...\n\ndef g():\n    return 1\n";
        let new = "def f():\n    ...\n\ndef g():\n    return 2\n";
        assert!(plan_change(&Action::Write { path: "s.py".into(), content: new.into() }, Some(old)).is_ok());
    }

    #[test]
    fn a_new_file_is_taken_whole() {
        let change = plan_change(&Action::Write { path: "n.php".into(), content: "<?php\n// ... é só um exemplo\n".into() }, None).unwrap();
        assert!(change.created);
    }

    #[test]
    fn edits_apply_in_order_and_follow_crlf() {
        let out = apply_edits("um\r\ndois\r\n", &[edit("um\ndois", "UM\nDOIS")]).unwrap();
        assert_eq!(out, "UM\r\nDOIS\r\n");
        let chained = apply_edits("a b", &[edit("a", "x"), edit("x b", "y")]).unwrap();
        assert_eq!(chained, "y");
    }

    #[test]
    fn plan_reports_created_and_line_counts() {
        let write = Action::Write { path: "n.txt".into(), content: "a\nb\n".into() };
        let created = plan_change(&write, None).unwrap();
        assert!(created.created);
        assert_eq!((created.added, created.removed), (2, 0));

        let patch = Action::Patch { path: "n.txt".into(), edits: vec![edit("b", "c")] };
        let change = plan_change(&patch, Some("a\nb\n")).unwrap();
        assert!(!change.created);
        assert_eq!(change.new, "a\nc\n");
        assert_eq!((change.added, change.removed), (1, 1));
    }

    #[test]
    fn a_proposal_cannot_turn_a_manifest_into_a_tree_or_broken_json() {
        let tree = "├── composer.json\n└── src/\n    └── Views/";
        let write = Action::Write { path: "composer.json".into(), content: tree.into() };
        assert!(plan_change(&write, Some("{}")).unwrap_err().contains("directory tree"));

        let broken = Action::Patch { path: "composer.json".into(), edits: vec![edit("\"a\": 1", "\"a\": ")] };
        assert!(plan_change(&broken, Some("{\"a\": 1}")).unwrap_err().contains("valid JSON"));

        let fine = Action::Patch { path: "composer.json".into(), edits: vec![edit("\"a\": 1", "\"a\": 2")] };
        assert_eq!(plan_change(&fine, Some("{\"a\": 1}")).unwrap().new, "{\"a\": 2}");
    }

    #[test]
    fn patch_to_a_missing_file_is_an_error() {
        let patch = Action::Patch { path: "nao.rs".into(), edits: vec![edit("a", "b")] };
        assert!(plan_change(&patch, None).unwrap_err().contains("write_file"));
    }

    #[test]
    fn reads_come_before_changes() {
        let p = parse_actions(
            "<action type=\"read_file\" path=\"a.rs\" /><action type=\"write_file\" path=\"b.rs\">x</action>",
        );
        assert_eq!(next_step(&p, 0), Step::Read(vec!["a.rs".into()]));
    }

    #[test]
    fn reads_stop_after_the_last_round() {
        let p = parse_actions("<action type=\"read_file\" path=\"a.rs\" /><action type=\"write_file\" path=\"b.rs\">x</action>");
        assert_eq!(next_step(&p, MAX_ROUNDS), Step::Propose(vec![Action::Write { path: "b.rs".into(), content: "x".into() }]));
        let only_read = parse_actions("<action type=\"read_file\" path=\"a.rs\" />");
        assert_eq!(next_step(&only_read, MAX_ROUNDS), Step::Finished);
    }

    #[test]
    fn plain_answers_finish() {
        assert_eq!(next_step(&parse_actions("Pronto."), 0), Step::Finished);
    }

    #[test]
    fn tool_result_carries_files_and_errors() {
        let text = tool_result(&[
            ("src/a.rs".into(), Ok("fn a() {}\n".into())),
            ("src/b.rs".into(), Err("não existe".into())),
        ]);
        assert!(text.starts_with("<tool_result>\n<file path=\"src/a.rs\">\nfn a() {}\n</file>\n"));
        assert!(text.contains("<error path=\"src/b.rs\">não existe</error>"));
        assert!(text.contains("</tool_result>"));
    }

    #[test]
    fn oversized_files_are_cut_on_a_character_boundary() {
        let big = "é".repeat(MAX_FILE_BYTES);
        let text = tool_result(&[("big.txt".into(), Ok(big))]);
        assert!(text.contains("[... truncado ...]"));
    }

    #[test]
    fn the_system_prompt_names_every_action() {
        for needle in ["read_file", "write_file", "patch_file", "<search>", "<replace>"] {
            assert!(AGENT_SYSTEM_PROMPT.contains(needle), "missing {needle}");
        }
    }
}
