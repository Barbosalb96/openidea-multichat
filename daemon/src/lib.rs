//! gemfix: agente local que corrige erros do `cargo check` pelo Gemini web.
//!
//! Toda análise é local e determinística; só o problema mínimo vai à IA.

pub mod apply;
pub mod diagnose;
pub mod prompt;
pub mod response;
pub mod safety;
pub mod slice;
pub mod verify;
