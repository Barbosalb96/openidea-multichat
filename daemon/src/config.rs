//! Configuração do gemfix: um JSON em `~/.config/gemfix/config.json`.
//!
//! Criado na primeira execução, com um token de sessão novo (permissão 0600).
//! A extensão e o plugin usam esse mesmo token para falar com o daemon.
//! As flags da linha de comando passam por cima do arquivo.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::apply::ApprovalMode;
use crate::bridge::session_token;

pub const DEFAULT_PORT: u16 = 47832;
pub const DEFAULT_API_PORT: u16 = 47834;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Porta do WebSocket da extensão.
    pub port: u16,
    /// Porta do servidor compatível com a OpenAI (`gemfix serve` e `gemfix opencode`).
    pub api_port: u16,
    pub token: String,
    /// `dry-run`, `confirm` ou `auto`.
    pub mode: ApprovalMode,
    pub max_attempts: usize,
    pub max_context_lines: usize,
    /// Pastas que o modo `auto` pode alterar sem perguntar.
    pub auto_allow: Vec<PathBuf>,
    /// Quanto esperar o Gemini terminar uma resposta.
    pub ask_timeout_s: u64,
    /// O mesmo, no servidor da API (`gemfix claude`, `opencode`, `serve`): os pedidos levam o prompt de sistema e as
    /// ferramentas do cliente, e o Gemini demora bem mais. Fica abaixo dos 10 min que o Claude Code espera.
    pub api_timeout_s: u64,
    /// Usar `cargo clippy` em vez de `cargo check`.
    pub clippy: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            api_port: DEFAULT_API_PORT,
            token: String::new(),
            mode: ApprovalMode::Confirm,
            max_attempts: 3,
            max_context_lines: 120,
            auto_allow: vec![PathBuf::from("src")],
            ask_timeout_s: 120,
            api_timeout_s: 480,
            clippy: false,
        }
    }
}

/// `$GEMFIX_CONFIG`, ou `$XDG_CONFIG_HOME/gemfix/config.json`, ou `~/.config/gemfix/config.json`.
pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("GEMFIX_CONFIG") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("gemfix").join("config.json")
}

/// Lê o arquivo; se não existe, cria com os padrões e um token novo. Um token
/// ausente ou curto é refeito e o arquivo é regravado.
pub fn load_or_create(path: &Path) -> Result<Config> {
    let mut cfg = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str::<Config>(&text).with_context(|| format!("{} não é um JSON de configuração válido", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e).with_context(|| format!("lendo {}", path.display())),
    };
    if cfg.token.len() < 16 {
        cfg.token = session_token();
        save(path, &cfg)?;
    }
    Ok(cfg)
}

pub fn save(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("criando {}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(cfg)? + "\n";
    let tmp = path.with_extension("json.tmp");
    write_private(&tmp, &text).with_context(|| format!("gravando {}", tmp.display()))?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(unix)]
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(text.as_bytes())
}

#[cfg(not(unix))]
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    std::fs::write(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_creates_the_file_with_a_token_and_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.json");
        let cfg = load_or_create(&path).unwrap();
        assert_eq!(cfg.token.len(), 32);
        assert_eq!((cfg.port, cfg.mode, cfg.max_attempts), (DEFAULT_PORT, ApprovalMode::Confirm, 3));
        assert_eq!(load_or_create(&path).unwrap(), cfg, "o token é o mesmo na segunda execução");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn partial_files_use_defaults_and_modes_are_kebab_case() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, r#"{"mode":"dry-run","max_attempts":5,"token":"0123456789abcdef0123"}"#).unwrap();
        let cfg = load_or_create(&path).unwrap();
        assert_eq!((cfg.mode, cfg.max_attempts, cfg.port, cfg.max_context_lines), (ApprovalMode::DryRun, 5, DEFAULT_PORT, 120));
        assert_eq!(cfg.token, "0123456789abcdef0123");
    }

    #[test]
    fn broken_file_is_an_error_not_silently_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, "{ não é json").unwrap();
        assert!(load_or_create(&path).unwrap_err().to_string().contains("JSON de configuração"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ não é json");
    }
}
