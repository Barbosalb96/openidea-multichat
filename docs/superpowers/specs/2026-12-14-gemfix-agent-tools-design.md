# gemfix: agente com ferramentas na sessão interativa

## Intenção
Hoje o texto livre da sessão `gemfix` é uma pergunta simples ao Gemini (`repl.rs`, `ask_free`), e a única ação real é `/fix` (erros do `cargo check`, só `.rs`). O usuário quer um agente parecido com o Claude Code dentro do próprio gemfix: criar arquivos, editar, rodar comandos, sem depender do opencode.

## Metas
- Texto livre vira um laço de agente: o Gemini pede uma ferramenta, o gemfix executa, devolve o resultado, e repete até haver resposta final em texto.
- Ferramentas: `read`, `glob`, `grep`, `write`, `edit`, `bash`.
- Reaproveitar `tools_prompt` e `parse_calls` (`api.rs`), o `Backup`/`/undo` (`apply.rs`), `safety.rs` e os modos `dry-run`/`confirm`/`auto`.

## Não metas
- Não mexer no caminho `gemfix opencode`/`serve`, que continua como está.
- Não desfazer comandos executados.
- Não trocar o `/fix`.

## Antimetas
- Gastar a cota do Gemini web sem necessidade (saídas enormes, reenvio do projeto).
- Gravar ou executar fora do projeto, ou expor segredos ao Gemini.

## Regras
- Ler é livre, dentro do projeto.
- `write`/`edit` seguem o `/mode`: `confirm` mostra o diff e pergunta; `auto` aplica só dentro do projeto.
- `bash` sempre pergunta, em qualquer modo; tempo limite e saída truncada.
- `/undo` reverte arquivos criados e editados; o gemfix avisa que comandos não se desfazem.
- `.env`, `.pem`, `.key` nunca são lidos nem enviados.

## Abordagens consideradas
1. **Laço nativo na sessão do gemfix (escolhida):** reaproveita o protocolo de ferramentas e a segurança já existentes; uma só ferramenta para o usuário.
2. Melhorar só o caminho do opencode: já tem as ferramentas, mas é outro app e não resolve a sessão do gemfix.
3. Chamar o opencode por dentro do gemfix: acopla a um binário externo e a duas versões de config.
Escolha: 1 (aprovada pelo usuário).

## Fica para o construtor
Limites exatos (tempo do `bash`, tamanho da saída, máximo de voltas do laço), formato da confirmação no terminal, e como o laço conversa com `Session` para contar tokens.
