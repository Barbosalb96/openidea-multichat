//! Linha de comando do gemfix.
//!
//! Sem subcomando abre a sessão interativa (`chat`), parecida com a do Claude
//! Code: você digita pedidos ou comandos `/`, e o agente corrige, mostra o diff
//! e verifica.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "gemfix",
    version,
    about = "Corrige erros do cargo check usando o Gemini web. A análise é local; só o problema mínimo vai à IA.",
    after_help = "Sem subcomando, abre a sessão interativa (digite /help lá dentro)."
)]
pub struct Cli {
    /// Projeto Rust (padrão: a pasta atual).
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    pub project: Option<PathBuf>,

    /// Só mostra o diff; não grava nada.
    #[arg(long, global = true, conflicts_with = "yes")]
    pub dry_run: bool,

    /// Aplica sem perguntar (só em arquivos .rs do projeto).
    #[arg(short, long, global = true)]
    pub yes: bool,

    /// Tentativas por erro.
    #[arg(long, global = true, value_name = "N")]
    pub max_attempts: Option<usize>,

    /// Limite de linhas de contexto enviadas por pedido.
    #[arg(long, global = true, value_name = "N")]
    pub max_context_lines: Option<usize>,

    /// Porta do WebSocket da extensão em 127.0.0.1 (padrão: a do arquivo de configuração).
    #[arg(long, global = true, value_name = "PORTA")]
    pub port: Option<u16>,

    /// Porta do servidor compatível com a OpenAI (padrão: a do arquivo de configuração).
    #[arg(long, global = true, value_name = "PORTA")]
    pub api_port: Option<u16>,

    /// Usa o Gemini simulado de demonstração (devolve o trecho sem mudanças).
    #[arg(long, global = true)]
    pub mock: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Corrige os erros do projeto. Com ARQUIVO[:LINHA], só os dessa parte.
    Fix {
        #[arg(value_name = "ARQUIVO[:LINHA]")]
        target: Option<String>,
    },
    /// Observa os arquivos e corrige a cada alteração (Ctrl-C para sair).
    Watch,
    /// Faz uma pergunta avulsa ao Gemini e mostra a resposta.
    Ask {
        #[arg(required = true, value_name = "TEXTO")]
        text: Vec<String>,
    },
    /// Mostra a configuração e se a porta está em uso.
    Status {
        /// Imprime o token de sessão (para configurar a extensão).
        #[arg(long)]
        token: bool,
    },
    /// Servidor compatível com a OpenAI (`/v1/chat/completions`) para usar o Gemini do site em outras ferramentas.
    Serve,
    /// Abre o opencode já configurado para usar o Gemini do site (sobe o servidor sozinho; não altera seus arquivos).
    Opencode {
        /// Argumentos repassados ao opencode (por exemplo: `gemfix opencode run "oi"`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Abre o Claude Code usando o Gemini do site no lugar do Claude (sobe o servidor sozinho; não altera seus arquivos).
    Claude {
        /// Argumentos repassados ao `claude` (por exemplo: `gemfix claude -p "oi"`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Imprime a configuração do opencode para o Gemini do site (para colar no `opencode.jsonc`, se você usa o app Desktop).
    OpencodeConfig {
        /// No formato do opencode 1.x (padrão: o 2.x).
        #[arg(long)]
        v1: bool,
    },
    /// Imprime só o token de sessão (para colar no popup da extensão: `gemfix token | pbcopy`).
    Token,
    /// Sessão interativa (é o padrão).
    Chat,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("gemfix").chain(args.iter().copied()))
    }

    #[test]
    fn no_subcommand_means_chat() {
        assert!(parse(&[]).unwrap().command.is_none());
    }

    #[test]
    fn flags_work_before_and_after_the_subcommand() {
        let a = parse(&["--dry-run", "--max-attempts", "5", "fix", "src/a.rs:12"]).unwrap();
        let b = parse(&["fix", "src/a.rs:12", "--dry-run", "--max-attempts", "5"]).unwrap();
        for cli in [a, b] {
            assert!(cli.dry_run);
            assert_eq!(cli.max_attempts, Some(5));
            assert!(matches!(cli.command, Some(Command::Fix { target: Some(t) }) if t == "src/a.rs:12"));
        }
    }

    #[test]
    fn dry_run_and_yes_conflict_and_ask_needs_text() {
        assert!(parse(&["--dry-run", "--yes"]).is_err());
        assert!(parse(&["ask"]).is_err());
        let cli = parse(&["ask", "o", "que", "é", "borrow?"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Ask { text }) if text.join(" ") == "o que é borrow?"));
        assert!(matches!(parse(&["status", "--token"]).unwrap().command, Some(Command::Status { token: true })));
        assert!(matches!(parse(&["token"]).unwrap().command, Some(Command::Token)));
        assert!(matches!(parse(&["serve", "--api-port", "9"]).unwrap().command, Some(Command::Serve)));
        assert!(matches!(parse(&["opencode-config", "--v1"]).unwrap().command, Some(Command::OpencodeConfig { v1: true })));
        let cc = parse(&["claude", "-p", "oi"]).unwrap();
        assert!(matches!(cc.command, Some(Command::Claude { args }) if args == ["-p", "oi"]));
        let oc = parse(&["opencode", "run", "-m", "x", "oi"]).unwrap();
        assert!(matches!(oc.command, Some(Command::Opencode { args }) if args == ["run", "-m", "x", "oi"]));
    }
}
