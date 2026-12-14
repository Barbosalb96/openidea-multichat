# gemfix: agente com ferramentas Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** O texto livre da sessão `gemfix` vira um laço de agente que lê, cria, edita arquivos e roda comandos, com aprovação e `/undo`.

**Architecture:** Novo módulo `tools` (execução das 6 ferramentas, sem I/O de terminal) e novo `agent_loop` (laço Gemini ↔ ferramentas sobre `Bridge::ask`, reaproveitando `api::tools_prompt` e `api::parse_calls`). O `repl` passa o texto livre ao laço; `Ui` ganha `approve`. Desfazer de arquivos usa `FileUndo`, uma pilha nova na `Session`.

**Tech Stack:** Rust 2021, tokio, crate `ignore` 0.4 (novo, para `glob` respeitando `.gitignore`), `similar` (diff), `tempfile` nos testes.

**Spec:** `docs/superpowers/specs/2026-12-14-gemfix-agent-tools-design.md`

## Global Constraints

- Ferramentas: `read`, `glob`, `grep`, `write`, `edit`, `bash` (nomes exatos, argumentos abaixo).
- Tudo dentro do projeto (`Options.root`); caminhos via `safety::clean_relative`; `safety::is_secret_path` nunca lido, escrito nem enviado.
- `bash` sempre pergunta, em qualquer modo, exceto `dry-run` (nega); `write`/`edit` seguem `ApprovalMode`.
- Constantes (minhas escolhas, ajustáveis): `BASH_TIMEOUT = 60s`, `MAX_OUTPUT_CHARS = 8_000`, `MAX_READ_CHARS = 20_000`, `MAX_LOOP_ROUNDS = 25`, `MAX_WRITE_BYTES = 1_000_000`.
- Não alterar `api.rs` (caminho opencode) além de tornar `pub` o que faltar; `/fix` intacto.
- Mensagens ao usuário em português; commits em português, com a linha `Co-Authored-By`.

## Review Focus

- `write` sobre arquivo existente fora de `confirm`/aprovação: nunca substitui sem mostrar diff.
- Caminho com `..`, absoluto ou symlink para fora da raiz em qualquer ferramenta: recusado com mensagem ao Gemini, sem derrubar o laço.
- `bash` que não termina ou imprime muito: morto no tempo limite, saída truncada com aviso.
- Gemini que repete a mesma chamada sem parar, ou nunca responde em texto: o laço para em `MAX_LOOP_ROUNDS` e diz isso.
- Ctrl-C no meio do laço: para entre chamadas sem deixar arquivo pela metade (`Session.cancel`).

---

### Task 1: Sandbox de caminhos e ferramentas de leitura

**Files:**
- Create: `daemon/src/tools.rs`
- Modify: `daemon/src/lib.rs` (`pub mod tools;`), `daemon/Cargo.toml` (`ignore = "0.4"`)
- Test: módulo `#[cfg(test)]` em `tools.rs`

**Interfaces:**
- Produces:
  - `pub struct ToolOutput { pub text: String, pub is_error: bool }`
  - `pub fn resolve(root: &Path, raw: &str) -> Result<PathBuf, String>` (absoluto canônico dentro da raiz; erro em português; recusa segredo)
  - `pub fn tool_defs() -> Vec<api::ToolDef>` com: `read(path*: string, offset: number, limit: number)`, `glob(pattern*: string)`, `grep(pattern*: string, path: string)`, `write(path*: string, content*: string)`, `edit(path*: string, old*: string, new*: string)`, `bash(command*: string)`
  - `pub fn read(root: &Path, args: &Value) -> ToolOutput`, `glob(...)`, `grep(...)` (mesma assinatura)

- [ ] **Step 1: Testes que falham** (nomes e asserções):
  - `resolve_rejeita_fora_da_raiz`: `resolve(root, "../x")` e `"/etc/passwd"` são `Err`.
  - `resolve_rejeita_symlink_para_fora`: link dentro da raiz apontando para outra pasta temporária é `Err`.
  - `resolve_rejeita_segredo`: `.env` existente é `Err` contendo "segredo".
  - `read_corta_e_avisa`: arquivo de 30 000 chars devolve `text` com no máximo `MAX_READ_CHARS` mais a linha `[gemfix: cortado…]`; `offset`/`limit` contam linhas.
  - `glob_respeita_gitignore`: `**/*.rs` não lista arquivos ignorados nem `target/`.
  - `grep_acha_literal`: devolve linhas `caminho:linha: texto`, no máximo 100, ignorando segredos e binários.
- [ ] **Step 2:** `cd daemon && rtk cargo test tools::` → FAIL (módulo não existe).
- [ ] **Step 3:** Implementar `resolve` (canonicaliza e confere `starts_with(root)`; para arquivo inexistente, canonicaliza o pai), `tool_defs`, `read`, `glob` (`ignore::WalkBuilder` + `ignore::overrides`), `grep` (busca de substring literal, sem regex; minha escolha). Erros viram `ToolOutput { is_error: true }`, nunca panic.
- [ ] **Step 4:** `rtk cargo test tools::` → PASS.
- [ ] **Step 5:** Commit `feat(gemfix): ferramentas de leitura e sandbox de caminhos`.

### Task 2: `write`, `edit` e desfazer de arquivos

**Files:**
- Modify: `daemon/src/tools.rs`, `daemon/src/agent.rs` (campo `Session.file_undo: Vec<FileUndo>` e `Session.undo_order: Vec<UndoKind>`), `daemon/src/repl.rs` (`undo`)
- Test: `tools.rs` e `repl`/`tests/tools_loop.rs`

**Interfaces:**
- Consumes: `resolve` (Task 1).
- Produces:
  - `pub enum FileUndo { Created { abs: PathBuf, written: String }, Edited { abs: PathBuf, old: String, written: String } }` com `pub fn restore(&self) -> anyhow::Result<()>` (não toca arquivo editado por outra pessoa depois, igual ao `Backup::restore`).
  - `pub enum UndoKind { Fix, Files }` (qual pilha desfazer primeiro).
  - `pub struct Planned { pub diff: String, pub undo: FileUndo, new_text: String }`
  - `pub fn plan_write(root, args) -> Result<Planned, String>` (calcula o diff com `similar`, sem gravar; recusa `content` > `MAX_WRITE_BYTES` e segredos via `safety::find_secret`), `plan_edit(root, args)` (falha se `old` não aparece exatamente uma vez), `pub fn commit(root, planned: Planned) -> anyhow::Result<FileUndo>` (grava de forma atômica, cria pastas).

- [ ] **Step 1: Testes que falham:** `write_arquivo_novo_gera_diff_so_de_adicoes`; `write_existente_mostra_diff_e_so_grava_no_commit`; `edit_old_ausente_ou_repetido_e_erro`; `restore_remove_arquivo_criado`; `restore_nao_toca_arquivo_editado_depois`; `write_recusa_conteudo_com_segredo`; `write_recusa_caminho_fora`.
- [ ] **Step 2:** `rtk cargo test tools::` → FAIL.
- [ ] **Step 3:** Implementar acima. Reaproveitar `apply::write_atomic` tornando-a `pub(crate)`. `repl::undo` desfaz a pilha apontada por `undo_order.pop()`; ao desfazer `Files`, avisar que comandos `bash` já executados não são desfeitos.
- [ ] **Step 4:** testes PASS.
- [ ] **Step 5:** Commit `feat(gemfix): write e edit com plano, diff e desfazer`.

### Task 3: `bash` com tempo limite

**Files:** Modify `daemon/src/tools.rs`

**Interfaces:**
- Produces: `pub async fn bash(root: &Path, args: &Value) -> ToolOutput` (roda `sh -c` na raiz via `tokio::process::Command`, `kill_on_drop(true)`, stdout+stderr juntos, código de saída na primeira linha: `exit 0`).

- [ ] **Step 1: Testes** (`#[tokio::test]`): `bash_devolve_saida_e_codigo` (`echo oi` → contém "oi" e "exit 0"); `bash_mata_no_tempo_limite` (`sleep 5` com timeout injetado de 200 ms via `bash_with(root, cmd, timeout)` → `is_error` e "tempo limite"); `bash_trunca_saida_grande` (`yes | head -c 100000` → no máximo `MAX_OUTPUT_CHARS` + aviso).
- [ ] **Step 2:** FAIL. **Step 3:** implementar `bash_with` e `bash` (usa `BASH_TIMEOUT`). **Step 4:** PASS. **Step 5:** Commit `feat(gemfix): ferramenta bash com tempo limite`.

### Task 4: Política de aprovação e `Ui::approve`

**Files:** Modify `daemon/src/agent.rs` (trait `Ui`), `daemon/src/ui.rs` (`TermUi`, `QuietUi`), `daemon/tests/agent.rs` (`TestUi` ganha o método), Create policy em `daemon/src/tools.rs`

**Interfaces:**
- Produces:
  - `pub struct Approval<'a> { pub title: &'a str, pub detail: &'a str }` (`detail`: diff ou comando)
  - `Ui::approve(&mut self, a: &Approval<'_>) -> bool` (método do trait; `QuietUi` devolve `false`; `TermUi` mostra e lê `s/n/t`, onde `t` seta `session`-wide via retorno separado: manter simples, só `s/n`)
  - `pub enum Gate { Run, Ask, Deny(&'static str) }` e `pub fn gate(mode: ApprovalMode, tool: &str, rel: Option<&Path>, auto_allow: &[PathBuf]) -> Gate`

- [ ] **Step 1: Testes** de `gate`: `read/glob/grep` → `Run` em todos os modos; `write` e `edit`: `dry-run` → `Deny`, `confirm` → `Ask`, `auto` dentro de `auto_allow` → `Run`, fora → `Ask`; `bash`: `dry-run` → `Deny`, `confirm` e `auto` → `Ask`.
- [ ] **Step 2:** FAIL. **Step 3:** implementar. **Step 4:** PASS (e `rtk cargo test` inteiro compila com o novo método no trait). **Step 5:** Commit `feat(gemfix): política de aprovação das ferramentas`.

### Task 5: O laço do agente

**Files:**
- Create: `daemon/src/agent_loop.rs`; Modify `daemon/src/lib.rs`
- Test: `daemon/tests/tools_loop.rs` (Gemini roteirizado como em `tests/agent.rs`: `MockExtension::spawn` com `Script`)

**Interfaces:**
- Consumes: `tools::{tool_defs, read, glob, grep, plan_write, plan_edit, commit, bash, gate}`, `api::{tools_prompt, parse_calls, Call}`, `agent::{ask_cancellable (tornar pub(crate)), Session, Ui, Event}`.
- Produces: `pub async fn run_agent(opts: &Options, bridge: &Bridge, session: &mut Session, ui: &mut dyn Ui, request: &str) -> Result<String, BridgeError>` devolve o texto final do Gemini.

Comportamento: 1ª volta envia `tools_prompt(tool_defs())` + instrução curta + `request` (só uma vez por sessão: `session.primed_tools`); voltas seguintes enviam só os resultados, no formato `[Resultado da ferramenta nome]\n…` (mesmo rótulo de `api::render`). Cada resposta passa por `parse_calls`: `Err(msg)` volta ao Gemini como erro (1 retentativa por volta); sem chamadas → fim. Para cada chamada: `gate` → `Run`/`Ask`(via `ui.approve`)/`Deny`; recusa do usuário volta ao Gemini como "o usuário recusou". Para em `MAX_LOOP_ROUNDS` ou `session.cancel`. Tokens somam em `session.tokens_*`; `FileUndo` entra em `session.file_undo` e `Files` em `undo_order`.

- [ ] **Step 1: Testes** (integração, WebSocket de verdade + roteiro):
  - `cria_arquivo_e_responde`: script devolve um bloco `write` de `notas.txt`, depois texto; `TestUi.approve` → `true`; arquivo existe e `session.file_undo.len() == 1`.
  - `recusa_do_usuario_nao_grava`: `approve` → `false`; arquivo não existe; o 2º prompt ao Gemini contém "recus".
  - `bash_pergunta_mesmo_em_auto`: modo `Auto`, `approve` contado == 1.
  - `para_no_limite_de_voltas`: script sempre devolve `read`; termina com erro/aviso após `MAX_LOOP_ROUNDS` e `mock.calls() == MAX_LOOP_ROUNDS`.
  - `json_invalido_volta_ao_gemini`: bloco ```tool quebrado; o próximo prompt contém a mensagem de `parse_calls`.
  - `ferramentas_so_no_primeiro_prompt`: o texto de `tools_prompt` aparece no 1º prompt e não no 2º.
- [ ] **Step 2:** `rtk cargo test --test tools_loop` → FAIL.
- [ ] **Step 3:** implementar `run_agent`.
- [ ] **Step 4:** PASS. **Step 5:** Commit `feat(gemfix): laço do agente com ferramentas`.

### Task 6: Ligar na sessão, `/help` e README

**Files:** Modify `daemon/src/repl.rs` (`App::ask` passa a chamar `run_agent`; `gemfix ask` continua simples), `daemon/src/ui.rs` (mostrar cada ferramenta: `▸ read src/lib.rs`), `README.md`, `VISAO-GERAL.md`

- [ ] **Step 1: Teste:** em `tests/tools_loop.rs`, `repl_texto_livre_usa_o_laco`: `App` com Gemini roteirizado que pede `read` e depois responde; a resposta final é a devolvida.
- [ ] **Step 2:** FAIL. **Step 3:** ligar; `/status` mostra "alterações de arquivos que dá para desfazer: N"; `/help` descreve que texto livre agora lê, cria, edita e roda comandos com aprovação. **Step 4:** `rtk cargo test` completo PASS e `rtk cargo clippy` sem avisos novos. **Step 5:** Commit `feat(gemfix): texto livre da sessão usa o agente com ferramentas`.
- [ ] **Step 6 (manual, com o Gemini de verdade):** em um projeto de teste, pedir "crie um hello.txt e liste a pasta"; confirmar o diff, depois `/undo`. Registrar o resultado no PR.

---
## Self-review

- **Cobertura da spec:** laço (T5), 6 ferramentas (T1–T3), modos e `bash` sempre pergunta (T4), `/undo` e aviso de comandos (T2), segredos (T1, T2), tempo limite e saída truncada (T3), reaproveitamento de `parse_calls`/`tools_prompt` (T5). Meta de não gastar cota: ferramentas só no 1º prompt e resultados truncados (T5, T3).
- **Tipos:** `ToolOutput`, `FileUndo`, `UndoKind`, `Planned`, `Approval`, `Gate` são usados com o mesmo nome em todas as tarefas.
- **Escolhas minhas (a confirmar):** `grep` literal sem regex; crate `ignore`; limites de 60 s, 8 000 e 20 000 caracteres, 25 voltas; resposta `s/n` sem "sempre".
