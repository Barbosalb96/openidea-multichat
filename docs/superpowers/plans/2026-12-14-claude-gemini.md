# claude-gemini Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans.

**Goal:** `gemfix claude` / `claude-gemini` abre o Claude Code usando o Gemini do site.
**Architecture:** `anthropic.rs` traduz (pedido Messages → formato OpenAI interno; `Outcome` → resposta/SSE Messages); `api.rs` roteia `/v1/messages`, `/v1/messages/count_tokens` e o modelo local; `main.rs` ganha o subcomando `claude`.
**Tech Stack:** Rust, serde_json, tokio.
**Spec:** `docs/superpowers/specs/2026-12-14-claude-gemini-design.md`

## Global Constraints
- `LOCAL_MODEL_ID = "gemfix-local"`; `MAX_SYSTEM_CHARS = 4_000`; sem chamada ao Gemini para o modelo local nem para `count_tokens`.
- Sem alterar o formato de `/v1/chat/completions`.

## Review Focus
- `tool_result` com conteúdo em blocos, `is_error` e vários resultados numa mensagem; `tool_use` do assistente de volta como bloco ```tool.
- Stream interrompido pelo cliente durante a espera; erro depois do cabeçalho vira evento `error`.
- `?beta=true` na rota; método errado; token ausente.
- Resposta sem texto (só `tool_use`) e resposta vazia.

### Task 1: pedido Messages → formato interno
**Files:** Create `daemon/src/anthropic.rs`; modify `lib.rs`.
**Interfaces:** Produces `pub fn to_openai(body: &Value) -> Result<Value, String>` (`messages`, `tools`, `stream`, `model` preservado; `system` cortado em `MAX_SYSTEM_CHARS`); `pub const LOCAL_MODEL_ID`, `MAX_SYSTEM_CHARS`.
- [ ] Testes (RED): system string e em blocos; `tool_use` → `tool_calls`; `tool_result` → mensagens `tool` (blocos, `is_error`, vários); imagem vira aviso; tools `input_schema` → `function.parameters`; sem `messages` → `Err`.
- [ ] Implementar, PASS, commit.

### Task 2: resposta interna → Messages
**Files:** Modify `anthropic.rs`.
**Interfaces:** Produces `pub fn message_json(id: &str, model: &str, visible: &str, calls: &[Call], input_tokens: usize, output_tokens: usize) -> Value` e `pub fn sse_events(...same...) -> Vec<String>` (message_start, content_block_start/delta/stop, message_delta, message_stop); `pub fn error_json(kind: &str, message: &str) -> Value`.
- [ ] Testes (RED): texto; só `tool_use`; texto + `tool_use` com `stop_reason: "tool_use"`; texto vazio gera bloco de texto vazio; SSE com `input_json_delta` cujo JSON concatenado é igual aos argumentos.
- [ ] Implementar, PASS, commit.

### Task 3: rotas no servidor
**Files:** Modify `api.rs`, `tests/api.rs`.
**Interfaces:** Consumes Tasks 1–2 e `complete`.
- [ ] Testes (RED, com o Gemini simulado): `/v1/messages` sem stream devolve texto; com stream devolve eventos na ordem; resposta com bloco ```tool vira `tool_use`; `model: gemfix-local` não chega ao Gemini (`ext.calls()==0`); `count_tokens` não chega ao Gemini; `?beta=true`; sem token → 401; `Write` (maiúsculo) recebe a conversão de heredoc.
- [ ] Implementar (`write_arg_names` ignora maiúsculas e a chamada usa o nome real), PASS, commit.

### Task 4: `gemfix claude`, atalho e README
**Files:** Modify `cli.rs`, `main.rs`; create `scripts/claude-gemini`; modify `README.md`.
**Interfaces:** Produces `pub fn claude_env(base_url: &str, token: &str) -> Vec<(String, String)>` e `pub fn claude_args(user: &[String]) -> Vec<String>` (testáveis).
- [ ] Testes (RED): env contém as variáveis do spec e não contém `ANTHROPIC_API_KEY`; args começam com `--tools` e `--system-prompt` quando o usuário não passou o seu, e respeitam `--system-prompt` do usuário.
- [ ] Implementar o subcomando (acha `claude` no PATH ou `GEMFIX_CLAUDE`), script, README (incluindo o aviso de não suportado); suíte PASS; commit.
