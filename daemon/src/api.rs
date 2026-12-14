//! Servidor compatível com a API da OpenAI, para usar o Gemini do site em ferramentas como o opencode.
//!
//! `POST /v1/chat/completions` (com ou sem `stream`) e `GET /v1/models`, só em `127.0.0.1`. A pergunta vai ao Gemini
//! pela extensão (o [`Bridge`]), uma por vez. Não há chamada de ferramentas: o Gemini do site responde em texto.
//!
//! Para não gastar tokens à toa, o servidor lembra o que já mandou ao Gemini em cada conversa. O opencode reenvia o
//! histórico inteiro a cada turno, mas o Gemini já o tem na conversa dele: só as mensagens novas vão. Se o histórico não
//! bate (conversa nova, editada ou reaberta), abre uma conversa nova no Gemini e manda tudo de novo.
//!
//! Segurança: exige `Authorization: Bearer <token>` (o token de sessão do gemfix) e confere o cabeçalho `Host`, para que
//! uma página web não use isto (nem por DNS rebinding). Não envia nenhum cabeçalho CORS.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::bridge::{Bridge, BridgeError, Chat};
use crate::prompt::estimate_tokens;
use crate::safety;

/// O nome do único modelo exposto.
pub const MODEL_ID: &str = "gemini-web";

const MAX_HEADERS: usize = 64 * 1024;
const MAX_BODY: usize = 32 * 1024 * 1024;
const KEEPALIVE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct ApiConfig {
    /// Precisa ser de loopback.
    pub addr: SocketAddr,
    pub token: String,
    /// Quanto esperar o Gemini terminar cada resposta (`api_timeout_s` da configuração).
    pub ask_timeout: Duration,
    /// Imprime uma linha por pedido no stderr (só para `gemfix serve`; a TUI do opencode não pode ser suja).
    pub verbose: bool,
    /// A pasta do projeto: os caminhos que o usuário cita na mensagem são resolvidos a partir dela.
    pub root: std::path::PathBuf,
}

pub struct Api {
    local_addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl Api {
    pub async fn start(bridge: Arc<Bridge>, cfg: ApiConfig) -> Result<Api> {
        if !cfg.addr.ip().is_loopback() {
            bail!("o servidor da API só escuta em 127.0.0.1 (recebi {})", cfg.addr.ip());
        }
        if cfg.token.len() < 16 {
            bail!("o token de sessão é curto demais (mínimo 16 caracteres)");
        }
        let listener = TcpListener::bind(cfg.addr).await.with_context(|| format!("não consegui abrir {}", cfg.addr))?;
        let local_addr = listener.local_addr()?;
        let state = Arc::new(State { bridge, cfg, sessions: Mutex::new(HashMap::new()) });
        let handle = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let state = state.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_connection(&state, stream).await {
                                debug!("conexão da API terminou: {e}");
                            }
                        });
                    }
                    Err(e) => {
                        warn!("accept da API falhou: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });
        Ok(Api { local_addr, handle })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.local_addr)
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Qual geração do opencode vai usar a configuração: os dois formatos são diferentes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpencodeMajor {
    /// 1.x (`provider`, `npm`, `options`, `agent`).
    V1,
    /// 2.x (`providers`, `package`, `settings`, `agents`, `permissions` em lista).
    V2,
}

impl OpencodeMajor {
    /// De "opencode v2.5.1" ou "1.19.6".
    pub fn from_version(text: &str) -> OpencodeMajor {
        let digits: String = text.trim().trim_start_matches(|c: char| !c.is_ascii_digit()).chars().take_while(char::is_ascii_digit).collect();
        if digits.parse::<u32>().is_ok_and(|n| n >= 2) { OpencodeMajor::V2 } else { OpencodeMajor::V1 }
    }
}

/// O prompt do agente. Curto de propósito: cada token vai na caixa de mensagem do Gemini. O texto que ensina o Gemini a
/// chamar as ferramentas é acrescentado pelo servidor, uma vez por conversa.
pub const AGENT_PROMPT: &str = "Você é um assistente de programação no terminal do usuário e tem acesso ao projeto dele pelas ferramentas. Para entender o projeto, leia os arquivos com as ferramentas em vez de supor (comece por README, manifestos e pela estrutura de pastas). Responda em português, de forma direta e curta, com código em blocos markdown quando ajudar. Nunca peça nem mostre chaves, senhas ou conteúdo de .env.";

/// A configuração do opencode que aponta para este servidor. O opencode aceita isto inteiro por
/// `OPENCODE_CONFIG_CONTENT`, então nenhum arquivo seu é alterado.
///
/// O agente `gemini` é enxuto: o prompt padrão do opencode tem ~9 mil tokens (regras, skills do ~/.claude) e afoga a
/// mensagem do usuário na caixa do Gemini. Ler (`read`, `glob`, `grep`) é livre; alterar (`edit`, `write`) e rodar
/// comandos pedem a sua aprovação no próprio opencode. O pedido de título, que viraria uma segunda conversa no Gemini,
/// fica desligado.
pub fn opencode_config(base_url: &str, token: &str, major: OpencodeMajor) -> Value {
    let model = format!("gemfix/{MODEL_ID}");
    match major {
        OpencodeMajor::V1 => {
            let on = ["read", "glob", "grep", "list", "edit", "write", "bash"];
            let off = ["patch", "skill", "task", "todowrite", "todoread", "webfetch"];
            let tools: serde_json::Map<String, Value> = on.iter().map(|t| ((*t).to_string(), Value::Bool(true))).chain(off.iter().map(|t| ((*t).to_string(), Value::Bool(false)))).collect();
            json!({
                "$schema": "https://opencode.ai/config.json",
                "provider": { "gemfix": {
                    "npm": "@ai-sdk/openai-compatible",
                    "name": "Gemini (site, via gemfix)",
                    "options": { "baseURL": base_url, "apiKey": token },
                    "models": { MODEL_ID: { "name": "Gemini web" } }
                } },
                "model": model,
                "small_model": model,
                "default_agent": "gemini",
                "agent": {
                    "gemini": { "description": "Gemini do site, com as ferramentas do opencode", "mode": "primary", "prompt": AGENT_PROMPT, "tools": tools },
                    "title": { "disable": true }
                },
                "permission": { "edit": "ask", "bash": "ask", "webfetch": "deny", "skill": "deny" }
            })
        }
        OpencodeMajor::V2 => {
            // Regras em ordem; vale a última que combina. Tudo negado, e depois o que o agente pode fazer.
            let rule = |action: &str, resource: &str, effect: &str| json!({ "action": action, "resource": resource, "effect": effect });
            let permissions = json!([
                rule("*", "*", "deny"),
                rule("read", "*", "allow"),
                rule("glob", "*", "allow"),
                rule("grep", "*", "allow"),
                rule("edit", "*", "ask"),
                rule("shell", "*", "ask"),
                // Segredos: nem o opencode lê (o gemfix também recusa enviá-los ao Gemini).
                rule("read", "*.env", "deny"),
                rule("read", "*.env.*", "deny"),
                rule("read", "*.pem", "deny"),
                rule("read", "*.key", "deny"),
            ]);
            json!({
                "providers": { "gemfix": {
                    "name": "Gemini (site, via gemfix)",
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": { "baseURL": base_url, "apiKey": token },
                    "models": { MODEL_ID: { "name": "Gemini web" } }
                } },
                "model": model,
                "default_agent": "gemini",
                "agents": {
                    "gemini": { "description": "Gemini do site, com as ferramentas do opencode", "mode": "primary", "system": AGENT_PROMPT, "permissions": permissions },
                    "title": { "disabled": true }
                }
            })
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------

struct State {
    bridge: Arc<Bridge>,
    cfg: ApiConfig,
    /// Uma entrada por conversa; a trava fica presa durante o pedido, então o Gemini recebe um de cada vez.
    sessions: Mutex<HashMap<u64, Sess>>,
}

#[derive(Default)]
struct Sess {
    /// Quantas mensagens da conversa o Gemini já tem (as enviadas mais a resposta dele).
    sent: usize,
    /// Impressão digital das mensagens que não são do assistente, nessas `sent` posições.
    fp: u64,
    started: bool,
}

struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct HttpError(u16, String);

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

async fn read_request(stream: &mut TcpStream) -> Result<Req, HttpError> {
    let bad = |m: &str| HttpError(400, m.to_string());
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADERS {
            return Err(bad("cabeçalhos grandes demais"));
        }
        let n = tokio::time::timeout(Duration::from_secs(15), stream.read(&mut chunk))
            .await
            .map_err(|_| bad("tempo esgotado lendo o pedido"))?
            .map_err(|_| bad("erro de leitura"))?;
        if n == 0 {
            return Err(bad("conexão fechada"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    if method.is_empty() || target.is_empty() {
        return Err(bad("pedido inválido"));
    }
    let path = target.split('?').next().unwrap_or_default().to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    if headers.get("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        return Err(HttpError(411, "envie o corpo com Content-Length".into()));
    }
    let length: usize = headers.get("content-length").map_or(Ok(0), |v| v.parse()).map_err(|_| bad("Content-Length inválido"))?;
    if length > MAX_BODY {
        return Err(HttpError(413, "corpo grande demais".into()));
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < length {
        let n = tokio::time::timeout(Duration::from_secs(30), stream.read(&mut chunk))
            .await
            .map_err(|_| bad("tempo esgotado lendo o corpo"))?
            .map_err(|_| bad("erro de leitura"))?;
        if n == 0 {
            return Err(bad("corpo incompleto"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Ok(Req { method, path, headers, body })
}

async fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        reason(status),
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

fn error_body(message: &str, kind: &str) -> Value {
    json!({ "error": { "message": message, "type": kind, "code": null } })
}

async fn write_json(stream: &mut TcpStream, status: u16, value: &Value) -> std::io::Result<()> {
    write_response(stream, status, "application/json; charset=utf-8", value.to_string().as_bytes()).await
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn handle_connection(state: &State, mut stream: TcpStream) -> std::io::Result<()> {
    let port = stream.local_addr()?.port();
    let req = match read_request(&mut stream).await {
        Ok(r) => r,
        Err(HttpError(status, message)) => return write_json(&mut stream, status, &error_body(&message, "invalid_request_error")).await,
    };

    // DNS rebinding: uma página web pode apontar um nome dela para 127.0.0.1. O Host dela seria outro.
    let host = req.headers.get("host").map(|h| h.to_ascii_lowercase()).unwrap_or_default();
    let allowed = [format!("127.0.0.1:{port}"), format!("localhost:{port}"), "127.0.0.1".into(), "localhost".into()];
    if !allowed.contains(&host) {
        return write_json(&mut stream, 403, &error_body("Host não permitido", "forbidden")).await;
    }
    if req.method == "OPTIONS" {
        return write_json(&mut stream, 403, &error_body("CORS não é permitido", "forbidden")).await;
    }
    if req.path == "/health" && req.method == "GET" {
        return write_json(&mut stream, 200, &json!({ "ok": true, "messages": true })).await;
    }

    let bearer = req.headers.get("authorization").and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").trim();
    if !constant_time_eq(bearer, &state.cfg.token) {
        return write_json(&mut stream, 401, &error_body("token inválido (use o de `gemfix token` como apiKey)", "invalid_api_key")).await;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/v1/models") => {
            let model = json!({ "id": MODEL_ID, "object": "model", "created": 0, "owned_by": "gemfix" });
            write_json(&mut stream, 200, &json!({ "object": "list", "data": [model] })).await
        }
        ("POST", "/v1/chat/completions") => chat(state, &req, &mut stream).await,
        ("POST", "/v1/messages") => messages(state, &req, &mut stream).await,
        ("POST", "/v1/messages/count_tokens") => count_tokens(&req, &mut stream).await,
        (_, "/v1/models" | "/v1/chat/completions" | "/v1/messages" | "/v1/messages/count_tokens") => write_json(&mut stream, 405, &error_body("método não permitido", "invalid_request_error")).await,
        _ => write_json(&mut stream, 404, &error_body("rota desconhecida", "not_found")).await,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// As mensagens

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flat {
    pub role: String,
    pub text: String,
    /// Em resultados de ferramenta: o nome da ferramenta que foi chamada.
    pub tool: Option<String>,
}

/// `content` pode ser texto, uma lista de partes (`{"type":"text","text":...}`) ou nulo.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| match p {
                Value::String(s) => Some(s.as_str()),
                _ => p.get("text").and_then(Value::as_str),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Uma chamada de ferramenta como o Gemini a escreve (e como ela volta ao histórico quando a conversa recomeça).
fn call_block(name: &str, arguments: &Value) -> String {
    format!("```tool\n{}\n```", json!({ "name": name, "arguments": arguments }))
}

pub fn flatten(messages: &Value) -> Option<Vec<Flat>> {
    let list = messages.as_array()?;
    let mut names: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    for m in list {
        let role = m.get("role")?.as_str()?.to_string();
        let mut text = content_text(m.get("content").unwrap_or(&Value::Null));
        let mut tool = None;
        if role == "assistant" {
            // As chamadas de ferramenta do assistente voltam como os blocos que o Gemini escreveu.
            for call in m.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
                let name = call.pointer("/function/name").and_then(Value::as_str).unwrap_or("?");
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    names.insert(id.to_string(), name.to_string());
                }
                let raw = call.pointer("/function/arguments");
                let arguments = match raw {
                    Some(Value::String(s)) => serde_json::from_str(s).unwrap_or_else(|_| json!(s)),
                    Some(v) => v.clone(),
                    None => json!({}),
                };
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&call_block(name, &arguments));
            }
        } else if role == "tool" {
            tool = m.get("tool_call_id").and_then(Value::as_str).and_then(|id| names.get(id)).cloned();
        }
        if text.trim().is_empty() && role == "assistant" {
            continue;
        }
        out.push(Flat { role, text, tool });
    }
    Some(out)
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(0x0100_0000_01b3);
}

/// Impressão digital das mensagens que não são do assistente (o texto do assistente pode voltar um pouco diferente).
fn fingerprint(msgs: &[Flat]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for m in msgs.iter().filter(|m| m.role != "assistant") {
        fnv(&mut h, m.role.as_bytes());
        fnv(&mut h, m.text.as_bytes());
    }
    h
}

/// O que identifica a conversa: o prompt de sistema e a primeira mensagem do usuário.
fn conversation_key(msgs: &[Flat]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for m in msgs.iter().filter(|m| m.role == "system" || m.role == "developer") {
        fnv(&mut h, m.text.as_bytes());
    }
    if let Some(first) = msgs.iter().find(|m| m.role == "user") {
        fnv(&mut h, first.text.as_bytes());
    }
    h
}

/// Um resultado de ferramenta maior que isto é cortado: cabe na caixa de mensagem do Gemini.
const MAX_TOOL_RESULT_CHARS: usize = 30_000;

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}\n[gemfix: resultado cortado; faltam {} caracteres]", text.chars().count() - max)
}

/// O texto enviado ao Gemini. `full`: a conversa inteira (conversa nova); senão, só as mensagens novas.
/// `tools`: o texto que ensina o Gemini a chamar ferramentas; entra logo depois das instruções do sistema.
pub fn render(msgs: &[&Flat], full: bool, tools: Option<&str>) -> String {
    if !full && msgs.len() == 1 && msgs[0].role == "user" {
        return msgs[0].text.clone();
    }
    let mut parts = Vec::new();
    let mut tools_at = None;
    for m in msgs {
        let label = match m.role.as_str() {
            "system" | "developer" => "[Instruções do sistema: siga-as durante toda a conversa]".to_string(),
            "user" => "[Mensagem do usuário]".to_string(),
            "assistant" => "[Resposta anterior do assistente]".to_string(),
            "tool" => format!("[Resultado da ferramenta {}]", m.tool.as_deref().unwrap_or("?")),
            other => other.to_string(),
        };
        let text = if m.role == "tool" { cut(&m.text, MAX_TOOL_RESULT_CHARS) } else { m.text.clone() };
        parts.push(format!("{label}\n{text}"));
        if matches!(m.role.as_str(), "system" | "developer") {
            tools_at = Some(parts.len());
        }
    }
    if full {
        if let Some(t) = tools {
            parts.insert(tools_at.unwrap_or(0), t.to_string());
        }
    } else if msgs.iter().any(|m| m.role == "tool") {
        parts.push("(Continue a tarefa: chame mais ferramentas em blocos ```tool, ou, se já tem o que precisa, responda ao usuário em texto normal, sem bloco.)".to_string());
    }
    parts.join("\n\n")
}

// ---------------------------------------------------------------------------------------------------------------------
// Ferramentas
//
// O Gemini do site não tem chamada de funções. O servidor descreve as ferramentas do cliente num texto curto e o Gemini
// as chama escrevendo blocos de código ```tool com JSON; o servidor os converte em `tool_calls`. O cliente (opencode)
// executa a ferramenta, com as permissões dele, e o resultado volta como uma mensagem `tool`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub kind: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub params: Vec<Param>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    pub arguments: Value,
}

fn first_sentence(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or("").trim();
    let end = line.find(". ").map_or(line.len(), |i| i + 1);
    let sentence = &line[..end];
    if sentence.chars().count() > 160 {
        format!("{}…", sentence.chars().take(160).collect::<String>())
    } else {
        sentence.to_string()
    }
}

fn kind_of(schema: &Value) -> String {
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        return options.iter().filter_map(Value::as_str).map(|o| format!("\"{o}\"")).collect::<Vec<_>>().join("|");
    }
    match schema.get("type") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("|"),
        _ => "any".to_string(),
    }
}

pub fn parse_tools(body: &Value) -> Vec<ToolDef> {
    let mut out = Vec::new();
    for t in body.get("tools").and_then(Value::as_array).into_iter().flatten() {
        let Some(f) = t.get("function") else { continue };
        let Some(name) = f.get("name").and_then(Value::as_str) else { continue };
        // Ferramentas de gestão do próprio opencode (worktrees, sessões): não servem ao Gemini e só gastam tokens.
        if name.starts_with("opencode_") {
            continue;
        }
        let schema = f.get("parameters").cloned().unwrap_or(Value::Null);
        let required: Vec<&str> = schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        let params = schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| Param { name: k.clone(), kind: kind_of(v), required: required.contains(&k.as_str()) })
            .collect();
        out.push(ToolDef { name: name.to_string(), description: first_sentence(f.get("description").and_then(Value::as_str).unwrap_or("")), params });
    }
    out
}

/// Um valor de exemplo para o argumento, só para o Gemini ver a forma.
fn example_value(p: &Param) -> Value {
    match p.kind.as_str() {
        "number" | "integer" => json!(1),
        "boolean" => json!(true),
        "string" if p.name.contains("path") || p.name.to_ascii_lowercase().contains("file") => json!("src/main.rs"),
        "string" => json!("..."),
        _ => json!("..."),
    }
}

/// O texto que ensina o Gemini a usar as ferramentas. Curto: vai na caixa de mensagem dele. O exemplo usa uma ferramenta
/// real da lista (`read`, se houver) com os nomes de argumento verdadeiros: o Gemini copia o que vê.
pub fn tools_prompt(tools: &[ToolDef]) -> String {
    let example = tools.iter().find(|t| t.name == "read").or_else(|| tools.first()).map(|t| {
        let args: serde_json::Map<String, Value> = t.params.iter().filter(|p| p.required).map(|p| (p.name.clone(), example_value(p))).collect();
        format!("```tool\n{}\n```", json!({ "name": t.name, "arguments": args }))
    });
    let mut out = format!(
        "[Ferramentas] Você pode ler e alterar o projeto do usuário com as ferramentas abaixo. Para usar uma, escreva um bloco de código com a linguagem `tool` contendo JSON, assim:\n\n{}\n\nRegras: um bloco por chamada (pode haver vários seguidos). Depois dos blocos, não escreva mais nada e espere: o resultado vem na próxima mensagem. Não invente o conteúdo de arquivos: leia-os. Quando tiver o que precisa, responda ao usuário em texto normal, sem bloco `tool`. Nunca escreva comandos como `cat << EOF > arquivo` (nem blocos bash) para o usuário rodar: chame a ferramenta de escrita. Aplique as mudanças você mesmo com `edit` ou `write`; nunca peça para o usuário copiar e colar. Você tem acesso ao projeto só por estas ferramentas; nunca diga que não tem acesso nem peça arquivos ao usuário. Use apenas estas ferramentas, com estes nomes de argumento (obrigatórios marcados com *):\n",
        example.unwrap_or_default()
    );
    for t in tools {
        let params: Vec<String> = t.params.iter().map(|p| format!("{}{}: {}", p.name, if p.required { "*" } else { "" }, p.kind)).collect();
        out.push_str(&format!("- {}({}) — {}\n", t.name, params.join(", "), t.description));
    }
    out.trim_end().to_string()
}

/// Separa o texto da resposta das chamadas de ferramenta. `Err` descreve o que está errado, para o Gemini corrigir.
///
/// Uma chamada é um bloco de código cujo JSON tem `name` e `arguments`. O rótulo ```tool nem sempre sobrevive à conversão
/// da página do Gemini (o bloco chega como ``` simples), então vale qualquer bloco cujo `name` seja uma ferramenta
/// conhecida; um bloco com outro JSON, ou de outra linguagem, é texto comum e fica na resposta.
pub fn parse_calls(text: &str, tools: &[ToolDef]) -> Result<(String, Vec<Call>), String> {
    const FENCE: &str = "```";
    let mut visible = String::new();
    let mut calls = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(FENCE) {
        let after = &rest[i + FENCE.len()..];
        let line_end = after.find('\n').unwrap_or(after.len());
        let explicit = after[..line_end].trim().eq_ignore_ascii_case("tool");
        let body_start = (line_end + 1).min(after.len());
        let Some(close) = after[body_start..].find(FENCE) else {
            if explicit {
                return Err("o bloco ```tool não foi fechado com ```".into());
            }
            break; // um ``` sem fim: o resto é texto
        };
        let block_end = body_start + close + FENCE.len();
        let parsed = serde_json::from_str::<Value>(after[body_start..body_start + close].trim());
        let known = |v: &Value| v.get("name").and_then(Value::as_str).is_some_and(|n| tools.iter().any(|t| t.name == n));
        if !explicit && !parsed.as_ref().is_ok_and(known) {
            visible.push_str(&rest[..i + FENCE.len() + block_end]);
            rest = &after[block_end..];
            continue;
        }
        visible.push_str(&rest[..i]);
        let value = parsed.map_err(|e| format!("o JSON do bloco ```tool é inválido ({e})"))?;
        calls.push(build_call(&value, tools)?);
        rest = &after[block_end..];
    }
    visible.push_str(rest);
    let (visible, bare) = extract_bare_calls(&visible, tools)?;
    calls.extend(bare);
    Ok((visible.trim().to_string(), calls))
}

/// Uma chamada a partir do JSON `{"name", "arguments"}`; `Err` descreve o que está errado, para o Gemini corrigir.
fn build_call(value: &Value, tools: &[ToolDef]) -> Result<Call, String> {
    let name = value.get("name").and_then(Value::as_str).ok_or("falta o campo \"name\" no bloco ```tool")?;
    let tool = tools.iter().find(|t| t.name == name).ok_or_else(|| {
        format!("a ferramenta `{name}` não existe; use uma destas: {}", tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "))
    })?;
    let arguments = match value.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(Value::String(s)) => serde_json::from_str(s).map_err(|_| format!("os \"arguments\" de `{name}` precisam ser um objeto JSON"))?,
        Some(v) => v.clone(),
    };
    let object = arguments.as_object().ok_or_else(|| format!("os \"arguments\" de `{name}` precisam ser um objeto JSON"))?;
    if let Some(missing) = tool.params.iter().find(|p| p.required && !object.contains_key(&p.name)) {
        let needed: Vec<&str> = tool.params.iter().filter(|p| p.required).map(|p| p.name.as_str()).collect();
        return Err(format!("`{name}` precisa do argumento `{}` (obrigatórios: {})", missing.name, needed.join(", ")));
    }
    Ok(Call { name: name.to_string(), arguments })
}

/// O Gemini às vezes escreve a chamada como JSON cru, sem o bloco de código: um objeto que começa uma linha, com só
/// `name` (de uma ferramenta conhecida) e `arguments`. Qualquer outro JSON, ou um que apareça no meio de uma frase, é texto.
fn extract_bare_calls(text: &str, tools: &[ToolDef]) -> Result<(String, Vec<Call>), String> {
    let mut visible = String::new();
    let mut calls = Vec::new();
    let mut pos = 0;
    while pos < text.len() {
        let line_end = text[pos..].find('\n').map_or(text.len(), |i| pos + i + 1);
        let line = &text[pos..line_end];
        if line.trim_start().starts_with('{') {
            let start = pos + (line.len() - line.trim_start().len());
            let mut stream = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
            if let Some(Ok(value)) = stream.next() {
                let end = start + stream.byte_offset();
                let only_call_keys = value.as_object().is_some_and(|o| o.keys().all(|k| k == "name" || k == "arguments"));
                let known = value.get("name").and_then(Value::as_str).is_some_and(|n| tools.iter().any(|t| t.name == n));
                let rest_of_line = text[end..].split('\n').next().unwrap_or("");
                if only_call_keys && known && rest_of_line.trim().is_empty() {
                    calls.push(build_call(&value, tools)?);
                    visible.push_str(&text[pos..pos.min(start)]);
                    pos = text[end..].find('\n').map_or(text.len(), |i| end + i + 1);
                    continue;
                }
            }
        }
        visible.push_str(line);
        pos = line_end;
    }
    Ok((visible, calls))
}

// ---------------------------------------------------------------------------------------------------------------------
// /v1/chat/completions

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn sse(value: &Value) -> String {
    format!("data: {value}\n\n")
}

fn completion_chunk(id: &str, created: u64, delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": id, "object": "chat.completion.chunk", "created": created, "model": MODEL_ID,
        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }]
    })
}

/// O texto em pedaços (a resposta chega inteira da extensão; o cliente a recebe em partes, como num streaming).
fn pieces(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        current.push(ch);
        if current.chars().count() >= 160 && ch.is_whitespace() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn status_for(error: &BridgeError) -> (u16, &'static str) {
    match error {
        BridgeError::NotConnected => (503, "server_error"),
        BridgeError::Secret(_) => (400, "invalid_request_error"),
        _ => (502, "server_error"),
    }
}

/// A resposta de `GET /health` (o texto HTTP inteiro) diz que o servidor entende `/v1/messages`? Um servidor de uma versão
/// anterior responde só `{"ok":true}`: quem o reaproveita para o Claude Code leva um 404 que parece "problema no modelo".
pub fn health_supports_messages(response: &str) -> bool {
    let body = response.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    serde_json::from_str::<Value>(body.trim()).ok().and_then(|v| v.get("messages").and_then(Value::as_bool)).unwrap_or(false)
}

/// O resultado de um pedido ao Gemini, com as contagens que os dois formatos de resposta (OpenAI e Anthropic) mostram.
struct Outcome {
    reply: Reply,
    prompt_tokens: usize,
    completion_tokens: usize,
}

/// O miolo comum aos dois formatos: escolhe o que enviar (conversa nova ou só o que mudou), espera o Gemini e anota a
/// conversa. `keepalive`: onde escrever (e o quê) a cada `KEEPALIVE` enquanto espera, para o cliente não achar que a
/// conexão morreu. `Ok(None)`: o cliente foi embora esperando.
async fn complete(state: &State, msgs: &[Flat], tools: &[ToolDef], mut keepalive: Option<(&mut TcpStream, &'static [u8])>) -> std::io::Result<Option<Result<Outcome, BridgeError>>> {
    // Uma conversa por vez: a trava vale até a resposta voltar, e o Gemini recebe um pedido de cada vez.
    let mut sessions = state.sessions.lock().await;
    let key = conversation_key(msgs);
    let sess = sessions.entry(key).or_default();
    let continuing = sess.started && msgs.len() > sess.sent && fingerprint(&msgs[..sess.sent]) == sess.fp;
    let delta: Vec<&Flat> = if continuing { msgs[sess.sent..].iter().filter(|m| m.role != "assistant").collect() } else { msgs.iter().collect() };
    let (continuing, delta) = if continuing && delta.is_empty() { (false, msgs.iter().collect()) } else { (continuing, delta) };
    let tools_text = (!tools.is_empty()).then(|| tools_prompt(tools));
    let attached = with_attachments(&delta, &state.cfg.root);
    let delta: Vec<&Flat> = attached.iter().collect();
    let prompt = render(&delta, !continuing, tools_text.as_deref());
    // Um trecho que parece segredo viraria um erro em TODA mensagem seguinte (o cliente reenvia a conversa): tira só
    // as linhas suspeitas e segue.
    let (prompt, removed) = crate::safety::redact_secrets(&prompt);
    if state.cfg.verbose && !removed.is_empty() {
        eprintln!("! {} trecho(s) com credencial removido(s) do pedido: {}", removed.len(), removed.join(", "));
    }
    let conv = format!("api-{key:016x}");
    let prompt_tokens = estimate_tokens(&prompt);
    if state.cfg.verbose {
        eprintln!("→ pedido: ~{prompt_tokens} tokens, {} ({conv})", if continuing { "continua a conversa" } else { "conversa nova no Gemini" });
    }

    let chat = Chat { conv: Some(&conv), new_chat: Some(!continuing), retry_timeout: false };
    let work = answer(&state.bridge, &prompt, state.cfg.ask_timeout, chat, &conv, tools, &state.cfg.root);
    tokio::pin!(work);
    let mut tick = tokio::time::interval(KEEPALIVE);
    tick.tick().await;
    let result = loop {
        tokio::select! {
            r = &mut work => break r,
            _ = tick.tick() => {
                if let Some((stream, bytes)) = keepalive.as_mut() {
                    if stream.write_all(bytes).await.is_err() {
                        return Ok(None); // o cliente foi embora
                    }
                }
            }
        }
    };

    Ok(Some(match result {
        Ok(reply) => {
            sess.started = true;
            // A resposta do assistente (texto ou chamadas) vira UMA mensagem no próximo pedido do cliente.
            sess.sent = msgs.len() + usize::from(!reply.visible.trim().is_empty() || !reply.calls.is_empty());
            sess.fp = fingerprint(msgs);
            let completion_tokens = estimate_tokens(&reply.raw);
            if state.cfg.verbose {
                let what = if reply.calls.is_empty() { String::new() } else { format!(", {} chamada(s): {}", reply.calls.len(), reply.calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")) };
                eprintln!("← resposta: ~{completion_tokens} tokens{what}");
            }
            Ok(Outcome { reply, prompt_tokens, completion_tokens })
        }
        Err(e) => {
            if state.cfg.verbose {
                eprintln!("✘ {e}");
            }
            Err(e)
        }
    }))
}

async fn chat(state: &State, req: &Req, stream: &mut TcpStream) -> std::io::Result<()> {
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return write_json(stream, 400, &error_body(&format!("JSON inválido: {e}"), "invalid_request_error")).await,
    };
    let Some(msgs) = body.get("messages").and_then(flatten).filter(|m| !m.is_empty()) else {
        return write_json(stream, 400, &error_body("`messages` ausente ou inválido", "invalid_request_error")).await;
    };
    let streaming = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    dump_request(req);
    let tools = parse_tools(&body);

    let id = format!("chatcmpl-{:x}", now_secs() ^ conversation_key(&msgs));
    let created = now_secs();
    if streaming {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(sse(&completion_chunk(&id, created, json!({ "role": "assistant", "content": "" }), None)).as_bytes()).await?;
        stream.flush().await?;
    }
    let keepalive = streaming.then_some((&mut *stream, &b": gemfix aguardando o Gemini\n\n"[..]));
    let Some(result) = complete(state, &msgs, &tools, keepalive).await? else { return Ok(()) };

    match result {
        Ok(Outcome { reply, prompt_tokens, completion_tokens }) => {
            let usage = json!({ "prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens, "total_tokens": prompt_tokens + completion_tokens });
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let calls: Vec<Value> = reply
                .calls
                .iter()
                .enumerate()
                .map(|(i, c)| json!({ "id": format!("call_{nanos:x}{i}"), "type": "function", "function": { "name": c.name, "arguments": c.arguments.to_string() } }))
                .collect();
            let finish = if calls.is_empty() { "stop" } else { "tool_calls" };
            if streaming {
                for piece in pieces(&reply.visible) {
                    stream.write_all(sse(&completion_chunk(&id, created, json!({ "content": piece }), None)).as_bytes()).await?;
                }
                for (i, call) in calls.iter().enumerate() {
                    let mut delta = call.clone();
                    delta["index"] = json!(i);
                    stream.write_all(sse(&completion_chunk(&id, created, json!({ "tool_calls": [delta] }), None)).as_bytes()).await?;
                }
                stream.write_all(sse(&completion_chunk(&id, created, json!({}), Some(finish))).as_bytes()).await?;
                let usage_chunk = json!({ "id": id, "object": "chat.completion.chunk", "created": created, "model": MODEL_ID, "choices": [], "usage": usage });
                stream.write_all(sse(&usage_chunk).as_bytes()).await?;
                stream.write_all(b"data: [DONE]\n\n").await?;
                stream.flush().await
            } else {
                let mut message = json!({ "role": "assistant", "content": reply.visible });
                if !calls.is_empty() {
                    message["tool_calls"] = json!(calls);
                    if reply.visible.is_empty() {
                        message["content"] = Value::Null;
                    }
                }
                let value = json!({
                    "id": id, "object": "chat.completion", "created": created, "model": MODEL_ID,
                    "choices": [{ "index": 0, "message": message, "finish_reason": finish }],
                    "usage": usage
                });
                write_json(stream, 200, &value).await
            }
        }
        Err(e) => {
            let (status, kind) = status_for(&e);
            let body = error_body(&e.to_string(), kind);
            if streaming {
                stream.write_all(sse(&body).as_bytes()).await?;
                stream.write_all(b"data: [DONE]\n\n").await?;
                stream.flush().await
            } else {
                write_json(stream, status, &body).await
            }
        }
    }
}

fn anthropic_error(kind: &str, message: &str) -> Value {
    crate::anthropic::error_json(kind, message)
}

/// A resposta do modelo "pequeno" do Claude Code (título, classificação): local, sem gastar o Gemini.
const LOCAL_REPLY: &str = "ok";

/// `/v1/messages`: o formato da Anthropic, para o Claude Code. Usa o mesmo miolo (`complete`) do `chat/completions`.
async fn messages(state: &State, req: &Req, stream: &mut TcpStream) -> std::io::Result<()> {
    use crate::anthropic;
    let raw: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => return write_json(stream, 400, &anthropic_error("invalid_request_error", &format!("JSON inválido: {e}"))).await,
    };
    let body = match anthropic::to_openai(&raw) {
        Ok(b) => b,
        Err(e) => return write_json(stream, 400, &anthropic_error("invalid_request_error", &e)).await,
    };
    let Some(msgs) = body.get("messages").and_then(flatten).filter(|m| !m.is_empty()) else {
        return write_json(stream, 400, &anthropic_error("invalid_request_error", "`messages` vazio")).await;
    };
    dump_request(req);
    let model = raw.get("model").and_then(Value::as_str).unwrap_or(MODEL_ID).to_string();
    let streaming = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let id = format!("msg_{:x}", now_secs() ^ conversation_key(&msgs));
    let input_estimate = estimate_tokens(&body["messages"].to_string());

    if model == anthropic::LOCAL_MODEL_ID {
        if !streaming {
            return write_json(stream, 200, &anthropic::message_json(&id, &model, LOCAL_REPLY, &[], input_estimate, 1)).await;
        }
        stream.write_all(SSE_HEAD.as_bytes()).await?;
        for ev in anthropic::sse_events(&id, &model, LOCAL_REPLY, &[], input_estimate, 1) {
            stream.write_all(ev.as_bytes()).await?;
        }
        return stream.flush().await;
    }

    if streaming {
        stream.write_all(SSE_HEAD.as_bytes()).await?;
        stream.write_all(anthropic::sse_start(&id, &model, input_estimate).as_bytes()).await?;
        stream.flush().await?;
    }
    let tools = parse_tools(&body);
    let keepalive = streaming.then_some((&mut *stream, anthropic::SSE_PING));
    let Some(result) = complete(state, &msgs, &tools, keepalive).await? else { return Ok(()) };
    match result {
        Ok(Outcome { reply, prompt_tokens, completion_tokens }) => {
            if streaming {
                for ev in anthropic::sse_body(&id, &reply.visible, &reply.calls, completion_tokens) {
                    stream.write_all(ev.as_bytes()).await?;
                }
                stream.flush().await
            } else {
                write_json(stream, 200, &anthropic::message_json(&id, &model, &reply.visible, &reply.calls, prompt_tokens, completion_tokens)).await
            }
        }
        Err(e) => {
            let (status, _) = status_for(&e);
            let kind = if status == 400 { "invalid_request_error" } else { "api_error" };
            let body = anthropic_error(kind, &e.to_string());
            if streaming {
                stream.write_all(format!("event: error\ndata: {body}\n\n").as_bytes()).await?;
                stream.flush().await
            } else {
                write_json(stream, status, &body).await
            }
        }
    }
}

/// `/v1/messages/count_tokens`: uma estimativa local (o Gemini não conta tokens).
async fn count_tokens(req: &Req, stream: &mut TcpStream) -> std::io::Result<()> {
    let raw: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let text = crate::anthropic::to_openai(&raw).map_or_else(|_| String::new(), |b| b["messages"].to_string());
    write_json(stream, 200, &json!({ "input_tokens": estimate_tokens(&text).max(1) })).await
}

const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";

/// Depuração: `GEMFIX_DUMP=/pasta` grava cada pedido recebido (cuidado: tem o seu código e o prompt do cliente).
fn dump_request(req: &Req) {
    if let Some(dir) = std::env::var_os("GEMFIX_DUMP") {
        let name = format!("req-{}-{}.json", now_secs(), req.body.len());
        let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(std::path::Path::new(&dir).join(name), &req.body));
    }
}

/// O que o Gemini respondeu, já separado em texto e chamadas de ferramenta.
struct Reply {
    /// O texto como veio.
    raw: String,
    /// O texto sem os blocos ```tool.
    visible: String,
    calls: Vec<Call>,
}

/// Heredocs de shell na resposta (`cat << 'EOF' > arquivo`) viram chamadas da ferramenta de escrita do cliente, com os
/// nomes de argumento dela (`filePath` no opencode v1, `path` no v2). Sem ferramenta `write`, não converte nada.
/// (nome real da ferramenta de escrita, argumento do caminho, argumento do conteúdo). O nome vale sem distinguir
/// maiúsculas: o opencode usa `write`, o Claude Code `Write`.
fn write_arg_names(tools: &[ToolDef]) -> Option<(String, String, String)> {
    let write = tools.iter().find(|t| t.name.eq_ignore_ascii_case("write"))?;
    let find = |names: &[&str]| write.params.iter().find(|p| names.contains(&p.name.as_str())).map(|p| p.name.clone());
    Some((write.name.clone(), find(&["filePath", "path", "file_path", "file"])?, find(&["content", "contents", "text"])?))
}

fn write_call(names: &(String, String, String), path: &str, content: &str) -> Call {
    Call { name: names.0.clone(), arguments: json!({ names.1.clone(): path, names.2.clone(): content }) }
}

fn heredoc_calls(text: &str, tools: &[ToolDef]) -> Vec<Call> {
    let Some(names) = write_arg_names(tools) else { return Vec::new() };
    crate::tools::parse_heredocs(text)
        .into_iter()
        .map(|c| write_call(&names, c.arguments["path"].as_str().unwrap_or(""), c.arguments["content"].as_str().unwrap_or("")))
        .collect()
}

/// Blocos de shell que o Gemini manda o USUÁRIO rodar ("execute no terminal: ```bash ...```") viram UMA chamada da
/// ferramenta de shell do cliente por bloco (o cliente pede aprovação, como sempre). As partes com heredoc ficam de fora:
/// já viram `write`.
fn shell_block_calls(text: &str, tools: &[ToolDef]) -> Vec<Call> {
    let Some(shell) = tools.iter().find(|t| ["bash", "shell"].iter().any(|n| t.name.eq_ignore_ascii_case(n))) else { return Vec::new() };
    let Some(arg) = shell.params.iter().find(|p| p.name == "command" || p.name == "cmd").map(|p| p.name.clone()) else { return Vec::new() };
    if !tells_user_to_run(text) {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut calls = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(lang) = lines[i].trim_start().strip_prefix("```") else {
            i += 1;
            continue;
        };
        let lang = lang.trim().to_lowercase();
        let start = i + 1;
        let Some(end) = lines[start..].iter().position(|l| l.trim_start().starts_with("```")).map(|e| start + e) else { break };
        i = end + 1;
        if !matches!(lang.as_str(), "bash" | "sh" | "shell" | "zsh" | "console" | "terminal") {
            continue;
        }
        let mut kept: Vec<&str> = Vec::new();
        let mut heredoc_end: Option<String> = None;
        for line in &lines[start..end] {
            if let Some(delim) = &heredoc_end {
                if line.trim() == delim {
                    heredoc_end = None;
                }
                continue;
            }
            let trimmed = line.trim_start();
            if trimmed.starts_with("cat") && trimmed.contains("<<") {
                let after = trimmed.split_once("<<").map_or("", |(_, a)| a).trim_start_matches('-').trim_start();
                let delim = after.split_whitespace().next().unwrap_or("").trim_matches(|c| c == '\'' || c == '"');
                if !delim.is_empty() {
                    heredoc_end = Some(delim.to_string());
                    continue;
                }
            }
            kept.push(line.strip_prefix("$ ").unwrap_or(line));
        }
        let command = kept.join("\n").trim().to_string();
        if !command.is_empty() {
            calls.push(Call { name: shell.name.clone(), arguments: json!({ arg.clone(): command }) });
        }
    }
    calls
}

/// O texto manda o usuário rodar comandos?
fn tells_user_to_run(text: &str) -> bool {
    let t = text.to_lowercase();
    ["execute ", "execute:", "rode ", "rode:", "rodar ", "no terminal", "no seu terminal", "na raiz do projeto", "run the ", "run this", "in your terminal"].iter().any(|p| t.contains(p))
}

/// Blocos de código com o caminho de um arquivo NOVO (comentário na 1ª linha, ou `arquivo: caminho` antes do bloco) viram
/// chamadas de escrita. Arquivos que já existem ficam de fora: um trecho parcial poderia substituir o arquivo inteiro.
fn file_block_calls(text: &str, tools: &[ToolDef], root: &std::path::Path) -> Vec<Call> {
    let Some(names) = write_arg_names(tools) else { return Vec::new() };
    let lines: Vec<&str> = text.lines().collect();
    let mut calls = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(lang) = lines[i].trim_start().strip_prefix("```") else {
            i += 1;
            continue;
        };
        let fence = i;
        let lang = lang.trim().to_lowercase();
        let start = fence + 1;
        let Some(end) = lines[start..].iter().position(|l| l.trim_start().starts_with("```")).map(|e| start + e) else { break };
        i = end + 1;
        if matches!(lang.as_str(), "tool" | "bash" | "sh" | "shell" | "zsh" | "console") {
            continue;
        }
        let body = &lines[start..end];
        let (path, skip) = match body.first().and_then(|l| comment_path(l)) {
            Some(p) => (Some(p), 1),
            None => (lines[..fence].iter().rev().find(|l| !l.trim().is_empty()).and_then(|l| label_path(l)), 0),
        };
        let Some(path) = path else { continue };
        let content = body[skip..].join("\n");
        if content.trim().is_empty() || root.join(&path).exists() || safety::find_secret(&content).is_some() {
            continue;
        }
        calls.push(write_call(&names, &path, &format!("{content}\n")));
    }
    calls
}

/// `token` como caminho relativo seguro de um arquivo (com extensão), ou `None`.
fn path_token(token: &str) -> Option<String> {
    let token = token.trim_matches(|c: char| matches!(c, '*' | '`' | '"' | '\'' | ':' | ',')).trim_end_matches('.');
    if token.is_empty() || token.contains(char::is_whitespace) || token.contains("://") {
        return None;
    }
    let rel = safety::clean_relative(token).ok()?;
    (rel.extension().is_some() && !safety::is_secret_path(&rel)).then(|| rel.display().to_string())
}

/// A primeira linha do bloco, se for só um comentário com o caminho: `// src/A.php`, `# a.py`, `/* a.css */`...
fn comment_path(line: &str) -> Option<String> {
    let mut t = line.trim();
    t = ["<!--", "/*", "//", "--", "#", ";"].iter().find_map(|m| t.strip_prefix(m))?;
    t = t.trim().trim_end_matches("-->").trim_end_matches("*/");
    path_token(t)
}

/// A linha antes do bloco, se for só o caminho: `Arquivo: x`, `**x**`, `` `x` ``, `### x`.
fn label_path(line: &str) -> Option<String> {
    let mut t = line.trim().trim_start_matches('#').trim();
    let lower = t.to_lowercase();
    for key in ["arquivo:", "file:", "caminho:", "path:"] {
        if lower.starts_with(key) {
            t = t[key.len()..].trim();
            break;
        }
    }
    path_token(t)
}

/// As mensagens novas, com o resumo local dos caminhos citados acrescentado à última do usuário.
fn with_attachments(delta: &[&Flat], root: &std::path::Path) -> Vec<Flat> {
    let mut out: Vec<Flat> = delta.iter().map(|m| (*m).clone()).collect();
    if let Some(last) = out.iter_mut().rev().find(|m| m.role == "user") {
        if let Some(extra) = crate::analyze::attach(root, &last.text) {
            last.text.push_str(&extra);
        }
    }
    out
}

/// Monta a resposta; se não houve chamada mas o Gemini escreveu um heredoc, usa-o como chamada de escrita.
fn finish(raw: String, visible: String, mut calls: Vec<Call>, tools: &[ToolDef], root: &std::path::Path) -> Reply {
    // Heredocs entram junto das chamadas reais (a resposta pode ter os dois); um caminho já escrito por uma chamada real
    // não é escrito de novo pelo heredoc.
    let written: Vec<String> = calls.iter().flat_map(|c| c.arguments.as_object().into_iter().flat_map(|o| o.values().filter_map(|v| v.as_str().map(str::to_string)))).collect();
    let extra = heredoc_calls(&raw, tools).into_iter().filter(|c| !c.arguments.as_object().is_some_and(|o| o.values().any(|v| v.as_str().is_some_and(|p| written.iter().any(|w| w == p)))));
    calls.extend(extra);
    // Depois de escrever os arquivos, os comandos que o Gemini mandou o usuário rodar (o cliente pede aprovação).
    let commands: Vec<Call> = shell_block_calls(&raw, tools).into_iter().filter(|c| !calls.iter().any(|k| k.name == c.name && k.arguments == c.arguments)).collect();
    calls.extend(commands);
    if calls.is_empty() {
        calls = file_block_calls(&raw, tools, root);
    }
    // "Não tenho acesso, rode você mesmo…" junto de chamadas que o gemfix vai fazer só confunde quem lê.
    let visible = if !calls.is_empty() && looks_like_refusal(&visible) { String::new() } else { visible };
    Reply { raw, visible, calls }
}

/// O Gemini do site às vezes diz que "não tem ferramentas" e pede para o usuário colar os arquivos, em vez de chamar a
/// ferramenta: o opencode então encerra o turno sem fazer nada.
fn looks_like_refusal(text: &str) -> bool {
    let t = text.to_lowercase();
    let no_access = ["não tenho ferramenta", "não tenho acesso", "não tenho como", "não consigo acessar", "não consigo ler", "não consigo ver", "sem acesso ao", "sem acesso a "];
    let paste_verb = ["envie", "cole ", "copie", "mande", "compartilhe"];
    let paste_object = ["conteúdo", "arquivo", "saída", "trecho"];
    no_access.iter().any(|p| t.contains(p)) || (paste_verb.iter().any(|v| t.contains(v)) && paste_object.iter().any(|o| t.contains(o)))
}

/// Uma única correção, na mesma conversa, quando o Gemini se recusou a usar as ferramentas.
async fn nudge(bridge: &Bridge, timeout: Duration, conv: &str, tools: &[ToolDef], root: &std::path::Path, original: Reply) -> Result<Reply, BridgeError> {
    let text = "Você TEM acesso ao projeto do usuário pelas ferramentas descritas no início da conversa. Não diga que não tem acesso nem peça para o usuário enviar ou colar arquivos. Responda agora apenas com o bloco ```tool da ferramenta adequada (por exemplo, ler um arquivo, listar uma pasta, escrever um arquivo).";
    let second = bridge.ask_in(text, timeout, Chat { conv: Some(conv), new_chat: Some(false), retry_timeout: false }).await?;
    Ok(match parse_calls(&second.text, tools) {
        Ok((visible, calls)) => finish(second.text, visible, calls, tools, root),
        Err(_) => original,
    })
}

/// Pergunta ao Gemini. Com ferramentas, confere o formato dos blocos ```tool; se estiverem errados, pede UMA correção
/// na mesma conversa (o Gemini erra o formato de vez em quando) antes de desistir e devolver o texto como veio.
async fn answer(bridge: &Bridge, prompt: &str, timeout: Duration, chat: Chat<'_>, conv: &str, tools: &[ToolDef], root: &std::path::Path) -> Result<Reply, BridgeError> {
    let first = bridge.ask_in(prompt, timeout, chat).await?;
    if tools.is_empty() {
        return Ok(Reply { visible: first.text.clone(), raw: first.text, calls: Vec::new() });
    }
    let why = match parse_calls(&first.text, tools) {
        Ok((visible, calls)) => {
            let reply = finish(first.text, visible, calls, tools, root);
            if reply.calls.is_empty() && looks_like_refusal(&reply.visible) {
                return nudge(bridge, timeout, conv, tools, root, reply).await;
            }
            return Ok(reply);
        }
        Err(why) => why,
    };
    let fix = format!("Sua chamada de ferramenta está inválida: {why}. Responda de novo apenas com o bloco ```tool corrigido (ou, se não precisa de ferramenta, só o texto da resposta).");
    let second = bridge.ask_in(&fix, timeout, Chat { conv: Some(conv), new_chat: Some(false), retry_timeout: false }).await?;
    match parse_calls(&second.text, tools) {
        Ok((visible, calls)) => Ok(finish(second.text, visible, calls, tools, root)),
        Err(why2) => {
            let visible = format!("{}\n\n[gemfix: não consegui interpretar a chamada de ferramenta: {why2}]", second.text.trim());
            Ok(Reply { raw: second.text, visible, calls: Vec::new() })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(role: &str, text: &str) -> Flat {
        Flat { role: role.into(), text: text.into(), tool: None }
    }

    #[test]
    fn content_can_be_text_parts_or_null() {
        let v = json!([
            { "role": "system", "content": "regras" },
            { "role": "user", "content": [{ "type": "text", "text": "a" }, { "type": "text", "text": "b" }] },
            { "role": "assistant", "content": null },
            { "role": "assistant", "content": "oi" },
            { "role": "tool", "content": "resultado" }
        ]);
        assert_eq!(
            flatten(&v).unwrap(),
            [flat("system", "regras"), flat("user", "a\nb"), flat("assistant", "oi"), flat("tool", "resultado")]
        );
        assert_eq!(flatten(&json!("não é lista")), None);
        assert_eq!(flatten(&json!([{ "content": "sem role" }])), None);
    }

    #[test]
    fn render_full_labels_everything_and_delta_is_plain() {
        let m = [flat("system", "S"), flat("user", "U"), flat("assistant", "A")];
        let all: Vec<&Flat> = m.iter().collect();
        assert_eq!(
            render(&all, true, None),
            "[Instruções do sistema: siga-as durante toda a conversa]\nS\n\n[Mensagem do usuário]\nU\n\n[Resposta anterior do assistente]\nA"
        );
        let one = [flat("user", "só isto")];
        assert_eq!(render(&[&one[0]], false, None), "só isto");
        assert_eq!(render(&[&one[0]], true, None), "[Mensagem do usuário]\nsó isto");
        let two = [flat("tool", "T"), flat("user", "U")];
        assert_eq!(
            render(&[&two[0], &two[1]], false, None),
            "[Resultado da ferramenta ?]\nT\n\n[Mensagem do usuário]\nU\n\n(Continue a tarefa: chame mais ferramentas em blocos ```tool, ou, se já tem o que precisa, responda ao usuário em texto normal, sem bloco.)"
        );
    }

    #[test]
    fn fingerprint_ignores_assistant_text_and_conversation_key_is_stable() {
        let a = [flat("system", "S"), flat("user", "U"), flat("assistant", "resposta A")];
        let b = [flat("system", "S"), flat("user", "U"), flat("assistant", "resposta B (um pouco diferente)")];
        assert_eq!(fingerprint(&a), fingerprint(&b));
        assert_ne!(fingerprint(&a), fingerprint(&[flat("system", "S"), flat("user", "outro")]));
        let more = [flat("system", "S"), flat("user", "U"), flat("assistant", "x"), flat("user", "U2")];
        assert_eq!(conversation_key(&a), conversation_key(&more), "a chave não muda com os turnos seguintes");
        assert_ne!(conversation_key(&a), conversation_key(&[flat("system", "título"), flat("user", "U")]));
    }

    #[test]
    fn pieces_reassemble_and_split_on_whitespace() {
        let text = "palavra ".repeat(100);
        let p = pieces(&text);
        assert!(p.len() > 1);
        assert_eq!(p.concat(), text);
        assert_eq!(pieces("curto"), ["curto"]);
        assert!(pieces("").is_empty());
        let unicode = "ação ".repeat(80);
        assert_eq!(pieces(&unicode).concat(), unicode);
    }

    #[test]
    fn opencode_config_points_at_the_server_in_both_formats() {
        let v1 = opencode_config("http://127.0.0.1:47834/v1", "tok", OpencodeMajor::V1);
        assert_eq!(v1["provider"]["gemfix"]["options"]["baseURL"], "http://127.0.0.1:47834/v1");
        assert_eq!(v1["provider"]["gemfix"]["options"]["apiKey"], "tok");
        assert_eq!((v1["model"].as_str(), v1["default_agent"].as_str()), (Some("gemfix/gemini-web"), Some("gemini")));
        assert_eq!(v1["agent"]["gemini"]["tools"]["read"], true);
        assert_eq!(v1["agent"]["gemini"]["tools"]["webfetch"], false);
        assert_eq!((v1["permission"]["edit"].as_str(), v1["permission"]["bash"].as_str()), (Some("ask"), Some("ask")));
        assert_eq!(v1["agent"]["title"]["disable"], true);

        let v2 = opencode_config("http://127.0.0.1:47834/v1", "tok", OpencodeMajor::V2);
        assert_eq!(v2["providers"]["gemfix"]["settings"]["baseURL"], "http://127.0.0.1:47834/v1");
        assert_eq!(v2["providers"]["gemfix"]["settings"]["apiKey"], "tok");
        assert!(v2["providers"]["gemfix"]["models"]["gemini-web"].is_object());
        assert_eq!(v2["default_agent"], "gemini");
        assert_eq!(v2["agents"]["title"]["disabled"], true);
        assert!(v2["agents"]["gemini"]["system"].as_str().unwrap().len() < 800, "o prompt precisa ser curto");
        // Ler é livre, alterar e rodar comandos pedem aprovação, o resto é negado, e segredos nunca são lidos.
        let rules = v2["agents"]["gemini"]["permissions"].as_array().unwrap();
        let effect = |action: &str, resource: &str| rules.iter().rev().find(|r| (r["action"] == action || r["action"] == "*") && glob_match(r["resource"].as_str().unwrap(), resource)).map(|r| r["effect"].as_str().unwrap().to_string());
        assert_eq!(effect("read", "src/main.rs").as_deref(), Some("allow"));
        assert_eq!(effect("read", ".env").as_deref(), Some("deny"));
        assert_eq!(effect("read", "config/.env.local").as_deref(), Some("deny"));
        assert_eq!(effect("edit", "src/main.rs").as_deref(), Some("ask"));
        assert_eq!(effect("shell", "ls").as_deref(), Some("ask"));
        assert_eq!(effect("webfetch", "x").as_deref(), Some("deny"));
    }

    /// `*` no começo ou fim, como nas regras acima.
    fn glob_match(pattern: &str, text: &str) -> bool {
        match (pattern.strip_prefix('*'), pattern.strip_suffix('*')) {
            _ if pattern == "*" => true,
            (Some(rest), _) if rest.ends_with('*') => text.contains(rest.trim_end_matches('*')),
            (Some(rest), _) => text.ends_with(rest),
            (_, Some(rest)) => text.starts_with(rest),
            _ => pattern == text,
        }
    }

    #[test]
    fn opencode_generation_from_the_version_text() {
        assert_eq!(OpencodeMajor::from_version("opencode v2.5.1
"), OpencodeMajor::V2);
        assert_eq!(OpencodeMajor::from_version("1.19.6"), OpencodeMajor::V1);
        assert_eq!(OpencodeMajor::from_version("opencode 10.0.0"), OpencodeMajor::V2);
        assert_eq!(OpencodeMajor::from_version("?"), OpencodeMajor::V1);
    }

    fn sample_tools() -> Vec<ToolDef> {
        parse_tools(&json!({ "tools": [
            { "type": "function", "function": { "name": "read", "description": "Lê um arquivo do disco. Aceita offset e limit para arquivos grandes.\nMais detalhes que não importam.", "parameters": { "type": "object", "properties": { "filePath": { "type": "string" }, "offset": { "type": "number" } }, "required": ["filePath"] } } },
            { "type": "function", "function": { "name": "mode", "description": "x", "parameters": { "type": "object", "properties": { "kind": { "enum": ["a", "b"] } }, "required": [] } } }
        ] }))
    }

    #[test]
    fn tools_are_described_compactly() {
        let tools = sample_tools();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].description, "Lê um arquivo do disco.");
        let prompt = tools_prompt(&tools);
        assert!(prompt.contains("- read(filePath*: string, offset: number) — Lê um arquivo do disco."), "{prompt}");
        // O exemplo usa o nome de argumento real da ferramenta (no v2 é `path`, no v1 `filePath`).
        assert!(prompt.contains("```tool\n{\"arguments\":{\"filePath\":\"src/main.rs\"},\"name\":\"read\"}\n```"), "{prompt}");
        assert!(prompt.contains("- mode(kind: \"a\"|\"b\") — x"), "{prompt}");
        assert!(prompt.contains("```tool"));
        assert!(prompt.len() < 2200, "o texto das ferramentas precisa ser curto: {}", prompt.len());
        assert!(parse_tools(&json!({})).is_empty());
    }

    #[test]
    fn calls_are_parsed_from_tool_blocks() {
        let tools = sample_tools();
        let text = "Vou ler o arquivo.\n\n```tool\n{\"name\": \"read\", \"arguments\": {\"filePath\": \"src/main.rs\"}}\n```\n```tool\n{\"name\":\"mode\"}\n```\n";
        let (visible, calls) = parse_calls(text, &tools).unwrap();
        assert_eq!(visible, "Vou ler o arquivo.");
        assert_eq!(calls, [Call { name: "read".into(), arguments: json!({ "filePath": "src/main.rs" }) }, Call { name: "mode".into(), arguments: json!({}) }]);

        // Texto puro, e blocos de outras linguagens, não são chamadas.
        let plain = "Use `cargo build`.\n```rust\nfn main() {}\n```\nUm bloco ```tools qualquer.";
        assert_eq!(parse_calls(plain, &tools).unwrap(), (plain.to_string(), vec![]));
        // Argumentos como texto JSON (alguns modelos escrevem assim).
        let (_, calls) = parse_calls("```tool\n{\"name\":\"read\",\"arguments\":\"{\\\"filePath\\\":\\\"a\\\"}\"}\n```", &tools).unwrap();
        assert_eq!(calls[0].arguments, json!({ "filePath": "a" }));
    }

    #[test]
    fn the_tool_label_may_be_lost_in_the_page_conversion() {
        let tools = sample_tools();
        // O Gemini do site entrega o bloco como ``` simples (ou ```json): vale se o `name` é uma ferramenta conhecida.
        for fence in ["```", "```json", "``` "] {
            let text = format!("Lendo.\n{fence}\n{{\"name\": \"read\", \"arguments\": {{\"filePath\": \"a.rs\"}}}}\n```\nfim");
            let (visible, calls) = parse_calls(&text, &tools).unwrap();
            assert_eq!(calls.len(), 1, "{fence:?}");
            assert_eq!(visible, "Lendo.\n\nfim");
        }
        // Conhecida, mas com argumento errado: é uma tentativa de chamada, então volta para o Gemini corrigir.
        let err = parse_calls("```\n{\"name\":\"read\",\"arguments\":{\"path\":\".\"}}\n```", &tools).unwrap_err();
        assert!(err.contains("precisa do argumento `filePath`"), "{err}");
        // JSON de outra coisa, ou de uma ferramenta que não existe, num bloco sem rótulo, é só texto.
        for other in ["```\n{\"name\": \"Ana\", \"idade\": 3}\n```", "```json\n{\"name\": \"apagar\", \"arguments\": {}}\n```", "```\nnão é json\n```", "```rust\nfn main() {}\n```"] {
            assert_eq!(parse_calls(other, &tools).unwrap(), (other.to_string(), vec![]), "{other}");
        }
        // Um bloco comum ANTES de uma chamada continua na resposta.
        let (visible, calls) = parse_calls("```rust\nlet x = 1;\n```\n```tool\n{\"name\":\"mode\"}\n```", &tools).unwrap();
        assert_eq!((visible.as_str(), calls.len()), ("```rust\nlet x = 1;\n```", 1));
    }

    #[test]
    fn opencode_housekeeping_tools_are_not_offered_to_gemini() {
        let tools = parse_tools(&json!({ "tools": [
            { "type": "function", "function": { "name": "opencode_worktree_remove", "description": "x", "parameters": { "type": "object", "properties": {} } } },
            { "type": "function", "function": { "name": "grep", "description": "x", "parameters": { "type": "object", "properties": { "pattern": { "type": "string" } }, "required": ["pattern"] } } }
        ] }));
        assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["grep"]);
    }

    #[test]
    fn invalid_calls_explain_what_to_fix() {
        let tools = sample_tools();
        let err = |t: &str| parse_calls(t, &tools).unwrap_err();
        assert!(err("```tool\n{\"name\":\"read\"").contains("não foi fechado"));
        assert!(err("```tool\nnão é json\n```").contains("JSON"));
        assert!(err("```tool\n{\"arguments\":{}}\n```").contains("\"name\""));
        assert!(err("```tool\n{\"name\":\"apagar\",\"arguments\":{}}\n```").contains("não existe") && err("```tool\n{\"name\":\"apagar\"}\n```").contains("read, mode"));
        assert!(err("```tool\n{\"name\":\"read\",\"arguments\":{}}\n```").contains("precisa do argumento `filePath` (obrigatórios: filePath)"));
        assert!(err("```tool\n{\"name\":\"read\",\"arguments\":[1]}\n```").contains("objeto JSON"));
    }

    #[test]
    fn history_keeps_tool_calls_and_results_with_the_tool_name() {
        let v = json!([
            { "role": "user", "content": "resuma" },
            { "role": "assistant", "content": null, "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "read", "arguments": "{\"filePath\":\"a.rs\"}" } }] },
            { "role": "tool", "tool_call_id": "c1", "content": "fn a() {}" }
        ]);
        let m = flatten(&v).unwrap();
        assert_eq!(m.len(), 3, "a chamada sem texto continua sendo uma mensagem do assistente");
        assert_eq!(m[1].role, "assistant");
        assert_eq!(m[1].text, "```tool\n{\"arguments\":{\"filePath\":\"a.rs\"},\"name\":\"read\"}\n```");
        assert_eq!((m[2].role.as_str(), m[2].tool.as_deref()), ("tool", Some("read")));
        // Reenviar tudo: o Gemini vê as próprias chamadas e o resultado rotulado.
        let all: Vec<&Flat> = m.iter().collect();
        let text = render(&all, true, None);
        assert!(text.contains("[Resposta anterior do assistente]\n```tool") && text.contains("[Resultado da ferramenta read]\nfn a() {}"), "{text}");
    }

    #[test]
    fn tools_text_goes_right_after_the_system_instructions_and_only_on_full_renders() {
        let m = [flat("system", "S"), flat("user", "U")];
        let all: Vec<&Flat> = m.iter().collect();
        let full = render(&all, true, Some("[Ferramentas] T"));
        assert_eq!(full, "[Instruções do sistema: siga-as durante toda a conversa]\nS\n\n[Ferramentas] T\n\n[Mensagem do usuário]\nU");
        let no_system = [flat("user", "U")];
        assert!(render(&[&no_system[0]], true, Some("[Ferramentas] T")).starts_with("[Ferramentas] T"));
        // Num pedido de continuação o Gemini já tem as regras: só o que é novo.
        assert_eq!(render(&[&no_system[0]], false, Some("[Ferramentas] T")), "U");
    }

    #[test]
    fn huge_tool_results_are_cut() {
        let big = Flat { role: "tool".into(), text: "x".repeat(MAX_TOOL_RESULT_CHARS + 500), tool: Some("read".into()) };
        let text = render(&[&big], false, None);
        assert!(text.contains("[gemfix: resultado cortado; faltam 500 caracteres]"));
        assert!(text.chars().count() < MAX_TOOL_RESULT_CHARS + 400);
    }

    fn write_tool(path_arg: &str) -> Vec<ToolDef> {
        let p = |name: &str| Param { name: name.into(), kind: "string".into(), required: true };
        vec![ToolDef { name: "write".into(), description: "Escreve".into(), params: vec![p(path_arg), p("content")] }]
    }

    #[test]
    fn the_tools_text_forbids_shell_heredocs() {
        let prompt = tools_prompt(&sample_tools());
        assert!(prompt.contains("Nunca escreva comandos como `cat << EOF > arquivo`"), "{prompt}");
        assert!(prompt.len() < 2200, "{}", prompt.len());
    }

    #[test]
    fn a_heredoc_becomes_a_write_call_with_the_clients_argument_names() {
        let text = "Rode:\n```bash\ncat << 'EOF' > public/index.php\n<?php\necho 1;\nEOF\n```";
        for arg in ["filePath", "path"] {
            let calls = heredoc_calls(text, &write_tool(arg));
            assert_eq!(calls, [Call { name: "write".into(), arguments: json!({ arg: "public/index.php", "content": "<?php\necho 1;\n" }) }], "{arg}");
        }
        assert!(heredoc_calls(text, &sample_tools()).is_empty(), "sem ferramenta write não converte");
        assert!(heredoc_calls("só texto", &write_tool("path")).is_empty());
    }

    #[test]
    fn finish_uses_the_heredoc_and_keeps_real_calls_first() {
        let tools = write_tool("filePath");
        let raw = "cat > a.txt <<EOF\nx\nEOF".to_string();
        let r = finish(raw.clone(), raw.clone(), vec![], &tools, std::path::Path::new("/nao/existe"));
        assert_eq!(r.calls.len(), 1);
        let real = Call { name: "write".into(), arguments: json!({ "filePath": "b", "content": "y" }) };
        let r = finish(raw.clone(), raw, vec![real.clone()], &tools, std::path::Path::new("/nao/existe"));
        assert_eq!(r.calls.len(), 2, "o heredoc de a.txt junta-se à chamada real de b");
        assert_eq!(r.calls[0], real);
    }

    #[test]
    fn attachments_go_only_on_the_last_user_message() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("loja")).unwrap();
        std::fs::write(root.join("loja/composer.json"), "{\"name\":\"acme/loja\"}").unwrap();
        let msgs = [flat("user", "antes: veja loja"), flat("assistant", "ok"), flat("user", "agora analise loja"), flat("tool", "loja")];
        let delta: Vec<&Flat> = msgs.iter().collect();
        let out = with_attachments(&delta, &root);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].text, "antes: veja loja");
        assert!(out[2].text.starts_with("agora analise loja") && out[2].text.contains("acme/loja"), "{}", out[2].text);
        assert_eq!(out[3].text, "loja");
        // Sem caminho citado, nada muda.
        let plain = [flat("user", "oi")];
        assert_eq!(with_attachments(&[&plain[0]], &root)[0].text, "oi");
    }

    fn blocks_env() -> (tempfile::TempDir, Vec<ToolDef>) {
        let dir = tempfile::tempdir().unwrap();
        (dir, write_tool("filePath"))
    }

    #[test]
    fn the_tools_text_says_to_apply_changes_without_copy_and_paste() {
        let prompt = tools_prompt(&sample_tools());
        assert!(prompt.contains("copiar e colar"), "{prompt}");
        assert!(prompt.contains("Você tem acesso ao projeto só por estas ferramentas; nunca diga que não tem acesso"), "{prompt}");
        assert!(prompt.len() < 2400, "{}", prompt.len());
    }

    #[test]
    fn a_block_with_a_path_comment_becomes_a_write() {
        let (dir, tools) = blocks_env();
        let text = "Segue:\n```php\n// src/Auth.php\n<?php\nclass A {}\n```\nPronto.";
        let calls = file_block_calls(text, &tools, dir.path());
        assert_eq!(calls, [Call { name: "write".into(), arguments: json!({ "filePath": "src/Auth.php", "content": "<?php\nclass A {}\n" }) }]);
    }

    #[test]
    fn a_file_label_before_the_block_becomes_a_write() {
        let (dir, tools) = blocks_env();
        for label in ["Arquivo: `config/app.json`", "**config/app.json**", "arquivo: config/app.json:"] {
            let text = format!("{label}\n```json\n{{\"a\": 1}}\n```");
            let calls = file_block_calls(&text, &tools, dir.path());
            assert_eq!(calls.len(), 1, "{label}");
            assert_eq!(calls[0].arguments, json!({ "filePath": "config/app.json", "content": "{\"a\": 1}\n" }), "{label}");
        }
    }

    #[test]
    fn an_existing_file_or_unsafe_path_never_becomes_a_write() {
        let (dir, tools) = blocks_env();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/Auth.php"), "<?php").unwrap();
        assert!(file_block_calls("```php\n// src/Auth.php\nx\n```", &tools, dir.path()).is_empty());
        for bad in ["../fora.txt", "/etc/passwd", "~/x.txt", ".env", "https://a.com/x.txt"] {
            let text = format!("```\n// {bad}\nx\n```");
            assert!(file_block_calls(&text, &tools, dir.path()).is_empty(), "{bad}");
        }
    }

    #[test]
    fn plain_blocks_and_missing_write_tool_convert_nothing() {
        let (dir, tools) = blocks_env();
        assert!(file_block_calls("```rust\nfn main() {}\n```", &tools, dir.path()).is_empty());
        assert!(file_block_calls("```php\n// src/A.php\nx\n```", &sample_tools(), dir.path()).is_empty());
    }

    #[test]
    fn refusals_to_use_the_tools_are_recognized() {
        for yes in [
            "Não tenho ferramentas de leitura de arquivos ou acesso ao sistema de arquivos neste ambiente.",
            "Infelizmente não tenho acesso ao seu projeto. Envie o conteúdo do README.",
            "Não consigo acessar os arquivos; cole aqui o conteúdo de package.json.",
            "Como não tenho como ler a pasta, me mande a saída do `ls -la`.",
        ] {
            assert!(looks_like_refusal(yes), "{yes}");
        }
        for no in ["Pronto, criei o arquivo src/a.rs.", "O projeto usa Rust; o main.rs chama run().", "Não tenho certeza se isso compila, mas a lógica está certa.", ""] {
            assert!(!looks_like_refusal(no), "{no}");
        }
    }

    #[test]
    fn health_tells_whether_the_server_speaks_messages() {
        let new = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true,\"messages\":true}";
        let old = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}";
        assert!(health_supports_messages(new));
        assert!(!health_supports_messages(old));
        assert!(!health_supports_messages(""));
        assert!(!health_supports_messages("HTTP/1.1 404 Not Found\r\n\r\nnada"));
    }

    #[test]
    fn bare_json_lines_are_tool_calls() {
        let tools = sample_tools();
        let text = "Aplicando:\n{\"arguments\":{\"filePath\":\"a.txt\"},\"name\":\"read\"}\n{\"name\":\"mode\"}\nFeito.";
        let (visible, calls) = parse_calls(text, &tools).unwrap();
        assert_eq!(calls, [Call { name: "read".into(), arguments: json!({ "filePath": "a.txt" }) }, Call { name: "mode".into(), arguments: json!({}) }]);
        assert_eq!(visible, "Aplicando:\nFeito.");
        // JSON em várias linhas também vale.
        let pretty = "Vou ler:\n{\n  \"name\": \"read\",\n  \"arguments\": { \"filePath\": \"b.rs\" }\n}\n";
        let (visible, calls) = parse_calls(pretty, &tools).unwrap();
        assert_eq!((calls.len(), visible.as_str()), (1, "Vou ler:"));
    }

    #[test]
    fn bare_json_that_is_not_a_call_stays_text() {
        let tools = sample_tools();
        for text in [
            "{\"name\": \"Ana\", \"idade\": 3}",
            "{\"name\": \"apagar\", \"arguments\": {}}",
            "{\"name\": \"read\", \"arguments\": {\"filePath\": \"a\"}, \"extra\": 1}",
            "Exemplo de resposta: {\"name\":\"read\",\"arguments\":{\"filePath\":\"a\"}} no meio da frase.",
        ] {
            assert_eq!(parse_calls(text, &tools).unwrap(), (text.to_string(), vec![]), "{text}");
        }
        // Ferramenta conhecida, mas argumento obrigatório faltando: volta para o Gemini corrigir.
        let err = parse_calls("{\"name\":\"read\",\"arguments\":{}}", &tools).unwrap_err();
        assert!(err.contains("precisa do argumento `filePath`"), "{err}");
    }

    #[test]
    fn heredocs_join_real_calls_without_duplicating_a_path() {
        let tools = write_tool("filePath");
        let raw = "cat <<'EOF' > a.txt\nA\nEOF\ne também:\ncat <<'EOF' > b.txt\nB\nEOF".to_string();
        let real = Call { name: "write".into(), arguments: json!({ "filePath": "b.txt", "content": "B2" }) };
        let r = finish(raw.clone(), raw, vec![real.clone()], &tools, std::path::Path::new("/nao/existe"));
        let paths: Vec<&str> = r.calls.iter().map(|c| c.arguments["filePath"].as_str().unwrap()).collect();
        assert_eq!(paths, ["b.txt", "a.txt"], "a chamada real de b.txt vale; o heredoc de b.txt é descartado");
        assert_eq!(r.calls[0], real);
    }

    fn write_and_bash_tools() -> Vec<ToolDef> {
        let p = |name: &str, required: bool| Param { name: name.into(), kind: "string".into(), required };
        vec![
            ToolDef { name: "write".into(), description: "Escreve".into(), params: vec![p("filePath", true), p("content", true)] },
            ToolDef { name: "bash".into(), description: "Roda".into(), params: vec![p("command", true), p("description", false)] },
        ]
    }

    const PASTED: &str = "Não tenho acesso direto ao seu sistema de arquivos local nesta sessão — por isso você pode aplicar as alterações pelo terminal.\nExecute o script abaixo na raiz do projeto:\n```bash\ncat <<'EOF' > src/Migration.php\n<?php\nclass M {}\nEOF\n\nphp -r '\nforeach (glob(\"x/*.php\") as $f) { echo $f; }\n'\n\ndocker compose exec app php artisan migrate\n```\nSe der erro, cole a saída aqui.";

    #[test]
    fn commands_the_user_is_told_to_run_become_one_bash_call() {
        let calls = shell_block_calls(PASTED, &write_and_bash_tools());
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].name, "bash");
        let cmd = calls[0].arguments["command"].as_str().unwrap();
        assert!(cmd.starts_with("php -r '") && cmd.ends_with("docker compose exec app php artisan migrate"), "{cmd}");
        assert!(!cmd.contains("cat <<") && !cmd.contains("class M"), "o heredoc já vira write: {cmd}");
    }

    #[test]
    fn finish_writes_first_then_runs_and_drops_the_refusal_text() {
        let tools = write_and_bash_tools();
        let r = finish(PASTED.to_string(), PASTED.to_string(), vec![], &tools, std::path::Path::new("/nao/existe"));
        let names: Vec<&str> = r.calls.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["write", "bash"]);
        assert!(!r.visible.contains("Não tenho acesso"), "{}", r.visible);
    }

    #[test]
    fn explanations_and_clients_without_a_shell_tool_run_nothing() {
        let tools = write_and_bash_tools();
        assert!(!tells_user_to_run("Para instalar, o comando é:\n```bash\nnpm i\n```"));
        assert!(tells_user_to_run("Execute no terminal:\n```bash\nnpm i\n```"));
        assert!(tells_user_to_run("Rode os comandos abaixo:"));
        let explain = "Para instalar, o comando é:\n```bash\nnpm i\n```";
        let r = finish(explain.to_string(), explain.to_string(), vec![], &tools, std::path::Path::new("/nao/existe"));
        assert!(r.calls.is_empty());
        assert!(shell_block_calls("Execute:\n```bash\nnpm i\n```", &write_tool("filePath")).is_empty());
        // Blocos de outras linguagens não são comandos.
        assert!(shell_block_calls("Execute:\n```php\necho 1;\n```", &tools).is_empty());
    }

    #[test]
    fn shell_tool_is_found_by_name_and_argument_in_any_client() {
        let p = |name: &str| Param { name: name.into(), kind: "string".into(), required: true };
        let claude = vec![ToolDef { name: "Bash".into(), description: "x".into(), params: vec![p("command")] }];
        let calls = shell_block_calls("Rode no terminal:\n```sh\n$ ls -la\n```", &claude);
        assert_eq!(calls, [Call { name: "Bash".into(), arguments: json!({ "command": "ls -la" }) }]);
    }
}
