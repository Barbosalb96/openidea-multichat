//! Extensão do navegador simulada, para testar o bridge sem Chrome nem Gemini.
//!
//! Conecta ao daemon como a extensão de verdade, responde `ping` e, para cada
//! `ask`, executa o que o roteiro mandar: responder, estourar o tempo, falhar
//! na leitura do DOM, ficar muda ou derrubar a conexão.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::protocol::{AnswerStatus, Msg};

/// O que a extensão simulada faz com um `ask`.
#[derive(Debug, Clone)]
pub enum MockAction {
    /// `answer` com `status: complete`.
    Complete(String),
    /// `answer` com `status: timeout`.
    Timeout,
    /// `answer` com `status: dom_error`.
    DomError(String),
    /// Mensagem `error` ligada ao pedido.
    Error(String),
    /// Não responde nunca.
    Silent,
    /// Fecha a conexão sem responder.
    Disconnect,
    /// Faz a ação depois de um tempo.
    After(Duration, Box<MockAction>),
}

/// Recebe o prompt e o número da chamada (a partir de 0, somando as reconexões).
pub type Script = Arc<dyn Fn(&str, usize) -> MockAction + Send + Sync>;

#[derive(Debug, Clone, Copy)]
pub struct MockOptions {
    /// Responder `pong` aos `ping`s. Com `false`, simula uma extensão travada.
    pub answer_pings: bool,
    /// Reconectar depois de uma queda, como a extensão real faz.
    pub reconnect: bool,
    /// Origem enviada no handshake.
    pub origin: &'static str,
}

impl Default for MockOptions {
    fn default() -> Self {
        Self { answer_pings: true, reconnect: true, origin: "chrome-extension://abcdefghijklmnopabcdefghijklmnop" }
    }
}

/// Um `ask` como a extensão o recebeu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenAsk {
    pub prompt: String,
    pub conv: Option<String>,
    pub new_chat: Option<bool>,
}

pub struct MockExtension {
    handle: JoinHandle<()>,
    calls: Arc<AtomicUsize>,
    prompts: Arc<Mutex<Vec<String>>>,
    asks: Arc<Mutex<Vec<SeenAsk>>>,
}

impl MockExtension {
    /// Conecta em `url` (de [`crate::bridge::Bridge::url`]) em segundo plano.
    pub fn spawn(url: String, script: Script, opts: MockOptions) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let asks = Arc::new(Mutex::new(Vec::new()));
        let handle = tokio::spawn({
            let (calls, prompts, asks) = (calls.clone(), prompts.clone(), asks.clone());
            async move {
                loop {
                    if let Err(e) = session(&url, &script, opts, &calls, &prompts, &asks).await {
                        tracing::debug!("mock: sessão terminou: {e:#}");
                    }
                    if !opts.reconnect {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        });
        Self { handle, calls, prompts, asks }
    }

    /// Sempre responde com o mesmo texto.
    pub fn always(url: String, text: &str) -> Self {
        let text = text.to_string();
        Self::spawn(url, Arc::new(move |_, _| MockAction::Complete(text.clone())), MockOptions::default())
    }

    /// Quantos `ask` chegaram.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Os prompts recebidos, na ordem.
    pub fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }

    /// Os `ask` completos (com conversa e `new_chat`), na ordem.
    pub fn asks(&self) -> Vec<SeenAsk> {
        self.asks.lock().unwrap().clone()
    }

    pub fn stop(self) {
        self.handle.abort();
    }
}

impl Drop for MockExtension {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn session(url: &str, script: &Script, opts: MockOptions, calls: &Arc<AtomicUsize>, prompts: &Arc<Mutex<Vec<String>>>, asks: &Arc<Mutex<Vec<SeenAsk>>>) -> Result<()> {
    let mut request = url.into_client_request().context("url inválida")?;
    request.headers_mut().insert("origin", opts.origin.parse().context("origem inválida")?);
    let (ws, _) = tokio_tungstenite::connect_async(request).await.context("conexão recusada")?;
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
    let kill = Arc::new(Notify::new());

    let result = loop {
        tokio::select! {
            _ = kill.notified() => break Ok(()),
            incoming = source.next() => {
                let message = match incoming {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => break Err(e.into()),
                    None => break Ok(()),
                };
                let Message::Text(text) = message else {
                    if matches!(message, Message::Close(_)) { break Ok(()); }
                    continue;
                };
                match Msg::from_json(text.as_str()) {
                    Some(Msg::Ping) if opts.answer_pings => {
                        let _ = tx.send(Message::text(Msg::Pong.to_json()));
                    }
                    Some(Msg::Ask { id, prompt, conv, new_chat, .. }) => {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        prompts.lock().unwrap().push(prompt.clone());
                        asks.lock().unwrap().push(SeenAsk { prompt: prompt.clone(), conv, new_chat });
                        let action = script(&prompt, n);
                        tokio::spawn(perform(action, id, tx.clone(), kill.clone()));
                    }
                    _ => {}
                }
            }
        }
    };
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_millis(500), writer).await;
    result
}

fn perform(action: MockAction, id: String, tx: mpsc::UnboundedSender<Message>, kill: Arc<Notify>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        let send = |msg: Msg| {
            let _ = tx.send(Message::text(msg.to_json()));
        };
        match action {
            MockAction::Complete(text) => send(Msg::Answer { id, status: AnswerStatus::Complete, text }),
            MockAction::Timeout => send(Msg::Answer { id, status: AnswerStatus::Timeout, text: String::new() }),
            MockAction::DomError(text) => send(Msg::Answer { id, status: AnswerStatus::DomError, text }),
            MockAction::Error(message) => send(Msg::Error { id: Some(id), message }),
            MockAction::Silent => {}
            MockAction::Disconnect => kill.notify_one(),
            MockAction::After(delay, next) => {
                tokio::time::sleep(delay).await;
                perform(*next, id, tx, kill).await;
            }
        }
    })
}

/// Roteiro de demonstração: devolve o trecho do pedido sem mudanças, no formato
/// certo. Mostra o caminho todo sem Chrome nem Gemini, mas não corrige nada.
pub fn echo_script() -> Script {
    Arc::new(|prompt, _| {
        MockAction::Complete(echo_block(prompt).unwrap_or_else(|| "Resposta de demonstração: o pedido não tinha um trecho.".into()))
    })
}

fn echo_block(prompt: &str) -> Option<String> {
    let start = prompt.rfind("<<<ARQUIVO caminho=\"")?;
    let header_end = start + prompt[start..].find(">>>")? + 3;
    let header = &prompt[start..header_end];
    let (_, rest) = prompt.split_once("TRECHO (linhas ")?.1.split_once("):\n")?;
    let end = ["\n\nCONTEXTO (", "\n\nTAREFA:", "\n\n<<<ARQUIVO"].iter().filter_map(|m| rest.find(m)).min().unwrap_or(rest.len());
    Some(format!("{header}\n{}\n<<<FIM>>>", &rest[..end]))
}

impl MockExtension {
    /// Extensão de demonstração (veja [`echo_script`]).
    pub fn echo(url: String) -> Self {
        Self::spawn(url, echo_script(), MockOptions::default())
    }
}
