//! As ferramentas do agente (`read`, `glob`, `grep`, `write`, `edit`, `bash`): tudo dentro da raiz do projeto, sem
//! nunca tocar em segredos. Não imprime nada: devolve texto para o Gemini.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::api::{Param, ToolDef};
use crate::safety;

pub const MAX_READ_CHARS: usize = 20_000;
pub const MAX_OUTPUT_CHARS: usize = 8_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub text: String,
    pub is_error: bool,
}

/// Caminho absoluto e canônico de `raw` dentro de `root`. Recusa `..`, absolutos, symlinks que saem da raiz e segredos.
/// O arquivo pode ainda não existir (para `write`): então vale o pai.
pub fn resolve(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let rel = safety::clean_relative(raw).map_err(|e| e.to_string())?;
    if safety::is_secret_path(&rel) {
        return Err(format!("arquivo com possíveis segredos (nunca é lido nem alterado): {raw}"));
    }
    let root = root.canonicalize().map_err(|e| format!("raiz do projeto inacessível: {e}"))?;
    let joined = root.join(&rel);
    let abs = match joined.canonicalize() {
        Ok(abs) => abs,
        Err(_) => {
            let parent = joined.parent().ok_or_else(|| format!("caminho inválido: {raw}"))?;
            let name = joined.file_name().ok_or_else(|| format!("caminho inválido: {raw}"))?;
            parent.canonicalize().map_err(|_| format!("a pasta não existe: {raw}"))?.join(name)
        }
    };
    if !abs.starts_with(&root) {
        return Err(format!("caminho fora do projeto: {raw}"));
    }
    Ok(abs)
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
fn walk(root: &Path, start: &Path) -> Vec<PathBuf> {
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
    let start = match args.get("path").and_then(Value::as_str) {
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
}
