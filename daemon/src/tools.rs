//! As ferramentas do agente (`read`, `glob`, `grep`, `write`, `edit`, `bash`): tudo dentro da raiz do projeto, sem
//! nunca tocar em segredos. Não imprime nada: devolve texto para o Gemini.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::api::{Param, ToolDef};
use crate::apply::ApprovalMode;
use crate::safety;

pub const MAX_READ_CHARS: usize = 20_000;
pub const MAX_WRITE_BYTES: usize = 1_000_000;
pub const MAX_OUTPUT_CHARS: usize = 8_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
}

/// Caminho absoluto e canônico de `raw` dentro de `root`. Recusa `..`, absolutos, symlinks que saem da raiz e segredos.
/// O arquivo pode ainda não existir (para `write`): então vale o pai.
pub fn resolve(root: &Path, raw: &str) -> Result<PathBuf, String> {
    resolve_with_rel(root, raw).map(|(abs, _)| abs)
}

/// Como `resolve`, e devolve também o caminho relativo **real** (com symlinks resolvidos): é ele que vale para segredos,
/// para a política do `/mode` e para o que o usuário vê, não o que o Gemini digitou.
pub fn resolve_with_rel(root: &Path, raw: &str) -> Result<(PathBuf, PathBuf), String> {
    let rel = safety::clean_relative(raw).map_err(|e| e.to_string())?;
    if safety::is_secret_path(&rel) {
        return Err(format!("arquivo com possíveis segredos (nunca é lido nem alterado): {raw}"));
    }
    let root = root.canonicalize().map_err(|e| format!("raiz do projeto inacessível: {e}"))?;
    let joined = root.join(&rel);
    // Valida a pasta existente mais próxima (symlinks resolvidos); o resto ainda não existe e não tem `..`.
    let mut existing = joined.as_path();
    let mut missing = PathBuf::new();
    let mut base = loop {
        match existing.canonicalize() {
            Ok(abs) => break abs,
            Err(_) => {
                let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else { return Err(format!("caminho inválido: {raw}")) };
                missing = if missing.as_os_str().is_empty() { PathBuf::from(name) } else { Path::new(name).join(&missing) };
                existing = parent;
            }
        }
    };
    if !missing.as_os_str().is_empty() {
        base.push(&missing);
    }
    let abs = base;
    let Ok(real_rel) = abs.strip_prefix(&root).map(Path::to_path_buf) else {
        return Err(format!("caminho fora do projeto: {raw}"));
    };
    if safety::is_secret_path(&real_rel) {
        return Err(format!("arquivo com possíveis segredos (nunca é lido nem alterado): {raw}"));
    }
    Ok((abs, real_rel))
}

fn err(text: impl Into<String>) -> ToolOutput {
    ToolOutput { text: text.into(), is_error: true }
}

fn ok(text: impl Into<String>) -> ToolOutput {
    ToolOutput { text: text.into(), is_error: false }
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, ToolOutput> {
    args.get(name).and_then(Value::as_str).ok_or_else(|| err(format!("falta o argumento `{name}` (texto)")))
}

/// Corta em `max` caracteres e avisa quanto faltou.
pub fn cut(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}\n[gemfix: cortado; faltam {} caracteres]", total - max)
}

pub fn tool_defs() -> Vec<ToolDef> {
    let p = |name: &str, kind: &str, required: bool| Param { name: name.into(), kind: kind.into(), required };
    let t = |name: &str, description: &str, params: Vec<Param>| ToolDef { name: name.into(), description: description.into(), params };
    vec![
        t("read", "Lê um arquivo do projeto (offset e limit contam linhas).", vec![p("path", "string", true), p("offset", "number", false), p("limit", "number", false)]),
        t("glob", "Lista os arquivos do projeto que casam com o padrão, como **/*.rs.", vec![p("pattern", "string", true)]),
        t("grep", "Procura um texto literal nos arquivos do projeto.", vec![p("pattern", "string", true), p("path", "string", false)]),
        t("write", "Cria ou substitui um arquivo com o conteúdo dado; o usuário aprova antes.", vec![p("path", "string", true), p("content", "string", true)]),
        t("edit", "Troca um trecho exato (old) por outro (new) em um arquivo; old precisa aparecer uma vez.", vec![p("path", "string", true), p("old", "string", true), p("new", "string", true)]),
        t("bash", "Roda um comando de shell na raiz do projeto; o usuário aprova antes.", vec![p("command", "string", true)]),
    ]
}

pub fn read(root: &Path, args: &Value) -> ToolOutput {
    let raw = match str_arg(args, "path") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let abs = match resolve(root, raw) {
        Ok(v) => v,
        Err(e) => return err(e),
    };
    let text = match std::fs::read_to_string(&abs) {
        Ok(t) => t,
        Err(e) => return err(format!("não consegui ler {raw}: {e}")),
    };
    let offset = args.get("offset").and_then(Value::as_u64);
    let limit = args.get("limit").and_then(Value::as_u64);
    let text = if offset.is_some() || limit.is_some() {
        let lines = text.lines().skip(offset.unwrap_or(0) as usize);
        lines.take(limit.map_or(usize::MAX, |l| l as usize)).collect::<Vec<_>>().join("\n")
    } else {
        text
    };
    ok(cut(&text, MAX_READ_CHARS))
}

const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];

/// Os arquivos (caminhos relativos) sob `start`, respeitando `.gitignore` e sem segredos nem pastas de build.
pub(crate) fn walk(root: &Path, start: &Path) -> Vec<PathBuf> {
    let walker = ignore::WalkBuilder::new(start)
        .require_git(false)
        .hidden(false)
        .filter_entry(|e| !e.file_type().is_some_and(|t| t.is_dir()) || !SKIP_DIRS.iter().any(|d| e.file_name() == *d))
        .build();
    let mut files: Vec<PathBuf> = walker
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| e.path().strip_prefix(root).ok().map(Path::to_path_buf))
        .filter(|rel| !safety::is_secret_path(rel))
        .collect();
    files.sort();
    files
}

pub fn glob(root: &Path, args: &Value) -> ToolOutput {
    let pattern = match str_arg(args, "pattern") {
        Ok(v) => v,
        Err(e) => return e,
    };
    let root = match root.canonicalize() {
        Ok(r) => r,
        Err(e) => return err(format!("raiz inacessível: {e}")),
    };
    // O padrão tem a sintaxe de uma linha de .gitignore (`*.rs`, `src/**/*.rs`).
    let mut b = ignore::gitignore::GitignoreBuilder::new(&root);
    if let Err(e) = b.add_line(None, pattern) {
        return err(format!("padrão inválido: {e}"));
    }
    let matcher = match b.build() {
        Ok(m) => m,
        Err(e) => return err(format!("padrão inválido: {e}")),
    };
    let found: Vec<String> = walk(&root, &root)
        .into_iter()
        .filter(|rel| matcher.matched_path_or_any_parents(rel, false).is_ignore())
        .map(|rel| rel.display().to_string())
        .collect();
    if found.is_empty() {
        return ok("nenhum arquivo casa com o padrão");
    }
    let extra = found.len().saturating_sub(200);
    let mut text = found.into_iter().take(200).collect::<Vec<_>>().join("\n");
    if extra > 0 {
        text.push_str(&format!("\n[gemfix: mais {extra} arquivo(s) não listados]"));
    }
    ok(text)
}

pub fn grep(root: &Path, args: &Value) -> ToolOutput {
    const MAX_MATCHES: usize = 100;
    let pattern = match str_arg(args, "pattern") {
        Ok(v) if !v.is_empty() => v,
        Ok(_) => return err("o padrão está vazio"),
        Err(e) => return e,
    };
    let root = match root.canonicalize() {
        Ok(r) => r,
        Err(e) => return err(format!("raiz inacessível: {e}")),
    };
    let start = match args.get("path").and_then(Value::as_str).filter(|p| !matches!(p.trim(), "" | "." | "./")) {
        Some(p) => match resolve(&root, p) {
            Ok(a) => a,
            Err(e) => return err(e),
        },
        None => root.clone(),
    };
    let files = if start.is_file() { vec![start.strip_prefix(&root).unwrap_or(&start).to_path_buf()] } else { walk(&root, &start) };
    let mut lines = Vec::new();
    let mut total = 0;
    for rel in files {
        let Ok(text) = std::fs::read_to_string(root.join(&rel)) else { continue }; // binário: pula
        for (i, line) in text.lines().enumerate() {
            if line.contains(pattern) {
                total += 1;
                if lines.len() < MAX_MATCHES {
                    lines.push(format!("{}:{}: {}", rel.display(), i + 1, cut(line.trim(), 300)));
                }
            }
        }
    }
    if lines.is_empty() {
        return ok("nenhuma ocorrência");
    }
    if total > lines.len() {
        lines.push(format!("[gemfix: mais {} ocorrência(s) não listadas]", total - lines.len()));
    }
    ok(lines.join("\n"))
}


/// Como desfazer uma alteração de arquivo feita por `write` ou `edit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileUndo {
    Created { abs: PathBuf, written: String },
    Edited { abs: PathBuf, old: String, written: String },
}

impl FileUndo {
    /// Volta o arquivo ao que era (ou o apaga, se foi criado). Um arquivo que outra pessoa editou depois não é tocado.
    pub fn restore(&self) -> anyhow::Result<()> {
        let (abs, written) = match self {
            Self::Created { abs, written } | Self::Edited { abs, written, .. } => (abs, written),
        };
        match std::fs::read_to_string(abs) {
            Ok(current) if &current == written => match self {
                Self::Created { .. } => Ok(std::fs::remove_file(abs)?),
                Self::Edited { old, .. } => write_atomic(abs, old),
            },
            Ok(_) => anyhow::bail!("{} foi editado depois da alteração; não mexi nele", abs.display()),
            Err(e) if matches!(self, Self::Created { .. }) && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => anyhow::bail!("{}: {e}", abs.display()),
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::Created { abs, .. } | Self::Edited { abs, .. } => abs,
        }
    }
}

/// Uma alteração calculada e ainda não gravada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// Caminho como o usuário o vê (relativo à raiz).
    pub rel: String,
    pub diff: String,
    abs: PathBuf,
    old: Option<String>,
    new_text: String,
}

fn write_atomic(abs: &Path, text: &str) -> anyhow::Result<()> {
    let mut tmp = abs.as_os_str().to_owned();
    tmp.push(".gemfix-tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)?;
    if let Ok(meta) = std::fs::metadata(abs) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, abs)?;
    Ok(())
}

fn make_diff(rel: &str, old: &str, new: &str) -> String {
    similar::TextDiff::from_lines(old, new).unified_diff().context_radius(3).header(&format!("a/{rel}"), &format!("b/{rel}")).to_string()
}

fn plan(root: &Path, raw: &str, new_text: String, edit_of: Option<String>) -> Result<Planned, String> {
    if new_text.len() > MAX_WRITE_BYTES {
        return Err(format!("conteúdo grande demais ({} bytes; o limite é {MAX_WRITE_BYTES})", new_text.len()));
    }
    if let Some(kind) = safety::find_secret(&new_text) {
        return Err(format!("o conteúdo parece ter {kind}; não gravei"));
    }
    let (abs, real_rel) = resolve_with_rel(root, raw)?;
    let old = match edit_of {
        Some(old) => Some(old),
        None => match std::fs::read_to_string(&abs) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("não consegui ler {raw}: {e}")),
        },
    };
    let rel = real_rel.display().to_string();
    let diff = make_diff(&rel, old.as_deref().unwrap_or(""), &new_text);
    Ok(Planned { rel, diff, abs, old, new_text })
}

pub fn plan_write(root: &Path, args: &Value) -> Result<Planned, String> {
    let path = str_arg(args, "path").map_err(|e| e.text)?;
    let content = str_arg(args, "content").map_err(|e| e.text)?;
    plan(root, path, content.to_string(), None)
}

pub fn plan_edit(root: &Path, args: &Value) -> Result<Planned, String> {
    let path = str_arg(args, "path").map_err(|e| e.text)?;
    let old = str_arg(args, "old").map_err(|e| e.text)?;
    let new = str_arg(args, "new").map_err(|e| e.text)?;
    if old.is_empty() {
        return Err("`old` está vazio".into());
    }
    let abs = resolve(root, path)?;
    let current = std::fs::read_to_string(&abs).map_err(|e| format!("não consegui ler {path}: {e}"))?;
    match current.matches(old).count() {
        0 => Err(format!("não encontrei o trecho `old` em {path}; leia o arquivo de novo e copie o trecho exato")),
        1 => plan(root, path, current.replacen(old, new, 1), Some(current)),
        n => Err(format!("o trecho `old` aparece {n} vezes em {path}; use um trecho maior, que apareça uma vez só")),
    }
}

/// Grava o plano. Falha se o arquivo mudou desde que foi planejado.
pub fn commit(planned: Planned) -> anyhow::Result<FileUndo> {
    let Planned { abs, old, new_text, rel, .. } = planned;
    let current = match std::fs::read_to_string(&abs) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => anyhow::bail!("{rel}: {e}"),
    };
    if current != old {
        anyhow::bail!("{rel} mudou depois da proposta; peça de novo");
    }
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(&abs, &new_text)?;
    Ok(match old {
        None => FileUndo::Created { abs, written: new_text },
        Some(old) => FileUndo::Edited { abs, old, written: new_text },
    })
}

pub const BASH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Lê o fluxo até o fim, guardando só os primeiros `keep` bytes (o resto é lido e descartado, sem ocupar memória).
async fn drain(stream: Option<impl tokio::io::AsyncRead + Unpin>, keep: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut kept = Vec::new();
    let Some(mut stream) = stream else { return kept };
    let mut buf = [0u8; 8192];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let room = keep.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
    kept
}

/// Roda `command` com `sh -c` na raiz. A saída (stdout e stderr juntos) vem depois de `exit N`. Passou de `timeout`,
/// mata e devolve o que já saiu. Só os primeiros caracteres da saída ficam na memória.
pub async fn bash_with(root: &Path, command: &str, timeout: std::time::Duration) -> ToolOutput {
    use std::process::Stdio;
    let keep = MAX_OUTPUT_CHARS * 4;
    let mut child = match tokio::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return err(format!("não consegui rodar o comando: {e}")),
    };
    let (out, errs) = (child.stdout.take(), child.stderr.take());
    let (out_task, err_task) = (tokio::spawn(drain(out, keep)), tokio::spawn(drain(errs, keep)));
    let status = tokio::time::timeout(timeout, child.wait()).await;
    let timed_out = status.is_err();
    if timed_out {
        let _ = child.kill().await;
    }
    let mut text = String::from_utf8_lossy(&out_task.await.unwrap_or_default()).into_owned();
    text.push_str(&String::from_utf8_lossy(&err_task.await.unwrap_or_default()));
    let body = cut(text.trim_end(), MAX_OUTPUT_CHARS);
    match status {
        Err(_) => err(format!("tempo limite: o comando passou de {}s e foi interrompido\n{body}", timeout.as_secs_f32().round())),
        Ok(Err(e)) => err(format!("não consegui rodar o comando: {e}")),
        Ok(Ok(st)) => {
            let code = st.code().unwrap_or(-1);
            ToolOutput { text: format!("exit {code}\n{body}"), is_error: code != 0 }
        }
    }
}

pub async fn bash(root: &Path, args: &Value) -> ToolOutput {
    match str_arg(args, "command") {
        Ok(c) => bash_with(root, c, BASH_TIMEOUT).await,
        Err(e) => e,
    }
}

/// O que fazer antes de rodar uma ferramenta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Run,
    Ask,
    Deny(&'static str),
}

/// A política do `/mode` para cada ferramenta. `rel`: o arquivo que `write`/`edit` vão alterar.
pub fn gate(mode: ApprovalMode, tool: &str, rel: Option<&Path>, auto_allow: &[PathBuf]) -> Gate {
    match tool {
        "read" | "glob" | "grep" => Gate::Run,
        "write" | "edit" => match mode {
            ApprovalMode::DryRun => Gate::Deny("modo dry-run: nada é gravado"),
            ApprovalMode::Confirm => Gate::Ask,
            ApprovalMode::Auto if rel.is_some_and(|r| auto_allow.iter().any(|a| r.starts_with(a))) => Gate::Run,
            ApprovalMode::Auto => Gate::Ask,
        },
        "bash" => match mode {
            ApprovalMode::DryRun => Gate::Deny("modo dry-run: nenhum comando é executado"),
            _ => Gate::Ask,
        },
        _ => Gate::Deny("ferramenta desconhecida"),
    }
}

/// Heredocs de shell na resposta (`cat << 'EOF' > arquivo`): o Gemini às vezes os escreve em vez de chamar `write`.
/// Viram chamadas `write`, que passam pela mesma aprovação.
pub fn parse_heredocs(text: &str) -> Vec<crate::api::Call> {
    let unquote = |t: &str| t.trim_matches(|c| c == '\'' || c == '"').to_string();
    let lines: Vec<&str> = text.lines().collect();
    let mut calls = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let tokens: Vec<&str> = lines[i].split_whitespace().collect();
        i += 1;
        if tokens.first() != Some(&"cat") || tokens.iter().any(|t| t.starts_with(">>")) {
            continue;
        }
        let Some(h) = tokens.iter().position(|t| t.starts_with("<<")) else { continue };
        let dash = tokens[h].starts_with("<<-");
        let attached = tokens[h].trim_start_matches("<<").trim_start_matches('-');
        let Some(delim) = (if attached.is_empty() { tokens.get(h + 1).copied() } else { Some(attached) }).map(unquote).filter(|d| !d.is_empty()) else { continue };
        let path = tokens.iter().enumerate().find_map(|(k, t)| match *t {
            ">" => tokens.get(k + 1).map(|p| unquote(p)),
            t if t.starts_with('>') => Some(unquote(&t[1..])),
            _ => None,
        });
        let Some(path) = path.filter(|p| !p.is_empty() && !p.starts_with('<') && !p.contains(['$', '`'])) else { continue };
        let end = lines[i..].iter().position(|l| if dash { l.trim_start_matches('\t') == delim } else { *l == delim });
        let Some(end) = end else { continue };
        let mut content = String::new();
        for l in &lines[i..i + end] {
            content.push_str(if dash { l.trim_start_matches('\t') } else { l });
            content.push('\n');
        }
        calls.push(crate::api::Call { name: "write".into(), arguments: serde_json::json!({ "path": path, "content": content }) });
        i += end + 1;
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn resolve_rejeita_fora_da_raiz() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve(dir.path(), "../x").is_err());
        assert!(resolve(dir.path(), "/etc/passwd").is_err());
    }

    #[test]
    fn resolve_rejeita_symlink_para_fora() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("a.txt"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(resolve(dir.path(), "link/a.txt").is_err());
    }

    #[test]
    fn resolve_rejeita_segredo() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "A=1").unwrap();
        let err = resolve(dir.path(), ".env").unwrap_err();
        assert!(err.contains("segredo"), "{err}");
    }

    #[test]
    fn read_corta_e_avisa() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.txt"), "a".repeat(30_000)).unwrap();
        let out = read(dir.path(), &json!({ "path": "big.txt" }));
        assert!(!out.is_error);
        assert!(out.text.contains("[gemfix: cortado"));
        assert!(out.text.chars().count() < MAX_READ_CHARS + 200);
    }

    #[test]
    fn read_offset_e_limit_contam_linhas() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("l.txt"), "um\ndois\ntres\nquatro\n").unwrap();
        let out = read(dir.path(), &json!({ "path": "l.txt", "offset": 1, "limit": 2 }));
        assert_eq!(out.text, "dois\ntres");
    }

    #[test]
    fn glob_respeita_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::create_dir_all(r.join("src")).unwrap();
        fs::create_dir_all(r.join("target")).unwrap();
        fs::write(r.join("src/a.rs"), "").unwrap();
        fs::write(r.join("target/b.rs"), "").unwrap();
        fs::write(r.join("c.rs"), "").unwrap();
        fs::write(r.join(".gitignore"), "c.rs\n").unwrap();
        fs::create_dir(r.join(".git")).unwrap();
        let out = glob(r, &json!({ "pattern": "**/*.rs" }));
        assert!(out.text.contains("src/a.rs"), "{}", out.text);
        assert!(!out.text.contains("target/b.rs") && !out.text.contains("c.rs"), "{}", out.text);
    }

    #[test]
    fn grep_acha_literal_e_ignora_segredos() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::write(r.join("a.txt"), "uma\nlinha com AGULHA aqui\n").unwrap();
        fs::write(r.join(".env"), "AGULHA=1\n").unwrap();
        let out = grep(r, &json!({ "pattern": "AGULHA" }));
        assert!(out.text.contains("a.txt:2: linha com AGULHA aqui"), "{}", out.text);
        assert!(!out.text.contains(".env"), "{}", out.text);
    }

    #[test]
    fn tool_defs_tem_as_seis_ferramentas() {
        let names: Vec<String> = tool_defs().into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["read", "glob", "grep", "write", "edit", "bash"]);
    }

    #[test]
    fn write_arquivo_novo_gera_diff_so_de_adicoes_e_so_grava_no_commit() {
        let dir = tempfile::tempdir().unwrap();
        let p = plan_write(dir.path(), &json!({ "path": "pasta/novo.txt", "content": "oi\n" })).unwrap();
        assert!(p.diff.contains("+oi"), "{}", p.diff);
        assert!(!p.diff.contains("\n-oi"), "{}", p.diff);
        assert!(!dir.path().join("pasta/novo.txt").exists());
        let undo = commit(p).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("pasta/novo.txt")).unwrap(), "oi\n");
        assert!(matches!(undo, FileUndo::Created { .. }));
    }

    #[test]
    fn write_existente_mostra_diff_e_so_grava_no_commit() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "velho\n").unwrap();
        let p = plan_write(dir.path(), &json!({ "path": "a.txt", "content": "novo\n" })).unwrap();
        assert!(p.diff.contains("-velho") && p.diff.contains("+novo"), "{}", p.diff);
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "velho\n");
        let undo = commit(p).unwrap();
        assert!(matches!(undo, FileUndo::Edited { .. }));
        undo.restore().unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "velho\n");
    }

    #[test]
    fn edit_troca_um_trecho_unico() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "um dois tres\n").unwrap();
        let p = plan_edit(dir.path(), &json!({ "path": "a.txt", "old": "dois", "new": "2" })).unwrap();
        commit(p).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("a.txt")).unwrap(), "um 2 tres\n");
    }

    #[test]
    fn edit_old_ausente_ou_repetido_e_erro() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "x x\n").unwrap();
        let ausente = plan_edit(dir.path(), &json!({ "path": "a.txt", "old": "y", "new": "z" })).unwrap_err();
        assert!(ausente.contains("não encontrei"), "{ausente}");
        let repetido = plan_edit(dir.path(), &json!({ "path": "a.txt", "old": "x", "new": "z" })).unwrap_err();
        assert!(repetido.contains("2 vezes"), "{repetido}");
    }

    #[test]
    fn restore_remove_arquivo_criado() {
        let dir = tempfile::tempdir().unwrap();
        let undo = commit(plan_write(dir.path(), &json!({ "path": "n.txt", "content": "a" })).unwrap()).unwrap();
        undo.restore().unwrap();
        assert!(!dir.path().join("n.txt").exists());
    }

    #[test]
    fn restore_nao_toca_arquivo_editado_depois() {
        let dir = tempfile::tempdir().unwrap();
        let undo = commit(plan_write(dir.path(), &json!({ "path": "n.txt", "content": "a" })).unwrap()).unwrap();
        fs::write(dir.path().join("n.txt"), "outra pessoa").unwrap();
        assert!(undo.restore().is_err());
        assert_eq!(fs::read_to_string(dir.path().join("n.txt")).unwrap(), "outra pessoa");
    }

    #[test]
    fn write_recusa_conteudo_com_segredo() {
        let dir = tempfile::tempdir().unwrap();
        let err = plan_write(dir.path(), &json!({ "path": "a.txt", "content": "api_key: 'abcdefghijklmnopqrstu'" })).unwrap_err();
        assert!(err.contains("credencial"), "{err}");
    }

    #[test]
    fn write_recusa_caminho_fora_e_conteudo_enorme() {
        let dir = tempfile::tempdir().unwrap();
        assert!(plan_write(dir.path(), &json!({ "path": "../x.txt", "content": "a" })).is_err());
        let big = "a".repeat(MAX_WRITE_BYTES + 1);
        assert!(plan_write(dir.path(), &json!({ "path": "g.txt", "content": big })).is_err());
    }

    #[tokio::test]
    async fn bash_devolve_saida_e_codigo() {
        let dir = tempfile::tempdir().unwrap();
        let out = bash_with(dir.path(), "echo oi; echo erro >&2; exit 3", BASH_TIMEOUT).await;
        assert!(out.text.starts_with("exit 3"), "{}", out.text);
        assert!(out.text.contains("oi") && out.text.contains("erro"), "{}", out.text);
        assert!(out.is_error);
        let ok = bash_with(dir.path(), "pwd", BASH_TIMEOUT).await;
        assert!(ok.text.starts_with("exit 0") && !ok.is_error, "{}", ok.text);
    }

    #[tokio::test]
    async fn bash_mata_no_tempo_limite() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let out = bash_with(dir.path(), "sleep 5", std::time::Duration::from_millis(200)).await;
        assert!(out.is_error && out.text.contains("tempo limite"), "{}", out.text);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[tokio::test]
    async fn bash_trunca_saida_grande() {
        let dir = tempfile::tempdir().unwrap();
        let out = bash_with(dir.path(), "yes | head -c 100000", BASH_TIMEOUT).await;
        assert!(out.text.contains("[gemfix: cortado"), "{}", &out.text[..50]);
        assert!(out.text.chars().count() < MAX_OUTPUT_CHARS + 200);
    }

    #[test]
    fn gate_leitura_sempre_roda() {
        for mode in [ApprovalMode::DryRun, ApprovalMode::Confirm, ApprovalMode::Auto] {
            for t in ["read", "glob", "grep"] {
                assert_eq!(gate(mode, t, None, &[]), Gate::Run, "{t} {mode:?}");
            }
        }
    }

    #[test]
    fn gate_write_e_edit_seguem_o_modo() {
        let allow = [PathBuf::from("src")];
        for t in ["write", "edit"] {
            assert!(matches!(gate(ApprovalMode::DryRun, t, Some(Path::new("src/a.rs")), &allow), Gate::Deny(_)));
            assert_eq!(gate(ApprovalMode::Confirm, t, Some(Path::new("src/a.rs")), &allow), Gate::Ask);
            assert_eq!(gate(ApprovalMode::Auto, t, Some(Path::new("src/a.rs")), &allow), Gate::Run);
            assert_eq!(gate(ApprovalMode::Auto, t, Some(Path::new("notas.txt")), &allow), Gate::Ask);
        }
    }

    #[test]
    fn gate_bash_sempre_pergunta_e_dry_run_nega() {
        assert!(matches!(gate(ApprovalMode::DryRun, "bash", None, &[]), Gate::Deny(_)));
        assert_eq!(gate(ApprovalMode::Confirm, "bash", None, &[]), Gate::Ask);
        assert_eq!(gate(ApprovalMode::Auto, "bash", None, &[]), Gate::Ask);
    }

    #[test]
    fn gate_ferramenta_desconhecida_nega() {
        assert!(matches!(gate(ApprovalMode::Auto, "rm", None, &[]), Gate::Deny(_)));
    }

    fn writes(text: &str) -> Vec<(String, String)> {
        parse_heredocs(text)
            .into_iter()
            .map(|c| {
                assert_eq!(c.name, "write");
                (c.arguments["path"].as_str().unwrap().to_string(), c.arguments["content"].as_str().unwrap().to_string())
            })
            .collect()
    }

    #[test]
    fn heredoc_com_redirecao_depois_do_delimitador() {
        let text = "Crie assim:\n```bash\ncat << 'EOF' > public/index.php\n<?php\necho 1;\nEOF\n```\n";
        assert_eq!(writes(text), [("public/index.php".to_string(), "<?php\necho 1;\n".to_string())]);
    }

    #[test]
    fn heredoc_com_cat_redirecionado_antes() {
        let text = "cat > \"src/a.txt\" <<EOF\num\ndois\nEOF";
        assert_eq!(writes(text), [("src/a.txt".to_string(), "um\ndois\n".to_string())]);
    }

    #[test]
    fn heredoc_varios_arquivos_e_texto_no_meio() {
        let text = "cat <<'A' > um.txt\n1\nA\nagora o outro\ncat <<-B > dois.txt\n\t2\n\tB\n";
        assert_eq!(writes(text), [("um.txt".to_string(), "1\n".to_string()), ("dois.txt".to_string(), "2\n".to_string())]);
    }

    #[test]
    fn heredoc_sem_fim_append_e_texto_comum_sao_ignorados() {
        assert!(writes("cat << 'EOF' > a.txt\nsem fim\n").is_empty());
        assert!(writes("cat << 'EOF' >> a.txt\nx\nEOF\n").is_empty());
        assert!(writes("use cat para ver o arquivo; o > é redirecionamento").is_empty());
    }

    #[test]
    fn read_nao_segue_symlink_interno_para_segredo() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "DB_PASS=hunter2\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join(".env"), dir.path().join("cfg")).unwrap();
        let out = read(dir.path(), &json!({ "path": "cfg" }));
        assert!(out.is_error && out.text.contains("segredo") && !out.text.contains("hunter2"), "{}", out.text);
        let g = grep(dir.path(), &json!({ "pattern": "hunter2", "path": "cfg" }));
        assert!(!g.text.contains("hunter2"), "{}", g.text);
    }

    #[test]
    fn plan_usa_o_destino_real_do_symlink() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        std::os::unix::fs::symlink("../Cargo.toml", dir.path().join("src/l")).unwrap();
        let p = plan_write(dir.path(), &json!({ "path": "src/l", "content": "x\n" })).unwrap();
        assert_eq!(p.rel, "Cargo.toml");
        let allow = [PathBuf::from("src")];
        assert_eq!(gate(ApprovalMode::Auto, "write", Some(Path::new(&p.rel)), &allow), Gate::Ask);
    }

    #[tokio::test]
    async fn bash_no_tempo_limite_devolve_a_saida_parcial_sem_acumular() {
        let dir = tempfile::tempdir().unwrap();
        let out = bash_with(dir.path(), "yes", std::time::Duration::from_millis(300)).await;
        assert!(out.is_error && out.text.contains("tempo limite"), "{}", &out.text[..60.min(out.text.len())]);
        assert!(out.text.contains("y\ny\ny"), "falta a saída parcial");
        assert!(out.text.chars().count() < MAX_OUTPUT_CHARS * 4 + 300);
    }

    #[test]
    fn grep_aceita_ponto_como_a_raiz() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "achei\n").unwrap();
        let out = grep(dir.path(), &json!({ "pattern": "achei", "path": "." }));
        assert!(!out.is_error && out.text.contains("a.txt:1: achei"), "{}", out.text);
    }

    #[test]
    fn heredoc_com_variavel_ou_substituicao_no_caminho_e_ignorado() {
        assert!(writes("cat > $DIR/a.txt <<EOF\nx\nEOF\n").is_empty());
        assert!(writes("cat > `pwd`/a.txt <<EOF\nx\nEOF\n").is_empty());
    }
}
