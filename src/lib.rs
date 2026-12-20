//! Multi Chat — one chat panel for any AI provider (Gemini, Claude, OpenAI,
//! OpenRouter, DeepSeek, Groq, Mistral, Ollama and your own endpoints).
//!
//! The panel is a web view (`web/index.html`). It talks to this component with
//! `openidea.postMessage`; the component keeps one streaming HTTP response open,
//! answers the page's `poll` messages with the text that arrived, and stores the
//! conversations in plugin storage. API keys live in the OS keychain: the plugin
//! writes `{{secret:name}}` in a header and the IDE fills it in on the way out.
//!
//! There is no agent loop: it does not edit files or run commands.

mod agent;
mod context;
mod providers;

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

use openidea_plugin::host;
use openidea_plugin::sse;
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{ContentDiff, Error, Event, HttpRequest, Invocation, LogLevel, Plugin, Range, TextEdit, register_plugin, text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use agent::AGENT_SYSTEM_PROMPT;
use context::{Candidate, MAX_CONTEXT_CHARS, MAX_FILE_BYTES};
use openidea_plugin::Project;

use providers::{
    CUSTOM_SLOTS, GOOGLE_TOKEN_URL, Protocol, Provider, Tokens, Turn, Usage, auth_headers, build_chat, builtin,
    error_from_body, form_body, google_auth_url, models_url, parse_event, parse_models, parse_query, parse_tokens,
    redact_secrets, title_from, match_trailing_newline, web_prompt, Delta, answer_delta, apply_risk, Attachment, cap_attachments,
    context_block, files_label, safe_new_file_path, extract_new_files, wants_new_file, block_fits_file, apply_hunks, has_patch_markers, locate_snippet, parse_patches, plan_patches, Hunk,
};

pub const VIEW: &str = "chat";

const INDEX_KEY: &str = "multichat.v1.index";
const CURRENT_KEY: &str = "multichat.v1.current";
const PREFS_KEY: &str = "multichat.v1.prefs";
const PREFS_MIGRATION_KEY: &str = "multichat.v1.prefs-default-4";
/// Used for one answer when the chosen Gemini model stays overloaded after every retry.
const FALLBACK_MODEL: &str = "gemini-3.8-flash";
const CHAT_PREFIX: &str = "multichat.v1.chat.";
const MODELS_PREFIX: &str = "multichat.v1.models.";
const GOOGLE_REFRESH_KEY: &str = "multichat.v1.google.refresh";
const GOOGLE_EXPIRES_KEY: &str = "multichat.v1.google.expires";
const GOOGLE_SECRET: &str = "oauth-gemini";
/// The question the Chrome extension is still answering (see `PendingBridge`).
const PENDING_BRIDGE_KEY: &str = "multichat.v1.pending-bridge";
/// How long the relay keeps a job's answer; a pending question older than this cannot be picked up again.
const BRIDGE_JOB_TTL_MS: u64 = 30 * 60 * 1000;
/// How long a question may wait behind another one the extension is still answering.
const BRIDGE_QUEUE_LIMIT_MS: u64 = 10 * 60 * 1000;
/// The changes of the last answer waiting for the user (see `SavedProposals`).
const PROPOSALS_KEY: &str = "multichat.v1.proposals";
/// The model names read from the Gemini page's picker the last time the user refreshed them.
const SITE_MODELS_KEY: &str = "multichat.v1.site-models";

const DEFAULT_HISTORY: usize = 50;
/// Seconds to wait before each automatic retry when the provider is overloaded (429/5xx).
const RETRY_DELAYS: [u64; 3] = [3, 8, 15];
/// How long to wait for a provider to start answering. A call has 5 s unless a task is open (then 60 s).
const HEADERS_TIMEOUT_MS: u32 = 50_000;
const FIRST_TRY_TIMEOUT_MS: u32 = 30_000;
const MAX_CONTEXT_BYTES: usize = 400 * 1024;

thread_local! {
    static SEQ: Cell<u64> = const { Cell::new(0) };
}

fn warn(message: &str) {
    host::log(LogLevel::Warn, &redact_secrets(message));
}

/// The files the user attached to a message. Older pages sent one `context`/`attached` pair; keep reading that.
fn parse_attachments(msg: &Value) -> Vec<Attachment> {
    let mut out = Vec::new();
    if let Some(list) = msg["attachments"].as_array() {
        for a in list.iter().take(40) {
            let text = a["text"].as_str().unwrap_or("").to_string();
            if text.is_empty() {
                continue;
            }
            out.push(Attachment {
                name: a["name"].as_str().unwrap_or("text").to_string(),
                text,
                kind: a["kind"].as_str().unwrap_or("file").to_string(),
            });
        }
    } else if let Some(text) = msg["context"].as_str().filter(|t| !t.is_empty()) {
        out.push(Attachment {
            name: msg["attached"].as_str().filter(|n| !n.is_empty()).unwrap_or("text").to_string(),
            text: text.to_string(),
            kind: msg["kind"].as_str().unwrap_or("file").to_string(),
        });
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn new_id() -> String {
    let seq = SEQ.with(|s| {
        let n = s.get().wrapping_add(1);
        s.set(n);
        n
    });
    format!("{:x}-{seq:x}", now_ms())
}

// ---------------------------------------------------------------------------
// Stored data

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoredMessage {
    role: String,
    text: String,
    /// Text attached to this turn (a file or selection). Kept apart from `text`
    /// so the bubble stays short while follow-ups still carry what the model saw.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    context: String,
    /// Label of what was attached, shown on the bubble.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    attached: String,
    /// For assistant messages: who answered.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(default)]
    created: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Conversation {
    id: String,
    title: String,
    updated: u64,
    #[serde(default)]
    messages: Vec<StoredMessage>,
    /// Chat websites already opened for this conversation (they are opened once, then reused).
    #[serde(default)]
    opened: Vec<String>,
    /// A question sent to a chat website whose answer has not come back yet.
    #[serde(default)]
    awaiting: Option<Awaiting>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Awaiting {
    prompt: String,
    provider: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct IndexEntry {
    id: String,
    title: String,
    updated: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Prefs {
    provider: String,
    model: String,
    /// How much of the project goes into a question to the Gemini site: "project", "manual" or "off".
    #[serde(default)]
    ctx_mode: String,
    /// A working folder inside the project ("src/Models"); empty is the whole project. Used in "project" mode.
    #[serde(default)]
    ctx_scope: String,
    /// The model to pick on the Gemini page before each question, by the name the page shows; empty keeps whatever the
    /// page has selected.
    #[serde(default)]
    site_model: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { provider: "web-gemini".into(), model: String::new(), ctx_mode: String::new(), ctx_scope: String::new(), site_model: String::new() }
    }
}

fn load_index() -> Vec<IndexEntry> {
    let mut index = host::storage::get(INDEX_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<IndexEntry>>(&raw).ok())
        .unwrap_or_default();
    index.sort_by(|a, b| b.updated.cmp(&a.updated));
    index
}

fn save_index(index: &[IndexEntry]) {
    if let Ok(raw) = serde_json::to_string(index) {
        if let Err(error) = host::storage::set(INDEX_KEY, &raw) {
            warn(&format!("multichat: saving chat index failed: {error}"));
        }
    }
}

fn load_chat(id: &str) -> Option<Conversation> {
    host::storage::get(&format!("{CHAT_PREFIX}{id}"))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Conversation>(&raw).ok())
}

fn history_limit() -> usize {
    host::setting_number("historyLimit").map(|n| n as usize).unwrap_or(DEFAULT_HISTORY).clamp(5, 500)
}

fn max_context() -> usize {
    host::setting_number("maxContext").map(|n| n as usize).unwrap_or(20).clamp(2, 100)
}

fn save_chat(conversation: &Conversation) -> Result<(), Error> {
    let raw = serde_json::to_string(conversation).map_err(|e| Error::Failed(e.to_string()))?;
    host::storage::set(&format!("{CHAT_PREFIX}{}", conversation.id), &raw)?;
    let mut index = load_index();
    index.retain(|entry| entry.id != conversation.id);
    index.push(IndexEntry { id: conversation.id.clone(), title: conversation.title.clone(), updated: conversation.updated });
    index.sort_by(|a, b| b.updated.cmp(&a.updated));
    let limit = history_limit();
    if index.len() > limit {
        for dropped in index.drain(limit..) {
            let _ = host::storage::delete(&format!("{CHAT_PREFIX}{}", dropped.id));
        }
    }
    save_index(&index);
    Ok(())
}

fn remove_chat(id: &str) {
    let _ = host::storage::delete(&format!("{CHAT_PREFIX}{id}"));
    let mut index = load_index();
    index.retain(|entry| entry.id != id);
    save_index(&index);
}

// ---------------------------------------------------------------------------
// Providers: the built-in ones plus the user's custom slots from Settings

fn custom_providers() -> Vec<Provider> {
    let mut out = Vec::new();
    for slot in 1..=CUSTOM_SLOTS {
        let get = |field: &str| host::setting_string(&format!("custom{slot}{field}")).unwrap_or_default().trim().to_string();
        let url = get("Url");
        if url.is_empty() {
            continue;
        }
        let name = get("Name");
        let protocol = Protocol::parse(&get("Protocol")).unwrap_or(Protocol::OpenAi);
        let models: Vec<String> = get("Models").split([',', '\n']).map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect();
        out.push(Provider {
            id: format!("custom{slot}"),
            name: if name.is_empty() { format!("Custom {slot}") } else { name },
            protocol,
            base_url: url.trim_end_matches('/').to_string(),
            secret: Some(format!("key-custom-{slot}")),
            models,
            key_url: String::new(),
            oauth: false,
            web_url: String::new(),
            bridge_url: String::new(),
        });
    }
    out
}

fn all_providers() -> Vec<Provider> {
    let mut all = builtin();
    all.extend(custom_providers());
    all
}

fn find_provider(id: &str) -> Option<Provider> {
    all_providers().into_iter().find(|p| p.id == id)
}

fn has_key(provider: &Provider) -> bool {
    provider.secret.as_deref().is_none_or(host::secret_is_set)
}

/// A custom or local endpoint may not need a key; send auth only when one is stored.
fn key_stored(provider: &Provider) -> bool {
    provider.secret.as_deref().is_some_and(host::secret_is_set)
}

fn cached_models(provider_id: &str) -> Vec<String> {
    host::storage::get(&format!("{MODELS_PREFIX}{provider_id}"))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
}

fn provider_json(provider: &Provider) -> Value {
    let mut models = provider.models.clone();
    for model in cached_models(&provider.id) {
        if !models.contains(&model) {
            models.push(model);
        }
    }
    json!({
        "id": provider.id,
        "name": provider.name,
        "protocol": provider.protocol,
        "hasKey": has_key(provider),
        "keyless": provider.secret.is_none(),
        "listed": !cached_models(&provider.id).is_empty(),
        "oauth": provider.oauth,
        "web": provider.web_url,
        "bridge": !provider.bridge_url.is_empty(),
        "keyUrl": provider.key_url,
        "models": models,
        "host": provider.base_url,
    })
}

fn host_of(url: &str) -> String {
    url.split("://").nth(1).unwrap_or(url).split(['/', '?']).next().unwrap_or("").to_string()
}

// ---------------------------------------------------------------------------
// Google sign-in (OAuth, installed-app flow with a loopback redirect)

fn setting(key: &str) -> String {
    host::setting_string(key).unwrap_or_default().trim().to_string()
}

/// Headers that go with every request to `provider` besides the key: the quota project for Google logins.
fn extra_headers(provider: &Provider) -> Vec<(String, String)> {
    let project = setting("googleProject");
    if provider.oauth && !project.is_empty() {
        vec![("x-goog-user-project".into(), project)]
    } else {
        Vec::new()
    }
}

fn token_request(fields: &[(&str, &str)]) -> HttpRequest {
    HttpRequest::post(GOOGLE_TOKEN_URL, form_body(fields).into_bytes())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
}

fn post_token_request(request: &HttpRequest) -> Result<Tokens, String> {
    match host::fetch(request) {
        Ok(response) => parse_tokens(&String::from_utf8_lossy(&response.body)),
        Err(Error::Denied(_)) => Err("Network permission denied. Allow oauth2.googleapis.com for Multi Chat in Settings › Plugins.".into()),
        Err(error) => Err(redact_secrets(&format!("Could not reach Google: {error}"))),
    }
}

/// The access token lives in the keychain (the plugin only writes it); the refresh token in plugin storage,
/// because the IDE can fill secrets into headers but not into a request body.
fn store_tokens(tokens: &Tokens) -> Result<(), Error> {
    host::secret_set(GOOGLE_SECRET, &tokens.access_token)?;
    let expires = now_ms() + tokens.expires_in.saturating_sub(60) * 1000;
    host::storage::set(GOOGLE_EXPIRES_KEY, &expires.to_string())?;
    if let Some(refresh) = &tokens.refresh_token {
        host::storage::set(GOOGLE_REFRESH_KEY, refresh)?;
    }
    Ok(())
}

fn google_sign_out() {
    let _ = host::secret_delete(GOOGLE_SECRET);
    let _ = host::storage::delete(GOOGLE_REFRESH_KEY);
    let _ = host::storage::delete(GOOGLE_EXPIRES_KEY);
}

/// Makes sure the stored access token is fresh. `Err` carries what to tell the user.
fn ensure_google_token() -> Result<(), String> {
    if !host::secret_is_set(GOOGLE_SECRET) {
        return Err("Sign in with Google first.".into());
    }
    let expires = host::storage::get(GOOGLE_EXPIRES_KEY).ok().flatten().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    if expires > now_ms() + 30_000 {
        return Ok(());
    }
    let refresh = host::storage::get(GOOGLE_REFRESH_KEY).ok().flatten().filter(|r| !r.is_empty());
    let Some(refresh) = refresh else {
        return Err("Your Google login expired. Sign in again.".into());
    };
    let (id, secret) = (setting("googleClientId"), setting("googleClientSecret"));
    let mut fields = vec![("client_id", id.as_str()), ("refresh_token", refresh.as_str()), ("grant_type", "refresh_token")];
    if !secret.is_empty() {
        fields.push(("client_secret", secret.as_str()));
    }
    match post_token_request(&token_request(&fields)) {
        Ok(tokens) => store_tokens(&tokens).map_err(|e| format!("Could not store the Google token: {e}")),
        Err(message) => {
            google_sign_out();
            Err(format!("Google login expired ({message}). Sign in again."))
        }
    }
}

// ---------------------------------------------------------------------------
// The bridge to the Chrome extension (a local relay at 127.0.0.1)

/// One call to the relay. `Err` carries something to show the user.
fn load_site_models() -> Vec<String> {
    host::storage::get(SITE_MODELS_KEY).ok().flatten().and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok()).unwrap_or_default()
}

/// A model name as typed or picked in the panel: one line, no control characters, at most 60 characters.
fn clean_site_model(raw: &str) -> String {
    let one_line: String = raw.chars().filter(|c| !c.is_control()).collect();
    one_line.trim().chars().take(60).collect()
}

/// What the extension read from the Gemini page's model picker: the names it offers and the one selected now. When
/// nothing was read, the error says why in words the user can act on.
fn parse_site_models(text: &str) -> Result<(Vec<String>, String), String> {
    let value: Value = serde_json::from_str(text).map_err(|_| "A extensão devolveu algo que não entendi.".to_string())?;
    let models: Vec<String> = value["modelos"]
        .as_array()
        .map(|list| list.iter().filter_map(Value::as_str).map(clean_site_model).filter(|m| !m.is_empty()).take(20).collect())
        .unwrap_or_default();
    if models.is_empty() {
        return Err(match value["motivo"].as_str() {
            Some("sem_seletor") => "Não achei o seletor de modelo na página do Gemini. Se o Google mudou a página, o seletor precisa de ajuste.",
            Some("menu_vazio") => "Abri o seletor de modelo, mas não achei opções no menu.",
            _ => "Não consegui ler os modelos da página do Gemini.",
        }
        .to_string());
    }
    Ok((models, value["atual"].as_str().map(clean_site_model).unwrap_or_default()))
}

/// The project's files as root-relative paths, without the ignored folders. Sorted.
fn project_paths(project: &Project) -> Vec<String> {
    let root = project.root().unwrap_or_default();
    let base = format!("{}/", root.trim_end_matches('/'));
    let mut out = Vec::new();
    for path in project.find_files("**/*", 5000).unwrap_or_default() {
        let rel = match path.strip_prefix(&base) {
            Some(rel) => rel.to_string(),
            None => path.clone(),
        };
        if rel.is_empty() || rel.starts_with('/') || context::is_ignored(&rel) {
            continue;
        }
        out.push(rel);
    }
    out.sort();
    out
}

/// Where a change ended up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Written {
    /// On disk: the file is saved with the change.
    Saved,
    /// Only in the open editor, because the file had unsaved changes of the user's: it still has to be saved.
    InEditor,
}

/// Puts a proposed change into its file, on disk. The plugin cannot save an open editor, so writing the file is the way
/// "accepted" means saved; the IDE reloads the editor and keeps the old version in its local history. Lines that did not
/// change are written back exactly as they were. Only when the file has unsaved changes of the user's (which the IDE
/// refuses to overwrite) is the change made in the editor, on the changed lines only, so none of the user's work is lost.
fn write_change(project: &Project, change: &agent::Change) -> Result<Written, Error> {
    match project.write_file(&change.path, &change.new) {
        Ok(()) => Ok(Written::Saved),
        Err(Error::Invalid(_)) if !change.created => {
            let doc = project.document(&change.path)?;
            if doc.text != change.old {
                return Err(Error::Stale);
            }
            let edits: Vec<TextEdit> = providers::minimal_hunks(&change.old, &change.new)
                .iter()
                .map(|h| TextEdit {
                    range: Range::new(text::position(&doc.text, h.start), text::position(&doc.text, h.end)),
                    text: h.replacement.clone(),
                })
                .collect();
            project.apply_document_edits(&change.path, doc.version, &edits)?;
            Ok(Written::InEditor)
        }
        Err(error) => Err(error),
    }
}

/// The file's text as it is now (unsaved editor text included), or `None` when it does not exist.
fn current_text(project: &Project, path: &str) -> Result<Option<String>, String> {
    match project.exists(path) {
        Ok(false) => Ok(None),
        Ok(true) => project.read_file(path).map(Some).map_err(|e| format!("não consegui ler {path}: {e}")),
        Err(e) => Err(format!("não consegui verificar {path}: {e}")),
    }
}

fn bridge_request(method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
    let url = format!("{}{path}", providers::BRIDGE_URL);
    let mut request = match &body {
        Some(value) => HttpRequest::post(&url, value.to_string().into_bytes()),
        None => HttpRequest::get(&url),
    };
    if method == "POST" && body.is_none() {
        request.method = "POST".into();
    }
    request = request.header("X-Multichat-Client", "plugin").header("Content-Type", "application/json");
    request.timeout_ms = Some(3000);
    match host::fetch(&request) {
        Ok(response) if response.status == 200 => {
            serde_json::from_slice::<Value>(&response.body).map_err(|e| format!("The relay sent something unexpected: {e}"))
        }
        Ok(response) => Err(format!(
            "The relay answered HTTP {}: {}",
            response.status,
            error_from_body(&String::from_utf8_lossy(&response.body))
        )),
        Err(Error::Denied(_)) => Err("Allow 127.0.0.1 for Multi Chat in Settings › Plugins › Permissions.".into()),
        Err(_) => Err(
            "The local relay is not running. Open Chrome with the Multi Chat Bridge extension installed (see bridge/README.md in the plugin folder)."
                .into(),
        ),
    }
}

// ---------------------------------------------------------------------------
// The chat

#[derive(Default)]
struct ActiveStream {
    /// Set when the answer comes from the Chrome extension through the local relay instead of an HTTP stream.
    bridge_job: Option<String>,
    /// The last phase the extension reported (queued, picked, abrindo, digitando, ...), so the page is told once per change.
    last_phase: String,
    /// The last note the extension sent about this question (for example, that the model could not be changed).
    last_note: String,
    last_poll: u64,
    poll_failures: u32,
    events: Option<sse::EventStream>,
    protocol: Option<Protocol>,
    provider_id: String,
    model: String,
    text: String,
    thinking: String,
    usage: Usage,
    stopped: bool,
    error_seen: bool,
}

/// How creating one file ended.
enum Created {
    Done { path: String, bytes: usize },
    /// A file with that name is already there and was left alone.
    Exists(String),
    Failed(String),
}

/// How applying one code block ended.
enum Applied {
    Done { name: String, text: String, saved: bool },
    /// Looks wrong for what was attached: needs the user's say-so. The flag says it is a short snippet offered for a
    /// whole file, which "apply all" retries as a change to just the part it refers to.
    Held(String, bool),
    /// The file was not open; it has been opened now.
    Opened(String),
    Failed(String),
}

/// What the user last attached from the editor: where it came from and what it said, so an answer can be applied back.
#[derive(Clone, Debug)]
struct Target {
    path: String,
    /// `None`: the whole file.
    range: Option<Range>,
    original: String,
}

#[derive(Clone)]
struct PendingRetry {
    msg: Value,
    attempt: usize,
    at: u64,
}

/// The agent state of the Gemini site conversation: the read rounds of the current question, what the website has
/// already been sent, and the changes waiting for the user.
#[derive(Default)]
struct AgentRun {
    round: usize,
    /// The text of the rounds before the current one, kept so the final answer shows all of it.
    transcript: String,
    /// The "write the action" correction was already sent for this question; it is never sent twice.
    corrected: bool,
    memory: context::ContextMemory,
    proposals: Vec<agent::Change>,
    applied: Vec<usize>,
    rejected: Vec<usize>,
    /// Actions of the last answer that could not be proposed, with the reason.
    notes: Vec<String>,
}

/// The changes of the last answer, kept in storage. The IDE drops the plugin instance when it is idle (for example while
/// the user reads the preview or the diff), and memory goes with it: without this the Accept buttons vanished.
#[derive(Serialize, Deserialize, Default)]
struct SavedProposals {
    conv: String,
    proposals: Vec<agent::Change>,
    applied: Vec<usize>,
    rejected: Vec<usize>,
    notes: Vec<String>,
}

/// The question the extension is answering, kept in storage. A slow answer can outlast the plugin instance (the IDE
/// drops it when idle, for example while the panel is hidden and stops polling); the relay still has the job, so the
/// answer is picked up again instead of being lost and leaving the chat stuck.
#[derive(Serialize, Deserialize)]
struct PendingBridge {
    conv: String,
    job: String,
    provider: String,
    round: usize,
    corrected: bool,
    transcript: String,
    started: u64,
}

/// What the workspace contributes to one question.
struct Gathered {
    tree: Option<String>,
    budget: context::Budget,
}

#[derive(Default)]
pub struct Chat {
    pending_retry: Option<PendingRetry>,
    targets: Vec<Target>,
    stream: Option<ActiveStream>,
    starting: bool,
    conversation: Conversation,
    prefs: Prefs,
    loaded: bool,
    agent: AgentRun,
}

impl Chat {
    fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.prefs = host::storage::get(PREFS_KEY)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Prefs>(&raw).ok())
            .unwrap_or_else(|| Prefs {
                provider: host::setting_string("provider").unwrap_or_else(|| Prefs::default().provider),
                model: host::setting_string("model").unwrap_or_default(),
                ..Prefs::default()
            });
        if find_provider(&self.prefs.provider).is_none() {
            self.prefs = Prefs::default();
        }
        // One time: move users who were on an earlier default to the Google login with a model that answers.
        if host::storage::get(PREFS_MIGRATION_KEY).ok().flatten().is_none() {
            if self.prefs.provider == "web-gemini" || self.prefs.provider == "gemini" || self.prefs.provider == "gemini-google" {
                // The user's own account on the website is the default; the API providers stay one click away.
                self.prefs = Prefs::default();
                self.save_prefs();
            }
            let _ = host::storage::set(PREFS_MIGRATION_KEY, "1");
        }
        // Google retired this id for accounts like this one (HTTP 404); keep the user on a model that answers.
        if self.prefs.provider.starts_with("gemini") && self.prefs.model == "gemini-2.5-pro" {
            self.prefs.model = "gemini-3.8-flash".into();
            self.save_prefs();
        }
        self.conversation = host::storage::get(CURRENT_KEY)
            .ok()
            .flatten()
            .and_then(|id| load_chat(&id))
            .unwrap_or_default();
        if self.conversation.id.is_empty() {
            self.new_conversation();
        }
        self.restore_proposals();
        self.restore_pending_bridge();
    }

    fn save_proposals(&self) {
        let saved = SavedProposals {
            conv: self.conversation.id.clone(),
            proposals: self.agent.proposals.clone(),
            applied: self.agent.applied.clone(),
            rejected: self.agent.rejected.clone(),
            notes: self.agent.notes.clone(),
        };
        let result = if saved.proposals.is_empty() && saved.notes.is_empty() {
            host::storage::delete(PROPOSALS_KEY)
        } else {
            host::storage::set(PROPOSALS_KEY, &serde_json::to_string(&saved).unwrap_or_default())
        };
        if let Err(error) = result {
            warn(&format!("multichat: saving the proposals failed: {error}"));
        }
    }

    fn save_pending_bridge(&self, job: &str, provider: &str) {
        let pending = PendingBridge {
            conv: self.conversation.id.clone(),
            job: job.to_string(),
            provider: provider.to_string(),
            round: self.agent.round,
            corrected: self.agent.corrected,
            transcript: self.agent.transcript.clone(),
            started: now_ms(),
        };
        if let Err(error) = host::storage::set(PENDING_BRIDGE_KEY, &serde_json::to_string(&pending).unwrap_or_default()) {
            warn(&format!("multichat: saving the pending question failed: {error}"));
        }
    }

    fn clear_pending_bridge(&self) {
        let _ = host::storage::delete(PENDING_BRIDGE_KEY);
    }

    /// Picks up a question the extension was still answering when the instance was dropped: the panel then sees the
    /// chat busy again and polls the same job, so the answer arrives as if nothing happened.
    fn restore_pending_bridge(&mut self) {
        let pending = host::storage::get(PENDING_BRIDGE_KEY).ok().flatten().and_then(|raw| serde_json::from_str::<PendingBridge>(&raw).ok());
        let Some(pending) = pending else { return };
        if pending.conv != self.conversation.id || now_ms().saturating_sub(pending.started) > BRIDGE_JOB_TTL_MS || self.stream.is_some() {
            return self.clear_pending_bridge();
        }
        host::log(LogLevel::Info, &format!("multichat: resuming bridge job {}", &pending.job[..pending.job.len().min(8)]));
        self.agent.round = pending.round;
        self.agent.corrected = pending.corrected;
        self.agent.transcript = pending.transcript;
        self.stream = Some(ActiveStream { bridge_job: Some(pending.job), provider_id: pending.provider, model: "site".into(), ..ActiveStream::default() });
    }

    /// Brings back the last answer's changes after the instance was dropped, if they belong to this conversation.
    fn restore_proposals(&mut self) {
        let saved = host::storage::get(PROPOSALS_KEY).ok().flatten().and_then(|raw| serde_json::from_str::<SavedProposals>(&raw).ok());
        if let Some(saved) = saved.filter(|s| s.conv == self.conversation.id) {
            self.agent.proposals = saved.proposals;
            self.agent.applied = saved.applied;
            self.agent.rejected = saved.rejected;
            self.agent.notes = saved.notes;
        }
    }

    fn new_conversation(&mut self) {
        self.conversation = Conversation { id: new_id(), updated: now_ms(), ..Conversation::default() };
        let _ = host::storage::set(CURRENT_KEY, &self.conversation.id);
    }

    fn post(&self, value: Value) {
        if let Err(error) = host::post_view_message(VIEW, &value.to_string()) {
            warn(&format!("multichat: post to chat view failed: {error}"));
        }
    }

    fn post_error(&self, message: impl Into<String>) {
        let message = redact_secrets(&message.into());
        host::log(LogLevel::Warn, &format!("multichat: {message}"));
        self.post(json!({ "op": "error", "message": message }));
    }

    fn post_conversations(&self) {
        self.post(json!({ "op": "conversations", "items": load_index() }));
    }

    fn state(&self) -> Value {
        let busy = self.stream.is_some() || self.starting;
        let providers: Vec<Value> = all_providers().iter().map(provider_json).collect();
        json!({
            "op": "state",
            "version": env!("CARGO_PKG_VERSION"),
            "locale": host::locale(),
            "providers": providers,
            "provider": self.prefs.provider,
            "model": self.prefs.model,
            "ctxMode": self.ctx_mode().as_str(),
            "ctxScope": self.prefs.ctx_scope,
            "proposals": self.proposals_json(),
            "siteModel": self.prefs.site_model,
            "siteModels": load_site_models(),
            "conversations": load_index(),
            "chat": self.conversation,
            "busy": busy,
            "awaiting": self.conversation.awaiting.is_some(),
            "autoCreate": host::setting_bool("autoCreateFiles").unwrap_or(false),
            "targets": self.targets.iter().map(|t| json!({
                "name": t.path.rsplit('/').next().unwrap_or(&t.path),
                "text": t.original,
            })).collect::<Vec<_>>(),
            "partial": self.stream.as_ref().map(|s| s.text.clone()).unwrap_or_default(),
            "thinking": self.stream.as_ref().map(|s| s.thinking.clone()).unwrap_or_default(),
        })
    }

    fn send_state(&self) {
        self.post(self.state());
    }

    fn save_prefs(&self) {
        if let Ok(raw) = serde_json::to_string(&self.prefs) {
            let _ = host::storage::set(PREFS_KEY, &raw);
        }
    }

    fn set_prefs(&mut self, msg: &Value) {
        if let Some(id) = msg["provider"].as_str() {
            if let Some(provider) = find_provider(id) {
                if self.prefs.provider != provider.id {
                    // A model id from another provider means nothing here: take this provider's first.
                    self.prefs.model = String::new();
                }
                self.prefs.provider = provider.id.clone();
                if self.prefs.model.is_empty() {
                    self.prefs.model = provider_json(&provider)["models"][0].as_str().unwrap_or_default().to_string();
                }
            }
        }
        if let Some(model) = msg["model"].as_str() {
            let model = model.trim();
            if !model.is_empty() && model.len() <= 200 {
                self.prefs.model = model.to_string();
            }
        }
        if let Some(mode) = msg["ctxMode"].as_str() {
            self.prefs.ctx_mode = context::Mode::parse(mode).as_str().to_string();
        }
        if let Some(model) = msg["siteModel"].as_str() {
            self.prefs.site_model = clean_site_model(model);
        }
        if let Some(scope) = msg["ctxScope"].as_str() {
            match context::normalize_scope(scope) {
                Ok(scope) => self.prefs.ctx_scope = scope,
                // The panel gets the saved value back below, so a bad folder is never shown as if it had been taken.
                Err(message) => self.post_error(message),
            }
        }
        self.save_prefs();
        self.send_state();
    }

    /// How much of the project goes into a question (the panel's "Projeto / Só anexos e @ / Sem projeto" control).
    fn ctx_mode(&self) -> context::Mode {
        context::Mode::parse(&self.prefs.ctx_mode)
    }

    /// Asks the extension to read the Gemini page's model picker. The panel then polls with `site-models-poll`.
    fn site_models_start(&mut self) {
        let fail = |this: &Self, message: String| this.post(json!({ "op": "site-models-result", "ok": false, "message": message }));
        match bridge_request("GET", "/ping", None) {
            Ok(status) if status["extension"].as_bool() == Some(true) => {}
            Ok(_) => return fail(self, "A extensão do Chrome não está conectada. Abra o Chrome com a Multi Chat Bridge ativada.".into()),
            Err(message) => return fail(self, message),
        }
        match bridge_request("POST", "/ask", Some(json!({ "conv": "", "kind": "models", "newChat": false }))) {
            Ok(v) => match v["id"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => self.post(json!({ "op": "site-models-started", "id": id })),
                None => fail(self, "O relay não aceitou o pedido.".into()),
            },
            Err(message) => fail(self, message),
        }
    }

    fn site_models_poll(&mut self, id: &str) {
        let fail = |this: &Self, message: String| this.post(json!({ "op": "site-models-result", "ok": false, "message": message }));
        let v = match bridge_request("GET", &format!("/result?id={id}"), None) {
            Ok(v) => v,
            Err(message) => return fail(self, message),
        };
        if let Some(error) = v["error"].as_str() {
            return fail(self, error.to_string());
        }
        if v["done"].as_bool() != Some(true) {
            return self.post(json!({ "op": "site-models-wait", "id": id }));
        }
        let read = v["text"].as_str().unwrap_or("");
        match parse_site_models(read) {
            Ok((models, current)) => {
                if let Err(error) = host::storage::set(SITE_MODELS_KEY, &serde_json::to_string(&models).unwrap_or_default()) {
                    warn(&format!("multichat: saving the site models failed: {error}"));
                }
                self.post(json!({ "op": "site-models-result", "ok": true, "models": models, "current": current }));
            }
            Err(message) => {
                // What the page showed around the message box, so the picker can be found: only button labels.
                host::log(LogLevel::Info, &format!("multichat: site models not read: {}", read.chars().take(2500).collect::<String>()));
                fail(self, message)
            }
        }
    }

    /// The working folder, only while the whole-project mode is on.
    fn ctx_scope(&self) -> &str {
        if self.ctx_mode() == context::Mode::Project { &self.prefs.ctx_scope } else { "" }
    }

    fn turns_for_request(&self, pending: &StoredMessage) -> Vec<Turn> {
        let mut messages: Vec<&StoredMessage> = self.conversation.messages.iter().collect();
        messages.push(pending);
        let skip = messages.len().saturating_sub(max_context());
        let mut turns: Vec<Turn> = messages
            .into_iter()
            .skip(skip)
            .map(|m| Turn {
                role: m.role.clone(),
                text: if m.context.is_empty() {
                    m.text.clone()
                } else {
                    format!("{}\n\n{}", m.context, m.text)
                },
            })
            .collect();
        // Every protocol wants the conversation to start with the user.
        while turns.first().is_some_and(|t| t.role != "user") {
            turns.remove(0);
        }
        turns
    }

    fn start_send(&mut self, msg: &Value, attempt: usize, ctx: Option<&Invocation>) -> Result<(), Error> {
        if attempt == 0 && (self.stream.is_some() || self.starting) {
            self.post_error("Wait for the current answer or press Stop.");
            return Ok(());
        }
        let text = msg["text"].as_str().unwrap_or("").trim().to_string();
        let mut files = parse_attachments(msg);
        let allow_edit = msg["edit"].as_bool().unwrap_or(false);
        if text.is_empty() && files.is_empty() {
            return Ok(());
        }
        cap_attachments(&mut files, MAX_CONTEXT_BYTES);

        let Some(provider) = find_provider(&self.prefs.provider) else {
            self.post_error("Pick a provider first.");
            self.post(json!({ "op": "idle" }));
            return Ok(());
        };
        if !provider.web_url.is_empty() {
            self.post_error("This one opens the website: use the “Open in …” button instead of an API call.");
            self.post(json!({ "op": "idle" }));
            return Ok(());
        }
        if !provider.bridge_url.is_empty() {
            return self.start_bridge(&provider, text, files, ctx);
        }
        let model = msg["_model"].as_str().map(str::to_string).unwrap_or_else(|| self.prefs.model.clone());
        if model.trim().is_empty() {
            self.post_error("Type or pick a model first.");
            self.post(json!({ "op": "idle" }));
            return Ok(());
        }
        if !has_key(&provider) {
            self.post(json!({ "op": "needkey", "provider": provider.id }));
            self.post(json!({ "op": "idle" }));
            return Ok(());
        }

        if provider.oauth {
            if let Err(message) = ensure_google_token() {
                self.post_error(message);
                self.post(json!({ "op": "needkey", "provider": provider.id }));
                self.post(json!({ "op": "idle" }));
                return Ok(());
            }
        }
        let system = host::setting_string("systemPrompt").unwrap_or_default();
        let pending = StoredMessage {
            role: "user".into(),
            text: if text.is_empty() { "Please look at the attached content and respond.".into() } else { text },
            context: context_block(&files, allow_edit),
            attached: files_label(&files),
            created: now_ms(),
            ..StoredMessage::default()
        };
        let turns = self.turns_for_request(&pending);
        let built = build_chat(&provider, &model, &system, &turns);

        let mut request = HttpRequest::post(&built.url, built.body.into_bytes());
        let auth = auth_headers(&provider, key_stored(&provider));
        for (name, value) in built.headers.iter().chain(auth.iter()).chain(extra_headers(&provider).iter()) {
            request = request.header(name, value);
        }

        // With a lighter model to fall back to, do not make the user wait the full time on the first one.
        let can_fall_back = provider.id.starts_with("gemini") && model != FALLBACK_MODEL && msg["_fallback"].as_bool() != Some(true);
        request.timeout_ms = Some(if can_fall_back { FIRST_TRY_TIMEOUT_MS } else { HEADERS_TIMEOUT_MS });
        self.starting = true;
        // Open while waiting: models that think first can take well over the 5 s a plain call gets.
        let waiting = host::begin_task(&format!("Waiting for {}", provider.name), true);
        let outcome = host::fetch_stream(&request);
        drop(waiting);
        match outcome {
            Ok(stream) => {
                let status = stream.status();
                if status != 200 {
                    let mut body = Vec::new();
                    for _ in 0..4 {
                        match stream.read(64 * 1024, 0) {
                            Ok(chunk) => {
                                body.extend_from_slice(&chunk.bytes);
                                if chunk.done || body.len() > 256 * 1024 {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let message = error_from_body(&String::from_utf8_lossy(&body));
                    if matches!(status, 429 | 500 | 502 | 503 | 504) && attempt < RETRY_DELAYS.len() {
                        // The provider is busy, not broken: wait and send the same turn again.
                        let delay = RETRY_DELAYS[attempt];
                        host::log(
                            LogLevel::Info,
                            &format!("multichat: {} HTTP {status}, retry {}/{} in {delay}s", provider.name, attempt + 1, RETRY_DELAYS.len()),
                        );
                        self.pending_retry = Some(PendingRetry { msg: msg.clone(), attempt: attempt + 1, at: now_ms() + delay * 1000 });
                        self.post(json!({
                            "op": "retrying", "status": status, "attempt": attempt + 1,
                            "of": RETRY_DELAYS.len(), "seconds": delay, "provider": provider.name,
                        }));
                        // `starting` stays true so the page keeps polling and does not resync to idle.
                        return Ok(());
                    }
                    if matches!(status, 429 | 503)
                        && provider.id.starts_with("gemini")
                        && model != FALLBACK_MODEL
                        && msg["_fallback"].as_bool() != Some(true)
                    {
                        host::log(LogLevel::Info, &format!("multichat: {model} stayed busy, answering with {FALLBACK_MODEL}"));
                        let mut next = msg.clone();
                        next["_model"] = json!(FALLBACK_MODEL);
                        next["_fallback"] = json!(true);
                        self.pending_retry = Some(PendingRetry { msg: next, attempt: 0, at: now_ms() });
                        self.post(json!({ "op": "fallback", "from": model, "to": FALLBACK_MODEL, "provider": provider.name }));
                        return Ok(());
                    }
                    if provider.oauth && status == 401 {
                        // Force a refresh on the next send.
                        let _ = host::storage::delete(GOOGLE_EXPIRES_KEY);
                    }
                    host::log(LogLevel::Warn, &format!("multichat: {} HTTP {status} on {}: {message}", provider.name, host_of(&built.url)));
                    self.post(json!({
                        "op": "error",
                        "message": format!("{} HTTP {status}: {message}", provider.name),
                        "code": status,
                        "provider": provider.id,
                    }));
                    self.starting = false;
                    self.post(json!({ "op": "idle" }));
                    return Ok(());
                }

                if self.conversation.title.is_empty() {
                    self.conversation.title = title_from(&pending.text);
                }
                self.conversation.messages.push(pending);
                self.conversation.updated = now_ms();
                if let Err(error) = save_chat(&self.conversation) {
                    warn(&format!("multichat: saving user turn failed: {error}"));
                }
                self.post_conversations();
                self.post(json!({ "op": "started" }));

                self.stream = Some(ActiveStream {
                    events: Some(stream.events()),
                    protocol: Some(provider.protocol),
                    provider_id: provider.id.clone(),
                    model: model.clone(),
                    ..ActiveStream::default()
                });
                self.starting = false;
                self.post(json!({ "op": "busy", "value": true }));
            }
            Err(error) if can_fall_back && error.to_string().contains("timed out") => {
                host::log(LogLevel::Info, &format!("multichat: {model} did not answer in time, answering with {FALLBACK_MODEL}"));
                let mut next = msg.clone();
                next["_model"] = json!(FALLBACK_MODEL);
                next["_fallback"] = json!(true);
                self.pending_retry = Some(PendingRetry { msg: next, attempt: 0, at: now_ms() });
                self.post(json!({ "op": "fallback", "from": model, "to": FALLBACK_MODEL, "provider": provider.name }));
            }
            Err(error) => {
                self.starting = false;
                host::log(LogLevel::Warn, &format!("multichat: request to {} failed: {error}", provider.name));
                self.post(json!({ "op": "error", "message": friendly_request_error(&provider, &error) }));
                self.post(json!({ "op": "idle" }));
            }
        }
        Ok(())
    }

    /// Ask your own conversation on gemini.google.com through the Chrome extension, and show the answer here.
    fn start_bridge(
        &mut self,
        provider: &Provider,
        text: String,
        files: Vec<Attachment>,
        ctx: Option<&Invocation>,
    ) -> Result<(), Error> {
        let fail = |this: &mut Self, message: String| {
            host::log(LogLevel::Warn, &format!("multichat: bridge: {message}"));
            this.starting = false;
            this.post_error(message);
            this.post(json!({ "op": "idle" }));
        };
        self.starting = true;
        let status = match bridge_request("GET", "/ping", None) {
            Ok(status) => status,
            Err(message) => {
                fail(self, message);
                return Ok(());
            }
        };
        if status["extension"].as_bool() != Some(true) {
            fail(
                self,
                "The relay is running but the Chrome extension has not checked in. Open Chrome, make sure Multi Chat Bridge is enabled, and try again."
                    .into(),
            );
            return Ok(());
        }

        let attached = files_label(&files);
        let new_chat = !self.conversation.opened.contains(&provider.id);
        self.agent.round = 0;
        self.agent.proposals.clear();
        self.agent.applied.clear();
        self.agent.rejected.clear();
        self.agent.notes.clear();
        self.agent.transcript.clear();
        self.save_proposals(); // a new question: the last answer's changes are gone
        self.agent.corrected = false;
        let prompt = self.bridge_prompt(&text, &files, new_chat, ctx);
        let id = match bridge_request("POST", "/ask", Some(json!({
            "conv": self.conversation.id, "text": prompt, "newChat": new_chat,
            "meta": { "model": self.prefs.site_model },
        }))) {
            Ok(v) => v["id"].as_str().unwrap_or("").to_string(),
            Err(message) => {
                fail(self, message);
                return Ok(());
            }
        };
        if id.is_empty() {
            fail(self, "The relay did not accept the question.".into());
            return Ok(());
        }

        if new_chat {
            self.conversation.opened.push(provider.id.clone());
        }
        let shown = if text.is_empty() { "Please look at the attached content and respond.".to_string() } else { text };
        if self.conversation.title.is_empty() {
            self.conversation.title = title_from(&shown);
        }
        self.conversation.messages.push(StoredMessage { role: "user".into(), text: shown, attached, created: now_ms(), ..StoredMessage::default() });
        self.conversation.updated = now_ms();
        if let Err(error) = save_chat(&self.conversation) {
            warn(&format!("multichat: saving the question failed: {error}"));
        }
        host::log(LogLevel::Info, &format!("multichat: bridge job {} new_chat={new_chat} bytes={}", &id[..id.len().min(8)], prompt.len()));
        self.post_conversations();
        self.post(json!({ "op": "started" }));
        self.save_pending_bridge(&id, &provider.id);
        self.stream = Some(ActiveStream {
            bridge_job: Some(id),
            provider_id: provider.id.clone(),
            model: "site".into(),
            ..ActiveStream::default()
        });
        self.starting = false;
        self.post(json!({ "op": "busy", "value": true }));
        Ok(())
    }

    /// Shows a line about the context being prepared, under the streaming answer.
    fn status(&self, text: impl Into<String>) {
        self.post(json!({ "op": "context-status", "text": text.into() }));
    }

    /// The text sent to the Chrome extension, by the panel's context mode:
    /// - "project": the agent rules (or a reminder), the project map and the files the question points to, inside the
    ///   working folder when one is set. Afterwards only the map (if it changed) and the files that are new or changed.
    /// - "manual": only what the user attached or named with `@`.
    /// - "off": the question and the attachments, as in a plain chat.
    fn bridge_prompt(&mut self, question: &str, files: &[Attachment], new_chat: bool, ctx: Option<&Invocation>) -> String {
        let mode = self.ctx_mode();
        if mode == context::Mode::Off {
            if ctx.is_some() {
                self.status("📎 Sem projeto: só a pergunta e os anexos. Enviando para o Gemini...");
            }
            return web_prompt(question, files, false);
        }
        let gathered = self.gather_context(question, files, ctx, mode);
        if new_chat {
            self.agent.memory.reset();
        }
        let tree_text = gathered.tree.unwrap_or_default();
        let (tree, changed) = self.agent.memory.delta(&tree_text, &gathered.budget.files);
        let tree = tree.filter(|t| !t.is_empty());
        let sent: usize = changed.iter().map(|f| f.content.chars().count()).sum();
        if ctx.is_some() {
            self.status(format!("✅ Contexto pronto: {} arquivos selecionados (~{sent} chars). Enviando para o Gemini...", changed.len()));
        }
        let request = web_prompt(question, &[], false);
        let body = context::format_agent_prompt(tree.as_deref(), &changed, &gathered.budget.dropped, &request);
        if new_chat {
            format!("{AGENT_SYSTEM_PROMPT}\n\n{body}")
        } else {
            format!("{}\n{body}", agent::AGENT_REMINDER)
        }
    }

    /// What the question brings from the workspace. Always the attached text. In "project" mode also the project map
    /// (of the working folder, if one is set), the files a pasted error names, and a guess by word when nothing was
    /// named. In "manual" mode no map and no guessing: only the files named with `@`. Without a project open there is
    /// only the attached text.
    fn gather_context(&self, question: &str, files: &[Attachment], ctx: Option<&Invocation>, mode: context::Mode) -> Gathered {
        let manual = mode == context::Mode::Manual;
        let scope = self.ctx_scope().to_string();
        let mut candidates: Vec<Candidate> = files
            .iter()
            .map(|f| Candidate { path: f.name.clone(), content: f.text.clone(), priority: 0, lines: None })
            .collect();
        let Some(project) = ctx.and_then(|c| c.project()) else {
            if ctx.is_some() {
                self.status("Abra um projeto no OpenIDEA para o Gemini ver a estrutura dele.");
            }
            return Gathered { tree: None, budget: context::fit_budget(candidates, MAX_CONTEXT_CHARS) };
        };

        if manual {
            self.status("📎 Modo manual: só anexos e arquivos citados com @...");
        } else if scope.is_empty() {
            self.status("🔍 Mapeando estrutura do projeto...");
        } else {
            self.status(format!("🔍 Mapeando estrutura de {scope}/..."));
        }
        let everything = project_paths(&project);
        // The working folder limits what the plugin picks on its own; a file named with `@` is the user's own choice.
        let scoped: Vec<String> = everything.iter().filter(|p| context::in_scope(p, &scope)).cloned().collect();
        if !manual && !scope.is_empty() && scoped.is_empty() {
            self.status(format!("⚠ Não há arquivos em {scope}/. Confira o nome da pasta de trabalho."));
        }
        let tree = (!manual && !scoped.is_empty()).then(|| context::build_scoped_tree(&everything, &scope, context::MAX_TREE_DEPTH));

        let mentions = context::parse_mentions(question);
        let (mentioned, unresolved) = context::resolve_mentions(&mentions, &everything);
        for secret in mentions.iter().filter(|m| context::is_sensitive(m)) {
            self.status(format!("⚠ {secret} pode ter senhas e não é enviado ao chat. Cole só o trecho que precisa."));
        }
        let missing: Vec<&String> = unresolved.iter().filter(|m| !context::is_sensitive(m)).collect();
        if !missing.is_empty() {
            self.status(format!("⚠ Não encontrei no projeto: {}", missing.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ")));
        }
        let mut wanted: Vec<(String, u8, Option<usize>)> = mentioned.into_iter().map(|p| (p, 1, None)).collect();
        if !manual {
            // A pasted error names the files that matter, and the line: they come before any guess by word.
            let traced = context::parse_trace_refs(question, &scoped);
            for found in traced.iter().take(8) {
                if !wanted.iter().any(|(w, _, _)| *w == found.path) {
                    wanted.push((found.path.clone(), 1, found.line));
                }
            }
            if wanted.is_empty() {
                // Nothing was named: guess by the words of the question.
                for path in context::relevant_paths(question, &scoped, 5) {
                    wanted.push((path, 2, None));
                }
            }
        }
        if !wanted.is_empty() {
            let names: Vec<&str> = wanted.iter().map(|(p, _, _)| p.as_str()).collect();
            self.status(format!("📂 Buscando e lendo arquivos relevantes: {}...", names.join(", ")));
        }
        for (path, priority, line) in wanted.into_iter().take(40) {
            if candidates.iter().any(|c| c.path == path) {
                continue;
            }
            if let Ok(content) = project.read_file(&path) {
                if content.len() <= MAX_FILE_BYTES {
                    // A long file is cut to the lines around the error; a short one goes whole.
                    let (content, lines) = match line.and_then(|l| context::window_around(&content, l)) {
                        Some((window, range)) => (window, Some(range)),
                        None => (content, None),
                    };
                    candidates.push(Candidate { path, content, priority, lines });
                }
            }
        }
        Gathered { tree, budget: context::fit_budget(candidates, MAX_CONTEXT_CHARS) }
    }

    /// Runs when the extension reports the answer complete. If the answer asked to read files, they are read and sent
    /// back in the same conversation; otherwise the answer is shown, and any changes it asked for are proposed.
    fn after_bridge_answer(&mut self, mut active: ActiveStream, ctx: Option<&Invocation>) {
        if self.ctx_mode() == context::Mode::Off {
            // No project in this mode: the answer is plain text, whatever it contains.
            self.agent.round = 0;
            self.agent.corrected = false;
            return self.finish_stream(active);
        }
        let parsed = agent::parse_actions(&active.text);
        let decision = agent::decide(&parsed, self.agent.round, self.agent.corrected);
        host::log(
            LogLevel::Info,
            &format!(
                "multichat: agent: round={} actions={} errors={}{} truncated={} decision={}",
                self.agent.round,
                parsed.actions.len(),
                parsed.errors.len(),
                parsed.errors.first().map(|e| format!(" [{}]", e.chars().take(160).collect::<String>())).unwrap_or_default(),
                parsed.truncated,
                match &decision {
                    agent::Decision::Read(_) => "read",
                    agent::Decision::Correct => "correct",
                    agent::Decision::Propose(_) => "propose",
                    agent::Decision::Finish => "finish",
                }
            ),
        );
        if let Some(ctx) = ctx {
            // A follow-up in the same conversation: the files the model asked for, or a request for the action it forgot.
            let follow_up = match &decision {
                agent::Decision::Read(paths) => ctx.project().map(|project| {
                    let body = agent::tool_result(&self.read_for_agent(paths, &project));
                    let lines: Vec<String> = paths.iter().map(|p| format!("🔍 Gemini solicitou leitura de: {p}...")).collect();
                    (body, lines)
                }),
                agent::Decision::Correct if parsed.truncated => Some((
                    agent::AGENT_TRUNCATED.to_string(),
                    vec!["↻ A resposta do Gemini foi cortada no meio de uma ação. Pedindo a ação completa...".to_string()],
                )),
                agent::Decision::Correct => Some((
                    agent::AGENT_CORRECTION.to_string(),
                    vec!["↻ O Gemini disse que ia usar um arquivo, mas não escreveu a ação. Pedindo a ação de novo...".to_string()],
                )),
                _ => None,
            };
            if let Some((body, lines)) = follow_up {
                match self.send_follow_up(&body) {
                    Ok(id) => {
                        self.agent.round += 1;
                        if decision == agent::Decision::Correct {
                            self.agent.corrected = true;
                        }
                        for line in lines {
                            self.status(line);
                        }
                        // What this round said stays in the bubble and in the saved answer; the next round's text follows it.
                        self.agent.transcript.push_str(&parsed.visible);
                        self.agent.transcript.push_str("\n\n");
                        self.save_pending_bridge(&id, &active.provider_id);
                        self.stream = Some(ActiveStream {
                            bridge_job: Some(id),
                            provider_id: active.provider_id.clone(),
                            model: "site".into(),
                            ..ActiveStream::default()
                        });
                        self.post(json!({ "op": "busy", "value": true }));
                        return;
                    }
                    Err(message) => self.post_error(message),
                }
            }
        }

        self.agent.round = 0;
        self.agent.corrected = false;
        // The whole answer: every round's text, then this one's, with the actions shown in place.
        active.text = format!("{}{}", std::mem::take(&mut self.agent.transcript), parsed.visible);
        let changes = match &decision {
            agent::Decision::Propose(actions) => self.plan_changes(actions, ctx),
            _ => Vec::new(),
        };
        self.finish_stream(active);
        if !changes.is_empty() || !parsed.errors.is_empty() {
            self.post_proposals(&changes, &parsed.errors);
        }
    }

    /// Reads the files an answer asked for, checking each path first. A failure is reported to the model in the result.
    fn read_for_agent(&self, paths: &[String], project: &Project) -> Vec<(String, Result<String, String>)> {
        let manual = self.ctx_mode() == context::Mode::Manual;
        let scope = self.ctx_scope().to_string();
        paths
            .iter()
            .map(|raw| {
                let path = match agent::validate_path(raw) {
                    Ok(path) => path,
                    Err(message) => return (raw.clone(), Err(message)),
                };
                if manual {
                    return (path, Err("modo manual: o plugin só envia o que o usuário anexa ou cita com @".into()));
                }
                if !context::in_scope(&path, &scope) {
                    return (path, Err(format!("fora da pasta de trabalho ({scope}/): o usuário limitou o trabalho a ela")));
                }
                if context::is_ignored(&path) {
                    return (path, Err("essa pasta é ignorada pelo plugin".into()));
                }
                if context::is_sensitive(&path) {
                    return (path, Err("arquivo que pode ter senhas: não é enviado ao chat".into()));
                }
                let result = project.stat(&path).map_err(|e| e.to_string()).and_then(|stat| {
                    if stat.size > MAX_FILE_BYTES as u64 {
                        Err("arquivo grande demais para ser lido".into())
                    } else {
                        project.read_file(&path).map_err(|e| e.to_string())
                    }
                });
                (path, result)
            })
            .collect()
    }

    /// Sends the files back to the same Gemini conversation. Returns the job id to follow.
    fn send_follow_up(&self, body: &str) -> Result<String, String> {
        let response = bridge_request("POST", "/ask", Some(json!({ "conv": self.conversation.id, "text": body, "newChat": false })))?;
        match response["id"].as_str().filter(|id| !id.is_empty()) {
            Some(id) => Ok(id.to_string()),
            None => Err("O relay não aceitou a continuação da resposta.".into()),
        }
    }

    /// Works out each change against the file as it is now, several changes to one file together. Nothing is written
    /// here. What the user's settings forbid (a folder outside the working folder, a file with secrets) is refused first.
    fn plan_changes(&self, actions: &[agent::Action], ctx: Option<&Invocation>) -> Vec<Result<agent::Change, String>> {
        let project = ctx.and_then(|c| c.project());
        let scope = self.ctx_scope().to_string();
        let mut refused: Vec<Result<agent::Change, String>> = Vec::new();
        let mut allowed: Vec<agent::Action> = Vec::new();
        for action in actions {
            let path = action.path();
            if !context::in_scope(path, &scope) {
                refused.push(Err(format!("{path} fica fora da pasta de trabalho ({scope}/); não altero esse arquivo.")));
            } else if context::is_ignored(path) {
                refused.push(Err(format!("{path} fica em uma pasta que o plugin ignora; não altero esse arquivo.")));
            } else if context::is_sensitive(path) {
                refused.push(Err(format!("{path} pode ter senhas; não altero esse arquivo.")));
            } else {
                allowed.push(action.clone());
            }
        }
        let mut planned = agent::plan_all(&allowed, |path| match &project {
            Some(project) => current_text(project, path),
            None => Err("Abra um projeto no OpenIDEA para aplicar alterações.".to_string()),
        });
        planned.extend(refused);
        planned
    }

    /// Keeps the changes of the last answer for the user to accept or reject, and shows them.
    fn post_proposals(&mut self, changes: &[Result<agent::Change, String>], errors: &[String]) {
        self.agent.proposals.clear();
        self.agent.applied.clear();
        self.agent.rejected.clear();
        self.agent.notes = errors.to_vec();
        for planned in changes {
            match planned {
                Ok(change) => self.agent.proposals.push(change.clone()),
                Err(message) => self.agent.notes.push(message.clone()),
            }
        }
        self.save_proposals();
        let mut message = self.proposals_json();
        message["op"] = json!("proposals");
        self.post(message);
    }

    /// The changes waiting for the user, each with its state. It is part of the chat state, so redrawing or reloading
    /// the panel never loses the Accept buttons.
    fn proposals_json(&self) -> Value {
        let items: Vec<Value> = self
            .agent
            .proposals
            .iter()
            .enumerate()
            .map(|(index, change)| {
                let status = if self.agent.applied.contains(&index) {
                    "accepted"
                } else if self.agent.rejected.contains(&index) {
                    "rejected"
                } else {
                    "pending"
                };
                json!({
                    "index": index, "path": change.path, "created": change.created,
                    "added": change.added, "removed": change.removed, "old": change.old, "new": change.new, "status": status,
                })
            })
            .collect();
        json!({ "items": items, "notes": self.agent.notes })
    }

    /// Puts a file back as it was before an accepted change. Only when the file is still exactly what the change left:
    /// anything edited after it is never overwritten. A file the change created cannot be removed (the IDE gives
    /// plugins no way to delete files), so that is refused with what to do instead.
    fn agent_undo(&mut self, index: usize, ctx: &Invocation) {
        let refuse = |this: &Self, message: String| this.post(json!({ "op": "agent-undo-result", "ok": false, "index": index, "message": message }));
        let Some(change) = self.agent.proposals.get(index).cloned() else {
            return refuse(self, "Essa alteração não existe mais.".into());
        };
        if !self.agent.applied.contains(&index) {
            return refuse(self, "Essa alteração não foi aceita, então não há o que desfazer.".into());
        }
        if change.created {
            return refuse(self, format!("{} foi criado por essa alteração; para desfazer, apague o arquivo no projeto.", change.path));
        }
        let Some(project) = ctx.project() else {
            return refuse(self, "Abra um projeto no OpenIDEA para desfazer.".into());
        };
        match current_text(&project, &change.path) {
            Ok(Some(now)) if now == change.new => {}
            Ok(_) => {
                return refuse(self, format!("{} mudou depois de aceito; não desfaço para não apagar o que veio depois. Use o histórico local do OpenIDEA.", change.path))
            }
            Err(message) => return refuse(self, message),
        }
        let back = agent::Change { path: change.path.clone(), old: change.new.clone(), new: change.old.clone(), created: false, added: change.removed, removed: change.added };
        match write_change(&project, &back) {
            Ok(written) => {
                self.agent.applied.retain(|i| *i != index);
                self.save_proposals();
                host::log(LogLevel::Info, &format!("multichat: undid agent change to {}", change.path));
                self.post(json!({ "op": "agent-undo-result", "ok": true, "index": index, "path": change.path, "saved": written == Written::Saved }));
            }
            Err(error) => refuse(self, format!("Não consegui desfazer {}: {error}", change.path)),
        }
    }

    fn agent_reject(&mut self, index: usize) {
        if index < self.agent.proposals.len() && !self.agent.applied.contains(&index) && !self.agent.rejected.contains(&index) {
            self.agent.rejected.push(index);
            self.save_proposals();
        }
    }

    /// Applies one proposed change, if the file is still what the proposal was made from.
    fn agent_apply(&mut self, index: usize, ctx: &Invocation) {
        let refuse = |this: &Self, message: String| this.post(json!({ "op": "agent-result", "ok": false, "message": message }));
        if self.agent.applied.contains(&index) {
            return refuse(self, "Essa alteração já foi aplicada.".into());
        }
        let Some(change) = self.agent.proposals.get(index).cloned() else {
            return refuse(self, "Essa proposta não existe mais. Peça a alteração de novo.".into());
        };
        let Some(project) = ctx.project() else {
            return refuse(self, "Abra um projeto no OpenIDEA para aplicar.".into());
        };
        match current_text(&project, &change.path) {
            Ok(now) => {
                let unchanged = if change.created { now.is_none() } else { now.as_deref() == Some(change.old.as_str()) };
                if !unchanged {
                    return refuse(self, format!("{} mudou desde a proposta. Peça a alteração de novo.", change.path));
                }
            }
            Err(message) => return refuse(self, message),
        }
        match write_change(&project, &change) {
            Ok(written) => {
                let _ = host::open_editor(&change.path, None);
                let saved = written == Written::Saved;
                host::log(LogLevel::Info, &format!("multichat: applied agent change to {} (saved: {saved})", change.path));
                self.agent.applied.push(index);
                self.save_proposals();
                self.post(json!({ "op": "agent-result", "ok": true, "index": index, "path": change.path, "saved": saved }));
            }
            Err(Error::Denied(_)) => refuse(self, "Permita \"project.write\" para o Multi Chat em Settings › Plugins › Permissions.".into()),
            Err(Error::Stale) => refuse(self, format!("{} mudou enquanto a alteração era aplicada. Tente de novo.", change.path)),
            Err(error) => refuse(self, format!("Não consegui gravar {}: {error}", change.path)),
        }
    }

    /// Read what the extension has collected so far (at most four times a second) and pass it to the page.
    fn poll_bridge(&mut self, mut active: ActiveStream, ctx: Option<&Invocation>) {
        let now = now_ms();
        if now.saturating_sub(active.last_poll) < 250 {
            self.stream = Some(active);
            self.post(json!({ "op": "busy", "value": true }));
            return;
        }
        active.last_poll = now;
        let id = active.bridge_job.clone().unwrap_or_default();
        match bridge_request("GET", &format!("/result?id={id}"), None) {
            Ok(v) => {
                active.poll_failures = 0;
                let text = v["text"].as_str().unwrap_or("").to_string();
                match answer_delta(&active.text, &text) {
                    Delta::None => {}
                    Delta::Append(rest) => {
                        self.post(json!({ "op": "delta", "text": rest }));
                        active.text = text;
                    }
                    Delta::Replace(whole) => {
                        self.post(json!({ "op": "replace", "text": whole }));
                        active.text = whole;
                    }
                }
                if let Some(note) = v["note"].as_str().filter(|n| !n.is_empty() && *n != active.last_note) {
                    active.last_note = note.to_string();
                    self.post(json!({ "op": "warn", "message": note }));
                }
                if let Some(phase) = v["phase"].as_str() {
                    if phase != active.last_phase {
                        active.last_phase = phase.to_string();
                        self.post(json!({ "op": "phase", "phase": phase }));
                    }
                }
                if let Some(error) = v["error"].as_str() {
                    active.error_seen = true;
                    let code = v["code"].as_str().unwrap_or("");
                    host::log(LogLevel::Warn, &format!("multichat: bridge error {code}: {error}"));
                    self.post_error(error.to_string());
                    return self.finish_stream(active);
                }
                // Queued: the extension is still answering an earlier question (a slow one, or one the panel lost track
                // of). That is a wait, not an error, while the extension is alive; it gives up only if the extension is
                // gone or the wait is unreasonable.
                let waited = v["waitedMs"].as_u64().unwrap_or(0);
                let extension_alive = v["extension"].as_bool() != Some(false);
                if v["status"].as_str() == Some("queued") && ((waited > 10_000 && !extension_alive) || waited > BRIDGE_QUEUE_LIMIT_MS) {
                    active.error_seen = true;
                    self.post_error(if extension_alive {
                        "The question waited too long behind an earlier one the Gemini site is still answering. Try again in a moment."
                    } else {
                        "The Chrome extension did not pick up the question. Check that Chrome is open and Multi Chat Bridge is enabled."
                    });
                    let _ = bridge_request("POST", "/cancel", Some(json!({ "id": id })));
                    return self.finish_stream(active);
                }
                if v["status"].as_str() == Some("queued") && waited > 3_000 && active.last_phase != "fila" {
                    active.last_phase = "fila".into();
                    self.status("⏳ Aguardando o Gemini terminar a resposta anterior...");
                }
                if v["done"].as_bool() == Some(true) {
                    return self.after_bridge_answer(active, ctx);
                }
            }
            Err(message) => {
                // The relay no longer knows this job: it expired, or a relay from before the jobs were kept on disk
                // restarted. Retrying cannot bring it back, so say it now and in plain words.
                if message.contains("HTTP 404") {
                    host::log(LogLevel::Warn, &format!("multichat: bridge job {} unknown to the relay", &id[..id.len().min(8)]));
                    active.error_seen = true;
                    self.post_error(
                        "A ponte local reiniciou e perdeu esta pergunta (por exemplo, a extensão foi recarregada no meio da resposta). Pergunte de novo."
                            .to_string(),
                    );
                    return self.finish_stream(active);
                }
                active.poll_failures += 1;
                if active.poll_failures >= 8 {
                    active.error_seen = true;
                    self.post_error(message);
                    return self.finish_stream(active);
                }
            }
        }
        self.stream = Some(active);
        self.post(json!({ "op": "busy", "value": true }));
    }

    fn poll_stream(&mut self, ctx: Option<&Invocation>) {
        if self.stream.is_none() {
            if let Some(retry) = self.pending_retry.clone() {
                if now_ms() >= retry.at {
                    self.pending_retry = None;
                    let _ = self.start_send(&retry.msg, retry.attempt, ctx);
                }
                return;
            }
        }
        let Some(mut active) = self.stream.take() else {
            if self.starting {
                return;
            }
            // A reload or a lost `done` leaves the page busy: send the real state.
            self.post(self.state());
            return;
        };

        if active.bridge_job.is_some() {
            return self.poll_bridge(active, ctx);
        }

        let mut updates: Vec<Value> = Vec::new();
        let mut finished = false;
        let mut count = 0;

        while count < 80 {
            let Some(events) = active.events.as_mut() else {
                finished = true;
                break;
            };
            let next = match events.next(0) {
                Ok(None) if !events.is_done() => events.next(30),
                other => other,
            };
            match next {
                Ok(Some(event)) => {
                    count += 1;
                    if consume_event(&mut active, event, &mut updates) {
                        finished = true;
                        break;
                    }
                }
                Ok(None) => {
                    finished = active.events.as_ref().is_some_and(|e| e.is_done());
                    break;
                }
                Err(error) => {
                    active.error_seen = true;
                    updates.push(json!({ "op": "error", "message": friendly_stream_error(&error) }));
                    finished = true;
                    break;
                }
            }
        }

        for update in updates {
            self.post(update);
        }

        if finished {
            self.finish_stream(active);
        } else {
            self.stream = Some(active);
            self.post(json!({ "op": "busy", "value": true }));
        }
    }

    fn finish_stream(&mut self, active: ActiveStream) {
        if active.bridge_job.is_some() {
            self.clear_pending_bridge();
        }
        let text = active.text.trim().to_string();
        let provider_name = find_provider(&active.provider_id).map(|p| p.name).unwrap_or_else(|| active.provider_id.clone());
        if !text.is_empty() {
            self.conversation.messages.push(StoredMessage {
                role: "assistant".into(),
                text: text.clone(),
                provider: active.provider_id.clone(),
                model: active.model.clone(),
                created: now_ms(),
                ..StoredMessage::default()
            });
            self.conversation.updated = now_ms();
            if let Err(error) = save_chat(&self.conversation) {
                warn(&format!("multichat: saving answer failed: {error}"));
            }
            self.post_conversations();
        } else if !active.stopped && !active.error_seen {
            self.post_error(format!("{provider_name} returned no content."));
        }
        self.stream = None;
        self.starting = false;
        self.post(json!({
            "op": "done",
            "text": text,
            "stopped": active.stopped,
            "provider": active.provider_id,
            "model": active.model,
            "usage": { "input": active.usage.input, "output": active.usage.output }
        }));
    }

    fn stop_stream(&mut self) {
        self.pending_retry = None;
        self.agent.round = 0;
        self.agent.transcript.clear();
        self.agent.corrected = false;
        if let Some(mut active) = self.stream.take() {
            active.stopped = true;
            if let Some(id) = &active.bridge_job {
                let _ = bridge_request("POST", "/cancel", Some(json!({ "id": id })));
            }
            self.finish_stream(active);
        } else {
            self.starting = false;
            self.post(json!({ "op": "idle" }));
        }
    }

    fn new_chat(&mut self) {
        self.stop_stream();
        self.agent = AgentRun::default();
        self.new_conversation();
        self.send_state();
    }

    fn open_chat(&mut self, id: &str) {
        self.stop_stream();
        self.agent = AgentRun::default();
        if let Some(conversation) = load_chat(id) {
            self.conversation = conversation;
            let _ = host::storage::set(CURRENT_KEY, id);
        } else {
            self.post_error("That conversation no longer exists.");
        }
        self.send_state();
    }

    fn delete_chat(&mut self, id: &str) {
        remove_chat(id);
        if self.conversation.id == id {
            self.stop_stream();
            self.new_conversation();
        }
        self.send_state();
    }

    fn rename_chat(&mut self, id: &str, title: &str) {
        let title: String = title.trim().chars().take(80).collect();
        if title.is_empty() {
            return;
        }
        if self.conversation.id == id {
            self.conversation.title = title.clone();
        }
        if let Some(mut conversation) = load_chat(id) {
            conversation.title = title;
            let _ = save_chat(&conversation);
        }
        self.post_conversations();
    }

    fn export_chat(&self, id: &str) {
        let conversation = if id == self.conversation.id { Some(self.conversation.clone()) } else { load_chat(id) };
        let Some(conversation) = conversation else {
            self.post_error("That conversation no longer exists.");
            return;
        };
        let mut md = format!("# {}\n\n", if conversation.title.is_empty() { "Chat" } else { &conversation.title });
        for message in &conversation.messages {
            if message.role == "assistant" {
                let who = find_provider(&message.provider).map(|p| p.name).unwrap_or_else(|| "Assistant".into());
                md.push_str(&format!("**{who}** · `{}`\n\n{}\n\n", message.model, message.text));
            } else {
                md.push_str(&format!("**You**\n\n{}\n\n", message.text));
            }
        }
        let name: String = if conversation.title.is_empty() { "chat".into() } else { conversation.title.chars().take(60).collect() };
        self.post(json!({ "op": "export", "name": format!("{name}.md"), "markdown": md }));
    }

    fn clear_history(&mut self) {
        self.stop_stream();
        for entry in load_index() {
            let _ = host::storage::delete(&format!("{CHAT_PREFIX}{}", entry.id));
        }
        save_index(&[]);
        self.new_conversation();
        self.send_state();
    }

    /// Ask the provider which models it offers, so the list never goes stale.
    fn refresh_models(&mut self, provider_id: &str, silent: bool) {
        let Some(provider) = find_provider(provider_id) else {
            return;
        };
        if !has_key(&provider) {
            if !silent {
                self.post(json!({ "op": "needkey", "provider": provider.id }));
            }
            self.post(json!({ "op": "models-done", "provider": provider.id, "ok": false }));
            return;
        }
        if provider.oauth {
            if let Err(message) = ensure_google_token() {
                if !silent {
                    self.post_error(message);
                }
                self.post(json!({ "op": "models-done", "provider": provider.id, "ok": false }));
                return;
            }
        }
        let mut request = HttpRequest::get(&models_url(&provider)).header("Accept", "application/json");
        for (name, value) in auth_headers(&provider, key_stored(&provider)).into_iter().chain(extra_headers(&provider)) {
            request = request.header(&name, &value);
        }
        match host::fetch(&request) {
            Ok(response) if response.status == 200 => {
                let ids = parse_models(provider.protocol, &String::from_utf8_lossy(&response.body));
                if ids.is_empty() {
                    if !silent {
                        self.post_error(format!("{} returned no models.", provider.name));
                    }
                } else if let Ok(raw) = serde_json::to_string(&ids) {
                    let _ = host::storage::set(&format!("{MODELS_PREFIX}{}", provider.id), &raw);
                }
            }
            Ok(response) => {
                let body = String::from_utf8_lossy(&response.body);
                let message = format!("{} HTTP {}: {}", provider.name, response.status, error_from_body(&body));
                if silent {
                    host::log(LogLevel::Info, &format!("multichat: model list skipped: {message}"));
                } else {
                    self.post_error(message);
                }
            }
            Err(error) => {
                if silent {
                    host::log(LogLevel::Info, &format!("multichat: model list skipped: {error}"));
                } else {
                    self.post_error(friendly_request_error(&provider, &error));
                }
            }
        }
        self.post(json!({ "op": "models-done", "provider": provider.id, "ok": !silent }));
        self.send_state();
    }

    fn login_result(&self, ok: bool, message: &str) {
        host::log(LogLevel::Info, &format!("multichat: google login ok={ok} {}", redact_secrets(message)));
        self.post(json!({ "op": "login-result", "ok": ok, "message": redact_secrets(message) }));
    }

    fn login_google(&mut self) {
        host::log(LogLevel::Info, "multichat: google login started");
        let (id, secret) = (setting("googleClientId"), setting("googleClientSecret"));
        if id.is_empty() {
            self.post(json!({ "op": "login-result", "ok": false, "needSetup": true,
                "message": "Fill in the OAuth Client ID under Settings › Plugins › Multi Chat › Google login first." }));
            return;
        }
        let loopback = match host::begin_loopback("oauth/callback") {
            Ok(loopback) => loopback,
            Err(error) => {
                self.post(json!({ "op": "login-result", "ok": false, "message": format!("Could not start the login listener: {error}") }));
                return;
            }
        };
        let redirect = loopback.redirect_uri();
        let state = new_id();
        self.post(json!({ "op": "login-waiting" }));
        if let Err(error) = host::open_url(&google_auth_url(&id, &redirect, &state)) {
            self.post(json!({ "op": "login-result", "ok": false, "message": format!("Could not open the browser: {error}") }));
            return;
        }
        let query = match loopback.wait(180_000) {
            Ok(Some(query)) => query,
            Ok(None) => {
                self.login_result(false, "The login timed out. Try again.");
                return;
            }
            Err(error) => {
                self.login_result(false, &format!("Login failed: {error}"));
                return;
            }
        };
        let params = parse_query(&query);
        let get = |key: &str| params.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        if let Some(error) = get("error") {
            self.login_result(false, &format!("Google refused the login: {error}"));
            return;
        }
        if get("state").as_deref() != Some(state.as_str()) {
            self.login_result(false, "The login answer did not match this request; try again.");
            return;
        }
        let Some(code) = get("code") else {
            self.login_result(false, "Google sent no authorization code.");
            return;
        };
        let mut fields = vec![
            ("code", code.as_str()),
            ("client_id", id.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("grant_type", "authorization_code"),
        ];
        if !secret.is_empty() {
            fields.push(("client_secret", secret.as_str()));
        }
        match post_token_request(&token_request(&fields)).and_then(|t| store_tokens(&t).map_err(|e| e.to_string())) {
            Ok(()) => {
                self.login_result(true, "");
                self.refresh_models("gemini-google", true);
                self.send_state();
            }
            Err(message) => self.login_result(false, &message),
        }
    }

    /// For chat websites: copy the question (with the attached file) and open the site, so the user pastes it in their own session.
    /// What the conversation needs to remember (site opened, answer awaited) lives here, not in the page, which reloads.
    fn web_send(&mut self, msg: &Value) {
        let Some(provider) = find_provider(msg["provider"].as_str().unwrap_or("")).filter(|p| !p.web_url.is_empty()) else {
            self.post_error("Unknown website provider.");
            return;
        };
        let text = msg["text"].as_str().unwrap_or("");
        let mut files = parse_attachments(msg);
        cap_attachments(&mut files, MAX_CONTEXT_BYTES);
        let attached = files_label(&files);
        let attached = attached.as_str();
        let prompt = web_prompt(text, &files, msg["edit"].as_bool().unwrap_or(false));
        if prompt.trim().is_empty() {
            return;
        }
        let copied = host::copy_to_clipboard(&prompt).is_ok();
        // Only the first question of a conversation opens the site: later ones go to the tab already open, so the
        // website keeps one conversation instead of starting a new one each time.
        let first = !self.conversation.opened.contains(&provider.id);
        let opened = first && host::open_url(&provider.web_url).is_ok();
        if opened {
            self.conversation.opened.push(provider.id.clone());
        }
        let shown = if text.trim().is_empty() { "Please look at the attached content and respond.".to_string() } else { text.trim().to_string() };
        if self.conversation.title.is_empty() {
            self.conversation.title = title_from(&shown);
        }
        self.conversation.messages.push(StoredMessage {
            role: "user".into(),
            text: shown,
            attached: attached.to_string(),
            created: now_ms(),
            ..StoredMessage::default()
        });
        self.conversation.awaiting = copied.then(|| Awaiting { prompt: prompt.trim().to_string(), provider: provider.id.clone() });
        self.conversation.updated = now_ms();
        if let Err(error) = save_chat(&self.conversation) {
            warn(&format!("multichat: saving the question failed: {error}"));
        }
        host::log(LogLevel::Info, &format!("multichat: web-send {} copied={copied} opened={opened} reused={} bytes={}", provider.id, !first, prompt.len()));
        self.post_conversations();
        self.post(json!({
            "op": "web-sent", "provider": provider.id, "name": provider.name,
            "copied": copied, "opened": opened, "reused": !first, "prompt": prompt
        }));
        self.send_state();
    }

    /// The answer the user copied on a chat website. Read by the plugin, so it works even when the page may not read the clipboard.
    /// `auto` is a background check (the user came back to the IDE): it only takes text that differs from the question sent.
    fn read_reply(&mut self, auto: bool) {
        let text = match host::read_clipboard() {
            Ok(content) => content.text.unwrap_or_default().trim().to_string(),
            Err(Error::Denied(_)) => {
                host::log(LogLevel::Info, &format!("multichat: clipboard read denied (auto={auto})"));
                if !auto {
                    self.post_error("Allow \"clipboard.read\" for Multi Chat in Settings › Plugins › Permissions to bring the answer back.");
                }
                return;
            }
            Err(error) => {
                host::log(LogLevel::Info, &format!("multichat: clipboard read failed (auto={auto}): {error}"));
                if !auto {
                    self.post_error(format!("Could not read the clipboard: {error}"));
                }
                return;
            }
        };
        if text.is_empty() {
            if !auto {
                self.post(json!({ "op": "reply-text", "text": "", "auto": false }));
            }
            return;
        }
        let provider = match &self.conversation.awaiting {
            Some(waiting) => {
                if auto && text == waiting.prompt {
                    return;
                }
                waiting.provider.clone()
            }
            None if auto => return,
            None => self.prefs.provider.clone(),
        };
        host::log(LogLevel::Info, &format!("multichat: web answer taken from the clipboard, {} bytes", text.len()));
        self.conversation.messages.push(StoredMessage {
            role: "assistant".into(),
            text,
            provider,
            created: now_ms(),
            ..StoredMessage::default()
        });
        self.conversation.awaiting = None;
        self.conversation.updated = now_ms();
        if let Err(error) = save_chat(&self.conversation) {
            warn(&format!("multichat: saving the answer failed: {error}"));
        }
        self.post_conversations();
        self.send_state();
    }

    /// Open the chat website again (the question stays in the clipboard unless something else was copied).
    fn web_open(&self, provider_id: &str) {
        match find_provider(provider_id).filter(|p| !p.web_url.is_empty()) {
            Some(provider) => {
                if let Err(error) = host::open_url(&provider.web_url) {
                    self.post_error(format!("Could not open the browser: {error}"));
                }
            }
            None => self.post_error("Unknown website provider."),
        }
    }

    /// The active editor's file (or selection) as text the user can attach to the next message.
    fn attach_editor(&mut self, ctx: &Invocation) {
        let Some(editor) = ctx.editor() else {
            self.post(json!({ "op": "attach-result", "ok": false, "message": "Open a file in the editor first." }));
            return;
        };
        let document = match editor.document() {
            Ok(document) => document,
            Err(error) => {
                let message = match error {
                    Error::Denied(_) => "Allow \"editor.read\" for Multi Chat in Settings › Plugins to attach files.".to_string(),
                    other => format!("Could not read the editor: {other}"),
                };
                self.post(json!({ "op": "attach-result", "ok": false, "message": message }));
                return;
            }
        };
        let path = editor.path();
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let selection = editor
            .selections()
            .ok()
            .and_then(|ranges| ranges.into_iter().find(|r| r.start != r.end))
            .and_then(|range| document.text_in(range).map(str::to_string));
        let selected_range = editor.selections().ok().and_then(|ranges| ranges.into_iter().find(|r| r.start != r.end));
        let (label, body, kind, range) = match (selection, selected_range) {
            (Some(selected), Some(range)) => (format!("{name} (selection)"), selected, "selection", Some(range)),
            _ => (name, document.text.clone(), "file", None),
        };
        let target = Target { path: path.clone(), range, original: body.clone() };
        match self.targets.iter_mut().find(|t| t.path == target.path) {
            Some(existing) => *existing = target,
            None => {
                self.targets.push(target);
                if self.targets.len() > 20 {
                    self.targets.remove(0);
                }
            }
        }
        self.post(json!({
            "op": "attach-result", "ok": true, "name": label, "text": body, "kind": kind,
            "path": path, "language": editor.language()
        }));
    }

    /// Put one code block into the attached file it belongs to, as one undoable change. Nothing is posted here: the
    /// caller decides how to report it, so "apply" and "apply all" share this.
    /// The attached file a code block is for, as it is now: the open editor, else the project's document, else what
    /// was attached. `None` when no attached file matches.
    fn current_text(&self, file_hint: &str, ctx: &Invocation) -> Option<(String, String)> {
        let name_of = |t: &Target| t.path.rsplit('/').next().unwrap_or(&t.path).to_string();
        let hint = file_hint.trim().trim_matches('`');
        let active_path = ctx.editor().map(|e| e.path());
        let index = if !hint.is_empty() {
            self.targets.iter().position(|t| name_of(t) == hint || t.path.ends_with(hint) || hint.ends_with(&name_of(t)))
        } else if self.targets.len() == 1 {
            Some(0)
        } else {
            self.targets.iter().position(|t| Some(&t.path) == active_path.as_ref())
        }?;
        let target = &self.targets[index];
        let name = name_of(target);
        if let Some(text) = ctx.editor().filter(|e| e.path() == target.path).and_then(|e| e.document().ok()).map(|d| d.text) {
            return Some((name, text));
        }
        if let Some(p) = ctx.project() {
            let rel = match p.root() {
                Ok(root) => target.path.strip_prefix(root.trim_end_matches('/')).map(|r| r.trim_start_matches('/').to_string()).unwrap_or_else(|| target.path.clone()),
                Err(_) => target.path.clone(),
            };
            if let Ok(d) = p.document(&rel) {
                return Some((name, d.text));
            }
        }
        Some((name, target.original.clone()))
    }

    /// The IDE's diff viewer. For a code block of an attached file the left side is that file as it is now.
    fn open_diff(&self, msg: &Value, ctx: &Invocation) {
        let label = |k: &str, d: &str| Some(msg[k].as_str().filter(|s| !s.is_empty()).unwrap_or(d).to_string());
        let mut left = msg["left"].as_str().unwrap_or("").to_string();
        let mut file_name = msg["fileName"].as_str().unwrap_or("").to_string();
        if let Some(hint) = msg["file"].as_str() {
            match self.current_text(hint, ctx) {
                Some((name, text)) => {
                    left = text;
                    file_name = name;
                }
                None if left.is_empty() => {
                    self.post_error("Which file is this for? Put the file name on the line before the code block, or attach the file.");
                    return;
                }
                None => {}
            }
        }
        let diff = ContentDiff {
            left,
            right: msg["right"].as_str().unwrap_or("").to_string(),
            left_label: label("leftLabel", "Current"),
            right_label: label("rightLabel", "Proposed"),
            title: Some(msg["title"].as_str().filter(|s| !s.is_empty()).unwrap_or(&file_name).to_string()),
        };
        let name = Some(file_name.as_str()).filter(|n| !n.is_empty());
        if let Err(error) = host::open_diff(&diff, name) {
            self.post_error(format!("Could not open the diff: {error}"));
        }
    }

    fn apply_one(&mut self, code: &str, force: bool, file_hint: &str, part: bool, ctx: &Invocation) -> Applied {
        if self.targets.is_empty() {
            return Applied::Failed("Attach a file or selection first, then ask for the change.".into());
        }
        let name_of = |t: &Target| t.path.rsplit('/').next().unwrap_or(&t.path).to_string();
        let hint = file_hint.trim().trim_matches('`');
        let active_path = ctx.editor().map(|e| e.path());
        let index = if !hint.is_empty() {
            self.targets.iter().position(|t| name_of(t) == hint || t.path.ends_with(hint) || hint.ends_with(&name_of(t)))
        } else if self.targets.len() == 1 {
            Some(0)
        } else {
            self.targets.iter().position(|t| Some(&t.path) == active_path.as_ref())
        };
        let Some(index) = index else {
            let names: Vec<String> = self.targets.iter().map(name_of).collect();
            return Applied::Failed(format!(
                "Which file is this for? {} Attached: {}. Put the file name on the line before the code block, or open the file you want and apply again.",
                if hint.is_empty() { "The answer does not say." } else { "No attached file matches that name." },
                names.join(", ")
            ));
        };
        let target = self.targets[index].clone();
        let file_name = name_of(&target);
        // A drawing of a directory tree, or text that is not JSON, never becomes composer.json: not even if forced.
        if !has_patch_markers(code) {
            if let Some(reason) = providers::hard_misfit(&file_name, code) {
                return Applied::Failed(reason);
            }
        }

        // Edit the file where it is: the active editor when it is that file, otherwise the open document of that name
        // (opening it first if needed). The IDE wants such background paths relative to the project.
        let editor = ctx.editor().filter(|e| e.path() == target.path);
        let project = ctx.project();
        let relative = |p: &openidea_plugin::Project| -> String {
            match p.root() {
                Ok(root) => {
                    let root = root.trim_end_matches('/');
                    target.path.strip_prefix(root).map(|r| r.trim_start_matches('/').to_string()).unwrap_or_else(|| target.path.clone())
                }
                Err(_) => target.path.clone(),
            }
        };
        let rel_path = project.as_ref().map(&relative).unwrap_or_else(|| target.path.clone());

        let document = if let Some(e) = &editor {
            match e.document() {
                Ok(d) => d,
                Err(error) => return Applied::Failed(format!("Could not read the editor: {error}")),
            }
        } else if let Some(p) = &project {
            match p.document(&rel_path) {
                Ok(d) => d,
                Err(Error::Denied(_)) => {
                    return Applied::Failed(format!(
                        "Open {file_name} in the editor to apply this change (or allow \"project.read\" for Multi Chat in Settings › Plugins › Permissions, so it can edit files that are not in front)."
                    ))
                }
                Err(_) => {
                    // Not open: open it, then read it again.
                    let _ = host::open_editor(&target.path, None);
                    match p.document(&rel_path) {
                        Ok(d) => d,
                        Err(_) => return Applied::Opened(format!("{file_name} was opened. Press Apply again.")),
                    }
                }
            }
        } else {
            return Applied::Failed(format!("Open {file_name} in the editor to apply this change."));
        };

        let whole = Range::new(text::position(&document.text, 0), text::position(&document.text, document.text.len()));
        let mut range = target.range.unwrap_or(whole);
        let mut base = target.original.clone();
        let mut whole_file = target.range.is_none();
        // One "Apply" for everything: a block that is only a piece of the attached file is placed where that piece
        // belongs, instead of replacing the whole file with it. Whole-file answers still go through the minimal edit.
        let auto_part = !part && !force && whole_file && !has_patch_markers(code) && apply_risk(&base, code, false).is_some() && locate_snippet(&base, code).is_ok();
        let part_mode = part || has_patch_markers(code) || auto_part;
        let current = document.text_in(range).map(str::to_string);
        if current.as_deref() != Some(base.as_str()) {
            // The file is not what was attached any more (you edited it, or undid an earlier apply).
            if !part_mode {
                // A whole-file answer for a file that moved on: compare it with the file as it is now, after a confirm,
                // because the lines it changes may include edits of the user's that the answer does not have.
                if !force {
                    return Applied::Held(
                        format!(
                            "{file_name} changed since you attached it (you edited it, or applied something already). \
                             “Apply anyway” compares this answer with the file as it is now and changes only the lines that differ, \
                             including edits of yours that are not in this answer. Press Diff first to check."
                        ),
                        false,
                    );
                }
            }
            // Work on the text as it is now: a part finds its anchor there; a confirmed whole file is diffed against it.
            range = whole;
            base = document.text.clone();
            whole_file = true;
        }
        // "Part" mode changes only the piece the code refers to; the default replaces the whole attached file or selection.
        let region_offset = text::offset(&document.text, range.start).unwrap_or(0);
        let (edits, new_region): (Vec<TextEdit>, String) = if part_mode {
            let hunks: Result<Vec<Hunk>, String> = {
                let patches = parse_patches(code);
                if !patches.is_empty() {
                    plan_patches(&base, &patches)
                } else {
                    locate_snippet(&base, code).map(|h| vec![h])
                }
            };
            let mut hunks = match hunks {
                Ok(h) => h,
                Err(message) => return Applied::Failed(format!("{file_name}: {message}")),
            };
            providers::fit_line_endings(&base, &mut hunks);
            let edits = hunks
                .iter()
                .map(|h| TextEdit {
                    range: Range::new(
                        text::position(&document.text, region_offset + h.start),
                        text::position(&document.text, region_offset + h.end),
                    ),
                    text: h.replacement.clone(),
                })
                .collect();
            (edits, apply_hunks(&base, &hunks))
        } else {
            if !force {
                if let Some(why) = apply_risk(&base, code, !whole_file) {
                    host::log(LogLevel::Info, "multichat: apply held back, the answer does not look like what was attached");
                    return Applied::Held(why.to_string(), whole_file);
                }
            }
            // The answer stands for the whole attached text, but only the lines that really differ are edited: the rest
            // stays byte for byte as it is, so a model that returns the file with different spacing changes nothing else.
            let replacement = match_trailing_newline(&base, code);
            let hunks = providers::minimal_hunks(&base, &replacement);
            if hunks.is_empty() {
                return Applied::Done { name: file_name, text: base, saved: true };
            }
            let edits = hunks
                .iter()
                .map(|h| TextEdit {
                    range: Range::new(
                        text::position(&document.text, region_offset + h.start),
                        text::position(&document.text, region_offset + h.end),
                    ),
                    text: h.replacement.clone(),
                })
                .collect();
            (edits, apply_hunks(&base, &hunks))
        };
        let replacement = new_region;
        let start = region_offset;
        let end = text::offset(&document.text, range.end).unwrap_or(document.text.len());
        let mut new_doc = String::with_capacity(document.text.len() + replacement.len());
        new_doc.push_str(&document.text[..start]);
        new_doc.push_str(&replacement);
        new_doc.push_str(&document.text[end..]);

        // Saved on disk, like the agent's Accept: the plugin cannot save an editor, and "applied" must not mean
        // "applied but not saved". Only a file with unsaved changes of the user's is edited in the editor instead.
        let saved = project.as_ref().is_some_and(|p| p.write_file(&rel_path, &new_doc).is_ok());
        let result = if saved {
            Ok(document.version)
        } else {
            match (&editor, &project) {
                (Some(e), _) => e.apply_edits(document.version, &edits),
                (None, Some(p)) => p.apply_document_edits(&rel_path, document.version, &edits),
                (None, None) => Err(Error::NotFound("no editor".into())),
            }
        };
        match result {
            Ok(_) => {
                // Next apply works on what is there now.
                let new_range = Range::new(range.start, text::position(&new_doc, start + replacement.len()));
                self.targets[index] = Target {
                    path: target.path.clone(),
                    range: if whole_file { None } else { Some(new_range) },
                    original: replacement.clone(),
                };
                host::log(
                    LogLevel::Info,
                    &format!("multichat: applied {} change(s) to {file_name} ({} bytes in the region, saved: {saved})", edits.len(), replacement.len()),
                );
                Applied::Done { name: file_name, text: replacement, saved }
            }
            Err(Error::Denied(_)) => Applied::Failed("Allow \"editor.write\" for Multi Chat in Settings › Plugins › Permissions to edit files.".into()),
            Err(Error::Stale) => Applied::Failed(format!("{file_name} changed while applying. Try again.")),
            Err(error) => Applied::Failed(format!("Could not edit {file_name}: {error}")),
        }
    }

    /// Create one new file inside the open project. Never replaces an existing file unless `force`.
    fn create_one(project: &openidea_plugin::Project, code: &str, file: &str, force: bool) -> Created {
        let root = project.root().unwrap_or_default();
        let rel = match safe_new_file_path(file, &root) {
            Ok(rel) => rel,
            Err(message) => return Created::Failed(message),
        };
        if code.len() > 1024 * 1024 {
            return Created::Failed(format!("{rel} is over 1 MB; not creating it."));
        }
        // A refusal, not a question: confirming "create anyway" does not get past it.
        if let Some(reason) = providers::hard_misfit(&rel, code) {
            return Created::Failed(reason);
        }
        match project.exists(&rel) {
            Ok(true) if !force => return Created::Exists(rel),
            Ok(_) => {}
            Err(Error::Denied(_)) => return Created::Failed("Allow \"project.read\" for Multi Chat in Settings › Plugins › Permissions.".into()),
            Err(error) => return Created::Failed(format!("Could not check {rel}: {error}")),
        }
        let text = if code.ends_with('\n') { code.to_string() } else { format!("{code}\n") };
        match project.write_file(&rel, &text) {
            Ok(()) => {
                host::log(LogLevel::Info, &format!("multichat: created {rel} ({} bytes)", text.len()));
                let _ = host::open_editor(&rel, None);
                Created::Done { path: rel, bytes: text.len() }
            }
            Err(Error::Denied(_)) => Created::Failed("Allow \"project.write\" for Multi Chat in Settings › Plugins › Permissions to create files.".into()),
            Err(error) => Created::Failed(format!("Could not write {rel}: {error}")),
        }
    }

    /// The "Create file" button: one file, asking before replacing.
    fn create_file(&mut self, code: &str, file: &str, force: bool, ctx: &Invocation) {
        let Some(project) = ctx.project() else {
            return self.post(json!({ "op": "create-result", "ok": false, "message": "Open a project first: new files are created inside it." }));
        };
        if let Some(message) = providers::hard_misfit(file, code) {
            return self.post(json!({ "op": "create-result", "ok": false, "message": message }));
        }
        if !force && !block_fits_file("", file, code) {
            return self.post(json!({
                "op": "create-result", "ok": false, "confirm": true, "path": file,
                "message": format!("This block looks like a terminal command, not the contents of {file}. Create the file with it anyway?")
            }));
        }
        match Self::create_one(&project, code, file, force) {
            Created::Done { path, bytes } => self.post(json!({ "op": "create-result", "ok": true, "path": path, "bytes": bytes })),
            Created::Exists(path) => self.post(json!({
                "op": "create-result", "ok": false, "confirm": true, "path": path,
                "message": format!("{path} already exists. Replace it with this content?")
            })),
            Created::Failed(message) => self.post(json!({ "op": "create-result", "ok": false, "message": message })),
        }
    }

    /// The setting "save the files the AI creates straight into the project": after an answer to a request for a file,
    /// create the new files it brought. Off by default; never replaces a file that exists; never runs for other questions.
    fn auto_create(&mut self, ctx: &Invocation) {
        if !host::setting_bool("autoCreateFiles").unwrap_or(false) {
            return;
        }
        let msgs = &self.conversation.messages;
        let Some(answer) = msgs.iter().rev().find(|m| m.role == "assistant") else { return };
        let Some(question) = msgs.iter().rev().skip_while(|m| m.role != "assistant").find(|m| m.role == "user") else { return };
        if !wants_new_file(&question.text) {
            return;
        }
        let attached: Vec<String> = self.targets.iter().map(|t| t.path.rsplit('/').next().unwrap_or(&t.path).to_string()).collect();
        let files = extract_new_files(&answer.text, &attached);
        if files.is_empty() {
            return;
        }
        let Some(project) = ctx.project() else {
            return self.post(json!({ "op": "auto-created", "created": [], "skipped": [], "failed": ["Open a project to save the files the AI created."] }));
        };
        let (mut created, mut skipped, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        for (name, code) in files.into_iter().take(10) {
            match Self::create_one(&project, &code, &name, false) {
                Created::Done { path, .. } => created.push(path),
                Created::Exists(path) => skipped.push(path),
                Created::Failed(message) => failed.push(format!("{name}: {message}")),
            }
        }
        self.post(json!({ "op": "auto-created", "created": created, "skipped": skipped, "failed": failed }));
    }

    fn apply_code(&mut self, code: &str, force: bool, file_hint: &str, part: bool, ctx: &Invocation) {
        match self.apply_one(code, force, file_hint, part, ctx) {
            Applied::Done { name, text, saved } => self.post(json!({ "op": "apply-result", "ok": true, "name": name, "text": text, "saved": saved })),
            Applied::Held(message, _) => self.post(json!({ "op": "apply-result", "ok": false, "confirm": true, "message": message })),
            Applied::Opened(message) | Applied::Failed(message) => {
                host::log(LogLevel::Warn, &format!("multichat: apply failed: {message}"));
                self.post(json!({ "op": "apply-result", "ok": false, "message": message }));
            }
        }
    }

    /// Apply every code block of an answer, each to its own file. Blocks that do not look like what was attached are
    /// held back (the user can apply those one by one); files that had to be opened are tried once more at the end.
    fn apply_all(&mut self, items: &[(String, String, bool)], ctx: &Invocation) {
        let mut results: Vec<Value> = Vec::new();
        let mut retry: Vec<usize> = Vec::new();
        let mut outcomes: Vec<Option<Applied>> = Vec::new();
        for (i, (code, file, part)) in items.iter().enumerate() {
            let mut outcome = self.apply_one(code, false, file, *part, ctx);
            // A short snippet for a whole file is a change to one part of it: find where it goes instead of giving up.
            if matches!(outcome, Applied::Held(_, true)) {
                outcome = self.apply_one(code, false, file, true, ctx);
            }
            if matches!(outcome, Applied::Opened(_)) {
                retry.push(i);
            }
            outcomes.push(Some(outcome));
        }
        for i in retry {
            let (code, file, part) = &items[i];
            outcomes[i] = Some(self.apply_one(code, false, file, *part, ctx));
        }
        for ((_, file, _), outcome) in items.iter().zip(outcomes) {
            results.push(match outcome {
                Some(Applied::Done { name, text, saved }) => json!({ "file": file, "status": "done", "name": name, "text": text, "saved": saved }),
                Some(Applied::Held(message, _)) => json!({ "file": file, "status": "held", "message": message }),
                Some(Applied::Opened(message)) | Some(Applied::Failed(message)) => json!({ "file": file, "status": "failed", "message": message }),
                None => json!({ "file": file, "status": "failed", "message": "not applied" }),
            });
        }
        let done = results.iter().filter(|r| r["status"] == "done").count();
        host::log(LogLevel::Info, &format!("multichat: apply all: {done} of {} applied", results.len()));
        self.post(json!({ "op": "apply-all-result", "results": results }));
    }

    fn on_message(&mut self, raw: &str, ctx: &Invocation) -> Result<(), Error> {
        let msg: Value = serde_json::from_str(raw).map_err(|e| Error::Invalid(format!("bad message: {e}")))?;
        self.ensure_loaded();
        match msg["op"].as_str().unwrap_or("") {
            "hello" => self.send_state(),
            "send" => return self.start_send(&msg, 0, Some(ctx)),
            "poll" => self.poll_stream(Some(ctx)),
            "site-models" => self.site_models_start(),
            "site-models-poll" => self.site_models_poll(msg["id"].as_str().unwrap_or("")),
            "agent-undo" => self.agent_undo(msg["index"].as_u64().unwrap_or(u64::MAX) as usize, ctx),
            "agent-reject" => self.agent_reject(msg["index"].as_u64().unwrap_or(u64::MAX) as usize),
            "agent-apply" => self.agent_apply(msg["index"].as_u64().unwrap_or(u64::MAX) as usize, ctx),
            "stop" => self.stop_stream(),
            "new" => self.new_chat(),
            "open" => self.open_chat(msg["id"].as_str().unwrap_or("")),
            "delete" => self.delete_chat(msg["id"].as_str().unwrap_or("")),
            "rename" => self.rename_chat(msg["id"].as_str().unwrap_or(""), msg["title"].as_str().unwrap_or("")),
            "export" => self.export_chat(msg["id"].as_str().unwrap_or("")),
            "pref" => self.set_prefs(&msg),
            "models" => self.refresh_models(msg["provider"].as_str().unwrap_or(""), msg["silent"].as_bool().unwrap_or(false)),
            "attach" => self.attach_editor(ctx),
            "apply" => self.apply_code(
                msg["code"].as_str().unwrap_or(""),
                msg["force"].as_bool().unwrap_or(false),
                msg["file"].as_str().unwrap_or(""),
                msg["mode"].as_str() == Some("part"),
                ctx,
            ),
            "auto-create" => self.auto_create(ctx),
            "create-file" => self.create_file(
                msg["code"].as_str().unwrap_or(""),
                msg["file"].as_str().unwrap_or(""),
                msg["force"].as_bool().unwrap_or(false),
                ctx,
            ),
            "apply-all" => {
                let items: Vec<(String, String, bool)> = msg["items"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .map(|i| {
                                (
                                    i["code"].as_str().unwrap_or("").to_string(),
                                    i["file"].as_str().unwrap_or("").to_string(),
                                    i["mode"].as_str() == Some("part"),
                                )
                            })
                            .filter(|(code, _, _)| !code.is_empty())
                            .take(30)
                            .collect()
                    })
                    .unwrap_or_default();
                self.apply_all(&items, ctx);
            }
            "login-google" => self.login_google(),
            "web-send" => self.web_send(&msg),
            "web-open" => self.web_open(msg["provider"].as_str().unwrap_or("")),
            "read-reply" => self.read_reply(msg["auto"].as_bool().unwrap_or(false)),
            "logout-google" => {
                google_sign_out();
                self.send_state();
            }
            "clear" => self.clear_history(),
            "settings" => {
                if let Err(error) = host::open_settings(None) {
                    self.post_error(format!("Could not open Settings: {error}"));
                }
            }
            "open-url" => {
                // Only the key pages the plugin itself lists.
                let url = msg["url"].as_str().unwrap_or("");
                if all_providers().iter().any(|p| !p.key_url.is_empty() && p.key_url == url) {
                    let _ = host::open_url(url);
                }
            }
            "open-diff" => self.open_diff(&msg, ctx),
            "open-link" => {
                // A link in an answer, clicked by the user: only plain web pages go to the browser.
                let url = msg["url"].as_str().unwrap_or("");
                if is_web_link(url) {
                    let _ = host::open_url(url);
                } else {
                    self.post_error("Only http and https links can be opened.");
                }
            }
            "copy" => {
                // The page waits for the answer: a copy that failed is said to have failed.
                let id = msg["id"].clone();
                let outcome = match msg["text"].as_str() {
                    Some(text) => host::copy_to_clipboard(text),
                    None => Err(Error::Invalid("nothing to copy".into())),
                };
                let reply = match outcome {
                    Ok(()) => json!({ "op": "copy-result", "ok": true, "id": id }),
                    Err(Error::Denied(_)) => json!({
                        "op": "copy-result", "ok": false, "id": id,
                        "message": "Permita \"clipboard\" para o Multi Chat em Settings › Plugins › Permissions para copiar."
                    }),
                    Err(error) => {
                        warn(&format!("multichat: copy failed: {error}"));
                        json!({ "op": "copy-result", "ok": false, "id": id, "message": format!("Não consegui copiar: {error}") })
                    }
                };
                self.post(reply);
            }
            other => self.post_error(format!("Unknown message: {other}")),
        }
        Ok(())
    }
}

fn consume_event(active: &mut ActiveStream, event: sse::Event, updates: &mut Vec<Value>) -> bool {
    let update = parse_event(active.protocol.unwrap_or(Protocol::OpenAi), &event.event, &event.data);
    if let Some(error) = update.error {
        active.error_seen = true;
        updates.push(json!({ "op": "error", "message": error }));
        return true;
    }
    if let Some(delta) = update.delta {
        active.text.push_str(&delta);
        updates.push(json!({ "op": "delta", "text": delta }));
    }
    if let Some(reasoning) = update.reasoning {
        active.thinking.push_str(&reasoning);
        updates.push(json!({ "op": "thinking", "text": reasoning }));
    }
    if let Some(usage) = update.usage {
        // Anthropic reports input first and output last; the others report both at once.
        if usage.input > 0 {
            active.usage.input = usage.input;
        }
        if usage.output > 0 {
            active.usage.output = usage.output;
        }
    }
    update.done
}

fn friendly_request_error(provider: &Provider, error: &Error) -> String {
    redact_secrets(&match error {
        Error::Denied(reason) => format!(
            "Network permission denied ({reason}). Allow {} for Multi Chat in Settings › Plugins.",
            host_of(&provider.base_url)
        ),
        Error::Cancelled => "The request was cancelled.".into(),
        other if other.to_string().contains("timed out") => format!(
            "{} did not start answering in {} s. It may be overloaded: try again or pick another model.",
            provider.name,
            HEADERS_TIMEOUT_MS / 1000
        ),
        other => format!("Could not reach {}: {other}", provider.name),
    })
}

fn friendly_stream_error(error: &Error) -> String {
    redact_secrets(&match error {
        Error::Cancelled => "The stream was cancelled.".into(),
        other => format!("The stream failed: {other}"),
    })
}

// ---------------------------------------------------------------------------
// Plugin and view

impl Plugin for Chat {
    fn run_command(&mut self, id: &str, _ctx: &Invocation, _arg: Option<&str>) -> Result<Option<String>, Error> {
        self.ensure_loaded();
        match id {
            "open" => host::reveal_view(VIEW)?,
            "new-chat" => {
                self.new_chat();
                host::reveal_view(VIEW)?;
            }
            "settings" => host::open_settings(None)?,
            // A command the user ran is the one place the IDE lets a plugin read the clipboard.
            "paste-reply" => {
                self.read_reply(false);
                host::reveal_view(VIEW)?;
            }
            other => return Err(Error::NotFound(format!("command {other}"))),
        }
        Ok(None)
    }

    fn handle_events(&mut self, events: &[Event], _ctx: &Invocation) {
        for event in events {
            if let Event::Other { kind, .. } = event {
                if kind == "settings-changed" {
                    self.ensure_loaded();
                    if find_provider(&self.prefs.provider).is_none() {
                        self.prefs = Prefs::default();
                        self.save_prefs();
                    }
                    self.send_state();
                }
            }
        }
    }
}

impl Views for Chat {
    fn render(&mut self, view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        if view != VIEW {
            return Err(Error::NotFound(view.into()));
        }
        Ok(View::message("Multi Chat is shown by the plugin's web page."))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Err(Error::NotFound(view.into()));
        }
        if let ViewEvent::Message(message) = event {
            self.on_message(&message, ctx)?;
        }
        Ok(())
    }
}

register_plugin!(Chat, views);

/// A link the panel may open in the browser: http(s), with a host, no spaces or control characters.
fn is_web_link(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    match rest {
        Some(rest) => {
            url.len() <= 4096
                && !rest.is_empty()
                && !rest.starts_with('/')
                && !url.chars().any(|c| c.is_whitespace() || c.is_control())
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_web_links_open() {
        assert!(super::is_web_link("https://www.python.org/"));
        assert!(super::is_web_link("http://en.wikipedia.org/wiki/Python_(programming_language)"));
        assert!(!super::is_web_link("javascript:alert(1)"));
        assert!(!super::is_web_link("file:///etc/passwd"));
        assert!(!super::is_web_link("https://"));
        assert!(!super::is_web_link("https:///x"));
        assert!(!super::is_web_link("https://a b"));
    }

    use super::*;

    fn sample_change() -> agent::Change {
        agent::Change { path: "src/a.php".into(), old: "a\n".into(), new: "b\n".into(), created: false, added: 1, removed: 1 }
    }

    #[test]
    fn proposals_survive_the_plugin_instance_being_dropped() {
        let host = openidea_plugin::mock::MockHost::install();
        let mut chat = Chat::default();
        chat.ensure_loaded();
        save_chat(&chat.conversation).unwrap();
        chat.post_proposals(&[Ok(sample_change()), Ok(agent::Change { path: "src/b.php".into(), ..sample_change() })], &["aviso".into()]);
        chat.agent.applied.push(0);
        chat.save_proposals();
        chat.agent_reject(1);
        let conv = chat.conversation.id.clone();
        drop(chat); // what the IDE does to an idle plugin

        let mut again = Chat::default();
        again.ensure_loaded();
        assert_eq!(again.conversation.id, conv);
        assert_eq!(again.agent.proposals.len(), 2);
        assert_eq!(again.agent.applied, vec![0]);
        assert_eq!(again.agent.rejected, vec![1]);
        assert_eq!(again.agent.notes, vec!["aviso".to_string()]);
        // And the panel gets them with the state, with each one's status.
        let state = again.proposals_json();
        assert_eq!(state["items"][0]["status"], "accepted");
        assert_eq!(state["items"][1]["status"], "rejected");
        drop(host);
    }

    #[test]
    fn a_question_still_being_answered_is_picked_up_again_after_the_instance_is_dropped() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut chat = Chat::default();
        chat.ensure_loaded();
        save_chat(&chat.conversation).unwrap();
        chat.agent.round = 1;
        chat.agent.transcript = "rodada anterior\n\n".into();
        chat.save_pending_bridge("job-123", "gemini-bridge");
        drop(chat); // the IDE drops an idle plugin while Gemini is still thinking

        let mut again = Chat::default();
        again.ensure_loaded();
        let stream = again.stream.as_ref().expect("the pending question is resumed");
        assert_eq!(stream.bridge_job.as_deref(), Some("job-123"));
        assert_eq!(stream.provider_id, "gemini-bridge");
        assert_eq!(again.agent.round, 1);
        assert_eq!(again.agent.transcript, "rodada anterior\n\n");
        // The panel is told the chat is busy, so it keeps polling.
        assert_eq!(again.state()["busy"], true);
    }

    #[test]
    fn a_finished_question_is_not_resumed() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut chat = Chat::default();
        chat.ensure_loaded();
        save_chat(&chat.conversation).unwrap();
        chat.save_pending_bridge("job-1", "gemini-bridge");
        let active = ActiveStream { bridge_job: Some("job-1".into()), provider_id: "gemini-bridge".into(), stopped: true, ..ActiveStream::default() };
        chat.finish_stream(active);
        drop(chat);

        let mut again = Chat::default();
        again.ensure_loaded();
        assert!(again.stream.is_none());
    }

    #[test]
    fn a_pending_question_of_another_conversation_or_too_old_is_dropped() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut chat = Chat::default();
        chat.ensure_loaded();
        save_chat(&chat.conversation).unwrap();
        let old = PendingBridge {
            conv: chat.conversation.id.clone(), job: "j".into(), provider: "p".into(), round: 0, corrected: false,
            transcript: String::new(), started: now_ms() - BRIDGE_JOB_TTL_MS - 1,
        };
        host::storage::set(PENDING_BRIDGE_KEY, &serde_json::to_string(&old).unwrap()).unwrap();
        drop(chat);
        let mut again = Chat::default();
        again.ensure_loaded();
        assert!(again.stream.is_none(), "an answer the relay no longer has is not waited for");
        assert!(host::storage::get(PENDING_BRIDGE_KEY).unwrap().is_none());
    }

    #[test]
    fn proposals_of_another_conversation_are_not_restored() {
        let _host = openidea_plugin::mock::MockHost::install();
        let mut chat = Chat::default();
        chat.ensure_loaded();
        save_chat(&chat.conversation).unwrap();
        chat.post_proposals(&[Ok(sample_change())], &[]);
        chat.new_conversation();
        save_chat(&chat.conversation).unwrap();
        drop(chat);

        let mut again = Chat::default();
        again.ensure_loaded();
        assert!(again.agent.proposals.is_empty());
    }

    #[test]
    fn model_names_are_one_short_line() {
        assert_eq!(clean_site_model("  Raciocínio \n"), "Raciocínio");
        assert_eq!(clean_site_model("Pro\u{7}\u{0}"), "Pro");
        assert_eq!(clean_site_model(&"x".repeat(100)).chars().count(), 60);
        assert_eq!(clean_site_model("   "), "");
    }

    #[test]
    fn the_models_the_extension_read_are_parsed() {
        let text = r#"{"ok":true,"atual":"Rápido","modelos":["Rápido","Raciocínio"," Pro ",""]}"#;
        let (models, current) = parse_site_models(text).unwrap();
        assert_eq!(models, vec!["Rápido", "Raciocínio", "Pro"]);
        assert_eq!(current, "Rápido");
    }

    #[test]
    fn an_empty_read_says_why_in_plain_words() {
        let no_picker = parse_site_models(r#"{"ok":false,"motivo":"sem_seletor","modelos":[]}"#).unwrap_err();
        assert!(no_picker.contains("seletor de modelo"), "{no_picker}");
        let empty_menu = parse_site_models(r#"{"ok":false,"motivo":"menu_vazio","modelos":[]}"#).unwrap_err();
        assert!(empty_menu.contains("menu"), "{empty_menu}");
        assert!(parse_site_models("not json").unwrap_err().contains("não entendi"));
        assert!(parse_site_models("{}").is_err());
    }

    #[test]
    fn a_long_list_is_cut() {
        let names: Vec<String> = (0..40).map(|i| format!("\"m{i}\"")).collect();
        let text = format!("{{\"modelos\":[{}]}}", names.join(","));
        assert_eq!(parse_site_models(&text).unwrap().0.len(), 20);
    }
}
