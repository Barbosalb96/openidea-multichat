# Multi Chat para OpenIDEA

Um painel de chat único para vários modelos de IA dentro do [OpenIDEA](https://github.com/l0ng-ai/openidea): Google Gemini, Anthropic Claude, OpenAI, OpenRouter, DeepSeek, Groq, Mistral, Ollama e qualquer endpoint compatível com OpenAI. Você troca de provedor e de modelo a cada mensagem, anexa o arquivo ou a seleção abertos, aplica código na tela e guarda o histórico localmente.

Há também uma **ponte para o Gemini no site** (`gemini.google.com`): o plugin pode usar a sua própria conversa do Gemini, com a sua conta e o seu plano, sem chave de API.

O projeto também traz o **gemfix**, um agente de linha de comando em Rust que lê os erros do `cargo check`, recorta só o código necessário e monta o pedido mínimo para a IA (veja [Agente gemfix](#agente-gemfix-corrigir-erros-do-cargo-check)). Ele está em construção: hoje faz o diagnóstico e monta o pedido, e a ligação com o Gemini vem nos próximos passos. Um resumo de tudo o que já funciona está em [VISAO-GERAL.md](VISAO-GERAL.md).

O projeto tem estas partes, cada uma em uma linguagem:

| Parte | Onde está | Linguagem | Para que serve |
|---|---|---|---|
| Plugin | `src/`, `web/`, `plugin.toml`, `settings/` | Rust (compilado para WASM) + HTML/JS | O painel de chat e os provedores dentro do OpenIDEA |
| Relay | `bridge/relay/relay.js` | Node.js | Servidor HTTP local em `127.0.0.1:47831` que faz ponte entre o plugin e o Chrome |
| Extensão | `bridge/extension/` | JavaScript (Chrome MV3) | Digita a pergunta no Gemini, lê a resposta e devolve ao relay |
| Agente gemfix | `daemon/` | Rust | Lê os erros do `cargo check` e monta o pedido mínimo para a IA (em construção) |
| Scripts | `scripts/`, `bridge/*.sh` | sh | Instalação, build, diagnóstico e desinstalação |

## O que o plugin faz

O painel é uma aba no OpenIDEA (lado direito, ou pela barra de ferramentas e pelo botão de status). Abaixo, cada função e como usar.

### Conversar com qualquer provedor

- Escreva a pergunta e envie. A resposta aparece em tempo real, conforme chega.
- **Troque de provedor e de modelo a cada mensagem.** A escolha fica salva como preferência, mas cada resposta guarda qual provedor e modelo a gerou.
- A conversa inteira vai como contexto na próxima pergunta. O limite de mensagens enviadas é configurável (Settings › Multi Chat › *Messages sent as context*), e o limite de conversas guardadas também (*Conversations kept*, 50 por padrão).
- Um **prompt de sistema** é enviado no início de toda conversa, para qualquer provedor (Settings › *System prompt*).
- Se o provedor estiver sobrecarregado (erros 429 ou 5xx), o plugin tenta de novo sozinho: espera 3, 8 e 15 segundos. O botão **Parar** interrompe a resposta a qualquer momento.
- Para o Gemini, se o modelo escolhido continuar sobrecarregado depois das tentativas, ele responde uma vez com um modelo de reserva.
- A lista de modelos é buscada no próprio provedor (botão de atualizar). Você também pode digitar os modelos à mão nas configurações de cada provedor custom.

### Anexar o arquivo ou a seleção

- Clique em **Attach** (ou *Anexar*). O plugin pega o **arquivo aberto** ou, se houver texto selecionado, **só a seleção**.
- Você pode anexar vários arquivos; o plugin guarda até 20 e mostra a lista de anexos antes de enviar.
- Os anexos entram no contexto da pergunta, então você pode pedir, por exemplo, "refatore esta função" ou "explique o erro".
- Anexar não altera nada no arquivo. Só **Aplicar** (ou **Aceitar**, no modo agente) mexe nele, e só quando você aperta o botão.

### Copiar código

- Cada bloco de código da resposta tem o botão **Copiar**. Ele usa a área de transferência do sistema.
- A cópia tenta, em ordem: a área de transferência da página, a seleção de texto e, por último, o próprio OpenIDEA (que pode pedir a permissão `clipboard`). O botão só mostra *Copiado* se uma delas funcionou; se nenhuma funcionou, mostra *Não consegui copiar* e, quando falta permissão, diz qual.

### Ver o diff antes de aplicar

- Em um bloco de código que pode ser aplicado a um arquivo anexado, o botão **Diff** abre o **diff do IDE**: à esquerda, *Atual* (o arquivo como está), e à direita, *Proposto* (como ficaria com a resposta).
- Nada é gravado ao abrir o diff. Você decide depois se aplica.

### Aplicar a resposta no arquivo

Um único botão **Aplicar** decide sozinho como colocar o código, sempre no arquivo anexado:

- Se a resposta traz trechos no formato `<<<<<<< SEARCH` / `=======` / `>>>>>>> REPLACE`, cada trecho é procurado no arquivo atual e trocado pelo novo. Um trecho que aparece mais de uma vez não é aplicado.
- Se o bloco é só um pedaço do arquivo (por exemplo, uma função), ele é colocado onde esse pedaço pertence, localizado pela assinatura da função ou da classe, em vez de substituir o arquivo inteiro por ele.
- Se o bloco é o arquivo (ou a seleção) inteiro, o bloco vale como o novo conteúdo, mas **só as linhas que realmente mudaram são editadas**. As linhas iguais ficam exatamente como estavam, mesmo que o Gemini devolva o arquivo com espaços ou fim de linha diferentes, e o fim de linha do arquivo (LF ou CRLF) é mantido.

O arquivo é **salvo no disco** (o histórico local do OpenIDEA guarda a versão anterior, caso precise voltar). Se o arquivo tiver mudanças suas ainda não salvas, a alteração é feita só no editor, para não apagar o seu trabalho, e o painel avisa para salvar com ⌘S. Quando vêm vários blocos, **Aplicar todos** aplica cada um no arquivo certo, na ordem. Um bloco que o plugin não consegue ligar a um arquivo anexado fica em espera, e você aplica esse um a um.

Antes de aplicar, o plugin confere se o código parece mesmo ser para aquele arquivo. Mudanças suspeitas (por exemplo, um arquivo inteiro colado sobre uma seleção pequena, ou código de outro arquivo) são retidas e pedem confirmação. Se o arquivo mudou desde que você o anexou, a aplicação é recusada, com a orientação de anexar o arquivo de novo.

Para o que é editado pelo plugin valem as permissões `editor.read` e `editor.write`. Nada é aplicado sem o clique no botão.

### Criar arquivo novo

- Em um bloco de código, o botão **Criar arquivo** grava o conteúdo como um arquivo novo dentro do projeto aberto, e o abre no editor.
- Se o arquivo já existe, o plugin **pergunta antes de substituir**. Nunca substitui em silêncio.
- Caminhos fora do projeto (como `../` ou `/etc/...`) são recusados.
- Um bloco que parece um comando de terminal, e não o conteúdo do arquivo, pede confirmação antes de virar arquivo.
- Se você pedir um arquivo na pergunta ("crie um README.md"), o plugin reconhece os arquivos da resposta e pode criá-los sozinho. Isso é **desligado por padrão** (Settings › *Save files the AI creates straight into the project*). Mesmo ligado, nunca substitui um arquivo existente.

### Usar o Gemini pelo site (sem chave)

- Com o provedor **Gemini — site automático (extensão)**, a pergunta é enviada à sua conversa no gemini.google.com, na conta que você já usa. Há também os provedores **Gemini, Claude e ChatGPT — site (sua conta)**, que usam o site do respectivo serviço pelo mesmo mecanismo de área de transferência descrito abaixo.
- Na primeira pergunta o plugin abre o site em segundo plano; nas seguintes, continua a mesma conversa.
- O plugin não lê cookies nem a sua senha. Veja a seção da ponte mais abaixo para a instalação.
- **Modelo do site:** com a extensão, o botão de modelo do cabeçalho (o mesmo dos outros provedores) escolhe o modelo do Gemini. O botão de atualizar (↻) ao lado lê os nomes direto do seletor da página, então a lista é a que o seu Gemini oferece. Até você ler, aparecem só sugestões (Rápido, Raciocínio, Pro). Você também pode digitar um nome que não está na lista. A primeira entrada, *Modelo do site*, mantém o que estiver selecionado na página. Antes de cada pergunta, a extensão abre o seletor e escolhe o modelo, se ele já não for o atual; nomes equivalentes em outro idioma contam como o mesmo (a página em inglês mostra *Fast* onde o plugin mostra *Rápido*). Se a extensão não achar o seletor ou o modelo, a pergunta segue com o modelo da página e o painel avisa o motivo, com as opções que ela viu. Como o Google muda a página sem aviso, essa parte usa vários caminhos para achar o seletor e pode precisar de ajuste quando ele mudar. Depois de atualizar o plugin, **recarregue também a extensão** em `chrome://extensions`: é isso que carrega a versão nova da extensão e reinicia o relay.
- Modo "site" sem extensão: o plugin abre o site, você copia a resposta e aperta **Trazer a resposta copiada** (⌘⌥V). O plugin reconhece a próxima resposta diferente que aparecer na área de transferência.

### Modo agente (Gemini pelo site)

Com o provedor do site, o plugin também envia ao Gemini o **contexto do projeto** e aceita que ele peça arquivos e proponha alterações.

**O que vai junto com cada pergunta:**

- **Mapa do projeto:** uma árvore compacta, de até 4 níveis, sem `.git`, `target`, `node_modules`, `.idea`, `.vscode`, `dist`, `build`, `__pycache__`, `vendor` e `.next`. O que o `.gitignore` já exclui não aparece (o próprio OpenIDEA não lista esses arquivos).
- **Arquivos da pergunta:** o arquivo aberto ou a seleção que você anexou; os arquivos citados com `@caminho/do/arquivo` (ou `@pasta/`, até 20 arquivos); e **os arquivos que um erro colado cita**. O plugin lê o stack trace (PHP, Python, JavaScript, Rust, Java e formatos parecidos), acha cada arquivo do projeto que aparece nele, na ordem do erro, e usa a linha indicada: um arquivo com mais de 300 linhas vai só com 60 linhas antes e depois do ponto do erro, marcado com `lines="a-b"`. Frames de `vendor/` e arquivos que não existem no projeto são ignorados.
- **Palpite por palavras:** só quando nada foi citado (nem `@`, nem trace), o plugin escolhe até 5 arquivos cujo nome combina com as palavras da pergunta.
- **Arquivos com segredos nunca vão:** `.env` e `.env.*` (menos `.example`, `.sample`, `.dist`), chaves (`.pem`, `.key`, `.p12`, `id_rsa`…), `.npmrc`, `.netrc`, `secrets.*`, `credentials*` e `service-account*.json` não entram no contexto, nem por `@`, nem por palavra, nem por trace, e o Gemini não consegue pedi-los com `read_file` nem alterá-los. O painel avisa quando você cita um deles.
- **Orçamento:** no máximo 50 mil caracteres de arquivos por pergunta (`MAX_CONTEXT_CHARS`). O que passa do limite é cortado com o aviso `[... truncado ...]`, começando pelos arquivos de menor prioridade, e os arquivos deixados de fora são listados na mensagem. Arquivos maiores que 200 KB não entram.
- **Primeira mensagem de cada conversa:** as regras do agente e o mapa completo. Nas seguintes, só o mapa (se mudou) e os arquivos novos ou alterados, porque a conversa do Gemini já tem o resto.

Enquanto a resposta é preparada, o painel mostra as etapas: *🔍 Mapeando estrutura do projeto...*, *📂 Buscando e lendo arquivos relevantes: …*, *✅ Contexto pronto: N arquivos selecionados (~X chars). Enviando para o Gemini...*. Quando o Gemini pede um arquivo, aparece *🔍 Gemini solicitou leitura de: caminho...*; quando você aceita uma alteração, aparece *✏️ Alterado e salvo: caminho*.

**Você controla quanto do projeto vai.** Com o provedor do site selecionado, aparece uma barra acima da caixa de mensagem com um seletor de três modos (a escolha fica salva):

- **Projeto** (padrão): tudo o que está descrito acima. Ao lado do seletor há o campo **pasta de trabalho**: com `src/Models`, o mapa mostra só essa pasta, os arquivos escolhidos por trace ou por palavra vêm só dela, e o Gemini só consegue ler e propor alterações dentro dela. Vazio é o projeto todo. Uma pasta inválida (`..`, caminho absoluto, `vendor/`) é recusada com um aviso, e nunca vira "projeto todo".
- **Só anexos e @**: sem mapa, sem escolha automática de arquivos. Vai apenas o que você anexa ou cita com `@arquivo`. O Gemini não consegue pedir outros arquivos (cada `read_file` volta recusado com o motivo), mas pode propor alterações nos que recebeu, que continuam dependendo do seu *Aceitar*.
- **Sem projeto**: só a pergunta e os anexos, como num chat comum. O modo agente fica desligado, e a resposta é mostrada como veio.

Um arquivo citado com `@` vale em qualquer modo e ignora a pasta de trabalho, porque é uma escolha sua. Mudar o modo ou a pasta no meio de uma conversa funciona: o mapa é reenviado se mudou, e arquivos que o Gemini já recebeu não são repetidos.

**O que o Gemini pode pedir, em XML dentro da resposta:**

- `read_file`: ler um arquivo que está no mapa e ainda não foi enviado. O plugin lê, devolve o conteúdo em `<tool_result>` na mesma conversa e o Gemini continua a resposta. São no máximo 5 rodadas por pergunta.
- `write_file`: criar um arquivo novo. Em um arquivo que já existe, só as linhas diferentes viram alteração, e o conteúdo é recusado se vier abreviado (por exemplo, com `// ... resto do código`) ou se tiver menos da metade das linhas de um arquivo de 20 linhas ou mais, porque aplicar isso cortaria o arquivo.
- `patch_file`: trocar um trecho (`<search>`) por outro (`<replace>`). Os marcadores `<<<<<<< SEARCH` / `=======` / `>>>>>>> REPLACE` dos blocos de código do chat também valem aqui, porque o Gemini mistura os dois formatos. É o que o Gemini é instruído a usar em arquivo existente. O trecho é procurado por linhas inteiras, tolerando espaços no fim da linha e indentação diferente (a substituição é reindentada para o arquivo), e depois como texto dentro de uma linha. Precisa aparecer **exatamente uma vez**; se aparecer mais de uma vez ou não aparecer, a proposta é recusada com o motivo.

**O que aparece no chat:** a resposta inteira, sem partes escondidas. Cada `write_file` aparece como o arquivo completo em um bloco de código, cada `patch_file` como as linhas removidas (`-`) e adicionadas (`+`), e cada `read_file` como uma linha *Leitura solicitada*. O texto das rodadas de leitura fica no mesmo chat, antes da continuação. A resposta é pedida para ficar no chat, e não no Canvas do Gemini.

**Como as alterações chegam até você:** o Gemini lê o arquivo (pedindo com `read_file` se ainda não o recebeu), decide sozinho em que ponto cada parte entra e manda um `patch_file` para cada alteração. Você não escolhe onde colocar nada: cada arquivo alterado aparece na resposta como uma **prévia** (*Prévia: caminho*, com as linhas `-` e `+`), e os botões ficam nela, na última resposta:

- **Diff:** abre o diff do IDE (atual × proposto). Nada é gravado.
- **Aceitar:** um clique grava a alteração **e salva o arquivo no disco**. As linhas que não mudaram ficam exatamente como estavam, e o histórico local do OpenIDEA guarda a versão anterior. Se o arquivo tiver mudanças suas não salvas, a alteração é feita só no editor (para não perder o seu trabalho) e o painel pede para salvar com ⌘S. Antes, o plugin confere se o arquivo continua igual ao que foi usado para a proposta; se mudou, recusa e pede para perguntar de novo.
- **Rejeitar:** descarta a alteração, sem gravar nada.
- **Desfazer** (aparece depois de aceitar): devolve o arquivo ao conteúdo de antes, salvo no disco. Só desfaz se o arquivo ainda estiver exatamente como a alteração o deixou, para nunca apagar o que você editou depois (nesse caso, o histórico local do OpenIDEA ainda tem a versão anterior). Um arquivo **novo** não tem Desfazer, porque o OpenIDEA não deixa plugins apagarem arquivos: apague-o no projeto.

Abaixo da resposta, um card só aparece para *Avisos do agente* (ações que não puderam ser propostas, com o motivo) e, quando há mais de um arquivo pendente, para **Aceitar todas** e **Rejeitar todas**. As propostas ficam no armazenamento do plugin, não só na memória: continuam lá se o painel for redesenhado ou recarregado, e também quando o OpenIDEA descarta o plugin ocioso enquanto você lê a prévia ou o diff. Valem até a próxima pergunta naquela conversa.

Vários patches no mesmo arquivo viram **uma única alteração** (cada patch é planejado sobre o resultado do anterior), então aceitar é um passo só e o segundo patch nunca é julgado contra um arquivo que o primeiro já mudou.

**Limites e segurança:**

- Caminhos absolutos, `..`, `~`, caminhos com `\` ou `:` e qualquer coisa dentro de `.git` são recusados, tanto na leitura quanto na escrita. Arquivos em pastas ignoradas (como `node_modules`) não são lidos nem alterados.
- O plugin só lê e grava dentro do projeto aberto (as permissões `project.read`, `project.write` e `editor.read`).
- Uma ação malformada não derruba a resposta: ela não é aplicada, aparece no chat como o Gemini escreveu e o motivo vai para os avisos.
- As propostas sobrevivem a um reinício do plugin, mas são da última resposta daquela conversa: uma pergunta nova as substitui, e trocar de conversa as esconde.
- Vale a ressalva da ponte: o Gemini segue o protocolo por instrução, não por uma API de funções. Ele pode não seguir o formato em algumas respostas; nesses casos a ação é reportada como aviso, não aplicada.
- **Ação esquecida:** se o fim da resposta disser que o Gemini vai ler ou criar um arquivo (por exemplo, "vou ler o composer.json") e não houver nenhuma ação, o plugin pede a ação **uma vez**, na mesma conversa, e mostra *↻ Pedindo a ação de novo...*. Se o modelo continuar só em prosa, a resposta é mostrada como veio, sem repetir o pedido.
- **Ação recusada ou cortada:** uma ação que o plugin não aceita (tipo desconhecido, caminho inválido, patch sem `<search>`/`<replace>`) aparece no chat exatamente como o Gemini escreveu, com o motivo em *Avisos do agente*, e o motivo também vai para o log. Se a resposta terminar no meio de uma ação (sem o `</action>`), o plugin pede a ação completa uma vez. Nomes como `create_file`, `edit_file` e `open_file` são aceitos como `write_file`, `patch_file` e `read_file`, e uma ação aberta com `<action type="write_file">` pode ser fechada com `</write_file>`.
- **Prévia nunca é aplicada como código:** o bloco que mostra uma alteração proposta (*Prévia: caminho*, com as linhas `-` e `+`) não tem Aplicar, Diff nem Criar arquivo e não entra no *Aplicar todos*; a única forma de aplicá-la é o *Aceitar*. Além disso, nenhum caminho de escrita grava um diff (linhas marcadas com `+` e `-`) como conteúdo de um arquivo de código.
- **Forma abreviada:** se o Gemini escrever `<read_file path="..." />`, `<write_file path="...">...</write_file>` ou `<patch_file ...>` sem o `<action type="...">` em volta, o plugin entende como a mesma ação. Um bloco de ações nunca recebe os botões de Aplicar, Diff ou Criar arquivo, mesmo que o texto antes dele cite nomes de arquivos.
- **Diagnóstico:** cada resposta do modo agente registra uma linha no log do OpenIDEA, como `multichat: agent: round=0 actions=1 errors=0 decision=read`. A decisão é `read`, `correct`, `propose` ou `finish`. Com `actions=0` e `decision=finish` numa resposta que prometia um arquivo, o modelo ignorou o formato.
- Enquanto a resposta chega, as ações XML aparecem como *⏳ ação do agente…*; o conteúdo completo aparece quando ela termina.

### Histórico de conversas

- Cada conversa é salva localmente e aparece na lista lateral. Você pode abrir, renomear e apagar uma conversa.
- **Limpar histórico** apaga todas de uma vez.
- **Exportar** gera um arquivo Markdown (`.md`) com o título, cada pergunta, cada resposta com o provedor e o modelo usados.
- **Nova conversa** (⌘⌥N) começa do zero, sem apagar as anteriores.

### Entrar com Google (Gemini)

- Além da chave gratuita do Gemini, você pode entrar com a conta Google. O login é renovado sozinho e pode ser desfeito com *Sair*.

### O que o plugin **não** faz

- Não executa comandos no terminal.
- Não edita arquivos sem você clicar em **Aplicar** (ou ativar a criação automática de arquivos novos).
- No modo agente do Gemini pelo site, as alterações são só **propostas** até você clicar em **Aceitar**.
- Não envia nada a um provedor que você não escolheu.

## Estrutura

```
.
├── Cargo.toml / Cargo.lock      crate Rust do plugin (depende de openidea-plugin)
├── plugin.toml                  manifesto do plugin: id, versão, permissões, views, comandos, atalhos, segredos
├── src/
│   ├── lib.rs                   lógica do plugin: conversas, histórico, ações do IDE, ponte e modo agente
│   ├── providers.rs             adaptadores de cada provedor de IA, patches e diff mínimo
│   ├── context.rs               contexto do projeto: mapa, @menções, stack trace, orçamento, segredos
│   └── agent.rs                 modo agente: ações XML, validação, planejamento e aplicação das alterações
├── web/index.html               interface do painel (HTML, CSS e JS em um arquivo)
├── settings/general.json        páginas de configuração mostradas no OpenIDEA
├── icon.svg / icon-dark.svg     ícones (tema claro e escuro)
├── VISAO-GERAL.md               resumo de tudo o que o projeto já faz e do que falta
├── daemon/                      agente gemfix (crate Rust independente, com Cargo.toml próprio)
│   └── src/
│       ├── diagnose.rs          roda o cargo check e extrai só os erros
│       ├── slice.rs             recorta o item do erro e as assinaturas de que ele depende
│       ├── prompt.rs            monta o pedido, agrupa erros, estima tokens, cache
│       ├── response.rs          lê só os blocos <<<ARQUIVO>>> da resposta
│       ├── apply.rs             troca só o item, gera o diff, faz backup e desfaz
│       ├── verify.rs            roda o check de novo e decide se a alteração fica
│       ├── safety.rs            allowlist de comandos, escrita só na raiz, filtro de segredos
│       └── main.rs              comando provisório: mostra os pedidos
├── scripts/                     build, instalação, diagnóstico e desinstalação do plugin
│   ├── iniciar.sh               inicia tudo: gemfix, plugin no OpenIDEA e Chrome com a ponte
│   └── test-bridge.js           testes da ponte sem o Gemini (relay e nomes de modelo)
└── bridge/                      ponte com o Gemini no site
    ├── README.md                detalhes da ponte (em inglês)
    ├── install.sh               registra o relay como "native messaging host" do Chrome
    ├── autostart.sh             opcional: abre o Chrome escondido no login do Mac
    ├── relay/relay.js           relay HTTP em Node.js (sem dependências externas)
    └── extension/               extensão do Chrome "Multi Chat Bridge"
        ├── manifest.json        MV3, permissões e URLs permitidas
        ├── background.js        service worker: fila de perguntas e comunicação com o relay
        ├── content.js           roda em gemini.google.com: escreve, envia, lê a resposta e usa o seletor de modelo
        ├── modelo.js            regras puras de nome de modelo (testadas em scripts/test-bridge.js)
        ├── popup.html / .js     janela da extensão (estado da ponte)
        └── .id                  ID público da extensão
```

Não vão para o repositório (estão no `.gitignore`): `target/` (build do Rust, inclusive o de `daemon/`), `dist/` (o `plugin.wasm` gerado), `bridge/relay/host.sh` (gerado pelo `install.sh`, tem caminho local) e `bridge/extension/.key.b64` (chave privada local da extensão, que não é usada ao carregar a pasta sem compactar).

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

## Agente gemfix: corrigir erros do `cargo check`

O `gemfix` (pasta `daemon/`) é um programa de linha de comando em Rust. A ideia é gastar o mínimo de tokens da IA: toda a análise do código é local e determinística, e só o problema mínimo vai ao Gemini. A resposta volta num formato fixo, é aplicada só no item que mudou e é verificada rodando o `cargo check` de novo.

### Estado atual

Ele está sendo construído por etapas. O que já funciona e tem testes:

| Etapa | Módulo | O que faz |
|---|---|---|
| Diagnóstico | `diagnose.rs` | Roda `cargo check --message-format=json` e fica só com os erros (arquivo, linha, coluna, código, mensagem), sem duplicatas |
| Recorte | `slice.rs` | Acha a função, o método ou o `impl` que contém o erro e junta só as assinaturas, sem corpo, do que ele usa. Se o arquivo não compila no parser, usa ±20 linhas |
| Pedido | `prompt.rs` | Monta o pedido no template fixo, junta erros do mesmo item, nunca reenvia contexto já enviado e estima os tokens (caracteres ÷ 4) |
| Resposta | `response.rs` | Extrai só os blocos `<<<ARQUIVO caminho="..." item="...">>> ... <<<FIM>>>` e ignora o resto |
| Aplicação | `apply.rs` | Troca só o item devolvido, valida o código com `syn`, gera o diff e, no modo CLI, grava com backup em `target/gemfix-backup/` |
| Verificação | `verify.rs` | Roda o check de novo: a alteração fica se os erros diminuíram e é desfeita se piorou ou não mudou (até 3 tentativas por erro) |
| Segurança | `safety.rs` | Só executa `cargo check`, `clippy`, `test` e `fmt --check`, sem shell. Só grava em `.rs` dentro do projeto. Bloqueia arquivos e textos com segredos |

**O que ainda não existe:** a conversa com o Gemini (bridge por WebSocket), o ciclo fechado e a CLI completa (`fix`, `watch`, `ask`, `status`), os ajustes da extensão e o comando no plugin. Por isso, hoje o `gemfix` **só mostra o pedido que iria ao Gemini**: não envia nada e não altera nenhum arquivo. O `apply` e o `verify` existem como biblioteca, ainda não ligados ao comando.

### Instalar

Precisa só do Rust (`rustup`). Não precisa do OpenIDEA, do Node nem do Chrome para usar o `gemfix`.

```sh
git clone https://github.com/Barbosalb96/openidea-multichat.git
cd openidea-multichat/daemon
cargo build --release        # gera daemon/target/release/gemfix
cargo test                   # 63 testes; alguns rodam o cargo de verdade num projeto temporário
```

Para usar o modo clippy no futuro, instale o componente: `rustup component add clippy`.

### Usar

```sh
# dentro de daemon/
cargo run --release -- /caminho/do/projeto-rust

# ou, se compilou: daemon/target/release/gemfix /caminho/do/projeto-rust
# sem argumento, usa a pasta atual
```

Saída de exemplo, num projeto com dois erros na mesma função:

```
2 erro(s) em 1 pedido(s)
### pedido 1 (~232 tokens)
Você corrige código Rust. Responda SOMENTE no formato indicado.

ERROS (cargo check):
E0308 mismatched types: expected `i32`, found `f64`
em src/main.rs:6:18
...
TRECHO (linhas 4-8 de src/main.rs):
fn main() { ... }

CONTEXTO (somente assinaturas):
pub struct Ponto { pub x: f64, pub y: f64 }
impl Ponto { ... }
```

Você pode colar esse pedido no Gemini e conferir a resposta no formato `<<<ARQUIVO ...>>>`. Esse passo manual é o que o bridge vai automatizar.

### Iniciar tudo de uma vez

```sh
scripts/iniciar.sh                      # testa e compila o gemfix, atualiza o plugin e abre o Chrome com a ponte
scripts/iniciar.sh ~/meu-projeto-rust   # o mesmo e, no fim, mostra os pedidos do gemfix para esse projeto
scripts/iniciar.sh --sem-plugin         # não recompila nem revincula o plugin
scripts/iniciar.sh --sem-chrome         # não abre o Chrome nem espera a ponte
```

O script pode ser rodado várias vezes: o que já está de pé é só conferido. As partes do plugin e do Chrome exigem a instalação descrita acima (`scripts/setup.sh --bridge`).

### Segurança do agente

- Só executa comandos de uma lista fixa, com argumentos separados e sem shell. Nunca executa algo que venha da resposta da IA.
- Só grava arquivos `.rs` dentro da raiz do projeto: caminhos com `..`, caminhos absolutos e symlinks que apontam para fora são recusados.
- Arquivos como `.env`, chaves e `credentials*` nunca são lidos para a IA nem alterados, e trechos com chaves de API ou senhas em texto são bloqueados.
- Antes de gravar, guarda uma cópia em `target/gemfix-backup/`. Se a alteração não melhora o `cargo check`, ela é desfeita. Um arquivo que você editou depois da alteração nunca é sobrescrito no desfazer.
- Modos de aprovação: `dry-run` só mostra o diff, `confirm` pergunta e `auto` só aplica em pastas da lista permitida.

## Scripts

| Script | O que faz |
|---|---|
| `scripts/iniciar.sh [projeto] [--sem-plugin] [--sem-chrome]` | Inicia tudo: compila o gemfix, atualiza o plugin, abre o Chrome e espera a ponte. Com um projeto, mostra os pedidos do gemfix |
| `scripts/setup.sh [--yes] [--bridge]` | Primeira instalação: ferramentas, build e, com `--bridge`, a ponte do Chrome |
| `scripts/build.sh [--bump]` | Testes (`cargo test --lib`), checagem de sintaxe do JS (`node --check`), build do WASM, validação e vínculo ao OpenIDEA. `--bump` sobe a versão de correção (0.3.12 → 0.3.13) |
| `node scripts/test-bridge.js` | Testes da ponte sem o Gemini: regras de nome de modelo e o protocolo do relay (um script faz o papel do plugin e da extensão). O `build.sh` roda junto |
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

- O **relay** (`relay.js`) guarda as perguntas e respostas em memória e também em `$TMPDIR/multichat-relay-jobs-47831.json` (só o seu usuário lê), para que um reinício do relay não perca a resposta em andamento nem a fila. Se a extensão reinicia no meio de uma resposta, o relay percebe quando ela pede o próximo job e devolve ao plugin o erro *A resposta foi interrompida... Pergunte de novo.* Expõe `/ping`, `/ask`, `/result` e `/cancel` para o plugin, e `/hello`, `/job` e `/event` para a extensão. Escuta só em `127.0.0.1`, e o Chrome o inicia e para junto com ele (ao fechar a entrada `stdin`). Os jobs expiram em 30 minutos. O log fica em `$TMPDIR/multichat-relay.log`, com rotação de 256 KB.
- A **extensão** tem um service worker (`background.js`) que pega a próxima pergunta do relay, abre ou reaproveita uma aba do Gemini em segundo plano, e um content script (`content.js`) que escreve a pergunta, clica em enviar e lê a resposta conforme ela chega. Ela não lê cookies nem tráfego de rede.
- A primeira pergunta abre uma conversa no Gemini; as seguintes continuam a mesma conversa.
- **Resposta demorada:** a pergunta em andamento fica guardada no armazenamento do plugin. Se o Gemini demorar e, nesse meio-tempo, o OpenIDEA descartar o plugin ocioso (por exemplo, com o painel escondido), o plugin retoma a mesma pergunta quando volta, e a resposta chega normalmente; o relay guarda cada resposta por 30 minutos. Uma pergunta enviada enquanto a extensão ainda termina a anterior espera na fila (*Aguardando o Gemini terminar a resposta anterior...*) em vez de falhar; ela só desiste se a extensão sumir ou depois de 10 minutos. A extensão aceita até 3 minutos para o Gemini começar, 5 minutos pensando sem escrever e 20 minutos no total, e avisa a ponte a cada 15 segundos que continua viva.

**Limites:**

- Depende da página do Gemini. Se o Google mudar a interface, os seletores em `content.js` (`SELETORES_EDITOR`, `acharBotaoEnviar`, `respostaEmMarkdown` e, para o modelo, `acharSeletorModelo`) podem precisar de ajuste. Quando a extensão não acha o seletor de modelo, ela devolve um diagnóstico dos botões da região da caixa de mensagem, que o plugin grava no log do OpenIDEA.
- O Chrome precisa estar aberto, com a extensão ativa e uma aba do Gemini disponível.
- Automatizar o site do Gemini pode contrariar os termos de uso do Google. Use com volume humano; para volume, use a API do Gemini.

**Início automático (opcional):** `bridge/autostart.sh on` faz o Chrome abrir escondido no login. Ao fechar o Chrome com ⌘Q, ele só volta no próximo login. `off` remove.

## Segurança e privacidade

- **Chaves de API** ficam no Keychain do macOS (`contributes.secrets` em `plugin.toml`). O código do plugin as envia só ao provedor escolhido.
- **Permissões** são declaradas em `plugin.toml` e concedidas pelo OpenIDEA. Além do armazenamento e do segredo, o plugin pede acesso de rede aos provedores listados, ao `127.0.0.1` e aos endpoints custom; leitura e escrita no editor e no projeto só quando você aperta *Aplicar*, *Aceitar*, *Desfazer*, *Criar arquivo* ou anexa algo (no modo agente, o plugin também lê os arquivos que entram no contexto ou que o Gemini pede). `scripts/status.sh` mostra o que já foi concedido.
- **Conversas** ficam só no seu computador (armazenamento do plugin).
- **Relay**: a extensão é reconhecida pela origem `chrome-extension://…` (listada em `allowed_origins` do manifesto nativo), e o plugin precisa mandar o cabeçalho `X-Multichat-Client: plugin`. Uma página web não consegue chamar nenhum dos dois, porque o navegador recusa o preflight e não consegue forjar a origem. Qualquer processo rodando como o seu usuário ainda consegue alcançar o relay.

## Testes e checagens

```sh
cargo test --lib              # testes do plugin (providers, context, agent e o fluxo com o host simulado do SDK)
(cd daemon && cargo test)     # testes do agente gemfix
node scripts/test-bridge.js   # regras de modelo e protocolo do relay
node --check bridge/relay/relay.js bridge/extension/*.js
```

`scripts/build.sh` roda tudo isso antes de gerar o `plugin.wasm`.

## Licença

MIT, conforme `plugin.toml`.
