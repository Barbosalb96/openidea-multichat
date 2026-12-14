//! O ciclo fechado do agente: diagnose → slice → prompt → bridge → response →
//! apply → verify, repetido até acabar os erros, a paciência (tentativas) ou o
//! que dá para fazer sem você.
//!
//! O agente não imprime nada: manda [`Event`]s a uma [`Ui`] (terminal, plugin,
//! testes), que também decide a confirmação no modo `confirm`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use crate::apply::{decide, ApprovalMode, Backup, ChangeSet, Decision};
use crate::bridge::{Answer, Bridge, BridgeError};
use crate::diagnose::{CheckOptions, Diagnostic};
use crate::prompt::{build_followup, build_next, build_prompt, estimate_tokens, group_by_item, PromptCache, SentContext, Task};
use crate::response::{parse_response, Response};
use crate::safety;
use crate::slice::{slice_source, SignatureIndex, SliceOptions};
use crate::verify::{apply_and_verify, Attempts, CargoChecker, Checker, Verdict};
use crate::apply;

/// Teto de voltas do ciclo, por garantia.
const MAX_ROUNDS: usize = 100;

/// `arquivo` ou `arquivo:linha`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub file: PathBuf,
    pub line: Option<usize>,
}

impl Target {
    pub fn parse(text: &str) -> Target {
        if let Some((file, line)) = text.rsplit_once(':') {
            if let Ok(line) = line.parse::<usize>() {
                return Target { file: PathBuf::from(file), line: Some(line) };
            }
        }
        Target { file: PathBuf::from(text), line: None }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub root: PathBuf,
    pub mode: ApprovalMode,
    /// Responde "sim" sozinho às confirmações do modo `confirm`.
    pub yes: bool,
    pub max_attempts: usize,
    pub slice: SliceOptions,
    pub auto_allow: Vec<PathBuf>,
    pub ask_timeout: Duration,
    pub check: CheckOptions,
    pub target: Option<Target>,
}

impl Options {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            mode: ApprovalMode::Confirm,
            yes: false,
            max_attempts: 3,
            slice: SliceOptions::default(),
            auto_allow: vec![PathBuf::from("src")],
            ask_timeout: Duration::from_secs(120),
            check: CheckOptions::default(),
            target: None,
        }
    }
}

/// O que dura entre um pedido e o seguinte numa sessão.
pub struct Session {
    pub sent: SentContext,
    pub cache: PromptCache,
    /// O Gemini já recebeu o formato da resposta nesta sessão.
    pub primed: bool,
    /// O usuário respondeu "todas" a uma confirmação.
    pub approve_all: bool,
    /// O Gemini já recebeu o texto que ensina as ferramentas nesta sessão.
    pub tools_primed: bool,
    pub tokens_sent: usize,
    pub tokens_received: usize,
    /// Alterações mantidas, da mais antiga à mais nova (para `/undo`).
    pub backups: Vec<Backup>,
    /// Arquivos criados ou editados pelas ferramentas do agente, do mais antigo ao mais novo.
    pub file_undo: Vec<crate::tools::FileUndo>,
    /// Qual das duas pilhas (`backups` ou `file_undo`) recebeu a alteração mais recente.
    pub undo_order: Vec<UndoKind>,
    /// Ctrl-C: o ciclo para entre uma etapa e outra, nunca no meio de gravar e verificar.
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoKind {
    /// Uma correção do `/fix` (`Session.backups`).
    Fix,
    /// Um arquivo das ferramentas (`Session.file_undo`).
    Files,
}

impl Session {
    pub fn push_file_undo(&mut self, undo: crate::tools::FileUndo) {
        self.file_undo.push(undo);
        self.undo_order.push(UndoKind::Files);
    }

    /// Desfaz a alteração mais recente, de onde ela veio. `None`: nada a desfazer. Se falhar, ela continua na fila.
    pub fn undo_last(&mut self) -> Option<Result<()>> {
        let kind = *self.undo_order.last()?;
        let result = match kind {
            UndoKind::Fix => self.backups.last().map(|b| b.restore()),
            UndoKind::Files => self.file_undo.last().map(|u| u.restore()),
        };
        let Some(result) = result else {
            self.undo_order.pop(); // fila e pilha fora de sincronia: descarta a marca
            return self.undo_last();
        };
        if result.is_ok() {
            self.undo_order.pop();
            match kind {
                UndoKind::Fix => drop(self.backups.pop()),
                UndoKind::Files => drop(self.file_undo.pop()),
            }
        }
        Some(result)
    }
}

impl Default for Session {
    fn default() -> Self {
        Self {
            sent: SentContext::default(),
            cache: PromptCache::default(),
            primed: false,
            approve_all: false,
            tools_primed: false,
            tokens_sent: 0,
            tokens_received: 0,
            backups: Vec::new(),
            file_undo: Vec::new(),
            undo_order: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub initial: usize,
    pub remaining: usize,
    pub applied: usize,
    pub reverted: usize,
    /// (item, motivo) do que ficou sem correção.
    pub skipped: Vec<(String, String)>,
    pub tokens_sent: usize,
    pub tokens_received: usize,
    /// Por que o ciclo parou antes da hora (extensão ausente, Ctrl-C...).
    pub aborted: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    Yes,
    No,
    /// Sim, e não pergunte mais nesta sessão.
    All,
}

pub enum Event<'a> {
    Checking,
    Found { errors: usize },
    WaitingExtension { port_hint: &'a str },
    Working { item: &'a str, file: &'a Path, errors: &'a [Diagnostic], attempt: usize, max: usize },
    Sending { tokens: usize, cached: bool },
    Received { tokens: usize },
    Needs { text: &'a str },
    Proposed { diff: &'a str },
    NoChange,
    Rejected { reason: &'a str },
    Verdict { verdict: Verdict, before: usize, after: usize, reverted: bool, backup: &'a Path },
    Skipped { item: &'a str, reason: &'a str },
    /// O agente vai usar uma ferramenta.
    Tool { name: &'a str, summary: &'a str },
    Done(&'a Report),
}

/// Um pedido de aprovação de uma ferramenta: `detail` é o diff ou o comando.
pub struct Approval<'a> {
    pub title: &'a str,
    pub detail: &'a str,
}

pub trait Ui {
    fn event(&mut self, event: Event<'_>);
    fn confirm(&mut self, changes: &ChangeSet) -> Confirm;
    /// Pergunta se o agente pode rodar uma ferramenta. Quem não tem como perguntar recusa.
    fn approve(&mut self, _approval: &Approval<'_>) -> bool {
        false
    }
}

type ErrKey = (PathBuf, Option<String>, String);

fn key(d: &Diagnostic) -> ErrKey {
    (d.file.clone(), d.code.clone(), d.message.clone())
}

fn blocking<T>(f: impl FnOnce() -> T) -> T {
    tokio::task::block_in_place(f)
}

pub(crate) enum Asked {
    Answer(Answer),
    Failed(BridgeError),
    Cancelled,
}

pub(crate) async fn ask_cancellable(bridge: &Bridge, prompt: &str, timeout: Duration, cancel: &AtomicBool) -> Asked {
    let wait_cancel = async {
        while !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::select! {
        result = bridge.ask(prompt, timeout) => match result {
            Ok(answer) => Asked::Answer(answer),
            Err(e) => Asked::Failed(e),
        },
        () = wait_cancel => Asked::Cancelled,
    }
}

/// Um pedido avulso ao Gemini, sem recorte nem aplicação.
pub async fn ask_free(bridge: &Bridge, session: &mut Session, ui: &mut dyn Ui, text: &str, timeout: Duration) -> Result<String, BridgeError> {
    session.cancel.store(false, Ordering::SeqCst);
    let tokens = estimate_tokens(text);
    if !bridge.is_connected() {
        ui.event(Event::WaitingExtension { port_hint: &bridge.connection_hint() });
    }
    ui.event(Event::Sending { tokens, cached: false });
    match ask_cancellable(bridge, text, timeout, &session.cancel).await {
        Asked::Answer(a) => {
            session.tokens_sent += tokens;
            let received = estimate_tokens(&a.text);
            session.tokens_received += received;
            ui.event(Event::Received { tokens: received });
            Ok(a.text)
        }
        Asked::Failed(e) => Err(e),
        Asked::Cancelled => Err(BridgeError::Disconnected),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    let clean = |p: &Path| safety::clean_relative(&p.to_string_lossy()).unwrap_or_else(|_| p.to_path_buf());
    clean(a) == clean(b)
}

/// Lê, recorta e agrupa os erros em pedidos. O segundo valor traz os erros que
/// não deu para recortar (arquivo ilegível, com segredos ou fora do projeto).
fn build_tasks(opts: &Options, diags: &[Diagnostic]) -> (Vec<Task>, Vec<(Diagnostic, String)>) {
    let mut indexes: HashMap<PathBuf, SignatureIndex> = HashMap::new();
    let (mut items, mut bad) = (Vec::new(), Vec::new());
    for d in diags {
        if opts.target.as_ref().is_some_and(|t| !same_file(&t.file, &d.file)) {
            continue;
        }
        let rel = match safety::clean_relative(&d.file.to_string_lossy()) {
            Ok(rel) => rel,
            Err(e) => {
                bad.push((d.clone(), e.to_string()));
                continue;
            }
        };
        if safety::is_secret_path(&rel) {
            bad.push((d.clone(), "arquivo com possíveis segredos".into()));
            continue;
        }
        let source = match std::fs::read_to_string(opts.root.join(&rel)) {
            Ok(s) => s,
            Err(e) => {
                bad.push((d.clone(), format!("não consegui ler: {e}")));
                continue;
            }
        };
        let index = indexes.entry(rel.clone()).or_insert_with(|| SignatureIndex::for_crate_of(&opts.root, &rel));
        let slice = slice_source(&rel, &source, d.line, &d.idents(), index, &opts.slice);
        if let Some(Target { line: Some(l), .. }) = &opts.target {
            if !(slice.start_line <= *l && *l <= slice.end_line) {
                continue;
            }
        }
        items.push((d.clone(), slice));
    }
    (group_by_item(items), bad)
}

fn skip(ui: &mut dyn Ui, skipped: &mut HashSet<ErrKey>, report: &mut Report, item: &str, diags: &[Diagnostic], reason: &str) {
    // Registra TODAS as chaves (um `any` pararia na primeira nova).
    let mut fresh = false;
    for d in diags {
        fresh |= skipped.insert(key(d));
    }
    if fresh {
        ui.event(Event::Skipped { item, reason });
        report.skipped.push((item.to_string(), reason.to_string()));
    }
}

fn after_note(after: &[Diagnostic], verdict: Verdict) -> String {
    let head: Vec<String> = after.iter().take(3).map(|d| format!("{} (linha {})", d.headline(), d.line)).collect();
    match verdict {
        Verdict::Worse => format!("Sua correção anterior foi desfeita porque piorou o código; gerou: {}", head.join("; ")),
        _ => format!("Sua correção anterior foi desfeita porque o erro continuou: {}", head.join("; ")),
    }
}

/// Os comandos que rodam o cargo só fazem sentido num projeto Rust.
pub fn require_rust_project(root: &Path) -> Result<()> {
    if root.join("Cargo.toml").is_file() {
        return Ok(());
    }
    anyhow::bail!("{} não é um projeto Rust (sem Cargo.toml): este comando corrige erros do cargo check. Use -C para apontar um projeto Rust", root.display())
}

/// Roda o ciclo até acabarem os erros ou as possibilidades.
pub async fn run(opts: &Options, bridge: &Bridge, session: &mut Session, ui: &mut dyn Ui) -> Result<Report> {
    require_rust_project(&opts.root)?;
    session.cancel.store(false, Ordering::SeqCst);
    let mut checker = CargoChecker { root: opts.root.clone(), opts: opts.check };
    let mut report = Report::default();
    let mut skipped: HashSet<ErrKey> = HashSet::new();
    let mut attempts = Attempts::new(opts.max_attempts);
    let mut notes: HashMap<ErrKey, String> = HashMap::new();
    let (start_sent, start_received) = (session.tokens_sent, session.tokens_received);

    ui.event(Event::Checking);
    let mut diags = blocking(|| checker.check())?;
    report.initial = diags.len();
    ui.event(Event::Found { errors: diags.len() });

    for _ in 0..MAX_ROUNDS {
        if diags.is_empty() {
            break;
        }
        if session.cancel.load(Ordering::SeqCst) {
            report.aborted = Some("interrompido".into());
            break;
        }

        let (tasks, bad) = build_tasks(opts, &diags);
        for (d, reason) in &bad {
            let place = format!("{}:{}", d.file.display(), d.line);
            skip(ui, &mut skipped, &mut report, &place, std::slice::from_ref(d), reason);
        }
        let Some(task) = tasks.into_iter().find(|t| t.diagnostics.iter().all(|d| !skipped.contains(&key(d)))) else {
            break;
        };
        let item = task.slice.item_name.clone();
        let first_key = key(&task.diagnostics[0]);

        let Some(attempt) = attempts.next(&task.diagnostics) else {
            let reason = if opts.max_attempts == 1 { "1 tentativa sem sucesso".to_string() } else { format!("{} tentativas sem sucesso", opts.max_attempts) };
            skip(ui, &mut skipped, &mut report, &item, &task.diagnostics, &reason);
            continue;
        };
        ui.event(Event::Working { item: &item, file: &task.slice.file, errors: &task.diagnostics, attempt, max: opts.max_attempts });

        // O que foi enviado só vale se chegou ao Gemini.
        let snapshot = session.sent.clone();
        let note = notes.remove(&first_key);
        let used_short = session.primed;
        let prompt = match (session.primed, &note) {
            (false, _) => build_prompt(&task, &mut session.sent),
            (true, Some(n)) => build_followup(&task, &mut session.sent, Some(n)),
            (true, None) if attempt > 1 => build_followup(&task, &mut session.sent, None),
            (true, None) => build_next(&task, &mut session.sent),
        };

        let cached = (attempt == 1 && note.is_none()).then(|| session.cache.get(&task).map(str::to_string)).flatten();
        let (text, from_cache) = match cached {
            Some(text) => {
                ui.event(Event::Sending { tokens: 0, cached: true });
                (text, true)
            }
            None => {
                if !bridge.is_connected() {
                    ui.event(Event::WaitingExtension { port_hint: &bridge.connection_hint() });
                }
                let tokens = estimate_tokens(&prompt);
                ui.event(Event::Sending { tokens, cached: false });
                match ask_cancellable(bridge, &prompt, opts.ask_timeout, &session.cancel).await {
                    Asked::Answer(a) => {
                        session.primed = true;
                        session.tokens_sent += tokens;
                        (a.text, false)
                    }
                    Asked::Cancelled => {
                        session.sent = snapshot;
                        report.aborted = Some("interrompido".into());
                        break;
                    }
                    Asked::Failed(BridgeError::NotConnected) => {
                        session.sent = snapshot;
                        report.aborted = Some(BridgeError::NotConnected.to_string());
                        break;
                    }
                    Asked::Failed(e) => {
                        session.sent = snapshot;
                        skip(ui, &mut skipped, &mut report, &item, &task.diagnostics, &e.to_string());
                        continue;
                    }
                }
            }
        };
        let received = estimate_tokens(&text);
        session.tokens_received += received;
        ui.event(Event::Received { tokens: received });

        // Sem blocos: o Gemini pode ter perdido o formato (conversa nova). Uma vez, com o formato completo.
        let (text, parsed) = match parse_response(&text) {
            Ok(p) => (text, Ok(p)),
            Err(first) if used_short && !from_cache => {
                let full = build_prompt(&task, &mut SentContext::default());
                let tokens = estimate_tokens(&full);
                ui.event(Event::Sending { tokens, cached: false });
                match ask_cancellable(bridge, &full, opts.ask_timeout, &session.cancel).await {
                    Asked::Answer(a) => {
                        session.tokens_sent += tokens;
                        let r = estimate_tokens(&a.text);
                        session.tokens_received += r;
                        ui.event(Event::Received { tokens: r });
                        let parsed = parse_response(&a.text);
                        (a.text, parsed)
                    }
                    _ => (text, Err(first)),
                }
            }
            Err(e) => (text, Err(e)),
        };
        let parsed: Response = match parsed {
            Ok(p) => p,
            Err(e) => {
                skip(ui, &mut skipped, &mut report, &item, &task.diagnostics, &format!("resposta fora do formato: {e}"));
                continue;
            }
        };

        for need in &parsed.needs {
            ui.event(Event::Needs { text: need });
        }
        if parsed.files.is_empty() {
            skip(ui, &mut skipped, &mut report, &item, &task.diagnostics, "o Gemini pediu mais contexto");
            continue;
        }

        let changes = match apply::plan_changes(&opts.root, &task.slice, &parsed.files) {
            Ok(c) => c,
            Err(e) => {
                ui.event(Event::Rejected { reason: &e.to_string() });
                notes.insert(first_key, format!("Sua resposta anterior foi rejeitada: {e}"));
                continue;
            }
        };
        if changes.is_empty() {
            ui.event(Event::NoChange);
            notes.insert(first_key, "Sua resposta anterior não alterou o código.".into());
            continue;
        }

        ui.event(Event::Proposed { diff: &changes.diff() });
        let mut decision = decide(opts.mode, &changes, &opts.auto_allow);
        if decision == Decision::Ask && (opts.yes || session.approve_all) {
            decision = Decision::Apply;
        }
        match decision {
            Decision::ShowOnly => {
                skip(ui, &mut skipped, &mut report, &item, &task.diagnostics, "dry-run: nada foi gravado");
                continue;
            }
            Decision::Ask => match ui.confirm(&changes) {
                Confirm::Yes => {}
                Confirm::All => session.approve_all = true,
                Confirm::No => {
                    skip(ui, &mut skipped, &mut report, &item, &task.diagnostics, "alteração recusada");
                    continue;
                }
            },
            Decision::Apply => {}
        }

        let before = diags.clone();
        let outcome = match blocking(|| apply_and_verify(&opts.root, &changes, &mut checker, &before, &task.diagnostics)) {
            Ok(o) => o,
            Err(e) => {
                ui.event(Event::Rejected { reason: &format!("{e:#}") });
                continue;
            }
        };
        ui.event(Event::Verdict {
            verdict: outcome.verdict,
            before: before.len(),
            after: outcome.after.len(),
            reverted: outcome.reverted,
            backup: &outcome.backup.dir,
        });
        diags = outcome.current;
        if outcome.reverted {
            report.reverted += 1;
            notes.insert(first_key, after_note(&outcome.after, outcome.verdict));
        } else {
            report.applied += 1;
            session.cache.insert(&task, text);
            session.backups.push(outcome.backup);
            session.undo_order.push(UndoKind::Fix);
        }
    }

    report.remaining = diags.len();
    report.tokens_sent = session.tokens_sent - start_sent;
    report.tokens_received = session.tokens_received - start_received;
    ui.event(Event::Done(&report));
    Ok(report)
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::tools::{commit, plan_write};
    use serde_json::json;

    #[test]
    fn undo_last_desfaz_o_mais_recente_primeiro() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        assert!(s.undo_last().is_none());
        let a = commit(plan_write(dir.path(), &json!({ "path": "a.txt", "content": "a" })).unwrap()).unwrap();
        s.push_file_undo(a);
        let b = commit(plan_write(dir.path(), &json!({ "path": "b.txt", "content": "b" })).unwrap()).unwrap();
        s.push_file_undo(b);
        assert!(s.undo_last().unwrap().is_ok());
        assert!(dir.path().join("a.txt").exists() && !dir.path().join("b.txt").exists());
        assert_eq!(s.file_undo.len(), 1);
        assert!(s.undo_last().unwrap().is_ok());
        assert!(!dir.path().join("a.txt").exists());
        assert!(s.undo_last().is_none());
    }
}
