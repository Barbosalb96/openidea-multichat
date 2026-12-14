//! gemfix: agente local que corrige erros do `cargo check` pelo Gemini web.
//!
//! Toda análise é local e determinística; só o problema mínimo vai à IA.

pub mod agent;
pub mod analyze;
pub mod anthropic;
pub mod agent_loop;
pub mod api;
pub mod apply;
pub mod bridge;
pub mod claude;
pub mod cli;
pub mod config;
pub mod diagnose;
pub mod mock;
pub mod prompt;
pub mod protocol;
pub mod repl;
pub mod response;
pub mod safety;
pub mod slice;
pub mod tools;
pub mod ui;
pub mod verify;
pub mod watch;
