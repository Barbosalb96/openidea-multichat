//! Regras de segurança do agente.
//!
//! - Escrita só dentro da raiz do projeto: caminho relativo, sem `..`, e o
//!   caminho canônico (com symlinks resolvidos) precisa continuar na raiz.
//! - Comandos só da allowlist, com `Command` e argumentos separados, sem shell.
//!   Nada que venha da resposta da IA é executado.
//! - Arquivos e textos com segredos nunca vão à IA nem são alterados.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Os únicos comandos que o agente executa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedCommand {
    Check { all_targets: bool },
    Clippy { all_targets: bool },
    Test,
    FmtCheck,
}

impl AllowedCommand {
    /// Argumentos do `cargo`, fixos.
    pub fn args(self) -> Vec<&'static str> {
        let mut args = match self {
            Self::Check { .. } => vec!["check", "--message-format=json"],
            Self::Clippy { .. } => vec!["clippy", "--message-format=json"],
            Self::Test => vec!["test"],
            Self::FmtCheck => vec!["fmt", "--check"],
        };
        if let Self::Check { all_targets: true } | Self::Clippy { all_targets: true } = self {
            args.push("--all-targets");
        }
        args
    }

    /// `cargo <args>` em `root`, pronto para `.output()`.
    pub fn command(self, root: &Path) -> Command {
        let mut cmd = Command::new("cargo");
        cmd.args(self.args()).current_dir(root).env("CARGO_TERM_COLOR", "never");
        cmd
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafetyError {
    /// Caminho absoluto, com `..`, vazio ou fora da raiz.
    OutsideRoot(String),
    /// Arquivo que pode ter segredos.
    SecretFile(String),
    /// O agente só altera `.rs`.
    NotRust(String),
    /// Não existe ou não dá para resolver.
    NotFound(String),
}

impl fmt::Display for SafetyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutsideRoot(p) => write!(f, "caminho fora do projeto: {p}"),
            Self::SecretFile(p) => write!(f, "arquivo com possíveis segredos: {p}"),
            Self::NotRust(p) => write!(f, "só arquivos .rs podem ser alterados: {p}"),
            Self::NotFound(p) => write!(f, "arquivo não encontrado: {p}"),
        }
    }
}

impl std::error::Error for SafetyError {}

/// Caminho relativo normalizado (`./a\b.rs` → `a/b.rs`). Recusa absolutos,
/// `..`, `~` e vazios.
pub fn clean_relative(raw: &str) -> Result<PathBuf, SafetyError> {
    let unified = raw.trim().replace('\\', "/");
    let bad = || SafetyError::OutsideRoot(raw.to_string());
    if unified.is_empty() || unified.starts_with('~') || unified.contains(':') {
        return Err(bad());
    }
    let mut out = PathBuf::new();
    for comp in Path::new(&unified).components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            _ => return Err(bad()),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(bad());
    }
    Ok(out)
}

/// Resolve `rel` dentro de `root` para um `.rs` existente que pode ser
/// alterado. Symlinks são seguidos e o destino precisa estar na raiz.
pub fn resolve_writable(root: &Path, rel: &Path) -> Result<PathBuf, SafetyError> {
    let shown = rel.display().to_string();
    let rel = clean_relative(&shown)?;
    if is_secret_path(&rel) {
        return Err(SafetyError::SecretFile(shown));
    }
    if rel.extension().is_none_or(|e| e != "rs") {
        return Err(SafetyError::NotRust(shown));
    }
    let root = root.canonicalize().map_err(|_| SafetyError::NotFound(root.display().to_string()))?;
    let abs = root
        .join(&rel)
        .canonicalize()
        .map_err(|_| SafetyError::NotFound(shown.clone()))?;
    if !abs.starts_with(&root) {
        return Err(SafetyError::OutsideRoot(shown));
    }
    if abs.extension().is_none_or(|e| e != "rs") {
        return Err(SafetyError::NotRust(shown));
    }
    Ok(abs)
}

/// Nomes de arquivo que nunca vão à IA nem são alterados.
pub fn is_secret_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let name = name.to_ascii_lowercase();
    if name == ".env" {
        return true;
    }
    if let Some(rest) = name.strip_prefix(".env.") {
        return !matches!(rest, "example" | "sample" | "dist" | "template");
    }
    let ext = Path::new(&name).extension().and_then(|e| e.to_str()).unwrap_or("");
    matches!(ext, "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "asc" | "gpg")
        || matches!(
            name.as_str(),
            "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519" | ".npmrc" | ".netrc" | ".pypirc" | ".git-credentials"
        )
        || name.starts_with("secrets.")
        || name.starts_with("credentials")
        || (name.starts_with("service-account") && ext == "json")
}

/// Se `text` parece conter um segredo, devolve o tipo. Verificado antes de
/// qualquer envio ao Gemini.
pub fn find_secret(text: &str) -> Option<&'static str> {
    let token = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let upper = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit();

    if text.contains("PRIVATE KEY-----") {
        return Some("chave privada");
    }
    // prefixo, tamanho mínimo do resto, quais caracteres o resto aceita, nome do segredo
    type Check<'a> = (&'a str, usize, &'a dyn Fn(char) -> bool, &'static str);
    let checks: [Check; 9] = [
        ("AKIA", 16, &upper, "chave AWS"),
        ("ghp_", 30, &token, "token GitHub"),
        ("gho_", 30, &token, "token GitHub"),
        ("ghs_", 30, &token, "token GitHub"),
        ("github_pat_", 30, &token, "token GitHub"),
        ("sk-", 32, &token, "chave de API"),
        ("AIza", 35, &token, "chave Google"),
        ("xoxb-", 20, &token, "token Slack"),
        ("xoxp-", 20, &token, "token Slack"),
    ];
    for (prefix, min, allowed, kind) in checks {
        for (pos, _) in text.match_indices(prefix) {
            let before_ok = text[..pos].chars().last().is_none_or(|c| !token(c));
            let run = text[pos + prefix.len()..].chars().take_while(|c| allowed(*c)).count();
            if before_ok && run >= min {
                return Some(kind);
            }
        }
    }
    // `password = "..."`, `api_key: "..."` com valor longo e sem espaços.
    let lower = text.to_ascii_lowercase();
    for key in ["password", "passwd", "secret", "api_key", "apikey", "access_token", "auth_token"] {
        for (pos, _) in lower.match_indices(key) {
            let rest = lower[pos + key.len()..].trim_start_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace());
            let Some(rest) = rest.strip_prefix(['=', ':']) else { continue };
            let rest = rest.trim_start();
            let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
            let value: String = rest[1..].chars().take_while(|c| *c != quote).collect();
            if value.len() >= 16 && !value.contains(char::is_whitespace) {
                return Some("credencial em texto");
            }
        }
    }
    None
}

/// Troca por um aviso cada linha de `text` que parece ter um segredo (e blocos inteiros de chave privada), em vez de
/// recusar o pedido todo: a conversa reenviada a cada mensagem carregaria o mesmo trecho para sempre. Devolve o texto e
/// o tipo de cada trecho removido.
pub fn redact_secrets(text: &str) -> (String, Vec<&'static str>) {
    let mut out = String::with_capacity(text.len());
    let mut kinds = Vec::new();
    let mut in_key = false;
    for line in text.split_inclusive('\n') {
        let newline = if line.ends_with('\n') { "\n" } else { "" };
        if in_key {
            in_key = !(line.contains("END") && line.contains("PRIVATE KEY-----"));
            continue;
        }
        if line.contains("BEGIN") && line.contains("PRIVATE KEY-----") {
            in_key = !line.contains("END");
            kinds.push("chave privada");
            out.push_str(&format!("[gemfix: bloco removido, era uma chave privada]{newline}"));
        } else if let Some(kind) = find_secret(line) {
            kinds.push(kind);
            out.push_str(&format!("[gemfix: linha removida, parecia ter {kind}]{newline}"));
        } else {
            out.push_str(line);
        }
    }
    (out, kinds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn redact_replaces_only_the_suspicious_lines() {
        let text = "DB_HOST=db\nDB_PASSWORD: 'abcdefghijklmnopqrstu'\nfim\n";
        let (out, kinds) = redact_secrets(text);
        assert_eq!(kinds, ["credencial em texto"]);
        assert!(out.starts_with("DB_HOST=db\n") && out.ends_with("fim\n"), "{out}");
        assert!(!out.contains("abcdefghijklmnopqrstu") && out.contains("[gemfix: linha removida"), "{out}");
        assert_eq!(find_secret(&out), None);
    }

    #[test]
    fn redact_drops_a_whole_private_key_block() {
        let text = "antes\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\nsegredo\n-----END RSA PRIVATE KEY-----\ndepois";
        let (out, kinds) = redact_secrets(text);
        assert_eq!(kinds, ["chave privada"]);
        assert!(!out.contains("MIIEow") && !out.contains("segredo") && out.starts_with("antes\n") && out.ends_with("depois"), "{out}");
        assert_eq!(find_secret(&out), None);
    }

    #[test]
    fn redact_leaves_clean_text_untouched() {
        let text = "linha 1\nlinha 2 sem nada\n";
        assert_eq!(redact_secrets(text), (text.to_string(), vec![]));
    }

    #[test]
    fn commands_are_fixed() {
        assert_eq!(AllowedCommand::Check { all_targets: false }.args(), ["check", "--message-format=json"]);
        assert_eq!(
            AllowedCommand::Clippy { all_targets: true }.args(),
            ["clippy", "--message-format=json", "--all-targets"]
        );
        assert_eq!(AllowedCommand::FmtCheck.args(), ["fmt", "--check"]);
        let cmd = AllowedCommand::Test.command(Path::new("/tmp"));
        assert_eq!(cmd.get_program(), "cargo");
    }

    #[test]
    fn clean_relative_rejects_escapes() {
        assert_eq!(clean_relative("./src\\a.rs").unwrap(), Path::new("src/a.rs"));
        for bad in ["", "/etc/passwd", "../x.rs", "src/../../x.rs", "~/x.rs", "C:\\x.rs", "."] {
            assert!(clean_relative(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn resolve_writable_checks_root_symlinks_secrets_and_extension() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), "").unwrap();
        fs::write(root.join("Cargo.toml"), "").unwrap();
        fs::write(outside.path().join("b.rs"), "").unwrap();

        let ok = resolve_writable(root, Path::new("src/a.rs")).unwrap();
        assert!(ok.ends_with("src/a.rs"));
        assert!(matches!(resolve_writable(root, Path::new("Cargo.toml")), Err(SafetyError::NotRust(_))));
        assert!(matches!(resolve_writable(root, Path::new("src/nao.rs")), Err(SafetyError::NotFound(_))));
        assert!(matches!(resolve_writable(root, Path::new("../b.rs")), Err(SafetyError::OutsideRoot(_))));
        assert!(matches!(resolve_writable(root, Path::new("secrets.rs")), Err(SafetyError::SecretFile(_))));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path().join("b.rs"), root.join("src/link.rs")).unwrap();
            assert!(matches!(
                resolve_writable(root, Path::new("src/link.rs")),
                Err(SafetyError::OutsideRoot(_))
            ));
        }
    }

    #[test]
    fn secret_paths() {
        for p in [".env", "app/.env.local", "id_rsa", "cert.pem", "secrets.toml", "credentials.json", "service-account-x.json"] {
            assert!(is_secret_path(Path::new(p)), "{p}");
        }
        for p in [".env.example", "src/main.rs", "environment.rs", "keys.rs"] {
            assert!(!is_secret_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn secret_text() {
        assert_eq!(find_secret("-----BEGIN RSA PRIVATE KEY-----"), Some("chave privada"));
        assert_eq!(find_secret("let k = \"AKIAABCDEFGHIJKLMNOP\";"), Some("chave AWS"));
        assert_eq!(find_secret(&format!("token: ghp_{}", "a".repeat(36))), Some("token GitHub"));
        assert_eq!(find_secret(&format!("sk-{}", "x".repeat(40))), Some("chave de API"));
        assert_eq!(find_secret("const PASSWORD: &str = \"s3nh4-super-longa-1\";"), None, "tipo entre nome e valor");
        assert_eq!(find_secret("password = \"s3nh4-super-longa-1\""), Some("credencial em texto"));
        assert_eq!(find_secret("api_key: 'abcdefghijklmnopqrstu'"), Some("credencial em texto"));

        assert_eq!(find_secret("fn task-runner() {} let desk-top = 1;"), None);
        assert_eq!(find_secret("password = \"curta\""), None);
        assert_eq!(find_secret("let secret = \"isto tem espaços e é longo\";"), None);
        assert_eq!(find_secret("ask-me-anything-please-and-thanks-now"), None, "sk- no meio de palavra");
    }
}
