//! Pure logic for the multi-provider chat: which providers exist, how a request
//! is built for each wire protocol, and how streamed events and model lists are
//! parsed. Nothing here touches the IDE, so it is unit-tested with plain
//! `cargo test`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// `POST {base}/chat/completions` (OpenAI, OpenRouter, DeepSeek, Groq, Mistral, Ollama, LM Studio, Gemini's compat endpoint...).
    OpenAi,
    /// `POST {base}/v1/messages` (Anthropic).
    Anthropic,
    /// `POST {base}/models/{model}:streamGenerateContent` (Google Gemini).
    Gemini,
}

impl Protocol {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    /// No trailing slash.
    pub base_url: String,
    /// Name of the declared secret holding the key; `None` for keyless local servers.
    pub secret: Option<String>,
    /// Models offered before the user refreshes the list from the provider.
    pub models: Vec<String>,
    /// Where to create a key (shown when none is set).
    pub key_url: String,
    /// Signs in with a Google account (OAuth) instead of an API key; `secret` then holds the access token.
    pub oauth: bool,
    /// A chat website to open instead of calling an API (empty for API providers).
    pub web_url: String,
    /// The local relay of the Chrome extension that drives the website for you (empty for other providers).
    pub bridge_url: String,
}

fn p(id: &str, name: &str, protocol: Protocol, base: &str, secret: Option<&str>, models: &[&str], key_url: &str) -> Provider {
    Provider {
        id: id.into(),
        name: name.into(),
        protocol,
        base_url: base.into(),
        secret: secret.map(str::to_string),
        models: models.iter().map(|m| m.to_string()).collect(),
        key_url: key_url.into(),
        oauth: false,
        web_url: String::new(),
        bridge_url: String::new(),
    }
}

/// Where the relay listens (see `bridge/relay/relay.js`).
pub const BRIDGE_URL: &str = "http://127.0.0.1:47831";

fn bridge(id: &str, name: &str) -> Provider {
    Provider { bridge_url: BRIDGE_URL.into(), ..p(id, name, Protocol::OpenAi, "", None, &[], "") }
}

fn web(id: &str, name: &str, url: &str) -> Provider {
    Provider { web_url: url.into(), ..p(id, name, Protocol::OpenAi, "", None, &[], "") }
}

/// Providers that ship with the plugin. Their hosts and key slots are declared in `plugin.toml`.
pub fn builtin() -> Vec<Provider> {
    vec![
        bridge("bridge-gemini", "Gemini — site automático (extensão)"),
        web("web-gemini", "Gemini — site (sua conta)", "https://gemini.google.com/app"),
        web("web-claude", "Claude — site (sua conta)", "https://claude.ai/new"),
        web("web-chatgpt", "ChatGPT — site (sua conta)", "https://chatgpt.com/"),
        p(
            "gemini",
            "Google Gemini",
            Protocol::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            Some("key-gemini"),
            &["gemini-4-hydrogen", "gemini-3.8-flash"],
            "https://aistudio.google.com/apikey",
        ),
        Provider {
            id: "gemini-google".into(),
            name: "Google Gemini (conta Google)".into(),
            oauth: true,
            secret: Some("oauth-gemini".into()),
            key_url: String::new(),
            ..p(
                "gemini-google",
                "",
                Protocol::Gemini,
                "https://generativelanguage.googleapis.com/v1beta",
                None,
                &["gemini-4-hydrogen", "gemini-3.8-flash"],
                "",
            )
        },
        p(
            "anthropic",
            "Anthropic Claude",
            Protocol::Anthropic,
            "https://api.anthropic.com",
            Some("key-anthropic"),
            &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
            "https://console.anthropic.com/settings/keys",
        ),
        p(
            "openai",
            "OpenAI",
            Protocol::OpenAi,
            "https://api.openai.com/v1",
            Some("key-openai"),
            &["gpt-4.1", "gpt-4.1-mini"],
            "https://platform.openai.com/api-keys",
        ),
        p(
            "openrouter",
            "OpenRouter",
            Protocol::OpenAi,
            "https://openrouter.ai/api/v1",
            Some("key-openrouter"),
            &["openai/gpt-4.1", "google/gemini-2.5-pro", "anthropic/claude-sonnet-4"],
            "https://openrouter.ai/keys",
        ),
        p(
            "deepseek",
            "DeepSeek",
            Protocol::OpenAi,
            "https://api.deepseek.com",
            Some("key-deepseek"),
            &["deepseek-chat", "deepseek-reasoner"],
            "https://platform.deepseek.com/api_keys",
        ),
        p(
            "groq",
            "Groq",
            Protocol::OpenAi,
            "https://api.groq.com/openai/v1",
            Some("key-groq"),
            &["llama-3.3-70b-versatile"],
            "https://console.groq.com/keys",
        ),
        p(
            "mistral",
            "Mistral",
            Protocol::OpenAi,
            "https://api.mistral.ai/v1",
            Some("key-mistral"),
            &["mistral-large-latest", "codestral-latest"],
            "https://console.mistral.ai/api-keys",
        ),
        p("ollama", "Ollama (local)", Protocol::OpenAi, "http://127.0.0.1:11434/v1", None, &[], ""),
        p(
            "gemini-app",
            "Gemini App (local)",
            Protocol::OpenAi,
            "http://127.0.0.1:8000/v1",
            None,
            &[
                "gemini-web",
                "gemini-web-low",
                "gemini-web-medium",
                "gemini-web-high",
                "helio",
                "helio-low",
                "helio-medium",
                "helio-high",
                "neom",
                "neom-low",
                "neom-medium",
                "neom-high",
            ],
            "",
        ),
    ]
}

/// Number of user-defined provider slots (`custom1`..`customN`); settings and secrets are declared for each.
pub const CUSTOM_SLOTS: usize = 3;

/// One chat turn as kept in history.
#[derive(Clone, Debug)]
pub struct Turn {
    pub role: String, // "user" | "assistant"
    pub text: String,
}

/// A request ready to hand to `host::fetch_stream`.
#[derive(Debug)]
pub struct Built {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

fn secret_ref(name: &str) -> String {
    format!("{{{{secret:{name}}}}}")
}

/// Auth headers for `provider`; `key_set` says whether the user stored a key (keyless servers are fine without).
pub fn auth_headers(provider: &Provider, key_set: bool) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    let Some(secret) = provider.secret.as_deref().filter(|_| key_set) else {
        if provider.protocol == Protocol::Anthropic {
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
        }
        return headers;
    };
    if provider.oauth {
        headers.push(("Authorization".into(), format!("Bearer {}", secret_ref(secret))));
        return headers;
    }
    match provider.protocol {
        Protocol::OpenAi => headers.push(("Authorization".into(), format!("Bearer {}", secret_ref(secret)))),
        Protocol::Anthropic => {
            headers.push(("x-api-key".into(), secret_ref(secret)));
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
        }
        Protocol::Gemini => headers.push(("x-goog-api-key".into(), secret_ref(secret))),
    }
    headers
}

pub fn build_chat(provider: &Provider, model: &str, system: &str, turns: &[Turn]) -> Built {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    let (url, body) = match provider.protocol {
        Protocol::OpenAi => {
            let mut messages = Vec::new();
            if !system.trim().is_empty() {
                messages.push(json!({ "role": "system", "content": system }));
            }
            for t in turns {
                messages.push(json!({ "role": t.role, "content": t.text }));
            }
            (
                format!("{}/chat/completions", provider.base_url),
                json!({ "model": model, "messages": messages, "stream": true }),
            )
        }
        Protocol::Anthropic => {
            let messages: Vec<Value> = turns.iter().map(|t| json!({ "role": t.role, "content": t.text })).collect();
            let mut body = json!({ "model": model, "max_tokens": 8192, "stream": true, "messages": messages });
            if !system.trim().is_empty() {
                body["system"] = json!(system);
            }
            (format!("{}/v1/messages", provider.base_url), body)
        }
        Protocol::Gemini => {
            let contents: Vec<Value> = turns
                .iter()
                .map(|t| {
                    let role = if t.role == "assistant" { "model" } else { "user" };
                    json!({ "role": role, "parts": [{ "text": t.text }] })
                })
                .collect();
            let mut body = json!({ "contents": contents });
            if !system.trim().is_empty() {
                body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
            }
            (
                format!("{}/models/{}:streamGenerateContent?alt=sse", provider.base_url, model.trim_start_matches("models/")),
                body,
            )
        }
    };
    headers.push(("Accept".into(), "text/event-stream".into()));
    Built { url, headers, body: body.to_string() }
}

/// What the model-list endpoint is for `provider`.
pub fn models_url(provider: &Provider) -> String {
    match provider.protocol {
        Protocol::Anthropic => format!("{}/v1/models?limit=100", provider.base_url),
        Protocol::Gemini => format!("{}/models?pageSize=200", provider.base_url),
        Protocol::OpenAi => format!("{}/models", provider.base_url),
    }
}

/// Model ids out of a model-list response, sorted, deduplicated, chat-capable ones only where the provider says.
pub fn parse_models(protocol: Protocol, body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = match protocol {
        Protocol::Gemini => value["models"]
            .as_array()
            .map(|models| {
                models
                    .iter()
                    .filter(|m| {
                        m["supportedGenerationMethods"]
                            .as_array()
                            .is_none_or(|methods| methods.iter().any(|x| x == "generateContent"))
                    })
                    .filter_map(|m| m["name"].as_str())
                    .map(|n| n.trim_start_matches("models/").to_string())
                    .collect()
            })
            .unwrap_or_default(),
        Protocol::OpenAi | Protocol::Anthropic => value["data"]
            .as_array()
            .map(|models| models.iter().filter_map(|m| m["id"].as_str()).map(str::to_string).collect())
            .unwrap_or_default(),
    };
    ids.sort();
    ids.dedup();
    ids
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Default, PartialEq)]
pub struct Update {
    pub delta: Option<String>,
    pub reasoning: Option<String>,
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub done: bool,
}

fn error_message(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    Some(
        error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .unwrap_or("The provider returned an error")
            .to_string(),
    )
}

/// Parse one SSE event (`event` name and `data` payload) of `protocol`.
pub fn parse_event(protocol: Protocol, event: &str, data: &str) -> Update {
    let data = data.trim();
    if data == "[DONE]" {
        return Update { done: true, ..Update::default() };
    }
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return Update::default();
    };
    if let Some(message) = error_message(&value) {
        return Update { error: Some(redact_secrets(&message)), ..Update::default() };
    }
    match protocol {
        Protocol::OpenAi => {
            let delta = value.get("choices").and_then(|c| c.get(0)).and_then(|c| c.get("delta"));
            let text = |key: &str| {
                delta
                    .and_then(|d| d.get(key))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let usage = value.get("usage").and_then(|u| {
                let input = u["prompt_tokens"].as_u64().unwrap_or(0);
                let output = u["completion_tokens"].as_u64().unwrap_or(0);
                (input > 0 || output > 0).then_some(Usage { input, output })
            });
            Update {
                delta: text("content"),
                reasoning: text("reasoning_content").or_else(|| text("reasoning")),
                usage,
                ..Update::default()
            }
        }
        Protocol::Anthropic => {
            let kind = value["type"].as_str().unwrap_or(event);
            match kind {
                "content_block_delta" => {
                    let d = &value["delta"];
                    match d["type"].as_str() {
                        Some("text_delta") => Update { delta: d["text"].as_str().map(str::to_string), ..Update::default() },
                        Some("thinking_delta") => {
                            Update { reasoning: d["thinking"].as_str().map(str::to_string), ..Update::default() }
                        }
                        _ => Update::default(),
                    }
                }
                "message_start" => {
                    let input = value["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0);
                    Update { usage: Some(Usage { input, output: 0 }), ..Update::default() }
                }
                "message_delta" => {
                    let output = value["usage"]["output_tokens"].as_u64().unwrap_or(0);
                    Update { usage: Some(Usage { input: 0, output }), ..Update::default() }
                }
                "message_stop" => Update { done: true, ..Update::default() },
                _ => Update::default(),
            }
        }
        Protocol::Gemini => {
            let mut delta = String::new();
            let mut reasoning = String::new();
            if let Some(parts) = value["candidates"][0]["content"]["parts"].as_array() {
                for part in parts {
                    let Some(text) = part["text"].as_str() else { continue };
                    if part["thought"].as_bool().unwrap_or(false) {
                        reasoning.push_str(text);
                    } else {
                        delta.push_str(text);
                    }
                }
            }
            let usage = value.get("usageMetadata").and_then(|u| {
                let input = u["promptTokenCount"].as_u64().unwrap_or(0);
                let output = u["candidatesTokenCount"].as_u64().unwrap_or(0);
                (input > 0 || output > 0).then_some(Usage { input, output })
            });
            let blocked = value["promptFeedback"]["blockReason"].as_str().map(|r| format!("Gemini blocked the prompt ({r})."));
            Update {
                delta: (!delta.is_empty()).then_some(delta),
                reasoning: (!reasoning.is_empty()).then_some(reasoning),
                usage,
                error: blocked,
                done: false,
            }
        }
    }
}

/// The message inside an error body (`{"error":{"message":..}}`), else the trimmed body.
pub fn error_from_body(body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| error_message(&v).or_else(|| v.get("message").and_then(Value::as_str).map(str::to_string)))
        .unwrap_or_else(|| body.trim().chars().take(400).collect());
    redact_secrets(&message)
}

/// Blank anything that looks like an API key, so a server that echoes one cannot leak it into the page or the log.
pub fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let looks_like_key = word.len() >= 24
            && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && word.chars().any(|c| c.is_ascii_digit())
            && word.chars().any(|c| c.is_ascii_alphabetic());
        if looks_like_key {
            out.push_str("[redacted]");
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

// ---------------------------------------------------------------------------
// Google OAuth (installed-app flow with a loopback redirect)

pub const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Covers the Generative Language API when it is enabled in the project that owns the client id.
pub const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/generative-language.retriever";

pub fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                if let Some(v) = hex {
                    out.push(v);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `a=1&b=2` (a raw query, with or without a leading `?`) into pairs.
pub fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

pub fn form_body(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v))).collect::<Vec<_>>().join("&")
}

pub fn google_auth_url(client_id: &str, redirect_uri: &str, state: &str) -> String {
    format!(
        "{GOOGLE_AUTH_URL}?{}",
        form_body(&[
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("response_type", "code"),
            ("scope", GOOGLE_SCOPE),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", state),
        ])
    )
}

#[derive(Debug, PartialEq)]
pub struct Tokens {
    pub access_token: String,
    pub expires_in: u64,
    pub refresh_token: Option<String>,
}

pub fn parse_tokens(body: &str) -> Result<Tokens, String> {
    let value: Value = serde_json::from_str(body).map_err(|_| error_from_body(body))?;
    if let Some(error) = value.get("error") {
        let description = value["error_description"].as_str().or_else(|| error["message"].as_str()).or_else(|| error.as_str()).unwrap_or("login failed");
        return Err(redact_secrets(description));
    }
    let access_token = value["access_token"].as_str().ok_or("Google returned no access token")?.to_string();
    Ok(Tokens {
        access_token,
        expires_in: value["expires_in"].as_u64().unwrap_or(3600),
        refresh_token: value["refresh_token"].as_str().map(str::to_string),
    })
}

/// Make the replacement end the way the original did, so applying a code block does not add or drop a final newline.
pub fn match_trailing_newline(original: &str, replacement: &str) -> String {
    let mut out = replacement.replace("\r\n", "\n");
    if original.contains("\r\n") {
        out = out.replace('\n', "\r\n");
    }
    let orig_nl = original.ends_with('\n');
    let new_nl = out.ends_with('\n');
    if orig_nl && !new_nl {
        out.push_str(if original.ends_with("\r\n") { "\r\n" } else { "\n" });
    } else if !orig_nl && new_nl {
        while out.ends_with('\n') || out.ends_with('\r') {
            out.pop();
        }
    }
    out
}

/// One file (or selection) the user attached from the editor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub text: String,
    /// `"file"` or `"selection"`.
    pub kind: String,
}

/// A code fence longer than any run of backticks inside `text`, so a file that contains ``` does not break the prompt.
fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

fn fenced(text: &str) -> String {
    let fence = fence_for(text);
    format!("{fence}\n{text}\n{fence}")
}

/// The attached material as the model sees it. One attachment keeps the plain form; several get a heading each, which
/// is also how the model is asked to label its answers.
pub fn attachment_block(files: &[Attachment]) -> String {
    match files {
        [] => String::new(),
        [one] => format!("Attached ({}):\n{}", one.name, fenced(&one.text)),
        many => {
            let mut out = format!("Attached files ({}):", many.len());
            for f in many {
                out.push_str(&format!("\n\n### {}\n{}", f.name, fenced(&f.text)));
            }
            out
        }
    }
}

/// What the model is told when the user attached something and allows edits.
pub fn edit_instruction(files: &[Attachment]) -> String {
    if files.len() > 1 {
        return "If you change any of the attached files, reply with a short explanation and then, for EACH changed file, a line \
                \"### <file name exactly as attached>\" followed by ONE fenced code block with that file's COMPLETE new content: never \
                partial snippets, never placeholders such as \"// ...\" or \"rest unchanged\". Do not include files that need no change. \
                For a small change in a file you may instead put under its \"### name\" line a block of patches: one or more sections \
                \"<<<<<<< SEARCH\", the exact lines copied from that file, \"=======\", the new lines, \">>>>>>> REPLACE\"; each SEARCH must be unique in the file."
            .to_string();
    }
    let what = if files.first().is_some_and(|f| f.kind == "selection") { "selection" } else { "file" };
    format!(
        "If you change the attached {what}, reply with a short explanation and then the COMPLETE new {what} in ONE fenced code block: \
         never partial snippets, never placeholders such as \"// ...\" or \"rest unchanged\". If no change is needed, do not include a code block with the {what}. \
         For a small change you may instead send patches in ONE fenced block: one or more sections \"<<<<<<< SEARCH\", the exact lines copied from the {what}, \
         \"=======\", the new lines, \">>>>>>> REPLACE\"; each SEARCH must be unique in the {what}."
    )
}

/// The attachments (and, when editing is allowed, the edit rule) stored with a user turn.
pub fn context_block(files: &[Attachment], allow_edit: bool) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut out = attachment_block(files);
    if allow_edit {
        out.push_str("\n\n");
        out.push_str(&edit_instruction(files));
    }
    out
}

/// A short label for the attachments, shown on the user's message.
pub fn files_label(files: &[Attachment]) -> String {
    match files {
        [] => String::new(),
        [one] => one.name.clone(),
        many => {
            let names: Vec<&str> = many.iter().map(|f| f.name.as_str()).collect();
            if many.len() <= 3 { names.join(", ") } else { format!("{} + {} more", names[..2].join(", "), many.len() - 2) }
        }
    }
}

/// Keep the attachments within `limit` bytes in all, cutting the last ones first.
pub fn cap_attachments(files: &mut Vec<Attachment>, limit: usize) {
    let mut left = limit;
    let mut keep = Vec::new();
    for mut f in files.drain(..) {
        if left == 0 {
            continue;
        }
        if f.text.len() > left {
            let mut cut = left;
            while !f.text.is_char_boundary(cut) {
                cut -= 1;
            }
            f.text.truncate(cut);
            f.text.push_str("\n… (truncated)");
            left = 0;
        } else {
            left -= f.text.len();
        }
        keep.push(f);
    }
    *files = keep;
}

/// Does the question ask the AI to produce a file? (a creating verb and a file word, in Portuguese or English)
pub fn wants_new_file(text: &str) -> bool {
    let t = text.to_lowercase();
    const VERBS: [&str; 14] = ["crie", "criar", "cria ", "gere", "gerar", "escreva", "escrever", "monte", "montar", "create", "generate", "write", "make ", "produza"];
    const NOUNS: [&str; 10] = ["arquivo", ".md", "markdown", "readme", "documentação", "documentacao", "documento", " file", "document", "changelog"];
    VERBS.iter().any(|v| t.contains(v)) && NOUNS.iter().any(|n| t.contains(n))
}

/// Added when the question asks for a file. Gemini's website may put the "file" into its Canvas panel, which never
/// reaches OpenIDEA, and then says it created a file (it cannot write to the disk). This keeps the content in the chat.
pub const NEW_FILE_NOTE: &str = "Responda aqui no próprio chat. Não abra o Canvas nem diga que criou um arquivo (você não grava no meu computador): escreva o conteúdo completo em um bloco de código e coloque o nome do arquivo, por exemplo `README.md`, na linha antes do bloco.";

/// The text copied for a chat website: the question, the attached files and the edit rule.
pub fn web_prompt(text: &str, files: &[Attachment], allow_edit: bool) -> String {
    let mut out = text.trim().to_string();
    if !files.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&context_block(files, allow_edit));
    }
    if wants_new_file(text) {
        out.push_str("\n\n");
        out.push_str(NEW_FILE_NOTE);
    }
    out
}

/// What changed in an answer that is read again and again from the page: more text at the end, or a rewrite.
#[derive(Debug, PartialEq)]
pub enum Delta {
    None,
    Append(String),
    Replace(String),
}

pub fn answer_delta(old: &str, new: &str) -> Delta {
    if new == old {
        Delta::None
    } else if let Some(rest) = new.strip_prefix(old) {
        Delta::Append(rest.to_string())
    } else {
        Delta::Replace(new.to_string())
    }
}

/// Is this answer a plausible replacement for what was attached? Catches the two ways applying goes wrong:
/// a whole file poured over a small selection, or a short snippet poured over a whole file.
pub fn apply_risk(original: &str, code: &str, is_selection: bool) -> Option<&'static str> {
    let orig_lines = original.lines().count().max(1);
    let code_lines = code.lines().count().max(1);
    let opens_a_file = |t: &str| t.trim_start().starts_with("<?php") || t.trim_start().starts_with("#!") || t.trim_start().starts_with("<!doctype");
    if is_selection {
        let whole_file_over_a_selection =
            (opens_a_file(code) && !opens_a_file(original)) || (code_lines >= 40 && code_lines >= orig_lines * 4);
        if whole_file_over_a_selection {
            return Some(
                "The answer looks like a whole file, but only a selection was attached. Applying it would leave the old code around it. Attach the whole file (select nothing) and ask again, or apply anyway.",
            );
        }
    } else if (orig_lines >= 8 && code_lines * 2 <= orig_lines) || (original.len() >= 400 && code.len() * 3 < original.len()) {
        return Some(
            "The answer looks like a short snippet, but the whole file was attached. Applying it would replace the whole file with that snippet. Select the part you want changed and attach the selection, or apply anyway.",
        );
    }
    None
}


// ---------------------------------------------------------------------------
// Applying part of a file: patches and loose snippets

/// A change written as "this old text becomes that new text".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub search: String,
    pub replace: String,
}

/// A byte range of the text being edited and what replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub start: usize,
    pub end: usize,
    pub replacement: String,
}

fn is_marker(line: &str, word: &str) -> bool {
    let t = line.trim();
    let chevrons = t.chars().take_while(|c| *c == '<').count();
    chevrons >= 5 && t[chevrons..].trim().eq_ignore_ascii_case(word)
}

fn is_close_marker(line: &str) -> bool {
    let t = line.trim();
    let chevrons = t.chars().take_while(|c| *c == '>').count();
    chevrons >= 5 && t[chevrons..].trim().eq_ignore_ascii_case("REPLACE")
}

/// Patches in the form
/// ```text
/// <<<<<<< SEARCH
/// old lines
/// =======
/// new lines
/// >>>>>>> REPLACE
/// ```
/// (several allowed in one block). Empty when the code is not written that way.
pub fn parse_patches(code: &str) -> Vec<Patch> {
    let mut out = Vec::new();
    let mut state = 0; // 0 outside, 1 in search, 2 in replace
    let (mut search, mut replace): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    for line in code.replace("\r\n", "\n").lines().map(str::to_owned).collect::<Vec<_>>().iter() {
        match state {
            0 if is_marker(line, "SEARCH") => {
                state = 1;
                search.clear();
                replace.clear();
            }
            1 if line.trim() == "=======" => state = 2,
            2 if is_close_marker(line) => {
                out.push(Patch { search: search.join("\n"), replace: replace.join("\n") });
                state = 0;
            }
            1 => search.push(line),
            2 => replace.push(line),
            _ => {}
        }
    }
    out
}

pub fn has_patch_markers(code: &str) -> bool {
    code.lines().any(|l| is_marker(l, "SEARCH"))
}

struct Line<'a> {
    start: usize,
    /// Without the line break.
    end: usize,
    text: &'a str,
}

fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    for chunk in text.split_inclusive('\n') {
        let body = chunk.strip_suffix('\n').unwrap_or(chunk);
        let body = body.strip_suffix('\r').unwrap_or(body);
        out.push(Line { start, end: start + body.len(), text: body });
        start += chunk.len();
    }
    out
}

fn leading_ws(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Give `replacement` the indentation the file has where `search` was found, when the two differ only by that.
fn reindent(replacement: &str, file_first: &str, search_first: &str) -> String {
    let (fi, si) = (leading_ws(file_first), leading_ws(search_first));
    if fi == si || !fi.starts_with(si) {
        return replacement.to_string();
    }
    let extra = &fi[si.len()..];
    replacement.split('\n').map(|l| if l.trim().is_empty() { l.to_string() } else { format!("{extra}{l}") }).collect::<Vec<_>>().join("\n")
}

/// Where in `region` does `search` occur: exactly, then ignoring trailing spaces, then ignoring indentation.
fn find_lines(region: &str, search: &str) -> Vec<(usize, usize, usize)> {
    // (start byte, end byte, how loose the match had to be: 0 exact, 1 trailing spaces, 2 indentation)
    let want: Vec<&str> = search.split('\n').collect();
    if want.iter().all(|l| l.trim().is_empty()) {
        return Vec::new();
    }
    let have = lines_of(region);
    for level in 0..3 {
        let eq = |a: &str, b: &str| match level {
            0 => a == b,
            1 => a.trim_end() == b.trim_end(),
            _ => a.trim() == b.trim(),
        };
        let mut found = Vec::new();
        if have.len() >= want.len() {
            for i in 0..=have.len() - want.len() {
                if (0..want.len()).all(|j| eq(have[i + j].text, want[j])) {
                    found.push((have[i].start, have[i + want.len() - 1].end, level));
                }
            }
        }
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Turn patches into non-overlapping hunks of `region`. Each patch must match exactly one place.
pub fn plan_patches(region: &str, patches: &[Patch]) -> Result<Vec<Hunk>, String> {
    let mut hunks: Vec<Hunk> = Vec::new();
    for (n, patch) in patches.iter().enumerate() {
        let label = if patches.len() > 1 { format!("Patch {} of {}", n + 1, patches.len()) } else { "The patch".to_string() };
        if patch.search.trim().is_empty() {
            return Err(format!("{label} has no old code to look for. Say which lines it replaces."));
        }
        let found = find_lines(region, &patch.search);
        match found.as_slice() {
            [] => return Err(format!("{label}: could not find the old code in the file. It may have changed, or it was not copied exactly.")),
            [(start, end, level)] => {
                let replacement = if *level == 2 {
                    reindent(&patch.replace, &region[*start..*end], patch.search.split('\n').next().unwrap_or(""))
                } else {
                    patch.replace.clone()
                };
                hunks.push(Hunk { start: *start, end: *end, replacement });
            }
            many => return Err(format!("{label}: the old code appears in {} places. Ask for more surrounding lines so it is unique.", many.len())),
        }
    }
    hunks.sort_by_key(|h| h.start);
    if hunks.windows(2).any(|w| w[0].end > w[1].start) {
        return Err("Two patches touch the same lines. Ask for them to be merged.".into());
    }
    Ok(hunks)
}

pub fn apply_hunks(region: &str, hunks: &[Hunk]) -> String {
    let mut out = String::with_capacity(region.len());
    let mut at = 0;
    for h in hunks {
        out.push_str(&region[at..h.start]);
        out.push_str(&h.replacement);
        at = h.end;
    }
    out.push_str(&region[at..]);
    out
}

/// Give each hunk's replacement the line endings of the text it goes into (a CRLF file stays CRLF).
pub fn fit_line_endings(base: &str, hunks: &mut [Hunk]) {
    if base.contains("\r\n") {
        for h in hunks.iter_mut() {
            h.replacement = h.replacement.replace("\r\n", "\n").replace('\n', "\r\n");
        }
    }
}

/// A line with its byte span (terminator included) and its text without trailing whitespace, which is what is compared.
struct SpanLine<'a> {
    start: usize,
    end: usize,
    key: &'a str,
}

fn span_lines(text: &str) -> Vec<SpanLine<'_>> {
    let mut out = Vec::new();
    let mut start = 0;
    for chunk in text.split_inclusive('\n') {
        out.push(SpanLine { start, end: start + chunk.len(), key: chunk.trim_end() });
        start += chunk.len();
    }
    out
}

/// Largest middle section (old lines x new lines) that is compared line by line; beyond it the middle is one hunk.
const MAX_DIFF_CELLS: usize = 4_000_000;

/// "This whole text becomes that text", reduced to the hunks that really differ. Lines that are the same apart from
/// trailing spaces and line endings are left exactly as they are in `old`, so a model that returns a whole file with
/// small differences in spacing does not rewrite the file. Line endings and the final newline follow `old`.
pub fn minimal_hunks(old: &str, new: &str) -> Vec<Hunk> {
    // An empty side has no line endings or final newline to follow.
    let new = if old.is_empty() || new.is_empty() { new.to_string() } else { match_trailing_newline(old, new) };
    let a = span_lines(old);
    let b = span_lines(&new);
    let mut lo = 0;
    while lo < a.len() && lo < b.len() && a[lo].key == b[lo].key {
        lo += 1;
    }
    let (mut ea, mut eb) = (a.len(), b.len());
    while ea > lo && eb > lo && a[ea - 1].key == b[eb - 1].key {
        ea -= 1;
        eb -= 1;
    }
    let (n, m) = (ea - lo, eb - lo);
    // Pairs of equal lines inside the middle, from a longest common subsequence.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    if n > 0 && m > 0 && n.saturating_mul(m) <= MAX_DIFF_CELLS {
        let w = m + 1;
        let mut t = vec![0u16; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                t[i * w + j] = if a[lo + i].key == b[lo + j].key { t[(i + 1) * w + j + 1] + 1 } else { t[(i + 1) * w + j].max(t[i * w + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n && j < m {
            if a[lo + i].key == b[lo + j].key {
                pairs.push((lo + i, lo + j));
                i += 1;
                j += 1;
            } else if t[(i + 1) * w + j] >= t[i * w + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    pairs.push((ea, eb));
    let eol = if old.contains("\r\n") { "\r\n" } else { "\n" };
    let mut hunks = Vec::new();
    let (mut ai, mut bj) = (lo, lo);
    for (pi, pj) in pairs {
        if pi > ai || pj > bj {
            let start = if ai < a.len() { a[ai].start } else { old.len() };
            let end = if pi > ai { a[pi - 1].end } else { start };
            let mut replacement = if pj > bj { new[b[bj].start..b[pj - 1].end].to_string() } else { String::new() };
            // Lines added after a last line that has no newline need one to start on their own line.
            if start == old.len() && !old.is_empty() && !old.ends_with('\n') && !replacement.is_empty() {
                replacement.insert_str(0, eol);
            }
            hunks.push(Hunk { start, end, replacement });
        }
        ai = pi + 1;
        bj = pj + 1;
    }
    hunks
}

fn is_comment_or_attribute(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with("/**") || t.starts_with('*') || t.starts_with("*/") || t.starts_with("//") || t.starts_with('#') || t.starts_with('@')
}

/// The function name in a signature line: the identifier just before the first `(`.
fn name_before_paren(line: &str) -> Option<&str> {
    let head = &line[..line.find('(')?];
    let name = head.trim_end().rsplit(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).next()?;
    (!name.is_empty()).then_some(name)
}

/// Find the piece of `region` that a loose snippet (usually one function or method) replaces: the same signature line,
/// extended to the end of its braces, or of its indentation block.
pub fn locate_snippet(region: &str, snippet: &str) -> Result<Hunk, String> {
    let snippet = snippet.trim_end_matches('\n');
    let snip_lines: Vec<&str> = snippet.split('\n').collect();
    let Some(sig_idx) = snip_lines.iter().position(|l| !is_comment_or_attribute(l)) else {
        return Err("The code has nothing to match against the file.".into());
    };
    let sig = snip_lines[sig_idx].trim();
    let have = lines_of(region);

    let mut candidates: Vec<usize> = (0..have.len()).filter(|&i| have[i].text.trim() == sig).collect();
    if candidates.is_empty() {
        if let Some(name) = name_before_paren(sig) {
            let needle = format!("{name}(");
            let looks_like_definition = |l: &str| {
                let t = l.trim_start();
                ["function ", "def ", "fn ", "func ", "public ", "private ", "protected ", "static ", "async ", "export "].iter().any(|k| t.starts_with(k))
                    || t.starts_with(name)
            };
            candidates = (0..have.len()).filter(|&i| have[i].text.contains(&needle) && looks_like_definition(have[i].text)).collect();
        }
    }
    let first = match candidates.as_slice() {
        [] => return Err("Could not find where this code goes: no line in the file matches its first line. Select that part in the editor and attach the selection instead.".into()),
        [one] => *one,
        many => return Err(format!("This code could go in {} places. Select the part you want changed in the editor and attach the selection.", many.len())),
    };

    // The end of that definition.
    let mut depth: i32 = 0;
    let mut opened = false;
    let mut last = None;
    for (i, line) in have.iter().enumerate().skip(first) {
        for c in line.text.chars() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if opened && depth <= 0 {
            last = Some(i);
            break;
        }
        if !opened && i >= first + 3 {
            break;
        }
    }
    let last = match last {
        Some(i) => i,
        None => {
            // No braces: an indentation block (Python, YAML...).
            let base = leading_ws(have[first].text).len();
            let mut end = first;
            for (i, line) in have.iter().enumerate().skip(first + 1) {
                if line.text.trim().is_empty() {
                    continue;
                }
                if leading_ws(line.text).len() <= base {
                    break;
                }
                end = i;
            }
            end
        }
    };

    // Take the comment block right above it when the snippet brings its own.
    let mut top = first;
    if sig_idx > 0 {
        while top > 0 && {
            let t = have[top - 1].text.trim();
            t.starts_with("/**") || t.starts_with('*') || t.starts_with("*/") || t.starts_with("//") || t.starts_with('#') || t.starts_with('@')
        } {
            top -= 1;
        }
    }

    let body = reindent(snippet, have[first].text, snip_lines[sig_idx]);
    Ok(Hunk { start: have[top].start, end: have[last].end, replacement: body })
}

/// Where a new file may be created: a path inside the project, given relative to its root (or absolute under it).
/// Refuses anything that could leave the project or touch version control. Returns the root-relative path.
pub fn safe_new_file_path(name: &str, root: &str) -> Result<String, String> {
    let mut path = name.trim().trim_matches('`').trim().to_string();
    if path.is_empty() {
        return Err("The file has no name.".into());
    }
    let root = root.trim_end_matches('/');
    if path.starts_with('/') {
        match path.strip_prefix(root) {
            Some(rest) if !root.is_empty() && rest.starts_with('/') => path = rest.to_string(),
            _ => return Err("That path is outside the open project. Use a path relative to the project root.".into()),
        }
    }
    let path = path.trim_start_matches("./").trim_start_matches('/').to_string();
    if path.is_empty() || path.ends_with('/') {
        return Err("That is a folder, not a file name.".into());
    }
    if path.contains('\0') || path.contains('\\') || path.len() > 300 {
        return Err("That file name has characters that are not allowed.".into());
    }
    for part in path.split('/') {
        if part == ".." || part == "." || part.is_empty() {
            return Err("Paths with “..” or empty parts are not allowed.".into());
        }
        if part == ".git" {
            return Err("Files inside .git are never written.".into());
        }
    }
    Ok(path)
}

const FILE_EXTENSIONS: [&str; 36] = [
    "md", "txt", "php", "js", "mjs", "ts", "tsx", "jsx", "json", "yml", "yaml", "toml", "html", "htm", "css", "scss", "sql", "sh", "py", "rb",
    "go", "rs", "java", "kt", "c", "h", "cpp", "cs", "vue", "xml", "ini", "conf", "env", "gitignore", "svg", "csv",
];

/// The last thing in `line` that looks like a file name with a known extension (never a link).
fn file_name_in(line: &str, first: bool) -> Option<String> {
    if line.contains("://") {
        return None;
    }
    let mut found = None;
    for raw in line.split(|c: char| c.is_whitespace() || matches!(c, '`' | '*' | '#' | '(' | ')' | '[' | ']' | '>' | ',' | ';' | '"' | '\'')) {
        let token = raw.trim_matches(|c: char| matches!(c, ':' | '.' | '-' | '_' | '/')).to_string();
        let token = if raw.starts_with("./") { raw.trim_start_matches("./").trim_end_matches(':').to_string() } else { token };
        // `.env` and `.gitignore` have no stem: the dot is part of the name (`trim_matches` above removed it)
        let token = if matches!(raw.trim_matches(|c: char| matches!(c, ':' | ',' | ';' | ')' | '(')), ".env" | ".gitignore" | ".htaccess" | ".editorconfig") {
            raw.trim_matches(|c: char| matches!(c, ':' | ',' | ';' | ')' | '(')).to_string()
        } else {
            token
        };
        let dotfile = token.starts_with('.') && token.matches('.').count() == 1;
        let Some((stem, ext)) = token.rsplit_once('.') else { continue };
        if (stem.is_empty() && !dotfile) || !FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        if token.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')) {
            found = Some(token);
            if first {
                break;
            }
        }
    }
    found
}

/// A block that is a terminal command rather than the contents of a file: a shell language tag, or one or two short lines
/// that start like a command (`python3 x.py a.php`, `composer install`).
pub fn looks_like_command(lang: &str, body: &str) -> bool {
    let lang = lang.trim().to_ascii_lowercase();
    if matches!(lang.as_str(), "sh" | "bash" | "zsh" | "shell" | "console" | "terminal" | "cmd" | "powershell" | "ps1" | "fish") {
        return true;
    }
    let lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() || lines.len() > 2 || body.len() > 200 {
        return false;
    }
    const STARTS: [&str; 20] = [
        "$ ", "python ", "python3 ", "php ", "node ", "npm ", "npx ", "yarn ", "pnpm ", "composer ", "pip ", "pip3 ", "cargo ", "go run", "cd ", "ls", "git ",
        "curl ", "./", "sudo ",
    ];
    lines.iter().all(|l| STARTS.iter().any(|s| l.trim_start().starts_with(s)))
}

/// Can this block be the contents of `name`? A command block never is, unless the file itself is a shell script.
pub fn block_fits_file(lang: &str, name: &str, body: &str) -> bool {
    if hard_misfit(name, body).is_some() {
        return false;
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "sh" | "bash" | "zsh") {
        return true;
    }
    !looks_like_command(lang, body)
}

/// Files that tools read as JSON: anything that is not JSON would break the project that uses them.
const STRICT_JSON_FILES: [&str; 4] = ["composer.json", "package.json", "composer.lock", "package-lock.json"];

/// Is this a drawing of a directory tree (`├── src/`), the way an answer explains a layout?
pub fn looks_like_tree(body: &str) -> bool {
    body.lines().filter(|l| l.contains("├──") || l.contains("└──")).count() >= 2
}

/// Is this a diff (lines marked "+" and "-", or a unified diff header) rather than the contents of a file? A preview of a
/// change written over the file itself destroys it.
pub fn looks_like_diff(body: &str) -> bool {
    let lines: Vec<&str> = body.lines().filter(|l| !l.trim().is_empty()).collect();
    let Some(first) = lines.first() else { return false };
    if first.starts_with("diff --git") || first.starts_with("@@ ") || (first.starts_with("--- ") && lines.get(1).is_some_and(|l| l.starts_with("+++ "))) {
        return true;
    }
    let plus = lines.iter().filter(|l| l.starts_with('+')).count();
    let minus = lines.iter().filter(|l| l.starts_with('-')).count();
    lines.len() >= 3 && plus > 0 && minus > 0 && (plus + minus) * 10 >= lines.len() * 9
}

/// Why this block can never be the contents of `name`, whatever the user confirms; `None` when it may be. Unlike
/// `block_fits_file`, which only asks, this is a refusal: a layout drawing written into `composer.json` does harm.
pub fn hard_misfit(name: &str, body: &str) -> Option<String> {
    let file = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    let ext = file.rsplit('.').next().unwrap_or("");
    let is_text_doc = matches!(ext, "md" | "markdown" | "txt" | "text" | "rst");
    if looks_like_diff(body) && !is_text_doc && !matches!(ext, "diff" | "patch") {
        return Some(format!("This block is a diff (lines starting with + and -), not the contents of {name}. Nothing was written."));
    }
    if looks_like_tree(body) && !is_text_doc {
        return Some(format!("This block is a drawing of a directory tree, not the contents of {name}. Nothing was written."));
    }
    if STRICT_JSON_FILES.contains(&file.as_str()) && serde_json::from_str::<serde_json::Value>(body).is_err() {
        return Some(format!("{name} has to be valid JSON and this block is not. Nothing was written."));
    }
    None
}

/// Files an answer proposes to create: code blocks whose preceding lines name a file that was not attached.
/// Patch blocks are never files. Returns (file name, content) in order.
pub fn extract_new_files(markdown: &str, attached_names: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut hint: Option<String> = None;
    let mut strong = false; // the hint came from a heading or list title: prose cannot replace it
    let mut lines = markdown.replace("\r\n", "\n").lines().map(str::to_string).collect::<Vec<_>>().into_iter();
    while let Some(line) = lines.next() {
        let t = line.trim_start();
        let ticks = t.chars().take_while(|c| *c == '`').count();
        if ticks >= 3 {
            let mut code = Vec::new();
            for inner in lines.by_ref() {
                let it = inner.trim();
                if it.chars().take_while(|c| *c == '`').count() >= ticks && it.chars().all(|c| c == '`') {
                    break;
                }
                code.push(inner);
            }
            let body = code.join("\n");
            let lang = t.trim_start_matches('`').trim().to_string();
            if let Some(name) = hint.clone() {
                let base = name.rsplit('/').next().unwrap_or(&name).to_string();
                let attached = attached_names.iter().any(|a| a == &name || a == &base);
                if attached || has_patch_markers(&body) {
                    hint = None;
                    strong = false;
                } else if block_fits_file(&lang, &name, &body) && !body.trim().is_empty() {
                    out.push((name, body));
                    hint = None;
                    strong = false;
                }
                // a command block (`python3 x.py`) is skipped: the file's real contents come in a later block
            }
        } else {
            let heading = t.starts_with('#') || t.starts_with("**") || t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.contains(|c| c == '.' || c == ')');
            if let Some(name) = file_name_in(&line, true) {
                if heading || !strong {
                    hint = Some(name);
                    strong = heading;
                }
            }
        }
    }
    out
}

pub fn title_from(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Chat").trim();
    let mut title: String = line.chars().take(48).collect();
    if line.chars().count() > 48 {
        title.push('…');
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "├── composer.json\n├── public/\n│   └── index.php\n└── src/\n    └── Views/";

    #[test]
    fn a_directory_tree_is_never_the_content_of_a_source_file() {
        assert!(looks_like_tree(TREE));
        for name in ["composer.json", "src/Core/Router.php", "package.json", "main.rs"] {
            assert!(hard_misfit(name, TREE).is_some(), "{name} must refuse a tree");
            assert!(!block_fits_file("", name, TREE));
        }
        // Documentation may hold a tree.
        assert!(hard_misfit("README.md", TREE).is_none());
        assert!(hard_misfit("docs/layout.txt", TREE).is_none());
    }

    // What was written over UserController.php: the preview of a patch, with its "-" and "+" lines.
    const PREVIEW_DIFF: &str = "-         $render($viewPath, $data);\n-     }\n- }\n+         $render($viewPath, $data);\n+     }\n+ \n+     protected function flash(string $key, mixed $value): void\n+     {\n+         $_SESSION['_flash'][$key] = $value;\n+     }\n+ }\n";

    #[test]
    fn a_diff_is_never_written_as_the_contents_of_a_source_file() {
        assert!(looks_like_diff(PREVIEW_DIFF));
        for name in ["src/Controllers/UserController.php", "main.rs", "app.js", "composer.json"] {
            assert!(hard_misfit(name, PREVIEW_DIFF).is_some(), "{name}");
            assert!(!block_fits_file("diff", name, PREVIEW_DIFF));
        }
        assert!(looks_like_diff("diff --git a/x b/x\nindex 1..2\n"));
        assert!(looks_like_diff("--- a/x.php\n+++ b/x.php\n@@ -1 +1 @@\n-a\n+b\n"));
        // A diff file, or documentation, may hold one.
        assert!(hard_misfit("fix.patch", PREVIEW_DIFF).is_none());
        assert!(hard_misfit("CHANGES.md", PREVIEW_DIFF).is_none());
    }

    #[test]
    fn lists_and_code_with_minus_signs_are_not_diffs() {
        assert!(!looks_like_diff("- item um\n- item dois\n- item tres\n"));
        assert!(!looks_like_diff("services:\n  - web\n  - db\n"));
        assert!(!looks_like_diff("<?php\n$x = -1;\n$y = $x + 2;\n-- comentario sql\nreturn $y;\n"));
        assert!(!looks_like_diff(""));
    }

    #[test]
    fn manifests_must_stay_valid_json() {
        assert!(hard_misfit("composer.json", "{\"name\": \"a/b\", \"require\": {}}").is_none());
        assert!(hard_misfit("vendor/x/composer.json", "not json at all").is_some());
        assert!(hard_misfit("package.json", "{\"a\": ").is_some());
        // Other JSON files may be JSONC (comments in tsconfig.json): only the manifests are strict.
        assert!(hard_misfit("tsconfig.json", "{ // comment\n \"a\": 1 }").is_none());
    }

    fn lines_numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    /// The text with trailing spaces and line endings ignored, which is what `minimal_hunks` promises to preserve.
    fn same_text(a: &str, b: &str) -> bool {
        let norm = |t: &str| t.lines().map(|l| l.trim_end().to_string()).collect::<Vec<_>>();
        norm(a) == norm(b)
    }

    #[test]
    fn one_changed_line_is_one_small_hunk() {
        let old = lines_numbered(100);
        let new = old.replace("line 50\n", "line fifty\n");
        let hunks = minimal_hunks(&old, &new);
        assert_eq!(hunks.len(), 1);
        assert_eq!(&old[hunks[0].start..hunks[0].end], "line 50\n");
        assert_eq!(hunks[0].replacement, "line fifty\n");
        assert_eq!(apply_hunks(&old, &hunks), new);
    }

    #[test]
    fn inserting_and_deleting_lines_touches_only_those_lines() {
        let old = lines_numbered(10);
        let inserted = old.replace("line 5\n", "line 5\nnew a\nnew b\n");
        let hunks = minimal_hunks(&old, &inserted);
        assert_eq!(hunks.len(), 1);
        assert_eq!((hunks[0].start, hunks[0].end), (hunks[0].start, hunks[0].start), "a pure insertion removes nothing");
        assert_eq!(apply_hunks(&old, &hunks), inserted);

        let deleted = old.replace("line 3\nline 4\n", "");
        let hunks = minimal_hunks(&old, &deleted);
        assert_eq!(hunks.len(), 1);
        assert_eq!(&old[hunks[0].start..hunks[0].end], "line 3\nline 4\n");
        assert_eq!(apply_hunks(&old, &hunks), deleted);
    }

    #[test]
    fn two_far_apart_changes_are_two_hunks_and_the_middle_is_untouched() {
        let old = lines_numbered(60);
        let new = old.replace("line 5\n", "five\n").replace("line 55\n", "fifty-five\n");
        let hunks = minimal_hunks(&old, &new);
        assert_eq!(hunks.len(), 2);
        assert_eq!(apply_hunks(&old, &hunks), new);
    }

    #[test]
    fn spacing_noise_alone_changes_nothing() {
        let old = "<?php\nclass A {\n    function f() {  \n        return 1;\n    }\n}\n";
        let noisy = "<?php\r\nclass A {\r\n    function f() {\r\n        return 1;\r\n    }\r\n}";
        assert!(minimal_hunks(old, noisy).is_empty());
        assert!(minimal_hunks(old, old).is_empty());
    }

    #[test]
    fn unchanged_lines_keep_their_own_text_even_when_the_model_changed_their_spacing() {
        let old = "a  \nb\nc\t\nd\n";
        let new = "a\nB\nc\nd\n";
        let hunks = minimal_hunks(old, new);
        let result = apply_hunks(old, &hunks);
        assert_eq!(result, "a  \nB\nc\t\nd\n");
        assert!(same_text(&result, new));
    }

    #[test]
    fn a_crlf_file_stays_crlf() {
        let old = "um\r\ndois\r\ntres\r\n";
        let hunks = minimal_hunks(old, "um\ndois\nTRES\n");
        assert_eq!(apply_hunks(old, &hunks), "um\r\ndois\r\nTRES\r\n");
    }

    #[test]
    fn adding_after_a_last_line_without_a_newline_starts_a_new_line() {
        let old = "a\nb";
        let new = "a\nb\nc";
        assert_eq!(apply_hunks(old, &minimal_hunks(old, new)), "a\nb\nc");
        let crlf_old = "a\r\nb";
        assert_eq!(apply_hunks(crlf_old, &minimal_hunks(crlf_old, "a\nb\nc")), "a\r\nb\r\nc");
    }

    #[test]
    fn from_or_to_nothing() {
        assert_eq!(apply_hunks("", &minimal_hunks("", "novo\narquivo\n")), "novo\narquivo\n");
        assert_eq!(apply_hunks("tudo\nisto\n", &minimal_hunks("tudo\nisto\n", "")), "");
    }

    #[test]
    fn a_moved_block_and_a_rewrite_still_give_the_right_text() {
        let old = "a\nb\nc\nd\ne\nf\n";
        for new in ["a\nd\ne\nb\nc\nf\n", "x\ny\nz\n", "a\nb\nc\nd\ne\nf\ng\nh\n", "f\ne\nd\nc\nb\na\n", "b\nd\nf\n"] {
            let hunks = minimal_hunks(old, new);
            let result = apply_hunks(old, &hunks);
            assert!(same_text(&result, new), "{new:?} -> {result:?}");
            // Hunks never overlap and stay in order.
            assert!(hunks.windows(2).all(|w| w[0].end <= w[1].start));
        }
    }

    #[test]
    fn a_huge_change_falls_back_to_one_hunk_instead_of_a_giant_table() {
        let old: String = (0..3000).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..3000).map(|i| format!("new {i}\n")).collect();
        let hunks = minimal_hunks(&old, &new);
        assert_eq!(hunks.len(), 1);
        assert_eq!(apply_hunks(&old, &hunks), new);
    }

    #[test]
    fn patch_replacements_follow_the_line_endings_of_the_file() {
        let base = "um\r\ndois\r\n";
        let mut hunks = vec![Hunk { start: 0, end: 2, replacement: "UM\nextra".into() }];
        fit_line_endings(base, &mut hunks);
        assert_eq!(hunks[0].replacement, "UM\r\nextra");
        let mut lf = vec![Hunk { start: 0, end: 2, replacement: "a\nb".into() }];
        fit_line_endings("x\ny\n", &mut lf);
        assert_eq!(lf[0].replacement, "a\nb");
    }

    #[test]
    fn ordinary_code_is_not_refused() {
        assert!(hard_misfit("src/Models/User.php", "<?php\nclass User {}\n").is_none());
        assert!(block_fits_file("php", "src/Models/User.php", "<?php\nclass User {}\n"));
    }

    fn provider(id: &str) -> Provider {
        builtin().into_iter().find(|p| p.id == id).unwrap()
    }

    fn turns() -> Vec<Turn> {
        vec![
            Turn { role: "user".into(), text: "oi".into() },
            Turn { role: "assistant".into(), text: "olá".into() },
            Turn { role: "user".into(), text: "e agora?".into() },
        ]
    }

    #[test]
    fn openai_request_has_bearer_secret_and_system() {
        let p = provider("openai");
        let built = build_chat(&p, "gpt-4.1", "Seja breve", &turns());
        assert_eq!(built.url, "https://api.openai.com/v1/chat/completions");
        let body: Value = serde_json::from_str(&built.body).unwrap();
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"].as_array().unwrap().len(), 4);
        assert_eq!(body["stream"], true);
        let auth = auth_headers(&p, true);
        assert_eq!(auth[0], ("Authorization".to_string(), "Bearer {{secret:key-openai}}".to_string()));
    }

    #[test]
    fn anthropic_request_puts_system_apart() {
        let p = provider("anthropic");
        let built = build_chat(&p, "claude-sonnet-5-5", "Seja breve", &turns());
        assert_eq!(built.url, "https://api.anthropic.com/v1/messages");
        let body: Value = serde_json::from_str(&built.body).unwrap();
        assert_eq!(body["system"], "Seja breve");
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        let auth = auth_headers(&p, true);
        assert!(auth.iter().any(|(k, v)| k == "x-api-key" && v == "{{secret:key-anthropic}}"));
        assert!(auth.iter().any(|(k, _)| k == "anthropic-version"));
    }

    #[test]
    fn gemini_request_maps_roles_and_url() {
        let p = provider("gemini");
        let built = build_chat(&p, "models/gemini-2.5-flash", "Seja breve", &turns());
        assert_eq!(
            built.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
        let body: Value = serde_json::from_str(&built.body).unwrap();
        assert_eq!(body["contents"][1]["role"], "model");
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Seja breve");
        let auth = auth_headers(&p, true);
        assert_eq!(auth[0], ("x-goog-api-key".to_string(), "{{secret:key-gemini}}".to_string()));
    }

    #[test]
    fn keyless_provider_sends_no_auth() {
        assert!(auth_headers(&provider("ollama"), true).is_empty());
        assert!(auth_headers(&provider("openai"), false).is_empty());
    }

    #[test]
    fn parses_openai_stream() {
        let u = parse_event(Protocol::OpenAi, "message", r#"{"choices":[{"delta":{"content":"Olá"}}]}"#);
        assert_eq!(u.delta.as_deref(), Some("Olá"));
        assert!(parse_event(Protocol::OpenAi, "message", "[DONE]").done);
        let r = parse_event(Protocol::OpenAi, "message", r#"{"choices":[{"delta":{"reasoning_content":"hm"}}]}"#);
        assert_eq!(r.reasoning.as_deref(), Some("hm"));
    }

    #[test]
    fn parses_anthropic_stream() {
        let u = parse_event(
            Protocol::Anthropic,
            "content_block_delta",
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Oi"}}"#,
        );
        assert_eq!(u.delta.as_deref(), Some("Oi"));
        assert!(parse_event(Protocol::Anthropic, "message_stop", r#"{"type":"message_stop"}"#).done);
        let e = parse_event(Protocol::Anthropic, "error", r#"{"type":"error","error":{"message":"overloaded"}}"#);
        assert_eq!(e.error.as_deref(), Some("overloaded"));
    }

    #[test]
    fn parses_gemini_stream_and_thoughts() {
        let u = parse_event(
            Protocol::Gemini,
            "message",
            r#"{"candidates":[{"content":{"parts":[{"text":"pensando","thought":true},{"text":"Resposta"}]}}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":5}}"#,
        );
        assert_eq!(u.delta.as_deref(), Some("Resposta"));
        assert_eq!(u.reasoning.as_deref(), Some("pensando"));
        assert_eq!(u.usage, Some(Usage { input: 3, output: 5 }));
    }

    #[test]
    fn parses_model_lists() {
        let g = parse_models(
            Protocol::Gemini,
            r#"{"models":[{"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent"]},{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]}]}"#,
        );
        assert_eq!(g, vec!["gemini-2.5-pro"]);
        let o = parse_models(Protocol::OpenAi, r#"{"data":[{"id":"b"},{"id":"a"},{"id":"a"}]}"#);
        assert_eq!(o, vec!["a", "b"]);
    }

    #[test]
    fn error_bodies_are_unwrapped_and_redacted() {
        assert_eq!(error_from_body(r#"{"error":{"message":"Invalid key"}}"#), "Invalid key");
        let leaked = error_from_body("bad key sk-ant-api03-ABCDEF1234567890abcdef1234567890 sent");
        assert!(!leaked.contains("ABCDEF1234567890"));
        assert!(leaked.contains("[redacted]"));
    }

    #[test]
    fn titles_are_short() {
        assert_eq!(title_from("\n\nComo faço X?"), "Como faço X?");
        assert!(title_from(&"a".repeat(100)).ends_with('…'));
    }

    #[test]
    fn percent_round_trip() {
        let raw = "a b/c?d=é&x";
        assert_eq!(percent_decode(&percent_encode(raw)), raw);
        assert_eq!(percent_encode("a b"), "a%20b");
        assert_eq!(percent_decode("a+b%2Fc"), "a b/c");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn parses_callback_query() {
        let q = parse_query("?code=4%2F0AbC&state=xyz&scope=a+b");
        assert_eq!(q[0], ("code".into(), "4/0AbC".into()));
        assert_eq!(q[1], ("state".into(), "xyz".into()));
        assert_eq!(q[2].1, "a b");
    }

    #[test]
    fn auth_url_has_required_parts() {
        let url = google_auth_url("id.apps.googleusercontent.com", "http://127.0.0.1:5000/oauth/callback", "s1");
        assert!(url.starts_with(GOOGLE_AUTH_URL));
        assert!(url.contains("client_id=id.apps.googleusercontent.com"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5000%2Foauth%2Fcallback"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains("state=s1"));
    }

    #[test]
    fn parses_token_responses() {
        let t = parse_tokens(r#"{"access_token":"ya29.x","expires_in":3599,"refresh_token":"1//r"}"#).unwrap();
        assert_eq!(t.access_token, "ya29.x");
        assert_eq!(t.expires_in, 3599);
        assert_eq!(t.refresh_token.as_deref(), Some("1//r"));
        let e = parse_tokens(r#"{"error":"invalid_grant","error_description":"Bad Request"}"#).unwrap_err();
        assert_eq!(e, "Bad Request");
    }

    #[test]
    fn oauth_provider_sends_bearer() {
        let p = provider("gemini-google");
        assert!(p.oauth);
        let auth = auth_headers(&p, true);
        assert_eq!(auth, vec![("Authorization".to_string(), "Bearer {{secret:oauth-gemini}}".to_string())]);
        let built = build_chat(&p, "gemini-2.5-flash", "", &turns());
        assert!(built.url.contains(":streamGenerateContent"));
    }

    #[test]
    fn replacement_keeps_the_original_ending() {
        assert_eq!(match_trailing_newline("a\nb\n", "x\ny"), "x\ny\n");
        assert_eq!(match_trailing_newline("a\nb", "x\ny\n"), "x\ny");
        assert_eq!(match_trailing_newline("a\r\nb\r\n", "x\ny"), "x\r\ny\r\n");
        assert_eq!(match_trailing_newline("a", "x"), "x");
    }

    #[test]
    fn web_providers_have_urls_and_no_keys() {
        let g = provider("web-gemini");
        assert!(g.web_url.starts_with("https://gemini.google.com"));
        assert!(g.secret.is_none());
        // Every provider is exactly one of: an API, a website to open, or the bridge to the extension.
        assert!(builtin().iter().filter(|p| p.web_url.is_empty() && p.bridge_url.is_empty()).all(|p| !p.base_url.is_empty()));
        assert!(builtin().iter().all(|p| p.web_url.is_empty() || p.bridge_url.is_empty()));
    }

    #[test]
    fn gemini_app_provider_is_local_and_keyless() {
        let g = provider("gemini-app");
        assert_eq!(g.base_url, "http://127.0.0.1:8000/v1");
        assert!(g.secret.is_none());
        assert!(g.models.iter().any(|m| m == "gemini-web"));
        assert!(g.models.iter().any(|m| m == "helio"));
        assert!(g.models.iter().any(|m| m == "neom"));
    }

    #[test]
    fn answer_delta_appends_or_replaces() {
        assert_eq!(answer_delta("", "Oi"), Delta::Append("Oi".into()));
        assert_eq!(answer_delta("Oi", "Oi, tudo"), Delta::Append(", tudo".into()));
        assert_eq!(answer_delta("Oi", "Oi"), Delta::None);
        assert_eq!(answer_delta("Oi, tudo", "Ola"), Delta::Replace("Ola".into()));
    }

    #[test]
    fn bridge_provider_points_at_the_relay() {
        let b = provider("bridge-gemini");
        assert_eq!(b.bridge_url, BRIDGE_URL);
        assert!(b.web_url.is_empty() && b.secret.is_none());
        assert_eq!(builtin()[0].id, "bridge-gemini");
    }

    #[test]
    fn apply_risk_catches_whole_file_over_selection() {
        let selection = "public function get() {\n  return 1;\n}";
        let whole = format!("<?php\n\n{}", "line;\n".repeat(60));
        assert!(apply_risk(selection, &whole, true).is_some());
        // a normal edit of a selection is fine
        assert!(apply_risk(selection, "public function get() {\n  return 2;\n}", true).is_none());
    }

    #[test]
    fn apply_risk_catches_snippet_over_whole_file() {
        let file = "<?php\n".to_string() + &"line;\n".repeat(80);
        assert!(apply_risk(&file, "return 1;", false).is_some());
        // a full rewrite of a file is fine, and so is any edit of a small file
        assert!(apply_risk(&file, &file.replace("line", "row"), false).is_none());
        assert!(apply_risk("a\nb\n", "c\n", false).is_none());
        // a small file is not safe either: a 3-line snippet must not wipe a 14-line file
        let small = (0..14).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        assert!(apply_risk(&small, "x\ny\nz", false).is_some());
        assert!(apply_risk(&small, &small.replace("line", "row"), false).is_none());
    }

    fn file(name: &str, text: &str) -> Attachment {
        Attachment { name: name.into(), text: text.into(), kind: "file".into() }
    }

    #[test]
    fn one_attachment_keeps_the_plain_form() {
        let f = [file("app.js", "let a = 1")];
        let p = web_prompt("troque a por b", &f, true);
        assert!(p.starts_with("troque a por b"));
        assert!(p.contains("Attached (app.js):"));
        assert!(p.contains("COMPLETE new file"));
        assert_eq!(web_prompt("oi", &[], true), "oi");
    }

    #[test]
    fn several_attachments_get_a_heading_each_and_a_per_file_rule() {
        let f = [file("a.php", "<?php a();"), file("b.php", "<?php b();")];
        let p = web_prompt("refatore", &f, true);
        assert!(p.contains("Attached files (2):"));
        assert!(p.contains("### a.php\n```\n<?php a();\n```"));
        assert!(p.contains("### b.php"));
        assert!(p.contains("for EACH changed file"));
        assert_eq!(files_label(&f), "a.php, b.php");
        let many: Vec<Attachment> = (0..5).map(|i| file(&format!("f{i}"), "x")).collect();
        assert_eq!(files_label(&many), "f0, f1 + 3 more");
    }

    #[test]
    fn a_file_with_backticks_does_not_break_the_fence() {
        let f = [file("README.md", "uso:\n```sh\nls\n```")];
        let p = attachment_block(&f);
        assert!(p.contains("````\nuso:"), "{p}");
    }

    #[test]
    fn attachments_are_capped_in_total() {
        let mut f = vec![file("a", &"x".repeat(60)), file("b", &"y".repeat(60)), file("c", "z")];
        cap_attachments(&mut f, 80);
        assert_eq!(f.len(), 2);
        assert!(f[1].text.ends_with("(truncated)"));
        assert_eq!(f[0].text.len(), 60);
    }

    #[test]
    fn parses_search_replace_patches() {
        let code = "<<<<<<< SEARCH\nlet a = 1;\n=======\nlet a = 2;\n>>>>>>> REPLACE\n\n<<<<<<< SEARCH\nfoo();\n=======\n>>>>>>> REPLACE";
        let p = parse_patches(code);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], Patch { search: "let a = 1;".into(), replace: "let a = 2;".into() });
        assert_eq!(p[1].replace, "");
        assert!(has_patch_markers(code));
        assert!(!has_patch_markers("let a = 1;"));
        assert!(parse_patches("just code").is_empty());
    }

    #[test]
    fn a_patch_changes_only_the_matching_lines() {
        let file = "<?php\nclass A {\n    public function a() {\n        return 1;\n    }\n    public function b() {\n        return 2;\n    }\n}\n";
        let p = parse_patches("<<<<<<< SEARCH\n        return 2;\n=======\n        return 3;\n>>>>>>> REPLACE");
        let hunks = plan_patches(file, &p).unwrap();
        let out = apply_hunks(file, &hunks);
        assert_eq!(out, file.replace("return 2;", "return 3;"));
        assert!(out.contains("return 1;"));
    }

    #[test]
    fn a_patch_must_match_exactly_one_place() {
        let file = "x();\ny();\nx();\n";
        let ambiguous = plan_patches(file, &[Patch { search: "x();".into(), replace: "z();".into() }]);
        assert!(ambiguous.unwrap_err().contains("2 places"));
        let missing = plan_patches(file, &[Patch { search: "q();".into(), replace: "z();".into() }]);
        assert!(missing.unwrap_err().contains("could not find"));
        let overlapping = plan_patches(
            "a\nb\nc\n",
            &[Patch { search: "a\nb".into(), replace: "1".into() }, Patch { search: "b\nc".into(), replace: "2".into() }],
        );
        assert!(overlapping.is_err());
    }

    #[test]
    fn a_patch_tolerates_trailing_spaces_and_wrong_indentation() {
        let file = "fn main() {\n    let a = 1;  \n    run(a);\n}\n";
        let exactish = plan_patches(file, &[Patch { search: "    let a = 1;".into(), replace: "    let a = 2;".into() }]).unwrap();
        assert!(apply_hunks(file, &exactish).contains("let a = 2;"));
        // the model dropped the indentation: the replacement gets the file's
        let loose = plan_patches(file, &[Patch { search: "let a = 1;\nrun(a);".into(), replace: "let a = 5;\nrun(a);\nlog();".into() }]).unwrap();
        let out = apply_hunks(file, &loose);
        assert!(out.contains("    let a = 5;\n    run(a);\n    log();\n}"), "{out}");
    }

    #[test]
    fn a_loose_snippet_replaces_only_its_function() {
        let file = "<?php\nclass R {\n    public static function get(string $u): Route\n    {\n        return new self;\n    }\n\n    public static function post(string $u): Route\n    {\n        return new self;\n    }\n}\n";
        let snippet = "public static function post(string $u, callable $c): Route\n{\n    return new self($c);\n}";
        // the signature differs, so it is found by the function name
        let hunk = locate_snippet(file, snippet).unwrap();
        let out = apply_hunks(file, &[hunk]);
        assert!(out.contains("function get(string $u): Route\n    {\n        return new self;\n    }"), "{out}");
        assert!(out.contains("    public static function post(string $u, callable $c): Route\n    {\n        return new self($c);\n    }\n}"), "{out}");
        assert_eq!(out.matches("function post").count(), 1);
    }

    #[test]
    fn a_loose_snippet_with_the_exact_signature_and_a_python_block() {
        let py = "class A:\n    def a(self):\n        return 1\n\n    def b(self):\n        x = 1\n        return x\n\nclass B:\n    pass\n";
        let hunk = locate_snippet(py, "def b(self):\n    return 99").unwrap();
        let out = apply_hunks(py, &[hunk]);
        assert!(out.contains("    def b(self):\n        return 99\n\nclass B:"), "{out}");
        assert!(out.contains("def a(self):\n        return 1"));
    }

    #[test]
    fn a_loose_snippet_that_is_ambiguous_or_unknown_is_refused() {
        let file = "function a() {\n}\nfunction a() {\n}\n";
        assert!(locate_snippet(file, "function a() {\n  1;\n}").unwrap_err().contains("2 places"));
        assert!(locate_snippet(file, "function zzz() {\n}").unwrap_err().contains("Could not find"));
    }

    #[test]
    fn new_file_paths_stay_inside_the_project() {
        let root = "/Users/me/proj";
        assert_eq!(safe_new_file_path("README.md", root).unwrap(), "README.md");
        assert_eq!(safe_new_file_path("`docs/guia.md`", root).unwrap(), "docs/guia.md");
        assert_eq!(safe_new_file_path("./src/a.php", root).unwrap(), "src/a.php");
        assert_eq!(safe_new_file_path("/Users/me/proj/src/a.php", root).unwrap(), "src/a.php");
        for bad in ["../x.md", "a/../../x", "/etc/passwd", "/Users/me/projeto-outro/x", ".git/config", "a/.git/hooks/x", "dir/", "", "  ", "a//b", "a\\b"] {
            assert!(safe_new_file_path(bad, root).is_err(), "should refuse {bad:?}");
        }
    }

    #[test]
    fn a_request_for_a_file_adds_the_no_canvas_note() {
        for ask in ["crie um .md na raiz da pasta explicando tudo do projeto", "Gere o arquivo route_documentation.md", "create a README.md", "escreva a documentação"] {
            assert!(wants_new_file(ask), "{ask}");
            assert!(web_prompt(ask, &[], false).contains("Canvas"), "{ask}");
        }
        for ask in ["explique este código", "o que faz a função run?", "apague o arquivo antigo", "troque a por b"] {
            assert!(!wants_new_file(ask), "{ask}");
            assert!(!web_prompt(ask, &[], false).contains("Canvas"), "{ask}");
        }
    }

    #[test]
    fn finds_the_files_an_answer_wants_to_create() {
        let md = "Pronto.\n\n### README.md\n```markdown\n# Projeto\ntexto\n```\n\nA configuração em `config/app.json`:\n```json\n{\"a\": 1}\n```\n\nRode com https://exemplo.com/guia.md:\n```sh\nphp -S localhost:8000\n```\n\n**src/Route.php**\n```php\n<?php\nclass Route {}\n```";
        let files = extract_new_files(md, &["Route.php".to_string()]);
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["README.md", "config/app.json"], "{files:?}");
        assert_eq!(files[0].1, "# Projeto\ntexto");
        // a block with no file name before it is not a file, and neither is a patch
        assert!(extract_new_files("```sh\nls\n```", &[]).is_empty());
        assert!(extract_new_files("### a.php\n```\n<<<<<<< SEARCH\nx\n=======\ny\n>>>>>>> REPLACE\n```", &[]).is_empty());
        // one name serves one block only
        assert_eq!(extract_new_files("### a.md\n```\none\n```\n```\ntwo\n```", &[]).len(), 1);
    }

    #[test]
    fn a_command_block_is_never_taken_for_the_file() {
        assert!(looks_like_command("bash", "python3 validar_psr.py a.php"));
        assert!(looks_like_command("", "python3 validar_psr.py caminho/arquivo.php"));
        assert!(looks_like_command("", "composer install\nphp -S localhost:8000"));
        assert!(!looks_like_command("python", "import sys\nprint(1)"));
        assert!(!looks_like_command("", "<?php\necho 1;"));
        assert!(block_fits_file("bash", "deploy.sh", "ls"));
        assert!(!block_fits_file("bash", "validar_psr.py", "python3 validar_psr.py a.php"));
        // the answer mentions the file, shows the command first, and the code after: the code is the file
        let md = "Salve como `validar_psr.py` e rode:\n```bash\npython3 validar_psr.py a.php\n```\n\nCódigo de `validar_psr.py`:\n```python\nimport sys\nprint(\"ok\")\n```";
        let files = extract_new_files(md, &[]);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].0, "validar_psr.py");
        assert!(files[0].1.contains("import sys"), "{files:?}");
        // and the other way round: the code comes first, the command after
        let md2 = "### validar_psr.py\n```python\nimport sys\nprint(1)\n```\nRode:\n```bash\npython3 validar_psr.py a.php\n```";
        let files = extract_new_files(md2, &[]);
        assert_eq!(files.len(), 1);
        assert!(files[0].1.contains("import sys"));
    }

    #[test]
    fn a_heading_names_the_file_not_a_word_in_the_prose() {
        let md = "1. Variáveis de Ambiente (.env)\nArmazene fora do controle de versão (adicione o .env ao seu .gitignore).\n```\nDB_HOST=127.0.0.1\nDB_PORT=3306\n```\n";
        let files = extract_new_files(md, &[]);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].0, ".env");
        assert!(files[0].1.contains("DB_HOST"));
        // a language tag with accents, as Gemini labels plain snippets, still closes properly
        let g = "### .env\n```snippetdecódigo\nA=1\n```\n### src/Db.php\n```php\n<?php\nclass Db {}\n```";
        let files = extract_new_files(g, &[]);
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec![".env", "src/Db.php"], "{files:?}");
    }
}
