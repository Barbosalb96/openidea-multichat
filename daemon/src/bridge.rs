//! Passo 4 do agente: a ponte entre o daemon e a extensão do navegador.
//!
//! O daemon é o servidor WebSocket (só em `127.0.0.1`, com token de sessão);
//! a extensão conecta como cliente. [`Bridge::ask`] manda um pedido, espera a
//! resposta e repete quando a falha é recuperável (timeout, falha de leitura
//! do DOM, conexão que caiu e voltou). Uma resposta `error` da extensão não é
//! repetida.
//!
//! A conexão é vigiada por `ping`/`pong`: se a extensão fica três intervalos
//! sem dar sinal, a conexão é encerrada e os pedidos em andamento falham com
//! [`BridgeError::Disconnected`] (e entram no retry).

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, warn};

use crate::protocol::{AnswerStatus, Msg};
use crate::safety;

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    /// Precisa ser um endereço de loopback.
    pub addr: SocketAddr,
    /// Token de sessão: a extensão conecta em `ws://127.0.0.1:porta/?token=...`.
    pub token: String,
    /// De quanto em quanto tempo o daemon manda `ping`.
    pub ping_interval: Duration,
    /// Tentativas extras depois da primeira, para falhas recuperáveis.
    pub retries: usize,
    /// Espera antes de cada nova tentativa (multiplicada pelo número dela).
    pub retry_backoff: Duration,
    /// Quanto esperar a extensão (re)conectar antes de desistir.
    pub reconnect_wait: Duration,
    /// Folga somada ao `timeout_s` antes de o daemon desistir sozinho.
    pub grace: Duration,
}

impl BridgeConfig {
    pub fn new(port: u16, token: String) -> Self {
        Self {
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            token,
            ping_interval: Duration::from_secs(15),
            retries: 2,
            retry_backoff: Duration::from_secs(2),
            reconnect_wait: Duration::from_secs(20),
            grace: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// Nenhuma extensão conectada.
    NotConnected,
    /// A resposta não terminou no prazo.
    Timeout,
    /// A extensão não conseguiu ler o DOM.
    DomError(String),
    /// A extensão devolveu `error`.
    Remote(String),
    /// A conexão caiu com o pedido em andamento.
    Disconnected,
    /// O pedido tinha um segredo e nem foi enviado.
    Secret(&'static str),
}

impl BridgeError {
    /// Vale tentar de novo?
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Timeout | Self::DomError(_) | Self::Disconnected)
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => write!(f, "a extensão do navegador não está conectada ao daemon"),
            Self::Timeout => write!(f, "o Gemini não terminou de responder no prazo"),
            Self::DomError(m) => write!(f, "a extensão não conseguiu ler a página do Gemini: {m}"),
            Self::Remote(m) => write!(f, "erro da extensão: {m}"),
            Self::Disconnected => write!(f, "a conexão com a extensão caiu durante o pedido"),
            Self::Secret(kind) => write!(f, "o pedido contém {kind} e não foi enviado"),
        }
    }
}

impl std::error::Error for BridgeError {}

/// Em qual conversa do Gemini o pedido vai.
#[derive(Debug, Clone, Copy)]
pub struct Chat<'a> {
    /// Nome da conversa (a extensão guarda uma URL por nome). `None`: a padrão.
    pub conv: Option<&'a str>,
    /// `Some(true)` abre uma conversa nova; `Some(false)` continua; `None` deixa a extensão decidir.
    pub new_chat: Option<bool>,
    /// Repetir o pedido quando o prazo acaba. `false` quando o cliente já repete sozinho (o servidor da API): repetir
    /// aqui somaria prazos que ele não espera e mandaria o mesmo pedido de novo à conversa.
    pub retry_timeout: bool,
}

impl Default for Chat<'_> {
    fn default() -> Self {
        Self { conv: None, new_chat: None, retry_timeout: true }
    }
}

/// Resposta aceita, com quantas tentativas foram precisas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    pub attempts: usize,
}

enum Reply {
    Answer { status: AnswerStatus, text: String },
    Error(String),
    Disconnected,
}

struct Conn {
    tx: mpsc::UnboundedSender<Message>,
    generation: u64,
}

struct Inner {
    cfg: BridgeConfig,
    conn: Mutex<Option<Conn>>,
    /// id do pedido → (conexão em que foi enviado, destino da resposta).
    pending: Mutex<HashMap<String, (u64, oneshot::Sender<Reply>)>>,
    connected: watch::Sender<bool>,
    next_generation: AtomicU64,
    next_id: AtomicU64,
    /// Conexões TCP que chegaram (aceitas ou não), para dizer ao usuário por que a extensão não conecta.
    attempts: AtomicU64,
    /// A última recusa no handshake: quando e por quê.
    last_refusal: Mutex<Option<(Instant, String)>>,
}

pub struct Bridge {
    inner: Arc<Inner>,
    local_addr: SocketAddr,
    accept: JoinHandle<()>,
}

impl Bridge {
    /// Abre o servidor. Recusa endereços que não sejam de loopback.
    pub async fn bind(cfg: BridgeConfig) -> Result<Bridge> {
        if !cfg.addr.ip().is_loopback() {
            bail!("o bridge só escuta em 127.0.0.1 (recebi {})", cfg.addr.ip());
        }
        if cfg.token.len() < 16 {
            bail!("o token de sessão é curto demais (mínimo 16 caracteres)");
        }
        let listener = TcpListener::bind(cfg.addr).await.with_context(|| format!("não consegui abrir {}", cfg.addr))?;
        let local_addr = listener.local_addr()?;
        let (connected, _) = watch::channel(false);
        let inner = Arc::new(Inner {
            cfg,
            conn: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            connected,
            next_generation: AtomicU64::new(0),
            next_id: AtomicU64::new(0),
            attempts: AtomicU64::new(0),
            last_refusal: Mutex::new(None),
        });
        let accept = tokio::spawn(accept_loop(listener, inner.clone()));
        Ok(Bridge { inner, local_addr, accept })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// URL que a extensão usa para conectar.
    pub fn url(&self) -> String {
        format!("ws://{}/?token={}", self.local_addr, self.inner.cfg.token)
    }

    pub fn is_connected(&self) -> bool {
        *self.inner.connected.borrow()
    }

    /// Por que não há extensão conectada, em uma frase (vazio se há). Distingue o que o usuário precisa mexer:
    /// nada chegou (porta errada, extensão não recarregada, navegador fechado), token errado ou origem recusada.
    pub fn connection_hint(&self) -> String {
        if self.is_connected() {
            return String::new();
        }
        if let Some((when, why)) = &*self.inner.last_refusal.lock().unwrap() {
            let ago = when.elapsed();
            if ago < Duration::from_secs(120) {
                return format!("a extensão tentou conectar há {} s e foi recusada: {why}", ago.as_secs());
            }
        }
        if self.inner.attempts.load(Ordering::SeqCst) == 0 {
            return format!(
                "nenhuma tentativa de conexão chegou à porta {}: confira se o popup da extensão aponta para esta porta, se a extensão foi recarregada em chrome://extensions e se o navegador está aberto",
                self.local_addr.port()
            );
        }
        "a extensão conectou antes, mas a conexão caiu; ela tenta de novo sozinha".to_string()
    }

    /// Espera uma extensão conectar. `false` se `wait` passou.
    pub async fn wait_connected(&self, wait: Duration) -> bool {
        let mut rx = self.inner.connected.subscribe();
        tokio::time::timeout(wait, rx.wait_for(|c| *c)).await.is_ok_and(|r| r.is_ok())
    }

    /// Um pedido, com retry das falhas recuperáveis.
    pub async fn ask(&self, prompt: &str, timeout: Duration) -> Result<Answer, BridgeError> {
        self.ask_in(prompt, timeout, Chat::default()).await
    }

    /// Como [`Bridge::ask`], numa conversa específica do Gemini.
    pub async fn ask_in(&self, prompt: &str, timeout: Duration, chat: Chat<'_>) -> Result<Answer, BridgeError> {
        if let Some(kind) = safety::find_secret(prompt) {
            return Err(BridgeError::Secret(kind));
        }
        let cfg = &self.inner.cfg;
        let mut last = BridgeError::NotConnected;
        for attempt in 1..=cfg.retries + 1 {
            if attempt > 1 {
                tokio::time::sleep(cfg.retry_backoff * (attempt as u32 - 1)).await;
            }
            if !self.is_connected() && !self.wait_connected(cfg.reconnect_wait).await {
                return Err(BridgeError::NotConnected);
            }
            match self.ask_once(prompt, timeout, chat).await {
                Ok(text) => return Ok(Answer { text, attempts: attempt }),
                Err(e) if e.is_retryable() && (chat.retry_timeout || e != BridgeError::Timeout) => {
                    warn!("tentativa {attempt} falhou: {e}");
                    last = e;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    async fn ask_once(&self, prompt: &str, timeout: Duration, chat: Chat<'_>) -> Result<String, BridgeError> {
        let (tx, generation) = match &*self.inner.conn.lock().unwrap() {
            Some(c) => (c.tx.clone(), c.generation),
            None => return Err(BridgeError::NotConnected),
        };
        let id = format!("ask-{}", self.inner.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id.clone(), (generation, reply_tx));

        let msg = Msg::Ask {
            id: id.clone(),
            prompt: prompt.to_string(),
            timeout_s: timeout.as_secs_f64().ceil().max(1.0) as u64,
            conv: chat.conv.map(str::to_string),
            new_chat: chat.new_chat,
        };
        if tx.send(Message::text(msg.to_json())).is_err() {
            self.inner.pending.lock().unwrap().remove(&id);
            return Err(BridgeError::Disconnected);
        }

        let waited = tokio::time::timeout(timeout + self.inner.cfg.grace, reply_rx).await;
        match waited {
            Ok(Ok(Reply::Answer { status: AnswerStatus::Complete, text })) if text.trim().is_empty() => {
                Err(BridgeError::DomError("a resposta veio vazia".into()))
            }
            Ok(Ok(Reply::Answer { status: AnswerStatus::Complete, text })) => Ok(text),
            Ok(Ok(Reply::Answer { status: AnswerStatus::Timeout, .. })) => Err(BridgeError::Timeout),
            Ok(Ok(Reply::Answer { status: AnswerStatus::DomError, text })) => Err(BridgeError::DomError(text)),
            Ok(Ok(Reply::Error(message))) => Err(BridgeError::Remote(message)),
            Ok(Ok(Reply::Disconnected)) | Ok(Err(_)) => Err(BridgeError::Disconnected),
            Err(_) => {
                self.inner.pending.lock().unwrap().remove(&id);
                Err(BridgeError::Timeout)
            }
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.accept.abort();
        // Sem conexão registrada, as sessões abertas se encerram no próximo tick.
        *self.inner.conn.lock().unwrap() = None;
    }
}

/// Token aleatório de 32 caracteres hexadecimais.
pub fn session_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok();
    if !ok {
        // Sem /dev/urandom: mistura relógio e pid. Menos forte, mas nunca fixo.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let mixed = nanos ^ (u128::from(std::process::id()) << 64);
        bytes = mixed.to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn accept_loop(listener: TcpListener, inner: Arc<Inner>) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                debug!("conexão de {peer}");
                tokio::spawn(serve_connection(inner.clone(), stream));
            }
            Err(e) => {
                warn!("accept falhou: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Confere origem e token antes de aceitar o WebSocket. Uma página web pode
/// abrir `ws://127.0.0.1`, então qualquer origem que não seja de extensão é
/// recusada, e o token vale para todos.
fn check_request(req: &Request, token: &str) -> Result<(), ErrorResponse> {
    let deny = |code: StatusCode, why: &str| {
        let mut response = ErrorResponse::new(Some(why.to_string()));
        *response.status_mut() = code;
        response
    };
    if let Some(origin) = req.headers().get("origin") {
        if !origin.to_str().unwrap_or("").starts_with("chrome-extension://") {
            return Err(deny(StatusCode::FORBIDDEN, "origem não permitida"));
        }
    }
    let given = req
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=")))
        .unwrap_or("");
    if !constant_time_eq(given, token) {
        return Err(deny(StatusCode::UNAUTHORIZED, "token inválido"));
    }
    Ok(())
}

/// `GET /ping` em HTTP comum: responde 204 e fecha. A extensão confere a porta assim antes de abrir o WebSocket, porque
/// um WebSocket que falha (gemfix fechado) vira um erro na página chrome://extensions a cada tentativa, e um `fetch`
/// que falha, não. Devolve `true` se era o ping (a conexão já foi respondida).
async fn answer_ping(stream: &mut TcpStream) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const PING: &[u8] = b"GET /ping";
    let mut head = [0u8; PING.len()];
    let deadline = Instant::now() + Duration::from_secs(2);
    // `peek` não consome: se não for o ping, o handshake do WebSocket lê tudo desde o começo.
    loop {
        let n = match tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), stream.peek(&mut head)).await {
            Ok(Ok(n)) => n,
            _ => return false,
        };
        if n == 0 || !PING.starts_with(&head[..n]) {
            return false;
        }
        if n == PING.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Lê o pedido inteiro antes de responder: fechar com bytes não lidos manda RST, e o navegador veria erro.
    let mut request = Vec::new();
    let mut buf = [0u8; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 8192 {
        match tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => request.extend_from_slice(&buf[..n]),
            _ => return true,
        }
    }
    let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    let _ = stream.shutdown().await;
    true
}

async fn serve_connection(inner: Arc<Inner>, mut stream: TcpStream) {
    if answer_ping(&mut stream).await {
        return;
    }
    inner.attempts.fetch_add(1, Ordering::SeqCst);
    let token = inner.cfg.token.clone();
    let refused = inner.clone();
    let callback = move |req: &Request, resp: Response| match check_request(req, &token) {
        Ok(()) => Ok(resp),
        Err(refusal) => {
            let why = refusal.body().clone().unwrap_or_else(|| "recusada".into());
            *refused.last_refusal.lock().unwrap() = Some((Instant::now(), why));
            Err(refusal)
        }
    };
    let ws = match tokio_tungstenite::accept_hdr_async(stream, callback).await {
        Ok(ws) => ws,
        Err(e) => {
            debug!("handshake recusado: {e}");
            return;
        }
    };
    let (mut sink, mut source) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    let writer = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            if sink.send(message).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    // A conexão mais nova substitui a anterior.
    let generation = inner.next_generation.fetch_add(1, Ordering::SeqCst) + 1;
    *inner.conn.lock().unwrap() = Some(Conn { tx: tx.clone(), generation });
    inner.connected.send_replace(true);
    debug!("extensão conectada (conexão {generation})");

    let current = |inner: &Inner| inner.conn.lock().unwrap().as_ref().is_some_and(|c| c.generation == generation);
    let mut tick = tokio::time::interval(inner.cfg.ping_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            incoming = source.next() => match incoming {
                Some(Ok(message)) => {
                    last_seen = Instant::now();
                    if !handle_message(&inner, &tx, message) {
                        break;
                    }
                }
                _ => break,
            },
            _ = tick.tick() => {
                if !current(&inner) {
                    break;
                }
                if last_seen.elapsed() > inner.cfg.ping_interval * 3 {
                    warn!("a extensão não responde ao ping; encerrando a conexão");
                    break;
                }
                let _ = tx.send(Message::text(Msg::Ping.to_json()));
            }
        }
    }

    // Se esta ainda é a conexão atual, o daemon fica sem extensão.
    {
        let mut conn = inner.conn.lock().unwrap();
        if conn.as_ref().is_some_and(|c| c.generation == generation) {
            *conn = None;
            inner.connected.send_replace(false);
        }
    }
    let lost: Vec<_> = {
        let mut pending = inner.pending.lock().unwrap();
        let ids: Vec<String> = pending.iter().filter(|(_, (g, _))| *g == generation).map(|(id, _)| id.clone()).collect();
        ids.into_iter().filter_map(|id| pending.remove(&id)).collect()
    };
    for (_, reply) in lost {
        let _ = reply.send(Reply::Disconnected);
    }
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer).await;
}

/// `false` para encerrar a conexão.
fn handle_message(inner: &Inner, tx: &mpsc::UnboundedSender<Message>, message: Message) -> bool {
    let text = match message {
        Message::Text(t) => t,
        Message::Close(_) => return false,
        _ => return true,
    };
    let resolve = |id: &str, reply: Reply| {
        match inner.pending.lock().unwrap().remove(id) {
            Some((_, slot)) => {
                let _ = slot.send(reply);
            }
            // Resposta de um pedido que já deu timeout e foi repetido.
            None => debug!("resposta para {id}, que ninguém espera mais"),
        }
    };
    match Msg::from_json(text.as_str()) {
        Some(Msg::Answer { id, status, text }) => resolve(&id, Reply::Answer { status, text }),
        Some(Msg::Error { id: Some(id), message }) => resolve(&id, Reply::Error(message)),
        Some(Msg::Error { id: None, message }) => warn!("erro da extensão: {message}"),
        Some(Msg::Ping) => {
            let _ = tx.send(Message::text(Msg::Pong.to_json()));
        }
        Some(Msg::Pong | Msg::Ask { .. }) => {}
        None => debug!("mensagem inválida da extensão ignorada"),
    }
    true
}
