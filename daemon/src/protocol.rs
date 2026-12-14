//! Mensagens JSON entre o daemon e a extensão do navegador (WebSocket).
//!
//! ```json
//! {"id":"ask-1","type":"ask","prompt":"...","timeout_s":120}
//! {"id":"ask-1","type":"answer","status":"complete","text":"..."}
//! {"type":"ping"}   {"type":"pong"}   {"type":"error","id":"ask-1","message":"..."}
//! ```

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    /// O Gemini terminou de responder.
    Complete,
    /// A resposta não terminou dentro de `timeout_s`.
    Timeout,
    /// A extensão não conseguiu ler o DOM (seletor mudou, página fora do ar...). Recuperável.
    DomError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    Ask {
        id: String,
        prompt: String,
        timeout_s: u64,
        /// Qual conversa do Gemini usar (a extensão guarda uma URL por nome). Sem isso, a conversa padrão do gemfix.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conv: Option<String>,
        /// Abrir uma conversa nova em vez de continuar a anterior. Sem isso, a extensão decide (nova na 1ª pergunta
        /// de cada conexão).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_chat: Option<bool>,
    },
    Answer {
        id: String,
        status: AnswerStatus,
        #[serde(default)]
        text: String,
    },
    Ping,
    Pong,
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        message: String,
    },
}

impl Msg {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("Msg sempre serializa")
    }

    pub fn from_json(text: &str) -> Option<Msg> {
        serde_json::from_str(text).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_format_matches_the_spec() {
        let ask = Msg::Ask { id: "1".into(), prompt: "oi".into(), timeout_s: 120, conv: None, new_chat: None };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&ask.to_json()).unwrap(), json!({"id":"1","type":"ask","prompt":"oi","timeout_s":120}));

        let ans = Msg::from_json(r#"{"id":"1","type":"answer","status":"dom_error","text":"x"}"#).unwrap();
        assert_eq!(ans, Msg::Answer { id: "1".into(), status: AnswerStatus::DomError, text: "x".into() });
        // `text` é opcional.
        assert!(matches!(Msg::from_json(r#"{"id":"1","type":"answer","status":"timeout"}"#), Some(Msg::Answer { .. })));

        // `conv` e `new_chat` só vão no fio quando existem; um `ask` antigo (sem eles) continua válido.
        let with = Msg::Ask { id: "2".into(), prompt: "x".into(), timeout_s: 5, conv: Some("api-1".into()), new_chat: Some(true) };
        assert_eq!(serde_json::from_str::<serde_json::Value>(&with.to_json()).unwrap(), json!({"id":"2","type":"ask","prompt":"x","timeout_s":5,"conv":"api-1","new_chat":true}));
        assert_eq!(Msg::from_json(&with.to_json()), Some(with));
        assert!(matches!(Msg::from_json(r#"{"id":"3","type":"ask","prompt":"x","timeout_s":5}"#), Some(Msg::Ask { conv: None, new_chat: None, .. })));

        assert_eq!(Msg::Ping.to_json(), r#"{"type":"ping"}"#);
        assert_eq!(Msg::from_json(r#"{"type":"pong"}"#), Some(Msg::Pong));
        assert_eq!(Msg::Error { id: None, message: "m".into() }.to_json(), r#"{"type":"error","message":"m"}"#);
        assert_eq!(Msg::from_json(r#"{"type":"error","id":"7","message":"m"}"#), Some(Msg::Error { id: Some("7".into()), message: "m".into() }));
    }

    #[test]
    fn garbage_is_not_a_message() {
        assert_eq!(Msg::from_json("não é json"), None);
        assert_eq!(Msg::from_json(r#"{"type":"desconhecido"}"#), None);
        assert_eq!(Msg::from_json(r#"{"type":"answer","id":"1","status":"explodiu"}"#), None);
    }
}
