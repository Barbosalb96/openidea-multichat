//! Sobe o bridge e a extensão simulada e faz um pedido de verdade por WebSocket.
//!
//!     cargo run --example ask_mock

use std::time::Duration;

use gemfix::bridge::{session_token, Bridge, BridgeConfig};
use gemfix::mock::MockExtension;
use gemfix::response::parse_response;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bridge = Bridge::bind(BridgeConfig::new(0, session_token())).await?;
    println!("daemon em ws://{}/ (token escondido)", bridge.local_addr());

    let reply = "Aqui está.\n<<<ARQUIVO caminho=\"src/main.rs\" item=\"main\">>>\nfn main() {\n    let d: f64 = 1.0;\n}\n<<<FIM>>>\nPronto!";
    let _extension = MockExtension::always(bridge.url(), reply);
    bridge.wait_connected(Duration::from_secs(3)).await;
    println!("extensão simulada conectada: {}", bridge.is_connected());

    let answer = bridge.ask("Você corrige código Rust. ...", Duration::from_secs(10)).await?;
    println!("resposta bruta ({} tentativa):\n{}\n", answer.attempts, answer.text);
    let parsed = parse_response(&answer.text)?;
    for block in parsed.files {
        println!("bloco: {} :: {}\n{}", block.path, block.item, block.code);
    }
    Ok(())
}
