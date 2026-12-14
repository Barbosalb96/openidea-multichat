//! O ciclo fechado inteiro: cargo de verdade, WebSocket de verdade e um Gemini roteirizado.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gemfix::agent::{run, Confirm, Event, Options, Report, Session, Target, Ui};
use gemfix::apply::{ApprovalMode, ChangeSet};
use gemfix::bridge::{session_token, Bridge, BridgeConfig};
use gemfix::mock::{MockAction, MockExtension, MockOptions, Script};

const BROKEN: &str = "fn main() {\n    let x: i32 = \"a\";\n}\n";
const FIX: &str = "<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {\n    let _x: i32 = 1;\n}\n<<<FIM>>>";
// Troca um erro por dois: piora.
const WORSE: &str = "<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {\n    let _x: i32 = \"a\";\n    let _y: i32 = \"b\";\n}\n<<<FIM>>>";
// Muda o código, mas o erro continua igual.
const SAME: &str = "<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {\n    // tentativa\n    let x: i32 = \"a\";\n}\n<<<FIM>>>";

#[derive(Default)]
struct TestUi {
    log: Vec<String>,
    answers: Vec<Confirm>,
    asked: usize,
}

impl Ui for TestUi {
    fn event(&mut self, event: Event<'_>) {
        let line = match event {
            Event::Checking => "checking".into(),
            Event::Found { errors } => format!("found {errors}"),
            Event::WaitingExtension { .. } => "waiting".into(),
            Event::Working { item, attempt, .. } => format!("working {item} #{attempt}"),
            Event::Sending { cached, .. } => format!("sending cached={cached}"),
            Event::Received { .. } => "received".into(),
            Event::Needs { text } => format!("needs {text}"),
            Event::Proposed { .. } => "proposed".into(),
            Event::NoChange => "nochange".into(),
            Event::Rejected { reason } => format!("rejected {reason}"),
            Event::Verdict { verdict, reverted, .. } => format!("verdict {verdict:?} reverted={reverted}"),
            Event::Skipped { reason, .. } => format!("skipped {reason}"),
            Event::Tool { name, .. } => format!("tool {name}"),
            Event::Done(_) => "done".into(),
        };
        self.log.push(line);
    }

    fn confirm(&mut self, _: &ChangeSet) -> Confirm {
        self.asked += 1;
        if self.answers.is_empty() { Confirm::No } else { self.answers.remove(0) }
    }
}

impl TestUi {
    fn has(&self, prefix: &str) -> bool {
        self.log.iter().any(|l| l.starts_with(prefix))
    }
}

struct Env {
    dir: tempfile::TempDir,
    bridge: Bridge,
    session: Session,
    opts: Options,
}

fn project(src: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n").unwrap();
    std::fs::write(dir.path().join("src/main.rs"), src).unwrap();
    dir
}

async fn env(mode: ApprovalMode) -> Env {
    let dir = project(BROKEN);
    let mut cfg = BridgeConfig::new(0, session_token());
    cfg.retry_backoff = Duration::from_millis(10);
    cfg.reconnect_wait = Duration::from_millis(300);
    let bridge = Bridge::bind(cfg).await.unwrap();
    let mut opts = Options::new(dir.path().canonicalize().unwrap());
    opts.mode = mode;
    opts.ask_timeout = Duration::from_secs(10);
    Env { dir, bridge, session: Session::default(), opts }
}

fn script(f: impl Fn(&str, usize) -> MockAction + Send + Sync + 'static) -> Script {
    Arc::new(f)
}

fn connect(env: &Env, s: Script) -> MockExtension {
    MockExtension::spawn(env.bridge.url(), s, MockOptions::default())
}

fn reply(text: &'static str) -> Script {
    script(move |_, _| MockAction::Complete(text.into()))
}

fn file(env: &Env) -> String {
    std::fs::read_to_string(env.dir.path().join("src/main.rs")).unwrap()
}

async fn go(env: &mut Env, ui: &mut TestUi) -> Report {
    run(&env.opts, &env.bridge, &mut env.session, ui).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fixes_the_error_end_to_end() {
    let mut env = env(ApprovalMode::Auto).await;
    let ext = connect(&env, reply(FIX));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;

    assert_eq!((r.initial, r.remaining, r.applied, r.reverted), (1, 0, 1, 0), "{:?}", ui.log);
    assert!(file(&env).contains("let _x: i32 = 1;"));
    assert!(ui.has("verdict Fixed reverted=false"));
    assert_eq!(ui.asked, 0, "modo auto em src/ não pergunta");
    assert_eq!(env.session.backups.len(), 1);
    assert!(r.tokens_sent > 0 && r.tokens_received > 0);
    let prompt = &ext.prompts()[0];
    assert!(prompt.starts_with("Você corrige código Rust.") && prompt.contains("E0308 mismatched types"));

    // O /undo: a cópia desfaz o que o agente fez.
    env.session.backups.pop().unwrap().restore().unwrap();
    assert_eq!(file(&env), BROKEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worse_fix_is_reverted_and_the_retry_carries_what_went_wrong() {
    let mut env = env(ApprovalMode::Auto).await;
    let ext = connect(&env, script(|_, n| MockAction::Complete(if n == 0 { WORSE } else { FIX }.into())));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;

    assert_eq!((r.remaining, r.applied, r.reverted), (0, 1, 1), "{:?}", ui.log);
    assert!(ui.has("verdict Worse reverted=true"));
    assert!(file(&env).contains("let _x: i32 = 1;"));
    let second = &ext.prompts()[1];
    assert!(second.starts_with("A correção não resolveu."), "{second}");
    assert!(second.contains("piorou o código") && second.contains("E0308"));
    assert!(!second.contains("FORMATO DA RESPOSTA"), "o formato não é reenviado");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gives_up_after_max_attempts_and_leaves_the_file_alone() {
    let mut env = env(ApprovalMode::Auto).await;
    let ext = connect(&env, reply(SAME));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;

    assert_eq!(ext.calls(), 3);
    assert_eq!((r.remaining, r.applied, r.reverted), (1, 0, 3));
    assert!(ui.has("skipped 3 tentativas sem sucesso"));
    assert_eq!(file(&env), BROKEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dry_run_shows_the_diff_and_writes_nothing() {
    let mut env = env(ApprovalMode::DryRun).await;
    let _ext = connect(&env, reply(FIX));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;

    assert!(ui.has("proposed") && ui.has("skipped dry-run"));
    assert_eq!((r.remaining, r.applied), (1, 0));
    assert_eq!(file(&env), BROKEN);
    assert!(env.session.backups.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirm_mode_asks_and_respects_no_yes_and_all() {
    // Não.
    let mut e = env(ApprovalMode::Confirm).await;
    let _x = connect(&e, reply(FIX));
    let mut ui = TestUi { answers: vec![Confirm::No], ..TestUi::default() };
    go(&mut e, &mut ui).await;
    assert_eq!((ui.asked, file(&e)), (1, BROKEN.to_string()));
    assert!(ui.has("skipped alteração recusada"));

    // Sim.
    let mut e = env(ApprovalMode::Confirm).await;
    let _x = connect(&e, reply(FIX));
    let mut ui = TestUi { answers: vec![Confirm::Yes], ..TestUi::default() };
    let r = go(&mut e, &mut ui).await;
    assert_eq!((ui.asked, r.remaining), (1, 0));

    // --yes não pergunta; "todas" lembra para a sessão.
    let mut e = env(ApprovalMode::Confirm).await;
    e.opts.yes = true;
    let _x = connect(&e, reply(FIX));
    let mut ui = TestUi::default();
    assert_eq!(go(&mut e, &mut ui).await.remaining, 0);
    assert_eq!(ui.asked, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_mode_asks_outside_the_allowlist() {
    let mut env = env(ApprovalMode::Auto).await;
    env.opts.auto_allow = vec![PathBuf::from("outra_pasta")];
    let _ext = connect(&env, reply(FIX));
    let mut ui = TestUi { answers: vec![Confirm::Yes], ..TestUi::default() };
    let r = go(&mut env, &mut ui).await;
    assert_eq!((ui.asked, r.remaining), (1, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_for_context_is_reported_not_guessed() {
    let mut env = env(ApprovalMode::Auto).await;
    let ext = connect(&env, reply("<<<PRECISO_DE>>> a definição de `Foo` <<<FIM>>>"));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;
    assert!(ui.has("needs a definição de `Foo`") && ui.has("skipped o Gemini pediu mais contexto"));
    assert_eq!((ext.calls(), r.remaining), (1, 1));
    assert_eq!(file(&env), BROKEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_outside_the_format_gets_one_resend_with_the_full_format() {
    let mut env = env(ApprovalMode::Auto).await;
    // Primeiro pedido (formato completo) já primou a sessão; força o caso no segundo.
    env.session.primed = true;
    let ext = connect(&env, script(|prompt, n| {
        if n == 0 { MockAction::Complete("Desculpe, não entendi o formato.".into()) } else {
            assert!(prompt.contains("FORMATO DA RESPOSTA"), "o reenvio leva o formato completo");
            MockAction::Complete(FIX.into())
        }
    }));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;
    assert_eq!((ext.calls(), r.remaining), (2, 0), "{:?}", ui.log);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_answers_are_retried_with_the_reason() {
    let mut env = env(ApprovalMode::Auto).await;
    let bad = "<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() { let x = ;\n<<<FIM>>>";
    let ext = connect(&env, script(move |_, n| MockAction::Complete(if n == 0 { bad } else { FIX }.into())));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;
    assert_eq!(r.remaining, 0);
    assert!(ui.has("rejected o código devolvido para main não é Rust válido"));
    assert!(ext.prompts()[1].contains("Sua resposta anterior foi rejeitada"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_extension_aborts_with_a_clear_reason() {
    let mut env = env(ApprovalMode::Auto).await;
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;
    assert!(ui.has("waiting"));
    assert!(r.aborted.as_deref().unwrap().contains("extensão do navegador não está conectada"));
    assert_eq!(file(&env), BROKEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_target_filter_limits_the_errors_by_file_and_line() {
    let mut env = env(ApprovalMode::Auto).await;
    let ext = connect(&env, reply(FIX));

    env.opts.target = Some(Target::parse("src/outro.rs"));
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;
    assert_eq!((ext.calls(), r.remaining), (0, 1), "nada no arquivo pedido: nada enviado");

    env.opts.target = Some(Target::parse("src/main.rs:99"));
    let r = go(&mut env, &mut TestUi::default()).await;
    assert_eq!((ext.calls(), r.remaining), (0, 1), "linha fora do item do erro");

    env.opts.target = Some(Target::parse("src/main.rs:2"));
    let r = go(&mut env, &mut TestUi::default()).await;
    assert_eq!((ext.calls(), r.remaining), (1, 0));
    assert_eq!(Target::parse("a/b.rs:7"), Target { file: Path::new("a/b.rs").into(), line: Some(7) });
    assert_eq!(Target::parse("a/b.rs"), Target { file: Path::new("a/b.rs").into(), line: None });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_error_again_is_answered_from_the_cache_without_sending() {
    let mut env = env(ApprovalMode::Auto).await;
    let ext = connect(&env, reply(FIX));
    go(&mut env, &mut TestUi::default()).await;
    assert_eq!(ext.calls(), 1);

    // O usuário desfaz e pede de novo: o mesmo erro e o mesmo trecho não vão ao Gemini outra vez.
    env.session.backups.pop().unwrap().restore().unwrap();
    let mut ui = TestUi::default();
    let r = go(&mut env, &mut ui).await;
    assert_eq!((ext.calls(), r.remaining), (1, 0), "{:?}", ui.log);
    assert!(ui.has("sending cached=true"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_with_no_errors_sends_nothing() {
    let mut env = env(ApprovalMode::Auto).await;
    std::fs::write(env.dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    let ext = connect(&env, reply(FIX));
    let r = go(&mut env, &mut TestUi::default()).await;
    assert_eq!((r.initial, r.remaining, ext.calls()), (0, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_without_cargo_toml_is_a_clear_error_not_a_crash() {
    let mut env = env(ApprovalMode::Auto).await;
    std::fs::remove_file(env.dir.path().join("Cargo.toml")).unwrap();
    let err = run(&env.opts, &env.bridge, &mut env.session, &mut TestUi::default()).await.unwrap_err();
    assert!(err.to_string().contains("não é um projeto Rust"), "{err}");
}
