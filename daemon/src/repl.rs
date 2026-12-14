//! A sessão interativa e os comandos de uma execução (`fix`, `ask`, `watch`).

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use anyhow::Result;
use rustyline::error::ReadlineError;

use crate::agent::{self, Options, Report, Session, Target};
use crate::apply::ApprovalMode;
use crate::bridge::Bridge;
use crate::diagnose;
use crate::ui::{QuietUi, TermUi};
use crate::watch;

pub struct App {
    pub opts: Options,
    pub bridge: Bridge,
    pub session: Session,
    pub ui: TermUi,
    pub config_path: PathBuf,
}

const HELP: &str = "\
Comandos:
  /fix [arquivo[:linha]]   corrige os erros (do projeto, de um arquivo ou de um trecho)
  /check                   lista os erros do cargo check, sem enviar nada
  /undo                    desfaz a última alteração (arquivos do /fix ou do agente)
  /mode [dry-run|confirm|auto]   mostra ou muda o modo de aprovação
  /status                  conexão, modo, projeto e tokens da sessão
  /help                    esta ajuda
  /quit                    sai (ou Ctrl-D)

Qualquer outro texto vai ao agente: o Gemini lê o projeto, cria e edita arquivos e roda
comandos com as ferramentas (read, glob, grep, write, edit, bash). Você aprova cada
alteração; bash sempre pergunta. /undo desfaz arquivos, mas não comandos já executados.
Ctrl-C interrompe um /fix entre uma etapa e outra, sem deixar nada pela metade.";

impl App {
    pub async fn fix(&mut self, target: Option<Target>) -> Result<Report> {
        let mut opts = self.opts.clone();
        opts.target = target;
        agent::run(&opts, &self.bridge, &mut self.session, &mut self.ui).await
    }

    /// Um pedido ao agente: o Gemini lê, cria, edita e roda comandos com as ferramentas, com a sua aprovação.
    pub async fn agent(&mut self, text: &str) -> Result<String, crate::bridge::BridgeError> {
        crate::agent_loop::run_agent(&self.opts, &self.bridge, &mut self.session, &mut self.ui, text).await
    }

    /// Pergunta avulsa: devolve só a resposta.
    pub async fn ask(&mut self, text: &str) -> Result<String> {
        agent::ask_free(&self.bridge, &mut self.session, &mut QuietUi, text, self.opts.ask_timeout).await.map_err(Into::into)
    }

    pub async fn watch(&mut self) -> Result<()> {
        self.ui.step(&format!("Observando {}", self.opts.root.display()));
        self.ui.info("Cada alteração nos .rs roda o cargo check e, se houver erro, o agente. Ctrl-C para sair.");
        let cancel = self.session.cancel.clone();
        // Corrige o que já estiver quebrado ao começar.
        self.fix(None).await?;
        if cancel.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut last = watch::fingerprint(&self.opts.root);
        loop {
            let stop = {
                let cancel = cancel.clone();
                async move {
                    while !cancel.load(Ordering::SeqCst) {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            };
            let Some(_) = watch::wait_for_change(&self.opts.root, last, std::time::Duration::from_millis(700), stop).await else {
                self.ui.info("\nSaindo.");
                return Ok(());
            };
            println!();
            self.ui.step("Alteração detectada");
            self.fix(None).await?;
            if cancel.load(Ordering::SeqCst) {
                return Ok(());
            }
            // O que o próprio agente gravou não dispara outra rodada.
            last = watch::fingerprint(&self.opts.root);
        }
    }

    fn status(&self) {
        let u = &self.ui;
        let connected = if self.bridge.is_connected() { u.green("conectada") } else { u.yellow("aguardando conexão") };
        let kind = if self.opts.root.join("Cargo.toml").is_file() { "Rust: /fix e /check disponíveis" } else { "sem Cargo.toml: /fix e /check indisponíveis" };
        u.detail(&format!("projeto:   {} ({kind})", self.opts.root.display()));
        u.detail(&format!("modo:      {}", mode_name(self.opts.mode)));
        u.detail(&format!("extensão:  {connected} (ws://{})", self.bridge.local_addr()));
        let hint = self.bridge.connection_hint();
        if !hint.is_empty() {
            u.detail(&format!("           {}", u.dim(&hint)));
        }
        u.detail(&format!("tentativas por erro: {}, contexto: {} linhas", self.opts.max_attempts, self.opts.slice.max_context_lines));
        u.detail(&format!("tokens na sessão: ~{} enviados, ~{} recebidos", self.session.tokens_sent, self.session.tokens_received));
        u.detail(&format!("alterações que dá para desfazer (arquivos): {}", self.session.undo_order.len()));
        u.detail(&format!("configuração: {}", self.config_path.display()));
    }

    fn undo(&mut self) {
        let files = self.session.undo_order.last() == Some(&agent::UndoKind::Files);
        match self.session.undo_last() {
            None => self.ui.detail("nada para desfazer"),
            Some(Ok(())) => {
                self.ui.detail(&format!("{} alteração desfeita", self.ui.green("✔")));
                if files {
                    self.ui.detail(&self.ui.dim("comandos que o agente rodou não são desfeitos"));
                }
            }
            Some(Err(e)) => self.ui.error(&format!("{e:#}")),
        }
    }

    fn check(&mut self) -> Result<()> {
        agent::require_rust_project(&self.opts.root)?;
        self.ui.step("Rodando cargo check…");
        let diags = tokio::task::block_in_place(|| diagnose::run_check(&self.opts.root, self.opts.check))?;
        if diags.is_empty() {
            self.ui.detail("nenhum erro");
        }
        for d in &diags {
            self.ui.detail(&format!("{} {}:{}:{}", d.headline(), d.file.display(), d.line, d.column));
        }
        Ok(())
    }

    fn set_mode(&mut self, arg: &str) {
        let mode = match arg {
            "" => return self.ui.detail(&format!("modo: {}", mode_name(self.opts.mode))),
            "dry-run" => ApprovalMode::DryRun,
            "confirm" => ApprovalMode::Confirm,
            "auto" => ApprovalMode::Auto,
            _ => return self.ui.error("use /mode dry-run, confirm ou auto"),
        };
        self.opts.mode = mode;
        self.session.approve_all = false;
        let extra = if mode == ApprovalMode::Auto { format!(" (aplica sozinho só em: {}; fora disso, pergunta)", self.opts.auto_allow.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")) } else { String::new() };
        self.ui.detail(&format!("modo: {}{extra}", mode_name(mode)));
    }

    /// Sessão interativa. Devolve quando o usuário sai.
    pub async fn chat(&mut self) -> Result<()> {
        let u = &self.ui;
        println!("{} {}", u.bold("gemfix"), u.dim(env!("CARGO_PKG_VERSION")));
        u.info("Corrige os erros do cargo check com o Gemini, gastando o mínimo de tokens.");
        self.status();
        u.info("Digite /help para ver os comandos, ou escreva uma pergunta.\n");

        let mut rl = rustyline::DefaultEditor::new()?;
        let history = self.config_path.with_file_name("history");
        let _ = rl.load_history(&history);
        loop {
            let line = tokio::task::block_in_place(|| rl.readline("› "));
            let line = match line {
                Ok(l) => l,
                Err(ReadlineError::Interrupted) => {
                    self.ui.info("(Ctrl-D ou /quit para sair)");
                    continue;
                }
                Err(_) => break,
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let _ = rl.add_history_entry(line);
            if !self.dispatch(line).await {
                break;
            }
            println!();
        }
        let _ = rl.save_history(&history);
        Ok(())
    }

    /// `false` para sair.
    async fn dispatch(&mut self, line: &str) -> bool {
        let Some(command) = line.strip_prefix('/') else {
            self.ui.step("Enviando ao Gemini");
            match self.agent(line).await {
                Ok(answer) => println!("\n{answer}"),
                Err(e) => self.ui.error(&e.to_string()),
            }
            return true;
        };
        let (name, arg) = command.split_once(char::is_whitespace).map_or((command, ""), |(n, a)| (n, a.trim()));
        let result: Result<()> = match name {
            "quit" | "exit" | "q" => return false,
            "help" | "?" => {
                println!("{HELP}");
                Ok(())
            }
            "fix" => self.fix((!arg.is_empty()).then(|| Target::parse(arg))).await.map(|_| ()),
            "check" => self.check(),
            "undo" => {
                self.undo();
                Ok(())
            }
            "mode" => {
                self.set_mode(arg);
                Ok(())
            }
            "status" => {
                self.status();
                Ok(())
            }
            other => {
                self.ui.error(&format!("comando desconhecido: /{other} (veja /help)"));
                Ok(())
            }
        };
        if let Err(e) = result {
            self.ui.error(&format!("{e:#}"));
        }
        true
    }
}

pub fn mode_name(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::DryRun => "dry-run (só mostra o diff)",
        ApprovalMode::Confirm => "confirm (pergunta antes de aplicar)",
        ApprovalMode::Auto => "auto (aplica sozinho na allowlist)",
    }
}
