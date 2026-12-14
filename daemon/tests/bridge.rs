//! Bridge de ponta a ponta com a extensão simulada, por WebSocket de verdade em 127.0.0.1.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gemfix::bridge::{session_token, Bridge, BridgeConfig, BridgeError, Chat};
use gemfix::mock::{MockAction, MockExtension, MockOptions, Script};
use gemfix::response::parse_response;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn config() -> BridgeConfig {
    let mut cfg = BridgeConfig::new(0, session_token());
    cfg.ping_interval = Duration::from_millis(60);
    cfg.retries = 2;
    cfg.retry_backoff = Duration::from_millis(20);
    cfg.reconnect_wait = Duration::from_secs(3);
    cfg.grace = Duration::from_millis(150);
    cfg
}

async fn bridge() -> Bridge {
    Bridge::bind(config()).await.unwrap()
}

fn script(f: impl Fn(&str, usize) -> MockAction + Send + Sync + 'static) -> Script {
    Arc::new(f)
}

const REPLY: &str = "Claro!\n<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {}\n<<<FIM>>>";

#[tokio::test]
async fn ask_answer_roundtrip_feeds_the_response_parser() {
    let bridge = bridge().await;
    let ext = MockExtension::always(bridge.url(), REPLY);
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);

    let answer = bridge.ask("corrija isto", Duration::from_secs(5)).await.unwrap();
    assert_eq!(answer.attempts, 1);
    let parsed = parse_response(&answer.text).unwrap();
    assert_eq!(parsed.files[0].item, "main");
    assert_eq!(ext.prompts(), ["corrija isto"]);
}

#[tokio::test]
async fn dom_error_is_retried_until_it_works() {
    let bridge = bridge().await;
    let ext = MockExtension::spawn(
        bridge.url(),
        script(|_, n| if n < 2 { MockAction::DomError("seletor não achado".into()) } else { MockAction::Complete("ok".into()) }),
        MockOptions::default(),
    );
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let answer = bridge.ask("x", Duration::from_secs(5)).await.unwrap();
    assert_eq!((answer.text.as_str(), answer.attempts), ("ok", 3));
    assert_eq!(ext.calls(), 3);
}

#[tokio::test]
async fn extension_timeout_status_is_retried_then_reported() {
    let bridge = bridge().await;
    let ext = MockExtension::spawn(bridge.url(), script(|_, _| MockAction::Timeout), MockOptions::default());
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let err = bridge.ask("x", Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(err, BridgeError::Timeout);
    assert_eq!(ext.calls(), 3, "1 tentativa + 2 retries");
}

#[tokio::test]
async fn timeout_is_not_retried_when_the_chat_asks_for_it() {
    // O servidor do Claude Code: repetir mandaria o mesmo pedido de novo na conversa e somaria prazos que o cliente
    // não espera; quem repete é o cliente.
    let bridge = bridge().await;
    let ext = MockExtension::spawn(bridge.url(), script(|_, n| if n == 0 { MockAction::Timeout } else { MockAction::DomError("x".into()) }), MockOptions::default());
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let chat = Chat { conv: Some("api-1"), new_chat: Some(false), retry_timeout: false };
    let err = bridge.ask_in("x", Duration::from_secs(5), chat).await.unwrap_err();
    assert_eq!(err, BridgeError::Timeout);
    assert_eq!(ext.calls(), 1);
}

#[tokio::test]
async fn silent_extension_hits_the_daemon_side_timeout() {
    let mut cfg = config();
    cfg.retries = 1;
    let bridge = Bridge::bind(cfg).await.unwrap();
    let ext = MockExtension::spawn(bridge.url(), script(|_, _| MockAction::Silent), MockOptions::default());
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);

    let started = Instant::now();
    let err = bridge.ask("x", Duration::from_millis(100)).await.unwrap_err();
    assert_eq!(err, BridgeError::Timeout);
    assert_eq!(ext.calls(), 2);
    // 2 × (100 ms + 150 ms de folga) + espera do retry.
    assert!(started.elapsed() >= Duration::from_millis(500), "{:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn late_answer_to_a_timed_out_ask_is_ignored() {
    let mut cfg = config();
    cfg.grace = Duration::from_millis(20);
    let bridge = Bridge::bind(cfg).await.unwrap();
    // A 1ª chamada responde tarde demais; a 2ª, rápido. A resposta tardia não pode virar a da 2ª.
    let _ext = MockExtension::spawn(
        bridge.url(),
        script(|_, n| {
            if n == 0 {
                MockAction::After(Duration::from_millis(400), Box::new(MockAction::Complete("TARDIA".into())))
            } else {
                MockAction::Complete("CERTA".into())
            }
        }),
        MockOptions::default(),
    );
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let answer = bridge.ask("x", Duration::from_millis(100)).await.unwrap();
    assert_eq!((answer.text.as_str(), answer.attempts), ("CERTA", 2));
    tokio::time::sleep(Duration::from_millis(400)).await; // deixa a tardia chegar sem efeito
}

#[tokio::test]
async fn remote_error_is_not_retried() {
    let bridge = bridge().await;
    let ext = MockExtension::spawn(bridge.url(), script(|_, _| MockAction::Error("sem login".into())), MockOptions::default());
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let err = bridge.ask("x", Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(err, BridgeError::Remote("sem login".into()));
    assert_eq!(ext.calls(), 1);
}

#[tokio::test]
async fn dropped_connection_is_retried_after_the_extension_reconnects() {
    let bridge = bridge().await;
    let ext = MockExtension::spawn(
        bridge.url(),
        script(|_, n| if n == 0 { MockAction::Disconnect } else { MockAction::Complete("voltei".into()) }),
        MockOptions::default(),
    );
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let answer = bridge.ask("x", Duration::from_secs(5)).await.unwrap();
    assert_eq!((answer.text.as_str(), answer.attempts), ("voltei", 2));
    assert_eq!(ext.calls(), 2);
}

#[tokio::test]
async fn not_connected_gives_up_after_waiting() {
    let mut cfg = config();
    cfg.reconnect_wait = Duration::from_millis(100);
    let bridge = Bridge::bind(cfg).await.unwrap();
    assert!(!bridge.is_connected());
    assert_eq!(bridge.ask("x", Duration::from_secs(1)).await.unwrap_err(), BridgeError::NotConnected);
}

#[tokio::test]
async fn ping_pong_keeps_a_live_connection_and_drops_a_dead_one() {
    // Responde ao ping: continua conectada por bem mais que 3 intervalos.
    let alive = bridge().await;
    let _ext = MockExtension::always(alive.url(), "ok");
    assert!(alive.wait_connected(Duration::from_secs(2)).await);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(alive.is_connected());

    // Não responde ao ping: o daemon encerra a conexão depois de ~3 intervalos.
    let dead = bridge().await;
    let opts = MockOptions { answer_pings: false, reconnect: false, ..MockOptions::default() };
    let _ext = MockExtension::spawn(dead.url(), script(|_, _| MockAction::Silent), opts);
    assert!(dead.wait_connected(Duration::from_secs(2)).await);
    let deadline = Instant::now() + Duration::from_secs(2);
    while dead.is_connected() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!dead.is_connected(), "a extensão travada deveria ter sido desconectada");
}

#[tokio::test]
async fn pending_ask_fails_fast_when_a_hung_extension_is_dropped() {
    let mut cfg = config();
    cfg.retries = 0;
    let bridge = Bridge::bind(cfg).await.unwrap();
    let opts = MockOptions { answer_pings: false, reconnect: false, ..MockOptions::default() };
    let _ext = MockExtension::spawn(bridge.url(), script(|_, _| MockAction::Silent), opts);
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);

    let started = Instant::now();
    // Prazo longo: quem encerra o pedido é a queda da conexão, não o timeout.
    let err = bridge.ask("x", Duration::from_secs(30)).await.unwrap_err();
    assert_eq!(err, BridgeError::Disconnected);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn prompts_with_secrets_are_never_sent() {
    let bridge = bridge().await;
    let ext = MockExtension::always(bridge.url(), "ok");
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let err = bridge.ask("const K: &str = \"AKIAABCDEFGHIJKLMNOP\";", Duration::from_secs(1)).await.unwrap_err();
    assert_eq!(err, BridgeError::Secret("chave AWS"));
    assert_eq!(ext.calls(), 0);
}

#[tokio::test]
async fn only_loopback_and_a_real_token() {
    let mut cfg = config();
    cfg.addr = "0.0.0.0:0".parse().unwrap();
    assert!(Bridge::bind(cfg).await.is_err());
    let mut cfg = config();
    cfg.token = "curto".into();
    assert!(Bridge::bind(cfg).await.is_err());
    assert_eq!(session_token().len(), 32);
    assert_ne!(session_token(), session_token());
}

#[tokio::test]
async fn wrong_token_and_web_page_origins_are_refused() {
    let bridge = bridge().await;
    let addr = bridge.local_addr();

    let connect = |url: String, origin: Option<&'static str>| async move {
        let mut req = url.into_client_request().unwrap();
        if let Some(o) = origin {
            req.headers_mut().insert("origin", o.parse().unwrap());
        }
        tokio_tungstenite::connect_async(req).await.is_ok()
    };
    assert!(!connect(format!("ws://{addr}/?token=errado-errado-errado-errado"), None).await);
    assert!(!connect(format!("ws://{addr}/"), None).await);
    assert!(!connect(bridge.url(), Some("https://evil.example")).await, "página web com o token certo");
    assert!(!bridge.is_connected());
    assert!(connect(bridge.url(), Some("chrome-extension://abcdefghijklmnopabcdefghijklmnop")).await);
}

#[tokio::test]
async fn a_newer_connection_replaces_the_older_one() {
    let bridge = bridge().await;
    let old = MockExtension::spawn(bridge.url(), script(|_, _| MockAction::Complete("velha".into())), MockOptions { reconnect: false, ..MockOptions::default() });
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    let _new = MockExtension::spawn(bridge.url(), script(|_, _| MockAction::Complete("nova".into())), MockOptions { reconnect: false, ..MockOptions::default() });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(bridge.ask("x", Duration::from_secs(2)).await.unwrap().text, "nova");
    assert_eq!(old.calls(), 0);
}

#[tokio::test]
async fn the_hint_says_why_the_extension_is_not_connected() {
    let bridge = bridge().await;
    // Nada chegou: porta errada, extensão não recarregada, navegador fechado.
    assert!(bridge.connection_hint().contains("nenhuma tentativa de conexão chegou à porta"), "{}", bridge.connection_hint());

    let addr = bridge.local_addr();
    let try_connect = |url: String, origin: Option<&'static str>| async move {
        let mut req = url.into_client_request().unwrap();
        if let Some(o) = origin {
            req.headers_mut().insert("origin", o.parse().unwrap());
        }
        tokio_tungstenite::connect_async(req).await.is_ok()
    };
    assert!(!try_connect(format!("ws://{addr}/?token=errado-errado-errado-errado"), None).await);
    assert!(bridge.connection_hint().contains("recusada: token inválido"), "{}", bridge.connection_hint());

    assert!(!try_connect(bridge.url(), Some("https://evil.example")).await);
    assert!(bridge.connection_hint().contains("origem não permitida"), "{}", bridge.connection_hint());

    // Conectou: sem dica.
    let _ext = MockExtension::always(bridge.url(), "ok");
    assert!(bridge.wait_connected(Duration::from_secs(2)).await);
    assert_eq!(bridge.connection_hint(), "");
}

#[tokio::test]
async fn plain_http_ping_gets_a_204_without_counting_as_a_connection_attempt() {
    // A extensão confere a porta com `fetch(/ping)` antes do WebSocket: o fetch que falha não vira erro na página
    // chrome://extensions, o WebSocket que falha vira.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let bridge = bridge().await;
    for request in ["GET /ping HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: chrome-extension://abc\r\n\r\n", "GET /ping?t=1 HTTP/1.1\r\nHost: x\r\n\r\n"] {
        let mut s = tokio::net::TcpStream::connect(bridge.local_addr()).await.unwrap();
        // Em duas partes: o pedido pode chegar picado.
        let (a, b) = request.split_at(4);
        s.write_all(a.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        s.write_all(b.as_bytes()).await.unwrap();
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(2), s.read_to_string(&mut reply)).await.unwrap().unwrap();
        assert!(reply.starts_with("HTTP/1.1 204"), "{reply:?}");
    }
    assert!(bridge.connection_hint().contains("nenhuma tentativa"), "{}", bridge.connection_hint());
    // Outro GET qualquer segue para o WebSocket, que recusa.
    let mut s = tokio::net::TcpStream::connect(bridge.local_addr()).await.unwrap();
    s.write_all(b"GET /outro HTTP/1.1\r\nHost: x\r\n\r\n").await.unwrap();
    let mut reply = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), s.read_to_string(&mut reply)).await;
    assert!(!reply.starts_with("HTTP/1.1 204"), "{reply:?}");
}
