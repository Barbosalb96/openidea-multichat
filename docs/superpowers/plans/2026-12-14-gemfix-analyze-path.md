# gemfix: analisar o caminho citado Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans. Steps use checkbox syntax.

**Goal:** Anexar ao pedido do opencode um resumo local dos caminhos citados e aplicar mudanças sem copiar e colar.
**Architecture:** Novo módulo `analyze` (achar caminhos, resumir, anexar) usado por `api::chat`; `api::finish` ganha a conversão de blocos com caminho de arquivo novo; `tools_prompt` ganha uma regra.
**Tech Stack:** Rust, `ignore` (já presente).
**Spec:** `docs/superpowers/specs/2026-12-14-gemfix-analyze-path-design.md`

## Global Constraints
- Teto do anexo `MAX_ATTACH_CHARS = 6_000`; até 3 caminhos; árvore até 2 níveis, 80 entradas.
- Nunca segredos (`safety::is_secret_path`, `safety::find_secret`).
- Quem grava é o opencode; o servidor só devolve chamadas `write`.

## Review Focus
- Caminho inexistente, URL (`http://x/y`) ou palavra comum: nada anexado.
- Pasta enorme ou arquivo gigante: respeita o teto e avisa.
- `.env`/chave citados: omitidos.
- Bloco de código para arquivo que já existe: NÃO vira `write`.
- Caminho com `..` ou symlink: só leitura, sem seguir symlink para segredo.

### Task 1: `analyze.rs`
**Files:** Create `daemon/src/analyze.rs`; modify `lib.rs`, `tools.rs` (`walk` e `cut` já públicos/`pub(crate)`).
**Interfaces:** Produces `pub fn find_paths(text: &str, root: &Path) -> Vec<PathBuf>`, `pub fn summarize(path: &Path) -> String`, `pub fn attach(root: &Path, text: &str) -> Option<String>`, `pub const MAX_ATTACH_CHARS: usize`.
- [ ] Testes (RED): `find_paths_acha_pasta_arquivo_e_til`, `find_paths_ignora_url_inexistente_e_palavras`, `summarize_pasta_lista_arvore_e_manifestos`, `summarize_omite_segredos_e_credenciais`, `attach_respeita_o_teto_e_avisa`, `attach_none_sem_caminho`.
- [ ] Implementar; `cargo test analyze::` PASS; commit.

### Task 2: ligar no servidor
**Files:** Modify `api.rs` (`ApiConfig.root: PathBuf`, `chat`), `main.rs`, `tests/api.rs`.
**Interfaces:** Consumes `analyze::attach`. Produces `fn with_attachments(delta: &[&Flat], root: &Path) -> Vec<Flat>`.
- [ ] Testes (RED): unit `with_attachments_so_na_ultima_mensagem_do_usuario`; integração em `tests/api.rs`: pedido citando uma pasta temporária chega ao Gemini simulado com o resumo (`prompts()[0]` contém o nome de um arquivo da pasta).
- [ ] Implementar; suíte PASS; commit.

### Task 3: editar sem copiar e colar
**Files:** Modify `api.rs` (`tools_prompt`, `finish`).
**Interfaces:** Produces `fn file_block_calls(text: &str, tools: &[ToolDef], root: &Path) -> Vec<Call>` (só arquivos novos).
- [ ] Testes (RED): `tools_prompt` contém "copiar e colar"; `bloco_com_comentario_de_caminho_vira_write`; `linha_arquivo_antes_do_bloco_vira_write`; `arquivo_existente_nao_vira_write`; `sem_ferramenta_write_nao_converte`.
- [ ] Implementar (`finish` recebe `root`); suíte PASS; commit; README.
