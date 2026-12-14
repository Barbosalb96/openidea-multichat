//! O laço do agente: o Gemini pede ferramentas em blocos ```tool, o gemfix as executa (com aprovação, quando o modo
//! exige) e devolve os resultados, até o Gemini responder em texto.

use std::path::Path;
use std::sync::atomic::Ordering;

use crate::agent::{ask_cancellable, Approval, Asked, Event, Options, Session, Ui};
use crate::api::{parse_calls, tools_prompt, Call, ToolDef};
use crate::bridge::{Bridge, BridgeError};
use crate::prompt::estimate_tokens;
use crate::safety;
use crate::tools::{self, Gate, ToolOutput};

/// Teto de idas e vindas ao Gemini por pedido.
pub const MAX_LOOP_ROUNDS: usize = 10;

/// Dito ao Gemini uma vez por sessão, junto com a descrição das ferramentas.
const AGENT_RULES: &str = "Você executa as ferramentas você mesmo: para criar ou alterar arquivos use `write` e `edit`, e para comandos use `bash`. Nunca escreva comandos como `cat << EOF > arquivo` (nem blocos bash) para o usuário rodar. O usuário aprova cada alteração no terminal dele.";

fn summary(call: &Call) -> String {
    let arg = |k: &str| call.arguments.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let text = match call.name.as_str() {
        "bash" => arg("command").to_string(),
        "glob" | "grep" => arg("pattern").to_string(),
        _ => arg("path").to_string(),
    };
    tools::cut(text.lines().next().unwrap_or(""), 100)
}

fn refused(what: &str) -> ToolOutput {
    ToolOutput { text: format!("o usuário recusou {what}; não tente de novo sem ele pedir"), is_error: true }
}

async fn execute(opts: &Options, session: &mut Session, ui: &mut dyn Ui, call: &Call) -> ToolOutput {
    let root = opts.root.as_path();
    let args = &call.arguments;
    let name = call.name.as_str();
    match name {
        "read" => tools::read(root, args),
        "glob" => tools::glob(root, args),
        "grep" => tools::grep(root, args),
        "write" | "edit" => {
            let planned = if name == "write" { tools::plan_write(root, args) } else { tools::plan_edit(root, args) };
            let planned = match planned {
                Ok(p) => p,
                Err(e) => return ToolOutput { text: e, is_error: true },
            };
            match tools::gate(opts.mode, name, Some(Path::new(&planned.rel)), &opts.auto_allow) {
                Gate::Deny(why) => return ToolOutput { text: format!("não executado: {why}"), is_error: true },
                Gate::Ask => {
                    let title = format!("{name} {}", planned.rel);
                    if !ui.approve(&Approval { title: &title, detail: &planned.diff }) {
                        return refused(&format!("alterar {}", planned.rel));
                    }
                }
                Gate::Run => {}
            }
            let rel = planned.rel.clone();
            match tools::commit(planned) {
                Ok(undo) => {
                    session.push_file_undo(undo);
                    ToolOutput { text: format!("ok: {rel} gravado"), is_error: false }
                }
                Err(e) => ToolOutput { text: format!("{e:#}"), is_error: true },
            }
        }
        "bash" => {
            let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            match tools::gate(opts.mode, name, None, &[]) {
                Gate::Deny(why) => return ToolOutput { text: format!("não executado: {why}"), is_error: true },
                Gate::Ask => {
                    if !ui.approve(&Approval { title: "bash", detail: command }) {
                        return refused("rodar o comando");
                    }
                }
                Gate::Run => {}
            }
            tools::bash(root, args).await
        }
        _ => ToolOutput { text: format!("a ferramenta `{name}` não existe"), is_error: true },
    }
}

pub async fn run_agent(opts: &Options, bridge: &Bridge, session: &mut Session, ui: &mut dyn Ui, request: &str) -> Result<String, BridgeError> {
    session.cancel.store(false, Ordering::SeqCst);
    let defs: Vec<ToolDef> = tools::tool_defs();
    let mut prompt = if session.tools_primed {
        request.to_string()
    } else {
        format!("{}\n\n{AGENT_RULES}\n\n[Mensagem do usuário]\n{request}", tools_prompt(&defs))
    };
    let mut last_text = String::new();

    for _ in 0..MAX_LOOP_ROUNDS {
        let tokens = estimate_tokens(&prompt);
        if !bridge.is_connected() {
            ui.event(Event::WaitingExtension { port_hint: &bridge.connection_hint() });
        }
        ui.event(Event::Sending { tokens, cached: false });
        let answer = match ask_cancellable(bridge, &prompt, opts.ask_timeout, &session.cancel).await {
            Asked::Answer(a) => a,
            Asked::Failed(e) => return Err(e),
            Asked::Cancelled => return Err(BridgeError::Disconnected),
        };
        session.tools_primed = true; // só depois de o Gemini responder: se o envio falhou, as ferramentas vão de novo
        let received = estimate_tokens(&answer.text);
        session.tokens_sent += tokens;
        session.tokens_received += received;
        ui.event(Event::Received { tokens: received });

        let (visible, mut calls) = match parse_calls(&answer.text, &defs) {
            Ok(parsed) => parsed,
            Err(msg) => {
                prompt = format!("[Erro no bloco tool] {msg}. Corrija e envie o bloco de novo.");
                continue;
            }
        };
        let mut note = String::new();
        if calls.is_empty() {
            calls = tools::parse_heredocs(&answer.text);
            if calls.is_empty() {
                return Ok(visible);
            }
            note = "(Você escreveu um comando de shell; o gemfix converteu em chamada `write`. Da próxima vez use a ferramenta `write` direto.)\n\n".into();
        }
        last_text = visible;

        let mut results = Vec::new();
        for call in &calls {
            if session.cancel.load(Ordering::SeqCst) {
                return Ok("[gemfix] interrompido".into());
            }
            ui.event(Event::Tool { name: &call.name, summary: &summary(call) });
            let out = execute(opts, session, ui, call).await;
            let text = match safety::find_secret(&out.text) {
                Some(kind) => format!("[gemfix: o resultado tinha {kind} e não foi enviado ao Gemini]"),
                None => tools::cut(&out.text, tools::MAX_OUTPUT_CHARS * 4),
            };
            results.push(format!("[Resultado da ferramenta {}]\n{text}", call.name));
        }
        prompt = format!("{note}{}\n\n(Continue a tarefa: chame mais ferramentas em blocos ```tool, ou, se já tem o que precisa, responda ao usuário em texto normal, sem bloco.)", results.join("\n\n"));
    }
    let tail = if last_text.is_empty() { String::new() } else { format!("\n\n{last_text}") };
    Ok(format!("[gemfix] Parei: o Gemini não respondeu em texto depois de {MAX_LOOP_ROUNDS} voltas.{tail}"))
}
