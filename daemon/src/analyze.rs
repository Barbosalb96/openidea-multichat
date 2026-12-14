//! Análise local dos caminhos que o usuário cita na mensagem: o resumo vai junto do pedido, para o Gemini não precisar de
//! várias idas e vindas só para "olhar" a pasta. Somente leitura; nunca segredos.

use std::path::{Path, PathBuf};

use crate::{safety, tools};

/// Teto do que é anexado a uma mensagem.
pub const MAX_ATTACH_CHARS: usize = 6_000;

/// Os caminhos existentes citados em `text` (no máximo 3). `~` vale a pasta pessoal; relativos valem a partir de `root`.
pub fn find_paths(text: &str, root: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    find_paths_with(text, root, home.as_deref())
}

fn find_paths_with(text: &str, root: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    const MAX_PATHS: usize = 3;
    let mut found: Vec<PathBuf> = Vec::new();
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '<' | '>' | '!' | '?')).trim_end_matches('.');
        if token.chars().count() < 2 || token.contains("://") {
            continue;
        }
        let candidate = if token == "~" || token.starts_with("~/") {
            let Some(home) = home else { continue };
            home.join(token.trim_start_matches('~').trim_start_matches('/'))
        } else if Path::new(token).is_absolute() {
            PathBuf::from(token)
        } else {
            root.join(token)
        };
        let Ok(path) = candidate.canonicalize() else { continue };
        if safety::is_secret_path(&path) || found.contains(&path) {
            continue;
        }
        found.push(path);
        if found.len() == MAX_PATHS {
            break;
        }
    }
    found
}

const MANIFESTS: [&str; 9] = ["Cargo.toml", "package.json", "composer.json", "pyproject.toml", "go.mod", "pom.xml", "Gemfile", "README.md", "README"];

fn read_text(path: &Path, max: usize) -> String {
    match std::fs::read_to_string(path) {
        Err(_) => "[omitido: não é um arquivo de texto]".into(),
        Ok(text) => match safety::find_secret(&text) {
            Some(kind) => format!("[omitido: o conteúdo parece ter {kind}]"),
            None => tools::cut(&text, max),
        },
    }
}

/// O resumo de um arquivo (começo do conteúdo) ou de uma pasta (árvore até 2 níveis, manifestos e README).
pub fn summarize(path: &Path) -> String {
    if safety::is_secret_path(path) {
        return format!("[Arquivo {}]\n[omitido: arquivo com possíveis segredos]", path.display());
    }
    if path.is_file() {
        return format!("[Arquivo {}]\n{}", path.display(), read_text(path, 3_000));
    }
    const MAX_ENTRIES: usize = 80;
    let mut entries = std::collections::BTreeSet::new();
    for rel in tools::walk(path, path) {
        let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        entries.insert(match parts.len() {
            1 => parts[0].clone(),
            2 => parts.join("/"),
            _ => format!("{}/{}/", parts[0], parts[1]),
        });
    }
    let total = entries.len();
    let mut out = format!("[Pasta {}]\n", path.display());
    out.push_str(&entries.into_iter().take(MAX_ENTRIES).collect::<Vec<_>>().join("\n"));
    if total > MAX_ENTRIES {
        out.push_str(&format!("\n[gemfix: mais {} entrada(s) não listadas]", total - MAX_ENTRIES));
    }
    for name in MANIFESTS {
        let file = path.join(name);
        if file.is_file() {
            out.push_str(&format!("\n\n--- {name} ---\n{}", read_text(&file, 1_500)));
        }
    }
    out
}

/// O texto a acrescentar à mensagem, ou `None` se ela não cita nenhum caminho existente.
pub fn attach(root: &Path, text: &str) -> Option<String> {
    let paths = find_paths(text, root);
    if paths.is_empty() {
        return None;
    }
    let body = paths.iter().map(|p| summarize(p)).collect::<Vec<_>>().join("\n\n");
    Some(format!("\n\n[gemfix: análise local do que você citou; não precisa ler de novo com ferramentas]\n{}", tools::cut(&body, MAX_ATTACH_CHARS)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        fs::create_dir_all(r.join("loja/src/Controller")).unwrap();
        fs::write(r.join("loja/composer.json"), "{\"name\":\"acme/loja\"}").unwrap();
        fs::write(r.join("loja/README.md"), "# Loja\nVende coisas.\n").unwrap();
        fs::write(r.join("loja/src/Controller/Auth.php"), "<?php\nclass Auth {}\n").unwrap();
        fs::write(r.join("loja/.env"), "SENHA=hunter2\n").unwrap();
        dir
    }

    #[test]
    fn find_paths_acha_pasta_arquivo_e_til() {
        let dir = project();
        let r = dir.path().canonicalize().unwrap();
        let found = find_paths_with("analise loja e veja loja/src/Controller/Auth.php, depois ~/loja.", &r, Some(&r));
        let names: Vec<String> = found.iter().map(|p| p.strip_prefix(&r).unwrap().display().to_string()).collect();
        assert_eq!(names, ["loja", "loja/src/Controller/Auth.php"]);
    }

    #[test]
    fn find_paths_ignora_url_inexistente_palavras_e_segredos() {
        let dir = project();
        let r = dir.path().canonicalize().unwrap();
        let text = "veja https://exemplo.com/loja e nada/disso.php e a palavra loja. mais loja/.env";
        let found = find_paths_with(text, &r, None);
        let names: Vec<String> = found.iter().map(|p| p.strip_prefix(&r).unwrap().display().to_string()).collect();
        assert_eq!(names, ["loja"], "{names:?}");
        assert!(find_paths_with("nada de caminho aqui, só texto.", &r, None).is_empty());
    }

    #[test]
    fn find_paths_limita_a_tres() {
        let dir = project();
        let r = dir.path().canonicalize().unwrap();
        fs::create_dir_all(r.join("a")).unwrap();
        fs::create_dir_all(r.join("b")).unwrap();
        fs::create_dir_all(r.join("c")).unwrap();
        assert_eq!(find_paths_with("a/ b/ c/ loja/", &r, None).len(), 3);
    }

    #[test]
    fn summarize_pasta_lista_arvore_e_manifestos() {
        let dir = project();
        let s = summarize(&dir.path().join("loja"));
        assert!(s.contains("src/Controller/") && s.contains("composer.json"), "{s}");
        assert!(s.contains("acme/loja") && s.contains("Vende coisas"), "{s}");
    }

    #[test]
    fn summarize_omite_segredos_e_credenciais() {
        let dir = project();
        fs::write(dir.path().join("loja/cfg.txt"), "api_key: 'abcdefghijklmnopqrstu'\n").unwrap();
        let tree = summarize(&dir.path().join("loja"));
        assert!(!tree.contains("hunter2") && !tree.contains(".env"), "{tree}");
        let file = summarize(&dir.path().join("loja/cfg.txt"));
        assert!(!file.contains("abcdefghijklmnopqrstu") && file.contains("credencial"), "{file}");
    }

    #[test]
    fn attach_respeita_o_teto_e_avisa() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path().canonicalize().unwrap();
        fs::write(r.join("grande.txt"), "linha\n".repeat(5_000)).unwrap();
        let out = attach(&r, "leia grande.txt").unwrap();
        assert!(out.chars().count() <= MAX_ATTACH_CHARS + 400, "{}", out.chars().count());
        assert!(out.contains("[gemfix: cortado"), "{out}");
    }

    #[test]
    fn attach_none_sem_caminho() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(attach(dir.path(), "oi, tudo bem?"), None);
    }
}
