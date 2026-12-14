//! O servidor compatível com a OpenAI, por HTTP de verdade, com a extensão simulada do outro lado.

use std::sync::Arc;
use std::time::Duration;

use gemfix::api::{Api, ApiConfig};
use gemfix::bridge::{session_token, Bridge, BridgeConfig};
use gemfix::mock::{MockAction, MockExtension, MockOptions, Script};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Env {
    dir: tempfile::TempDir,
    bridge: Arc<Bridge>,
    api: Api,
    token: String,
}

async fn env() -> Env {
    let token = session_token();
    let mut cfg = BridgeConfig::new(0, token.clone());
    cfg.retry_backoff = Duration::from_millis(10);
    cfg.reconnect_wait = Duration::from_millis(300);
    cfg.grace = Duration::from_millis(100);
    let bridge = Arc::new(Bridge::bind(cfg).await.unwrap());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let api = Api::start(
        bridge.clone(),
        ApiConfig { addr: "127.0.0.1:0".parse().unwrap(), token: token.clone(), ask_timeout: Duration::from_secs(5), verbose: false, root },
    )
    .await
    .unwrap();
    Env { dir, bridge, api, token }
}

fn script(f: impl Fn(&str, usize) -> MockAction + Send + Sync + 'static) -> Script {
    Arc::new(f)
}

fn connect(env: &Env, s: Script) -> MockExtension {
    MockExtension::spawn(env.bridge.url(), s, MockOptions::default())
}

/// Resposta crua: (status, cabeçalhos em texto, corpo).
async fn http(env: &Env, method: &str, path: &str, token: Option<&str>, host: Option<&str>, body: Option<Value>) -> (u16, String, String) {
    let addr = env.api.local_addr();
    let mut s = TcpStream::connect(addr).await.unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let host = host.map_or_else(|| addr.to_string(), str::to_string);
    let auth = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_string(), body.to_string())
}

async fn chat(env: &Env, messages: Value, stream: bool) -> (u16, String, String) {
    let t = env.token.clone();
    http(env, "POST", "/v1/chat/completions", Some(&t), None, Some(json!({ "model": "gemini-web", "messages": messages, "stream": stream }))).await
}

fn content_of(body: &str) -> String {
    serde_json::from_str::<Value>(body).unwrap()["choices"][0]["message"]["content"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn models_and_auth_and_host_rules() {
    let env = env().await;
    let t = env.token.clone();
    let (status, _, body) = http(&env, "GET", "/v1/models", Some(&t), None, None).await;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["data"][0]["id"], "gemini-web");

    assert_eq!(http(&env, "GET", "/v1/models", None, None, None).await.0, 401);
    assert_eq!(http(&env, "GET", "/v1/models", Some("errado"), None, None).await.0, 401);
    // DNS rebinding: uma página com outro nome apontado para 127.0.0.1, mesmo com o token certo.
    assert_eq!(http(&env, "GET", "/v1/models", Some(&t), Some("evil.example"), None).await.0, 403);
    assert_eq!(http(&env, "OPTIONS", "/v1/chat/completions", None, None, None).await.0, 403, "sem CORS");
    assert_eq!(http(&env, "GET", "/health", None, None, None).await.0, 200);
    assert_eq!(http(&env, "GET", "/v1/nada", Some(&t), None, None).await.0, 404);
    assert_eq!(http(&env, "GET", "/v1/chat/completions", Some(&t), None, None).await.0, 405);
}

#[tokio::test]
async fn non_streaming_roundtrip_with_usage() {
    let env = env().await;
    let ext = connect(&env, script(|p, _| MockAction::Complete(format!("ECO: {p}"))));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);

    let (status, _, body) = chat(&env, json!([{ "role": "user", "content": "olá" }]), false).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(content_of(&body), "ECO: [Mensagem do usuário]\nolá");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["object"], "chat.completion");
    assert!(v["usage"]["prompt_tokens"].as_u64().unwrap() > 0 && v["usage"]["completion_tokens"].as_u64().unwrap() > 0);
    let asks = ext.asks();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].new_chat, Some(true));
    assert!(asks[0].conv.as_deref().unwrap().starts_with("api-"));
}

#[tokio::test]
async fn streaming_sends_role_first_then_content_then_done() {
    let env = env().await;
    let reply = "palavra ".repeat(60);
    let r = reply.clone();
    let _ext = connect(&env, script(move |_, _| MockAction::Complete(r.clone())));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);

    let (status, head, body) = chat(&env, json!([{ "role": "user", "content": "x" }]), true).await;
    assert_eq!(status, 200);
    assert!(head.to_ascii_lowercase().contains("content-type: text/event-stream"));
    let events: Vec<&str> = body.lines().filter_map(|l| l.strip_prefix("data: ")).collect();
    assert_eq!(*events.last().unwrap(), "[DONE]");
    let chunks: Vec<Value> = events.iter().filter(|e| **e != "[DONE]").map(|e| serde_json::from_str(e).unwrap()).collect();
    assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
    let text: String = chunks.iter().filter_map(|c| c["choices"][0]["delta"]["content"].as_str()).collect();
    assert_eq!(text, reply);
    assert!(chunks.iter().any(|c| c["choices"][0]["finish_reason"] == "stop"));
    assert!(chunks.last().unwrap()["usage"]["total_tokens"].as_u64().unwrap() > 0, "o uso vem no fim");
}

#[tokio::test]
async fn follow_up_turns_send_only_what_is_new_in_the_same_gemini_chat() {
    let env = env().await;
    let ext = connect(&env, script(|_, n| MockAction::Complete(format!("resposta {n}"))));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);
    let sys = json!({ "role": "system", "content": "SISTEMA GIGANTE" });

    let (_, _, b1) = chat(&env, json!([sys, { "role": "user", "content": "primeira" }]), false).await;
    let a1 = content_of(&b1);
    let (_, _, b2) = chat(&env, json!([sys, { "role": "user", "content": "primeira" }, { "role": "assistant", "content": a1 }, { "role": "user", "content": "segunda" }]), false).await;
    let a2 = content_of(&b2);
    // Terceiro turno: o texto do assistente volta um pouco diferente (espaços): não pode quebrar a continuidade.
    let (_, _, _) = chat(
        &env,
        json!([sys, { "role": "user", "content": "primeira" }, { "role": "assistant", "content": a1 }, { "role": "user", "content": "segunda" }, { "role": "assistant", "content": format!("{a2}\n") }, { "role": "user", "content": "terceira" }]),
        false,
    )
    .await;

    let asks = ext.asks();
    assert_eq!(asks.len(), 3);
    assert!(asks[0].prompt.contains("SISTEMA GIGANTE") && asks[0].new_chat == Some(true));
    assert_eq!((asks[1].prompt.as_str(), asks[1].new_chat), ("segunda", Some(false)), "só a mensagem nova, sem repetir o sistema");
    assert_eq!((asks[2].prompt.as_str(), asks[2].new_chat), ("terceira", Some(false)));
    assert_eq!(asks[0].conv, asks[1].conv);
    assert_eq!(asks[1].conv, asks[2].conv);
}

#[tokio::test]
async fn a_history_that_does_not_match_starts_a_new_gemini_chat_with_everything() {
    let env = env().await;
    let ext = connect(&env, script(|_, _| MockAction::Complete("ok".into())));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);
    let sys = json!({ "role": "system", "content": "S" });

    chat(&env, json!([sys, { "role": "user", "content": "a" }]), false).await;
    chat(&env, json!([sys, { "role": "user", "content": "a" }, { "role": "assistant", "content": "ok" }, { "role": "user", "content": "b" }]), false).await;
    // O usuário editou uma mensagem antiga: o Gemini já tem outra versão. Recomeça e manda tudo.
    chat(&env, json!([sys, { "role": "user", "content": "a" }, { "role": "assistant", "content": "ok" }, { "role": "user", "content": "b EDITADA" }, { "role": "assistant", "content": "ok" }, { "role": "user", "content": "c" }]), false).await;
    // Repetir o mesmo pedido (regenerar): também recomeça.
    chat(&env, json!([sys, { "role": "user", "content": "z" }]), false).await;
    chat(&env, json!([sys, { "role": "user", "content": "z" }]), false).await;

    let asks = ext.asks();
    assert_eq!(asks[1].new_chat, Some(false));
    // A mensagem `b` já estava no Gemini; a versão nova é outra. Continuar deixaria a antiga lá: recomeça com tudo.
    assert_eq!(asks[2].new_chat, Some(true), "mensagem antiga editada recomeça");
    assert!(asks[2].prompt.contains("b EDITADA") && asks[2].prompt.contains("[Mensagem do usuário]\na") && asks[2].prompt.contains("c"));
    assert_ne!(asks[1].prompt, asks[2].prompt);
    assert_eq!(asks[4].new_chat, Some(true), "regenerar a mesma coisa recomeça");
}

#[tokio::test]
async fn different_system_prompts_get_separate_gemini_conversations() {
    let env = env().await;
    let ext = connect(&env, script(|_, _| MockAction::Complete("ok".into())));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);

    chat(&env, json!([{ "role": "system", "content": "agente principal" }, { "role": "user", "content": "trabalho" }]), false).await;
    // O opencode pede um título por outro prompt de sistema: não pode atrapalhar a conversa principal.
    chat(&env, json!([{ "role": "system", "content": "gere um título" }, { "role": "user", "content": "trabalho" }]), false).await;
    chat(&env, json!([{ "role": "system", "content": "agente principal" }, { "role": "user", "content": "trabalho" }, { "role": "assistant", "content": "ok" }, { "role": "user", "content": "continua" }]), false).await;

    let asks = ext.asks();
    assert_ne!(asks[0].conv, asks[1].conv);
    assert_eq!(asks[0].conv, asks[2].conv);
    assert_eq!((asks[2].prompt.as_str(), asks[2].new_chat), ("continua", Some(false)));
}

#[tokio::test]
async fn bridge_errors_become_http_errors() {
    let env = env().await;
    // Sem extensão: 503.
    let (status, _, body) = chat(&env, json!([{ "role": "user", "content": "x" }]), false).await;
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("não está conectada"));

    let ext = connect(&env, script(|_, _| MockAction::Error("sem login".into())));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);
    let (status, _, body) = chat(&env, json!([{ "role": "user", "content": "x" }]), false).await;
    assert_eq!(status, 502);
    assert!(body.contains("sem login"));

    // Segredo na pergunta: a linha é removida e o pedido segue; o segredo nunca chega à extensão.
    let (status, _, _) = chat(&env, json!([{ "role": "user", "content": "chave AKIAABCDEFGHIJKLMNOP" }]), false).await;
    assert_eq!(status, 502, "o pedido segue (e a extensão simulada responde com erro)");
    assert!(!ext.prompts().iter().any(|p| p.contains("AKIAABCDEFGHIJKLMNOP")), "{:?}", ext.prompts());

    // Em streaming o erro vem como evento, e a conexão termina com [DONE].
    let (status, _, body) = chat(&env, json!([{ "role": "user", "content": "y" }]), true).await;
    assert_eq!(status, 200);
    assert!(body.contains("sem login") && body.trim_end().ends_with("data: [DONE]"));
}

#[tokio::test]
async fn bad_requests_are_rejected_cleanly() {
    let env = env().await;
    let t = env.token.clone();
    let post = |body: Value| {
        let (env, t) = (&env, t.clone());
        async move { http(env, "POST", "/v1/chat/completions", Some(&t), None, Some(body)).await }
    };
    assert_eq!(post(json!({})).await.0, 400);
    assert_eq!(post(json!({ "messages": [] })).await.0, 400);
    assert_eq!(post(json!({ "messages": "x" })).await.0, 400);

    // JSON quebrado e corpo sem Content-Length correto.
    let addr = env.api.local_addr();
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("POST /v1/chat/completions HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {t}\r\nContent-Length: 5\r\n\r\n{{nao}}").as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 400"), "{out}");
}

#[tokio::test]
async fn non_loopback_or_weak_token_is_refused() {
    let bridge = Arc::new(Bridge::bind(BridgeConfig::new(0, session_token())).await.unwrap());
    let cfg = |addr: &str, token: &str| ApiConfig { addr: addr.parse().unwrap(), token: token.into(), ask_timeout: Duration::from_secs(1), verbose: false, root: std::env::temp_dir() };
    assert!(Api::start(bridge.clone(), cfg("0.0.0.0:0", &session_token())).await.is_err());
    assert!(Api::start(bridge, cfg("127.0.0.1:0", "curto")).await.is_err());
}

// ---------------------------------------------------------------------------------------------------------------------
// Ferramentas

fn read_tool() -> Value {
    json!([{ "type": "function", "function": {
        "name": "read", "description": "Lê um arquivo do disco.",
        "parameters": { "type": "object", "properties": { "filePath": { "type": "string" } }, "required": ["filePath"] }
    } }])
}

async fn chat_with_tools(env: &Env, messages: Value, stream: bool) -> (u16, String, String) {
    let t = env.token.clone();
    http(env, "POST", "/v1/chat/completions", Some(&t), None, Some(json!({ "model": "gemini-web", "messages": messages, "tools": read_tool(), "stream": stream }))).await
}

const CALL: &str = "Vou ler o arquivo.\n\n```tool\n{\"name\": \"read\", \"arguments\": {\"filePath\": \"src/main.rs\"}}\n```";

#[tokio::test]
async fn a_tool_block_becomes_a_tool_call_and_the_result_goes_back_as_the_next_message() {
    let env = env().await;
    let ext = connect(&env, script(|_, n| MockAction::Complete(if n == 0 { CALL.into() } else { "O projeto tem uma função main vazia.".into() })));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);
    let sys = json!({ "role": "system", "content": "Você é um assistente." });

    // Turno 1: o Gemini pede para ler um arquivo.
    let (status, _, body) = chat_with_tools(&env, json!([sys, { "role": "user", "content": "resuma o projeto" }]), false).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let choice = &v["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(choice["message"]["content"], "Vou ler o arquivo.");
    let call = &choice["message"]["tool_calls"][0];
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "read");
    assert_eq!(serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap()).unwrap(), json!({ "filePath": "src/main.rs" }));
    let call_id = call["id"].as_str().unwrap().to_string();
    // O Gemini foi ensinado a chamar ferramentas, com a lista delas, uma vez só.
    let first = &ext.asks()[0].prompt;
    assert!(first.contains("[Ferramentas]") && first.contains("- read(filePath*: string) — Lê um arquivo do disco."), "{first}");

    // Turno 2: o opencode executou a ferramenta e devolveu o resultado.
    let history = json!([
        sys,
        { "role": "user", "content": "resuma o projeto" },
        { "role": "assistant", "content": "Vou ler o arquivo.", "tool_calls": [{ "id": call_id, "type": "function", "function": { "name": "read", "arguments": "{\"filePath\":\"src/main.rs\"}" } }] },
        { "role": "tool", "tool_call_id": call_id, "content": "fn main() {}" }
    ]);
    let (status, _, body) = chat_with_tools(&env, history, false).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert_eq!(v["choices"][0]["message"]["content"], "O projeto tem uma função main vazia.");
    assert!(v["choices"][0]["message"].get("tool_calls").is_none());

    let asks = ext.asks();
    assert_eq!(asks.len(), 2);
    assert_eq!(asks[1].new_chat, Some(false), "continua a mesma conversa do Gemini");
    assert!(asks[1].prompt.starts_with("[Resultado da ferramenta read]\nfn main() {}"), "{}", asks[1].prompt);
    assert!(!asks[1].prompt.contains("[Ferramentas]") && !asks[1].prompt.contains("Você é um assistente"), "o que o Gemini já tem não é reenviado");
}

#[tokio::test]
async fn several_calls_in_one_answer_and_streaming_tool_call_chunks() {
    let env = env().await;
    let two = "```tool\n{\"name\":\"read\",\"arguments\":{\"filePath\":\"a.rs\"}}\n```\n```tool\n{\"name\":\"read\",\"arguments\":{\"filePath\":\"b.rs\"}}\n```";
    let _ext = connect(&env, script(move |_, _| MockAction::Complete(two.into())));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);

    let (status, _, body) = chat_with_tools(&env, json!([{ "role": "user", "content": "leia a e b" }]), true).await;
    assert_eq!(status, 200);
    let chunks: Vec<Value> = body.lines().filter_map(|l| l.strip_prefix("data: ")).filter(|e| *e != "[DONE]").map(|e| serde_json::from_str(e).unwrap()).collect();
    let calls: Vec<&Value> = chunks.iter().filter_map(|c| c["choices"][0]["delta"]["tool_calls"].get(0)).collect();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0]["index"].as_u64(), calls[1]["index"].as_u64()), (Some(0), Some(1)));
    assert_ne!(calls[0]["id"], calls[1]["id"], "ids únicos");
    assert_eq!(calls[1]["function"]["name"], "read");
    assert!(serde_json::from_str::<Value>(calls[0]["function"]["arguments"].as_str().unwrap()).is_ok(), "argumentos completos num chunk só");
    assert!(chunks.iter().any(|c| c["choices"][0]["finish_reason"] == "tool_calls"));
    assert!(body.trim_end().ends_with("data: [DONE]"));
}

#[tokio::test]
async fn a_badly_formatted_call_gets_one_correction_request_in_the_same_gemini_chat() {
    let env = env().await;
    let ext = connect(
        &env,
        script(|_, n| {
            MockAction::Complete(if n == 0 {
                "```tool\n{\"name\": \"apagar_tudo\", \"arguments\": {}}\n```".into()
            } else {
                "```tool\n{\"name\": \"read\", \"arguments\": {\"filePath\": \"src/lib.rs\"}}\n```".into()
            })
        }),
    );
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);

    let (status, _, body) = chat_with_tools(&env, json!([{ "role": "user", "content": "x" }]), false).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "read");
    let asks = ext.asks();
    assert_eq!(asks.len(), 2);
    assert!(asks[1].prompt.contains("inválida") && asks[1].prompt.contains("`apagar_tudo` não existe"), "{}", asks[1].prompt);
    assert_eq!((asks[1].new_chat, &asks[1].conv), (Some(false), &asks[0].conv));
}

#[tokio::test]
async fn if_the_correction_also_fails_the_text_goes_back_with_a_note_and_never_a_bogus_call() {
    let env = env().await;
    let _ext = connect(&env, script(|_, _| MockAction::Complete("```tool\n{\"name\": \"read\", \"arguments\": {}}\n```".into())));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);
    let (status, _, body) = chat_with_tools(&env, json!([{ "role": "user", "content": "x" }]), false).await;
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    assert!(v["choices"][0]["message"].get("tool_calls").is_none());
    assert!(v["choices"][0]["message"]["content"].as_str().unwrap().contains("não consegui interpretar a chamada de ferramenta"));
}

#[tokio::test]
async fn a_tool_call_with_no_text_keeps_the_conversation_in_sync_for_the_next_turn() {
    let env = env().await;
    let only_call = "```tool\n{\"name\":\"read\",\"arguments\":{\"filePath\":\"a.rs\"}}\n```";
    let ext = connect(&env, script(move |_, n| MockAction::Complete(if n == 0 { only_call.into() } else { "pronto".into() })));
    assert!(env.bridge.wait_connected(Duration::from_secs(2)).await);

    let (_, _, body) = chat_with_tools(&env, json!([{ "role": "user", "content": "u" }]), false).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["choices"][0]["message"]["content"].is_null());
    let id = v["choices"][0]["message"]["tool_calls"][0]["id"].as_str().unwrap().to_string();
    let history = json!([
        { "role": "user", "content": "u" },
        { "role": "assistant", "content": null, "tool_calls": [{ "id": id, "type": "function", "function": { "name": "read", "arguments": "{\"filePath\":\"a.rs\"}" } }] },
        { "role": "tool", "tool_call_id": id, "content": "conteúdo" }
    ]);
    chat_with_tools(&env, history, false).await;
    let asks = ext.asks();
    assert_eq!(asks[1].new_chat, Some(false), "um assistente só com chamada não pode quebrar a continuidade");
    assert!(asks[1].prompt.starts_with("[Resultado da ferramenta read]\nconteúdo"));
}

#[tokio::test]
async fn a_cited_path_is_analyzed_and_attached_to_the_request() {
    let env = env().await;
    std::fs::create_dir_all(env.dir.path().join("loja/src")).unwrap();
    std::fs::write(env.dir.path().join("loja/src/Auth.php"), "<?php").unwrap();
    std::fs::write(env.dir.path().join("loja/.env"), "SENHA=hunter2\n").unwrap();
    let ext = connect(&env, script(|_, _| MockAction::Complete("ok".into())));
    let (status, _, _) = chat(&env, json!([{ "role": "user", "content": "analise loja por favor" }]), false).await;
    assert_eq!(status, 200);
    let prompt = ext.prompts().remove(0);
    assert!(prompt.contains("analise loja por favor") && prompt.contains("src/Auth.php"), "{prompt}");
    assert!(!prompt.contains("hunter2"), "{prompt}");
}

// ---------------------------------------------------------------------------------------------------------------------
// /v1/messages (o formato da Anthropic, para o Claude Code)

async fn messages(env: &Env, path: &str, body: Value) -> (u16, String, String) {
    let t = env.token.clone();
    http(env, "POST", path, Some(&t), None, Some(body)).await
}

fn claude_read_tool() -> Value {
    json!({ "name": "Read", "description": "Lê um arquivo.", "input_schema": { "type": "object", "properties": { "file_path": { "type": "string" } }, "required": ["file_path"] } })
}

#[tokio::test]
async fn messages_without_stream_returns_a_message() {
    let env = env().await;
    let _ext = connect(&env, script(|_, _| MockAction::Complete("Olá".into())));
    let (status, _, body) = messages(&env, "/v1/messages?beta=true", json!({ "model": "gemini-web", "max_tokens": 100, "messages": [{ "role": "user", "content": "oi" }] })).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["type"], "message");
    assert_eq!(v["content"][0], json!({ "type": "text", "text": "Olá" }));
    assert_eq!(v["stop_reason"], "end_turn");
}

#[tokio::test]
async fn messages_stream_sends_the_events_in_order() {
    let env = env().await;
    let _ext = connect(&env, script(|_, _| MockAction::Complete("Olá".into())));
    let (status, head, body) = messages(&env, "/v1/messages", json!({ "model": "gemini-web", "stream": true, "messages": [{ "role": "user", "content": "oi" }] })).await;
    assert_eq!(status, 200);
    assert!(head.to_lowercase().contains("text/event-stream"), "{head}");
    let order: Vec<usize> = ["message_start", "content_block_start", "text_delta", "content_block_stop", "message_delta", "message_stop"].iter().map(|k| body.find(k).unwrap_or_else(|| panic!("falta {k}: {body}"))).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{body}");
    assert!(body.contains("Olá"));
}

#[tokio::test]
async fn messages_turns_a_tool_block_into_tool_use() {
    let env = env().await;
    let _ext = connect(&env, script(|_, _| MockAction::Complete("```tool\n{\"name\":\"Read\",\"arguments\":{\"file_path\":\"a.txt\"}}\n```".into())));
    let (status, _, body) = messages(&env, "/v1/messages", json!({ "model": "gemini-web", "messages": [{ "role": "user", "content": "leia a.txt" }], "tools": [claude_read_tool()] })).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["stop_reason"], "tool_use");
    let block = v["content"].as_array().unwrap().iter().find(|b| b["type"] == "tool_use").unwrap();
    assert_eq!((block["name"].as_str(), &block["input"]), (Some("Read"), &json!({ "file_path": "a.txt" })));
}

#[tokio::test]
async fn messages_converts_a_heredoc_for_a_capitalized_write_tool() {
    let env = env().await;
    let _ext = connect(&env, script(|_, _| MockAction::Complete("Rode:\n```bash\ncat << 'EOF' > public/index.php\n<?php\nEOF\n```".into())));
    let write = json!({ "name": "Write", "description": "Escreve.", "input_schema": { "type": "object", "properties": { "file_path": { "type": "string" }, "content": { "type": "string" } }, "required": ["file_path", "content"] } });
    let (_, _, body) = messages(&env, "/v1/messages", json!({ "model": "gemini-web", "messages": [{ "role": "user", "content": "crie" }], "tools": [write] })).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    let block = v["content"].as_array().unwrap().iter().find(|b| b["type"] == "tool_use").unwrap_or_else(|| panic!("{body}"));
    assert_eq!(block["name"], "Write");
    assert_eq!(block["input"], json!({ "file_path": "public/index.php", "content": "<?php\n" }));
}

#[tokio::test]
async fn the_local_model_and_count_tokens_never_reach_gemini() {
    let env = env().await;
    let ext = connect(&env, script(|_, _| MockAction::Complete("não devia chegar".into())));
    let (status, _, body) = messages(&env, "/v1/messages", json!({ "model": "gemfix-local", "messages": [{ "role": "user", "content": "dê um título" }] })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["type"], "message");
    let (status, _, body) = messages(&env, "/v1/messages/count_tokens", json!({ "model": "gemini-web", "messages": [{ "role": "user", "content": "um dois três" }] })).await;
    assert_eq!(status, 200, "{body}");
    assert!(serde_json::from_str::<Value>(&body).unwrap()["input_tokens"].as_u64().unwrap() > 0);
    assert_eq!(ext.calls(), 0);
}

#[tokio::test]
async fn messages_needs_the_token_and_reports_errors_in_the_anthropic_shape() {
    let env = env().await;
    let (status, _, _) = http(&env, "POST", "/v1/messages", None, None, Some(json!({ "messages": [{ "role": "user", "content": "x" }] }))).await;
    assert_eq!(status, 401);
    let (status, _, body) = messages(&env, "/v1/messages", json!({ "model": "gemini-web", "messages": [{ "role": "user", "content": "x" }] })).await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["type"], "error");
    let (status, _, body) = messages(&env, "/v1/messages", json!({ "model": "gemini-web" })).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["type"], "invalid_request_error");
}

#[tokio::test]
async fn a_refusal_to_use_tools_gets_one_automatic_correction() {
    let env = env().await;
    let ext = connect(&env, script(|_, n| {
        if n == 0 {
            MockAction::Complete("Não tenho ferramentas de leitura de arquivos. Envie o conteúdo do README.".into())
        } else {
            MockAction::Complete("```tool\n{\"name\":\"read\",\"arguments\":{\"filePath\":\"README.md\"}}\n```".into())
        }
    }));
    let (status, _, body) = chat_with_tools(&env, json!([{ "role": "user", "content": "resuma o projeto" }]), false).await;
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["choices"][0]["finish_reason"], "tool_calls", "{body}");
    assert_eq!(v["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "read");
    assert_eq!(ext.calls(), 2);
    assert!(ext.prompts()[1].contains("Você TEM"), "{}", ext.prompts()[1]);
}

#[tokio::test]
async fn a_plain_answer_is_not_corrected() {
    let env = env().await;
    let ext = connect(&env, script(|_, _| MockAction::Complete("Pronto, é só isso.".into())));
    let (_, _, body) = chat_with_tools(&env, json!([{ "role": "user", "content": "oi" }]), false).await;
    assert_eq!(content_of(&body), "Pronto, é só isso.");
    assert_eq!(ext.calls(), 1);
}

#[tokio::test]
async fn health_says_the_server_speaks_messages() {
    let env = env().await;
    let (status, _, body) = http(&env, "GET", "/health", None, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "ok": true, "messages": true }));
}

#[tokio::test]
async fn a_credential_in_the_conversation_is_removed_instead_of_blocking_every_message() {
    let env = env().await;
    let ext = connect(&env, script(|_, _| MockAction::Complete("oi!".into())));
    let history = "veja o compose:\nDB_HOST: db\nDB_PASSWORD: 'abcdefghijklmnopqrstu'\nfim do arquivo";
    let (status, _, body) = chat(&env, json!([{ "role": "user", "content": history }]), false).await;
    assert_eq!(status, 200, "{body}");
    let prompt = ext.prompts().remove(0);
    assert!(prompt.contains("DB_HOST: db") && prompt.contains("fim do arquivo"), "{prompt}");
    assert!(!prompt.contains("abcdefghijklmnopqrstu") && prompt.contains("[gemfix: linha removida"), "{prompt}");
}
