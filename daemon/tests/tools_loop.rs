//! O laço do agente com ferramentas: WebSocket de verdade e um Gemini roteirizado.

use std::sync::Arc;
use std::time::Duration;

use gemfix::agent::{Approval, Confirm, Event, Options, Session, Ui};
use gemfix::agent_loop::{run_agent, MAX_LOOP_ROUNDS};
use gemfix::apply::{ApprovalMode, ChangeSet};
use gemfix::bridge::{session_token, Bridge, BridgeConfig};
use gemfix::mock::{MockAction, MockExtension, MockOptions, Script};

#[derive(Default)]
struct TestUi {
    answer: bool,
    approvals: Vec<String>,
    tools: Vec<String>,
}

impl Ui for TestUi {
    fn event(&mut self, event: Event<'_>) {
        if let Event::Tool { name, summary } = event {
            self.tools.push(format!("{name} {summary}"));
        }
    }
    fn confirm(&mut self, _: &ChangeSet) -> Confirm {
        Confirm::No
    }
    fn approve(&mut self, a: &Approval<'_>) -> bool {
        self.approvals.push(a.title.to_string());
        self.answer
    }
}

struct Env {
    dir: tempfile::TempDir,
    bridge: Bridge,
    session: Session,
    opts: Options,
}

async fn env(mode: ApprovalMode) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = BridgeConfig::new(0, session_token());
    cfg.retry_backoff = Duration::from_millis(10);
    cfg.reconnect_wait = Duration::from_millis(300);
    let bridge = Bridge::bind(cfg).await.unwrap();
    let mut opts = Options::new(dir.path().canonicalize().unwrap());
    opts.mode = mode;
    opts.ask_timeout = Duration::from_secs(10);
    Env { dir, bridge, session: Session::default(), opts }
}

fn connect(env: &Env, f: impl Fn(&str, usize) -> String + Send + Sync + 'static) -> MockExtension {
    let s: Script = Arc::new(move |p, n| MockAction::Complete(f(p, n)));
    MockExtension::spawn(env.bridge.url(), s, MockOptions::default())
}

fn call(json: &str) -> String {
    format!("```tool\n{json}\n```")
}

async fn go(env: &mut Env, ui: &mut TestUi, request: &str) -> String {
    run_agent(&env.opts, &env.bridge, &mut env.session, ui, request).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cria_arquivo_e_responde() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"write","arguments":{"path":"notas.txt","content":"oi\n"}}"#),
        _ => "Criei o notas.txt.".into(),
    });
    let mut ui = TestUi { answer: true, ..Default::default() };
    let out = go(&mut env, &mut ui, "crie notas.txt").await;
    assert_eq!(out, "Criei o notas.txt.");
    assert_eq!(std::fs::read_to_string(env.dir.path().join("notas.txt")).unwrap(), "oi\n");
    assert_eq!(env.session.file_undo.len(), 1);
    assert_eq!(ui.approvals.len(), 1);
    assert_eq!(ext.calls(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recusa_do_usuario_nao_grava() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"write","arguments":{"path":"notas.txt","content":"oi\n"}}"#),
        _ => "Certo, não criei.".into(),
    });
    let mut ui = TestUi::default();
    go(&mut env, &mut ui, "crie notas.txt").await;
    assert!(!env.dir.path().join("notas.txt").exists());
    assert!(ext.prompts()[1].contains("recus"), "{}", ext.prompts()[1]);
    assert!(env.session.file_undo.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bash_pergunta_mesmo_em_auto() {
    let mut env = env(ApprovalMode::Auto).await;
    let _ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"bash","arguments":{"command":"echo oi"}}"#),
        _ => "feito".into(),
    });
    let mut ui = TestUi { answer: true, ..Default::default() };
    go(&mut env, &mut ui, "rode echo").await;
    assert_eq!(ui.approvals.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bash_aprovado_devolve_a_saida_ao_gemini() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"bash","arguments":{"command":"echo marcador-xyz"}}"#),
        _ => "feito".into(),
    });
    let mut ui = TestUi { answer: true, ..Default::default() };
    go(&mut env, &mut ui, "rode echo").await;
    assert!(ext.prompts()[1].contains("marcador-xyz"), "{}", ext.prompts()[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn para_no_limite_de_voltas() {
    let mut env = env(ApprovalMode::Confirm).await;
    std::fs::write(env.dir.path().join("a.txt"), "x").unwrap();
    let ext = connect(&env, |_, _| call(r#"{"name":"read","arguments":{"path":"a.txt"}}"#));
    let mut ui = TestUi::default();
    let out = go(&mut env, &mut ui, "leia sem parar").await;
    assert_eq!(ext.calls(), MAX_LOOP_ROUNDS);
    assert!(out.contains("voltas"), "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn json_invalido_volta_ao_gemini() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = connect(&env, |_, n| match n {
        0 => "```tool\n{ quebrado\n```".into(),
        _ => "ok".into(),
    });
    let mut ui = TestUi::default();
    go(&mut env, &mut ui, "x").await;
    assert!(ext.prompts()[1].contains("inválido"), "{}", ext.prompts()[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ferramentas_so_no_primeiro_prompt() {
    let mut env = env(ApprovalMode::Confirm).await;
    std::fs::write(env.dir.path().join("a.txt"), "x").unwrap();
    let ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"read","arguments":{"path":"a.txt"}}"#),
        _ => "pronto".into(),
    });
    let mut ui = TestUi::default();
    go(&mut env, &mut ui, "primeiro").await;
    go(&mut env, &mut ui, "segundo").await;
    let p = ext.prompts();
    assert!(p[0].contains("[Ferramentas]"));
    assert!(!p[1].contains("[Ferramentas]") && !p[2].contains("[Ferramentas]"));
    assert_eq!(ui.tools, ["read a.txt"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resultado_com_credencial_nao_vai_ao_gemini() {
    let mut env = env(ApprovalMode::Confirm).await;
    std::fs::write(env.dir.path().join("cfg.txt"), "api_key: 'abcdefghijklmnopqrstu'\n").unwrap();
    let ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"read","arguments":{"path":"cfg.txt"}}"#),
        _ => "ok".into(),
    });
    let mut ui = TestUi::default();
    go(&mut env, &mut ui, "leia").await;
    assert!(!ext.prompts()[1].contains("abcdefghijklmnopqrstu"), "{}", ext.prompts()[1]);
    assert!(ext.prompts()[1].contains("credencial"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heredoc_vira_write_com_aprovacao() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = connect(&env, |_, n| match n {
        0 => "Rode:\n```bash\ncat << 'EOF' > public/index.php\n<?php\necho 1;\nEOF\n```".into(),
        _ => "Criei o arquivo.".into(),
    });
    let mut ui = TestUi { answer: true, ..Default::default() };
    let out = go(&mut env, &mut ui, "crie o index").await;
    assert_eq!(out, "Criei o arquivo.");
    assert_eq!(std::fs::read_to_string(env.dir.path().join("public/index.php")).unwrap(), "<?php\necho 1;\n");
    assert_eq!(ui.approvals.len(), 1);
    assert_eq!(env.session.file_undo.len(), 1);
    assert!(ext.prompts()[1].contains("write"), "{}", ext.prompts()[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn primeiro_prompt_manda_usar_write_e_nao_heredoc() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = connect(&env, |_, _| "ok".into());
    let mut ui = TestUi::default();
    go(&mut env, &mut ui, "x").await;
    let p = &ext.prompts()[0];
    assert!(p.contains("Nunca escreva comandos") && p.contains("cat << EOF"), "{p}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_agent_usa_o_laco_com_a_ui_do_terminal() {
    let env = env(ApprovalMode::Confirm).await;
    std::fs::write(env.dir.path().join("a.txt"), "conteudo-do-arquivo").unwrap();
    let ext = connect(&env, |_, n| match n {
        0 => call(r#"{"name":"read","arguments":{"path":"a.txt"}}"#),
        _ => "O arquivo diz algo.".into(),
    });
    let mut app = gemfix::repl::App { opts: env.opts.clone(), bridge: env.bridge, session: Session::default(), ui: gemfix::ui::TermUi::new(), config_path: env.dir.path().join("config.toml") };
    let out = app.agent("o que tem em a.txt?").await.unwrap();
    assert_eq!(out, "O arquivo diz algo.");
    assert!(ext.prompts()[1].contains("conteudo-do-arquivo"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn falha_no_primeiro_envio_nao_desliga_as_ferramentas() {
    let mut env = env(ApprovalMode::Confirm).await;
    let ext = {
        let s: Script = Arc::new(|p, _| if p.contains("primeiro") { MockAction::Silent } else { MockAction::Complete("ok".into()) });
        MockExtension::spawn(env.bridge.url(), s, MockOptions::default())
    };
    let mut ui = TestUi::default();
    env.opts.ask_timeout = Duration::from_millis(300);
    let first = run_agent(&env.opts, &env.bridge, &mut env.session, &mut ui, "primeiro").await;
    env.opts.ask_timeout = Duration::from_secs(10);
    assert!(first.is_err());
    go(&mut env, &mut ui, "de novo").await;
    let prompts = ext.prompts();
    assert!(prompts.last().unwrap().contains("[Ferramentas]"), "{prompts:?}");
}
