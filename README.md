# Multi Chat para OpenIDEA

Um painel de chat único para vários modelos de IA dentro do [OpenIDEA](https://github.com/l0ng-ai/openidea): Google Gemini, Anthropic Claude, OpenAI, OpenRouter, DeepSeek, Groq, Mistral, Ollama e qualquer endpoint compatível com OpenAI. Você troca de provedor e de modelo a cada mensagem, anexa o arquivo ou a seleção abertos, aplica código na tela e guarda o histórico localmente.

Há também uma **ponte para o Gemini no site** (`gemini.google.com`): o plugin pode usar a sua própria conversa do Gemini, com a sua conta e o seu plano, sem chave de API.

O projeto tem três partes, cada uma em uma linguagem:

| Parte | Onde está | Linguagem | Para que serve |
|---|---|---|---|
| Plugin | `src/`, `web/`, `plugin.toml`, `settings/` | Rust (compilado para WASM) + HTML/JS | O painel de chat e os provedores dentro do OpenIDEA |
| Relay | `bridge/relay/relay.js` | Node.js | Servidor HTTP local em `127.0.0.1:47831` que faz ponte entre o plugin e o Chrome |
| Extensão | `bridge/extension/` | JavaScript (Chrome MV3) | Digita a pergunta no Gemini, lê a resposta e devolve ao relay |
| Scripts | `scripts/`, `bridge/*.sh` | sh | Instalação, build, diagnóstico e desinstalação |

## Estrutura

```
.
├── Cargo.toml / Cargo.lock      crate Rust do plugin (depende de openidea-plugin)
├── plugin.toml                  manifesto do plugin: id, versão, permissões, views, comandos, atalhos, segredos
├── src/
│   ├── lib.rs                   lógica do plugin: conversas, histórico, ações do IDE
│   └── providers.rs             adaptadores de cada provedor de IA (+ 37 testes unitários)
├── web/index.html               interface do painel (HTML, CSS e JS em um arquivo)
├── settings/general.json        páginas de configuração mostradas no OpenIDEA
├── icon.svg / icon-dark.svg     ícones (tema claro e escuro)
├── scripts/                     build, instalação, diagnóstico e desinstalação do plugin
└── bridge/                      ponte com o Gemini no site
    ├── README.md                detalhes da ponte (em inglês)
    ├── install.sh               registra o relay como "native messaging host" do Chrome
    ├── autostart.sh             opcional: abre o Chrome escondido no login do Mac
    ├── relay/relay.js           relay HTTP em Node.js (sem dependências externas)
    └── extension/               extensão do Chrome "Multi Chat Bridge"
        ├── manifest.json        MV3, permissões e URLs permitidas
        ├── background.js        service worker: fila de perguntas e comunicação com o relay
        ├── content.js           roda em gemini.google.com: escreve, envia e lê a resposta
        ├── popup.html / .js     janela da extensão (estado da ponte)
        └── .id                  ID público da extensão
```

Não vão para o repositório (estão no `.gitignore`): `target/` (build do Rust), `dist/` (o `plugin.wasm` gerado), `bridge/relay/host.sh` (gerado pelo `install.sh`, tem caminho local) e `bridge/extension/.key.b64` (chave privada local da extensão, que não é usada ao carregar a pasta sem compactar).

## Requisitos

- **macOS.** Os scripts usam `~/Library/...` e `launchctl`.
- **Rust** via [rustup](https://rustup.rs), com o alvo `wasm32-wasip2`.
- **openidea-plugin**, a ferramenta de linha de comando do OpenIDEA. A versão é a tag indicada em `Cargo.toml` (hoje `v0.1.59`). Leva de 10 a 20 minutos para compilar.
- **Node.js** (ex.: `brew install node`). Só é necessário para a ponte do Chrome e para a checagem de sintaxe do JavaScript. Não há `npm install`: o relay usa apenas módulos embutidos do Node.
- **OpenIDEA** versão `^1.22` ou mais nova (`engines.openidea` em `plugin.toml`).
- **Google Chrome 116+** para a ponte com o Gemini.

## Instalação rápida

```sh
git clone https://github.com/Barbosalb96/openidea-multichat.git
cd openidea-multichat
scripts/setup.sh              # confere o que falta e pergunta antes de instalar
scripts/setup.sh --bridge     # o mesmo, incluindo a ponte e a extensão do Chrome
```

`setup.sh` aceita `--yes` para não perguntar. Ele instala o Rust, o alvo WASM e o `openidea-plugin` se faltarem, e depois roda o `build.sh`.

Depois, no OpenIDEA, abra **Settings › Plugins › Multi Chat › Reload from disk** (ou `⌘⇧A` › *Reload Plugins*). Para usar a chave de API de um provedor, abra **Multi Chat: Settings and API Keys**. As chaves ficam no Keychain do macOS; o plugin nunca as lê de volta.

Atalhos do plugin: `Ctrl/⌘+Alt+J` abre o painel, `Ctrl/⌘+Alt+V` traz a resposta copiada de um site, `Ctrl/⌘+Alt+N` inicia uma conversa nova.

## Scripts

| Script | O que faz |
|---|---|
| `scripts/setup.sh [--yes] [--bridge]` | Primeira instalação: ferramentas, build e, com `--bridge`, a ponte do Chrome |
| `scripts/build.sh [--bump]` | Testes (`cargo test --lib`), checagem de sintaxe do JS (`node --check`), build do WASM, validação e vínculo ao OpenIDEA. `--bump` sobe a versão de correção (0.3.12 → 0.3.13) |
| `scripts/status.sh` | Diagnóstico somente leitura: versão, vínculo, permissões concedidas, ponte, extensão e logs |
| `scripts/uninstall.sh` | Desvincula o plugin, remove a ponte do Chrome e desliga o início automático. Não apaga código nem conversas |
| `bridge/install.sh [--uninstall]` | Registra (ou remove) o relay como host de mensagens nativas do Chrome |
| `bridge/autostart.sh on\|off\|status` | Opcional: abre o Chrome escondido ao entrar no Mac (LaunchAgent em `~/Library/LaunchAgents`) |

O ciclo do dia a dia é: editar, rodar `scripts/build.sh`, recarregar o plugin no OpenIDEA. Como o plugin é versionado, o IDE pede para revisar a permissão quando você usa `--bump`.

## Provedores

| Provedor | Como conectar |
|---|---|
| Google Gemini | Chave gratuita em aistudio.google.com, ou login com a conta Google |
| Gemini — site automático (extensão) | A ponte abaixo; usa a conta e o plano do gemini.google.com, sem chave |
| Anthropic Claude | Chave em console.anthropic.com (é separada da assinatura Claude.ai) |
| OpenAI | Chave em platform.openai.com (separada do ChatGPT) |
| OpenRouter | Uma chave para muitos modelos |
| DeepSeek, Groq, Mistral | Chave em cada console |
| Ollama / LM Studio | Servidor local em `127.0.0.1`, sem chave |
| Custom 1, 2, 3 | Qualquer endpoint compatível com OpenAI; a URL fica em Settings › Multi Chat |

## A ponte com o Gemini no site

```
OpenIDEA (plugin) ──HTTP──▶ relay local ◀──HTTP── extensão do Chrome ──digita/lê──▶ gemini.google.com
                          127.0.0.1:47831
```

1. Rode `bridge/install.sh` (ou `scripts/setup.sh --bridge`). Ele grava `relay/host.sh` com o caminho absoluto do Node e o manifesto `com.multichat.relay.json` em `~/Library/Application Support/Google/Chrome/NativeMessagingHosts/`.
2. Em `chrome://extensions`, ligue o **Modo do desenvolvedor**, clique em **Carregar sem compactação** e escolha a pasta `bridge/extension`.
3. Abra `https://gemini.google.com` no Chrome, entre na sua conta e deixe o Chrome aberto.
4. No OpenIDEA, escolha **Gemini — site automático (extensão)**.

Para conferir: `curl -H 'X-Multichat-Client: plugin' http://127.0.0.1:47831/ping` responde `"extension": true` quando o Chrome e a extensão estão ativos. Ou rode `scripts/status.sh`.

**Como funciona por dentro:**

- O **relay** (`relay.js`) guarda as perguntas e respostas em memória. Expõe `/ping`, `/ask`, `/result` e `/cancel` para o plugin, e `/hello`, `/job` e `/event` para a extensão. Escuta só em `127.0.0.1`, e o Chrome o inicia e para junto com ele (ao fechar a entrada `stdin`). Os jobs expiram em 30 minutos. O log fica em `$TMPDIR/multichat-relay.log`, com rotação de 256 KB.
- A **extensão** tem um service worker (`background.js`) que pega a próxima pergunta do relay, abre ou reaproveita uma aba do Gemini em segundo plano, e um content script (`content.js`) que escreve a pergunta, clica em enviar e lê a resposta conforme ela chega. Ela não lê cookies nem tráfego de rede.
- A primeira pergunta abre uma conversa no Gemini; as seguintes continuam a mesma conversa.

**Limites:**

- Depende da página do Gemini. Se o Google mudar a interface, os seletores em `content.js` (`EDITOR_SELECTORS`, `findSendButton`, `answerOf`) podem precisar de ajuste.
- O Chrome precisa estar aberto, com a extensão ativa e uma aba do Gemini disponível.
- Automatizar o site do Gemini pode contrariar os termos de uso do Google. Use com volume humano; para volume, use a API do Gemini.

**Início automático (opcional):** `bridge/autostart.sh on` faz o Chrome abrir escondido no login. Ao fechar o Chrome com ⌘Q, ele só volta no próximo login. `off` remove.

## Segurança e privacidade

- **Chaves de API** ficam no Keychain do macOS (`contributes.secrets` em `plugin.toml`). O código do plugin as envia só ao provedor escolhido.
- **Permissões** são declaradas em `plugin.toml` e concedidas pelo OpenIDEA. Além do armazenamento e do segredo, o plugin pede acesso de rede aos provedores listados, ao `127.0.0.1` e aos endpoints custom; leitura e escrita no editor e no projeto só quando você aperta *Apply*, *Create file* ou anexa algo. `scripts/status.sh` mostra o que já foi concedido.
- **Conversas** ficam só no seu computador (armazenamento do plugin).
- **Relay**: a extensão é reconhecida pela origem `chrome-extension://…` (listada em `allowed_origins` do manifesto nativo), e o plugin precisa mandar o cabeçalho `X-Multichat-Client: plugin`. Uma página web não consegue chamar nenhum dos dois, porque o navegador recusa o preflight e não consegue forjar a origem. Qualquer processo rodando como o seu usuário ainda consegue alcançar o relay.

## Testes e checagens

```sh
cargo test --lib        # 37 testes unitários em src/providers.rs
node --check bridge/relay/relay.js bridge/extension/*.js
```

`scripts/build.sh` roda tudo isso antes de gerar o `plugin.wasm`.

## Licença

MIT, conforme `plugin.toml`.
