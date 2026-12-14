# Visão geral: o que o projeto já faz

Este arquivo resume, num lugar só, tudo o que o projeto faz hoje e o que ainda falta.
Os detalhes de uso do plugin e da ponte estão no [README](README.md).

## As partes

```
                        ┌───────────────────────── já funciona ─────────────────────────┐
OpenIDEA ── plugin Multi Chat ──HTTP──▶ relay 127.0.0.1:47831 ◀──HTTP── extensão do Chrome ──▶ gemini.google.com
                                                                                  
daemon/ (gemfix) ── cargo check ─▶ recorte ─▶ prompt ─▶ [IA] ─▶ parser ─▶ aplica ─▶ cargo check
                    └──────── já se falam de verdade; o Gemini do site é simulado nos testes ────────┘
```

| Parte | Onde | Linguagem | Estado |
|---|---|---|---|
| Plugin Multi Chat | `src/`, `web/`, `plugin.toml`, `settings/` | Rust (WASM) + HTML/JS | Pronto e em uso |
| Relay (ponte local) | `bridge/relay/relay.js` | Node.js | Pronto |
| Extensão do Chrome | `bridge/extension/` | JavaScript (MV3) | Pronta |
| Agente gemfix | `daemon/` | Rust | Passos 1 a 6 de 8 prontos |
| Scripts | `scripts/`, `bridge/*.sh` | sh | Prontos |

---

## 1. Plugin Multi Chat (OpenIDEA)

Um painel de chat dentro do OpenIDEA que fala com vários modelos de IA.

**Provedores:** Google Gemini (chave grátis ou login Google), Gemini pelo site (sem chave, pela extensão),
Anthropic Claude, OpenAI, OpenRouter, DeepSeek, Groq, Mistral, Ollama/LM Studio e até três endpoints
compatíveis com OpenAI. Você troca de provedor e de modelo a cada mensagem. As chaves ficam no Keychain do macOS.

**Conversa**
- A resposta aparece enquanto chega, e o botão **Parar** interrompe.
- Quando o provedor está sobrecarregado (429/5xx), tenta de novo sozinho depois de 3, 8 e 15 s. No Gemini, se ainda falhar, usa um modelo de reserva.
- O prompt de sistema e o limite de mensagens enviadas como contexto são configuráveis.
- O histórico fica no seu computador. Você pode abrir, renomear, apagar, limpar tudo ou exportar para Markdown.

**Código**
- **Anexar:** manda o arquivo aberto ou só a seleção (até 20 anexos).
- **Copiar:** cada bloco de código tem o botão Copiar.
- **Diff:** abre o diff do IDE (atual × proposto) sem gravar nada.
- **Aplicar:** escolhe sozinho a forma de aplicar: blocos SEARCH/REPLACE, encaixe de uma função pela assinatura ou arquivo inteiro. Mesmo no arquivo inteiro, só as linhas que mudaram são editadas, e o fim de linha é mantido. Mudanças suspeitas pedem confirmação.
- **Criar arquivo:** cria o arquivo dentro do projeto e pergunta antes de substituir um que já existe.

**Modo agente (Gemini pelo site)**
- **O que vai junto com a pergunta:**
  - um mapa do projeto;
  - os anexos e os arquivos citados com `@arquivo`;
  - os arquivos citados num stack trace colado (PHP, Python, JS, Rust, Java...);
  - se nada foi citado, até 5 arquivos escolhidos pelas palavras da pergunta.
- **Limites de contexto:** no máximo 50 mil caracteres por pergunta. Nas mensagens seguintes da conversa vai só o que mudou.
- **O quanto do projeto vai:** você escolhe *Projeto* (com a opção de limitar a uma pasta de trabalho), *Só anexos e @* ou *Sem projeto*.
- **Ações do Gemini:** ele pode pedir `read_file` (até 5 rodadas), `write_file` e `patch_file`. Cada alteração aparece como prévia, com os botões **Diff / Aceitar / Rejeitar / Desfazer**. Também há Aceitar todas e Rejeitar todas.
- **Proteções:**
  - nunca envia nem altera arquivos com segredos (`.env`, chaves, `credentials*`...);
  - recusa caminhos fora do projeto;
  - recusa conteúdo abreviado ou um arquivo cortado pela metade;
  - pede de novo, uma vez, uma ação que o Gemini esqueceu ou cortou.

**Painel:** código colorido (sem biblioteca, tema claro e escuro), diffs com linhas verdes e vermelhas, botões em destaque e rolagem que não puxa quem está lendo (botão *Ir para o fim*). Testado num Chrome de verdade com `node scripts/test-painel.js`.

**Atalhos:** `Ctrl/⌘+Alt+J` abre o painel, `Ctrl/⌘+Alt+V` traz a resposta copiada de um site e `Ctrl/⌘+Alt+N` abre uma conversa nova.

## 2. Ponte com o Gemini no site (relay + extensão)

O plugin usa a sua conversa do gemini.google.com, com a sua conta e o seu plano, sem chave de API.

- **Relay (`relay.js`):**
  - escuta só em `127.0.0.1:47831`;
  - o Chrome liga e desliga o relay junto com a extensão;
  - guarda perguntas e respostas por 30 minutos, também em disco: se o Chrome reiniciar o relay, a resposta em andamento e a fila continuam;
  - se a extensão reiniciar no meio de uma resposta, avisa o plugin na hora ("Pergunte de novo"), em vez de deixá-lo esperando;
  - aceita só o plugin (por um cabeçalho próprio) e a extensão (pela origem `chrome-extension://`).
- **Extensão:**
  - abre ou reaproveita uma aba do Gemini em segundo plano;
  - digita a pergunta, envia e lê a resposta enquanto ela chega;
  - escolhe o modelo da página;
  - não lê cookies nem o tráfego de rede.
- **Fala também com o `gemfix`** (extensão 0.4): cliente WebSocket em `gemfix.js`, com o token e a porta salvos no popup, reconexão sozinha, `ping`/`pong` e `dom_error` em vez de exceção. A primeira pergunta de cada conexão abre uma conversa nova no Gemini.
- **Seletores num arquivo só** (`seletores.js`): é onde se ajusta quando o Gemini muda o HTML.
- **Respostas longas:** se o OpenIDEA descartar o plugin ocioso no meio de uma resposta, o plugin retoma a mesma pergunta quando volta. Uma pergunta nova espera na fila enquanto a anterior termina.

## 3. Agente gemfix (`daemon/`), em construção

O objetivo é corrigir erros do `cargo check` gastando o mínimo de tokens. Toda a análise é local e determinística, e só o
problema mínimo vai à IA. A resposta volta num formato fixo, é aplicada e verificada, num ciclo fechado.

### O que já funciona (passos 1 a 6)

| Módulo | O que faz |
|---|---|
| `diagnose.rs` | Roda `cargo check --message-format=json` (ou clippy) e fica só com os **erros**: arquivo, linha, coluna, código, mensagem, rótulo e até 3 notas `help:`. Remove duplicados, ordena e, quando o erro está dentro de uma macro da std, segue a expansão até a linha do seu código. |
| `slice.rs` | Com `syn`, acha o **item mais interno** que contém a linha do erro (função, método, `impl`, struct, item de um `mod tests`...) e dá um nome a ele (`Contador::inc`, `<Contador as Display>::fmt`). Junta **só as assinaturas, sem corpo**, do que esse item usa, tiradas do crate inteiro, com os nomes citados no erro primeiro e dentro de um limite de linhas. Se o arquivo não compila no parser, usa uma janela de ±20 linhas. |
| `prompt.rs` | Monta o pedido no template fixo. **Erros no mesmo item viram um pedido só.** Nunca reenvia uma assinatura que já foi mandada na conversa, e o follow-up leva só o erro novo e o recorte novo. Estima os tokens (caracteres ÷ 4) e guarda as respostas em cache pelo hash de erro + trecho. |
| `response.rs` | Extrai só os blocos `<<<ARQUIVO caminho=… item=…>>> … <<<FIM>>>` e `<<<PRECISO_DE>>> … <<<FIM>>>` e ignora todo o resto. Aceita cercas de markdown e aspas curvas. Uma resposta cortada é erro, nunca um bloco pela metade. |
| `apply.rs` | Troca **só o item** devolvido. Valida o código com `syn` (o item e o arquivo inteiro) e devolve a indentação, os doc comments e o CRLF que a IA esqueceu. Recusa nomes ambíguos, blocos que se sobrepõem e caminhos inseguros, e gera o diff. No modo CLI grava com **backup** em `target/gemfix-backup/`; no modo IDE só devolve o patch. Tem os modos de aprovação `dry-run`, `confirm` e `auto` (este só em pastas da allowlist). |
| `verify.rs` | Roda o `cargo check` de novo. A alteração **fica** se os erros acabaram, diminuíram ou foram trocados por outros; é **desfeita** se piorou ou não mudou, ou se a própria checagem falhou. No máximo 3 tentativas por erro. |
| `bridge.rs`, `protocol.rs` | **Ponte com a extensão por WebSocket**, só em `127.0.0.1`, com token de sessão (recusa token errado e origens que não sejam `chrome-extension://`). Envia `ask`, espera `answer` com timeout e repete timeout, falha de leitura do DOM e conexão que caiu e voltou; uma mensagem `error` da extensão não é repetida. Vigia a conexão com `ping`/`pong`, descarta respostas tardias e nunca envia um pedido com segredo. |
| `mock.rs` | Extensão simulada (responde, estoura o tempo, falha no DOM, fica muda ou derruba a conexão), usada nos testes e em `cargo run --example ask_mock`. |
| `agent.rs` | **O ciclo fechado**: diagnostica, recorta, pede ao Gemini, valida, aplica e verifica, e repete até acabar os erros ou as tentativas (3 por erro). Uma alteração que não melhora é desfeita, e a nova tentativa leva o motivo da falha. Reenvia o formato completo uma vez se o Gemini fugir dele, usa o cache, respeita dry-run/confirm/auto e para com Ctrl-C sem deixar nada pela metade. |
| `cli.rs`, `repl.rs`, `ui.rs`, `config.rs`, `watch.rs` | **A CLI, no estilo do Claude Code**: `gemfix` abre uma sessão com comandos `/fix`, `/check`, `/undo`, `/mode`, `/status`, e o texto livre vai ao agente com ferramentas (`tools.rs`, `agent_loop.rs`: ler, criar e editar arquivos, rodar comandos, com aprovação); também há `fix`, `watch`, `ask` e `status` diretos, com `--dry-run`, `--yes`, `--max-attempts`, `--max-context-lines`, `-C`. Diff colorido, confirmação `[s]im/[n]ão/[t]odas`, configuração em `~/.config/gemfix/config.json` com token gerado. |
| `api.rs` | **Servidor compatível com a OpenAI** (`/v1/chat/completions` com streaming e `/v1/models`, só em `127.0.0.1`, com token e checagem do `Host`) que leva o Gemini do site ao **opencode** (v2 ou 1.x): `gemfix opencode`, `gemfix serve`, `gemfix opencode-config`. Converte as ferramentas do opencode (`read`, `glob`, `grep`, `edit`, `write`, `shell`) em blocos de código que o Gemini escreve, com uma nova tentativa se o formato vier errado. Só manda ao Gemini o que é novo em cada turno. |
| `safety.rs` | Só executa comandos de uma allowlist (`check`, `clippy`, `test`, `fmt --check`), sem shell, e nunca um comando vindo da IA. Só grava em `.rs` dentro do projeto (sem `..` e sem symlink para fora). Bloqueia arquivos e textos com segredos (chaves AWS, GitHub, Google, `sk-…`, chaves privadas, senhas). |

Exemplo do que o gemfix monta hoje para um projeto com dois erros na mesma função: **um pedido de ~232 tokens**,
com os dois erros, a função e as assinaturas de `Ponto`. Não vai o arquivo inteiro nem o projeto.

```sh
cd daemon
cargo test                         # 101 testes, incluindo o ciclo fechado com cargo e WebSocket de verdade
cargo run --release                # sessão interativa no projeto da pasta atual (ou -C /caminho)
```

### O que falta

| Passo | O quê |
|---|---|
| 7 | Plugin: adaptar **o plugin do OpenIDEA atual** (decidido no lugar de um plugin IntelliJ) com o comando "Corrigir com IA", diff, aprovação, log e configurações |
| 8 | Teste ponta a ponta com um projeto Rust de exemplo que tenha erros reais |

---

## Scripts

| Script | O que faz |
|---|---|
| `scripts/iniciar.sh [projeto] [--sem-plugin] [--sem-chrome]` | **Inicia tudo:** testa e compila o gemfix, atualiza o plugin no OpenIDEA, abre o Chrome e espera a ponte e, se você passar um projeto, abre a sessão interativa do gemfix nele |
| `scripts/setup.sh [--yes] [--bridge]` | Primeira instalação: ferramentas, build e, com `--bridge`, a ponte do Chrome |
| `scripts/build.sh [--bump]` | Testes do plugin, checagem do JS, build do WASM e vínculo ao OpenIDEA |
| `scripts/status.sh` | Diagnóstico só de leitura: versão, permissões, ponte, extensão e logs |
| `scripts/uninstall.sh` | Desvincula o plugin e remove a ponte (não apaga código nem conversas) |
| `node scripts/test-bridge.js` | Testes do relay e dos nomes de modelo, sem o Gemini |
| `bridge/install.sh [--uninstall]` | Registra (ou remove) o relay no Chrome |
| `bridge/autostart.sh on\|off\|status` | Abre o Chrome escondido ao entrar no Mac (opcional) |

## Requisitos

macOS, Rust (com o alvo `wasm32-wasip2` para o plugin), a ferramenta `openidea-plugin`, Node.js para a ponte,
OpenIDEA `^1.22` e Chrome 116+.
