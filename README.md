# Multi Chat para OpenIDEA

Um painel de chat único para vários modelos de IA dentro do [OpenIDEA](https://github.com/l0ng-ai/openidea): Google Gemini, Anthropic Claude, OpenAI, OpenRouter, DeepSeek, Groq, Mistral, Ollama e qualquer endpoint compatível com OpenAI. Você troca de provedor e de modelo a cada mensagem, anexa o arquivo ou a seleção abertos, aplica código na tela e guarda o histórico localmente.

Há também uma **ponte para o Gemini no site** (`gemini.google.com`): o plugin pode usar a sua própria conversa do Gemini, com a sua conta e o seu plano, sem chave de API.

O projeto também traz o **gemfix**, um agente de linha de comando em Rust que lê os erros do `cargo check`, recorta só o código necessário e monta o pedido mínimo para a IA (veja [Agente gemfix](#agente-gemfix-corrigir-erros-do-cargo-check)). Ele funciona como uma sessão de terminal parecida com a do Claude Code (`gemfix`, com comandos `/fix`, `/undo`...). Está em construção: o ciclo completo e a extensão do Chrome já se falam por WebSocket (testado de ponta a ponta com um Gemini simulado); falta o comando no plugin do OpenIDEA e um teste com o Gemini de verdade. Um resumo de tudo o que já funciona está em [VISAO-GERAL.md](VISAO-GERAL.md).

O projeto tem estas partes, cada uma em uma linguagem:

| Parte | Onde está | Linguagem | Para que serve |
|---|---|---|---|
| Plugin | `src/`, `web/`, `plugin.toml`, `settings/` | Rust (compilado para WASM) + HTML/JS | O painel de chat e os provedores dentro do OpenIDEA |
| Relay | `bridge/relay/relay.js` | Node.js | Servidor HTTP local em `127.0.0.1:47831` que faz ponte entre o plugin e o Chrome |
| Extensão | `bridge/extension/` | JavaScript (Chrome MV3) | Digita a pergunta no Gemini, lê a resposta e devolve ao relay |
| Agente gemfix | `daemon/` | Rust | CLI interativa que corrige os erros do `cargo check` com o mínimo de tokens (em construção) |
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

### Código colorido, botões e rolagem

- **Código colorido.** Os blocos de código ganham cores de sintaxe sem biblioteca externa: Rust, JavaScript/TypeScript, JSON, Python, PHP, Java/Kotlin/C/Go, shell, SQL, CSS, HTML/XML, YAML/TOML e diff. A linguagem vem da marcação do bloco, do nome do arquivo ou, se faltar, do próprio código. A paleta acompanha o tema do IDE (claro ou escuro). Diffs, prévias do agente e blocos `SEARCH`/`REPLACE` têm linhas verdes (adicionadas) e vermelhas (removidas) de largura inteira. O texto do bloco não muda: **Copiar**, **Aplicar** e **Criar arquivo** usam exatamente o código original. Respostas com até 3 blocos de até 30 linhas já aparecem abertas; as maiores ficam recolhidas (*Expandir tudo* abre todas).
- **Botões em destaque.** **Aplicar** é azul sólido com ✓; **Diff** e **Copiar** têm contorno e ícone; **Aceitar** é verde, **Rejeitar** vermelho e **Desfazer** âmbar. Todos têm estado de foco, passar o mouse e clique.
- **Rolagem.** Quem está no fim da conversa acompanha a resposta enquanto ela chega. Quem sobe para ler **não é mais puxado de volta**: nem pelo texto que continua chegando, nem por outros redesenhos do painel (propostas, anexos, fim da resposta). Aparece um botão **Ir para o fim** (com o aviso "Resposta chegando" durante o streaming), e descer até o fim volta a acompanhar sozinho.

`node scripts/test-painel.js` abre o painel num Chrome temporário e testa isso de verdade: texto dos blocos intacto, cores nos pixels da tela, botões e a rolagem durante o streaming (`--shots pasta` salva capturas). Sem o Chrome, é pulado.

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
│       ├── protocol.rs          mensagens JSON ask/answer/ping/pong/error
│       ├── bridge.rs            servidor WebSocket para a extensão, com token, timeout e retry
│       ├── mock.rs              extensão simulada para testes
│       ├── agent.rs             o ciclo fechado: diagnostica, pede, aplica e verifica
│       ├── cli.rs / config.rs   linha de comando (clap) e arquivo de configuração
│       ├── repl.rs / ui.rs      sessão interativa e saída colorida no terminal
│       ├── watch.rs             observa os arquivos e corrige a cada alteração
│       └── main.rs              ponto de entrada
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
| Bridge | `bridge.rs`, `protocol.rs`, `mock.rs` | Servidor WebSocket só em `127.0.0.1` com token de sessão. Manda `ask`, espera `answer` com timeout e repete as falhas recuperáveis. Vigia a conexão com `ping`/`pong`. Tem uma extensão simulada para testar sem Chrome |
| Segurança | `safety.rs` | Só executa `cargo check`, `clippy`, `test` e `fmt --check`, sem shell. Só grava em `.rs` dentro do projeto. Bloqueia arquivos e textos com segredos |

| Ciclo e CLI | `agent.rs`, `cli.rs`, `repl.rs`, `watch.rs` | Liga tudo: diagnostica, pede ao Gemini, aplica, verifica e tenta de novo. Sessão interativa, `fix`, `watch`, `ask` e `status` |

**O que ainda não existe:** o comando no plugin do OpenIDEA e um teste com o Gemini de verdade (a extensão e o `gemfix` se falam de verdade nos testes, mas o Gemini do site é simulado, e o HTML dele muda sem aviso). Com `--mock` nada é corrigido: o Gemini de demonstração devolve o trecho sem mudanças.

### Instalar

Precisa só do Rust (`rustup`). Não precisa do OpenIDEA, do Node nem do Chrome para usar o `gemfix`.

```sh
git clone https://github.com/Barbosalb96/openidea-multichat.git
cd openidea-multichat/daemon
cargo build --release        # gera daemon/target/release/gemfix
cargo test                   # 131 testes; alguns rodam o cargo, o WebSocket e o HTTP de verdade
```

Para usar o modo clippy no futuro, instale o componente: `rustup component add clippy`.

### Usar

Entre na pasta do projeto Rust que você quer corrigir e abra a sessão com `gemfix` (veja logo abaixo como instalar o comando):

**Para chamar de qualquer pasta**, instale o binário em `~/.cargo/bin` (que o Rust já põe no seu `PATH`):

```sh
cargo install --path daemon --locked   # a partir da raiz do repositório
cd /qualquer/projeto-rust && gemfix    # abre a sessão no projeto da pasta atual
gemfix -C ~/outro-projeto fix          # ou indique o projeto com -C
```

Depois de atualizar o código, rode o mesmo `cargo install` de novo para trocar o binário. Para remover: `cargo uninstall gemfix`. (Sem instalar, também dá para usar `cargo run --release -- -C /caminho/do/projeto` dentro de `daemon/`.)

Você vê uma sessão parecida com a do Claude Code:

```
gemfix 0.1.0
  ⎿ projeto:   /caminho/do/projeto-rust
  ⎿ modo:      confirm (pergunta antes de aplicar)
  ⎿ extensão:  conectada (ws://127.0.0.1:47832)
› /fix
● Rodando cargo check…
  ⎿ 2 erro(s)
● Corrigindo main (src/main.rs) — tentativa 1/3
  ⎿ E0308 mismatched types src/main.rs:6
  ⎿ enviando ~232 tokens ao Gemini…
  ⎿ resposta recebida (~80 tokens)
  ⎿ alteração proposta:
    -    let d: i32 = p.dist(&Ponto { x: 1.0, y: 2.0 });
    +    let d: f64 = p.dist(&Ponto { x: 1.0, y: 2.0 });
  ? Aplicar em src/main.rs? [s]im / [n]ão / [t]odas:
  ⎿ ✔ todos os erros foram corrigidos
✔ Pronto: 2 erro(s) corrigido(s).
```

**Comandos da sessão** (qualquer outro texto vira uma pergunta ao Gemini):

| Comando | O que faz |
|---|---|
| `/fix [arquivo[:linha]]` | Corrige os erros do projeto, de um arquivo ou só do item que contém a linha |
| `/check` | Lista os erros do `cargo check`, sem enviar nada |
| `/undo` | Desfaz a última alteração que o agente manteve (nunca sobrescreve o que você editou depois) |
| `/mode dry-run\|confirm\|auto` | Mostra ou muda o modo de aprovação |
| `/status` | Conexão com a extensão, modo, projeto e tokens gastos na sessão |
| `/help`, `/quit` | Ajuda e saída (ou Ctrl-D) |

**Sem abrir a sessão**, cada comando também roda direto:

```sh
gemfix fix                    # corrige o projeto todo
gemfix fix src/main.rs:42     # só o item que contém a linha 42
gemfix fix --dry-run          # só mostra o diff, não grava nada
gemfix fix --yes              # aplica sem perguntar (só .rs dentro do projeto)
gemfix watch                  # observa os arquivos e corrige a cada alteração
gemfix ask "o que é um borrow?"   # pergunta avulsa ao Gemini; só a resposta vai para a saída
gemfix status                 # configuração e se a porta está em uso
gemfix token                  # imprime só o token (gemfix token | pbcopy)
gemfix opencode               # abre o opencode (TUI) usando o Gemini do site (veja abaixo)
```

### O agente na sessão (criar arquivos e rodar comandos)

Na sessão (`gemfix`), qualquer texto que não comece com `/` vai ao agente. O Gemini lê o projeto, cria e edita arquivos e roda comandos pelas ferramentas `read`, `glob`, `grep`, `write`, `edit` e `bash`. Ele executa as ferramentas por conta própria: não precisa colar `cat << EOF > arquivo` no terminal. Se o Gemini escrever um heredoc assim mesmo, o gemfix o converte em `write`.

- Ler é livre, só dentro do projeto. `.env`, `.pem`, `.key` e arquivos com credenciais nunca são lidos nem enviados.
- `write` e `edit` mostram o diff e seguem o `/mode`: em `confirm` perguntam sempre; em `auto` gravam sozinhos só nas pastas da allowlist (`src` por padrão); em `dry-run` nada é gravado.
- `bash` sempre pergunta (em `dry-run` nem roda), com tempo limite de 60 s e saída cortada em 8.000 caracteres.
- `/undo` desfaz arquivos criados e editados (uma alteração por vez, da mais recente). **Comandos já executados não são desfeitos.**
- Cada pedido faz no máximo 10 idas e vindas ao Gemini (cada uma conta na cota do Gemini do site); o agente nunca usa o Gemini CLI nem a API.
- `gemfix ask` continua sendo uma pergunta simples, sem ferramentas.
- No `gemfix opencode`, o texto das ferramentas também manda o Gemini chamar `write` em vez de escrever `cat << EOF > arquivo`; se ele escrever o heredoc, o servidor o converte em chamada `write` do opencode, que aplica as permissões dele.
- No `gemfix opencode`, se você citar um caminho na mensagem (`analise ~/projetos/loja`, `veja src/Auth.php`), o servidor o analisa localmente e anexa ao pedido um resumo: árvore de pastas até 2 níveis, manifestos e README, ou o começo do arquivo (no máximo 6.000 caracteres, com aviso de corte). Isso evita várias idas e vindas ao Gemini. Segredos (`.env`, chaves, credenciais) nunca entram.
- Para aplicar mudanças sem copiar e colar, o texto das ferramentas manda usar `edit`/`write`. Se o Gemini responder com um bloco de código marcado com o caminho de um arquivo **novo** (`// src/A.php` na primeira linha, ou `Arquivo: src/A.php` antes do bloco), o servidor converte em `write`. Blocos para arquivos que já existem não são convertidos: um trecho parcial poderia substituir o arquivo inteiro.
- O Gemini do site nem sempre chama as ferramentas do jeito certo; o servidor corrige os desvios mais comuns: chamadas escritas como JSON cru (sem o bloco ```tool) viram chamadas; heredocs (`cat << EOF > arquivo`) viram `write`; e blocos de shell que ele manda **você** rodar ("execute no terminal…") viram uma chamada da ferramenta de shell do cliente, depois das escritas, sempre com a aprovação do opencode/Claude Code. Blocos de shell que só explicam um comando não são executados. Se a resposta tiver chamadas, o texto "não tenho acesso, rode você mesmo" é apagado.
- Se a conversa tiver algo que parece credencial (por exemplo `DB_PASSWORD: '…'` de um arquivo lido antes), só a linha é removida do pedido, com um aviso no lugar; o resto segue (antes, toda mensagem seguinte falhava).

### Claude Code com o Gemini do site (`claude-gemini`)

`gemfix claude` (ou o atalho `claude-gemini`: `cp scripts/claude-gemini ~/.local/bin/`) sobe o servidor e abre o Claude Code apontado para ele, na pasta atual. A interface e as ferramentas são as do Claude Code; o modelo é o Gemini do site, na sua conta, sem chave. Nada é enviado à Anthropic.

```sh
cd ~/meu-projeto && claude-gemini              # sessão interativa
claude-gemini -p "resuma este projeto"          # uma pergunta e sai
```

- Pré-requisitos iguais aos do opencode: extensão do Chrome conectada e uma aba do Gemini logada.
- O prompt de sistema do Claude Code é trocado por um curto (o do gemfix) e as ferramentas ficam em `Read, Write, Edit, Bash, Glob, Grep`; assim o pedido ao Gemini tem cerca de mil tokens, e não dezenas de milhares. Para usar o seu, passe `--system-prompt`/`--system-prompt-file` e/ou `--tools`.
- As tarefas de segundo plano do Claude Code (títulos e classificações) usam um modelo local (`gemfix-local`) que o servidor responde sozinho, sem gastar mensagem do Gemini. A telemetria e as atualizações automáticas ficam desligadas. O `ANTHROPIC_API_KEY` do seu ambiente não é repassado ao filho.
- Quem executa as ferramentas e pede permissão é o Claude Code, como sempre. O servidor só aceita `Authorization: Bearer` com o token do gemfix.
- **Aviso:** a Anthropic não suporta rotear o Claude Code para outros modelos; pode haver arestas. O Claude Code não reconhece o `gemini-web` e assume uma janela de contexto de 1M tokens (não compacta a conversa sozinho), então em conversas longas use `/compact` ou `/clear` e fique de olho na cota do site.
- Cada ida e volta conta na cota do Gemini do site. Se o Gemini disser que "não tem ferramentas", o servidor faz uma única correção automática na mesma conversa (uma mensagem a mais).

Opções: `-C DIR` (projeto), `--max-attempts N` (padrão 3), `--max-context-lines N` (padrão 120), `--port N`, `--mock`. O `gemfix fix` sai com código 0 quando não sobram erros e 1 quando sobram, então serve em scripts.

**Como o ciclo funciona:** roda o `cargo check`, recorta o item de cada erro, agrupa os erros do mesmo item num pedido só e envia ao Gemini. A resposta é validada, aplicada só naquele item e verificada com o `cargo check` de novo. Se os erros não diminuíram, a alteração é desfeita e a próxima tentativa leva só o erro novo e o motivo de a anterior ter falhado. O formato da resposta é enviado uma vez por sessão, e assinaturas já enviadas não se repetem. Se o Gemini pedir mais contexto (`<<<PRECISO_DE>>>`), o agente mostra o pedido e pula aquele item.

**Modos de aprovação:** `confirm` (padrão) mostra o diff e pergunta; `dry-run` só mostra; `auto` aplica sozinho só em arquivos dentro das pastas da lista `auto_allow` (padrão: `src`) e pergunta nos demais. Responder `t` (todas) a uma pergunta vale para o resto da sessão. Ctrl-C durante um `/fix` para entre uma etapa e outra, nunca no meio de gravar e verificar.

### Configuração

Na primeira execução o gemfix cria `~/.config/gemfix/config.json` (permissão 0600; mude o local com `GEMFIX_CONFIG`) com um token de sessão novo. Você pode editar:

```json
{
  "port": 47832,
  "token": "…gerado sozinho…",
  "mode": "confirm",
  "max_attempts": 3,
  "max_context_lines": 120,
  "auto_allow": ["src"],
  "ask_timeout_s": 120,
  "api_timeout_s": 480,
  "clippy": false
}
```

`ask_timeout_s` é o prazo de cada resposta do Gemini no REPL e no `/fix`; `api_timeout_s`, no servidor da API (`gemfix claude`, `gemfix opencode`, `gemfix serve`), onde o pedido leva o prompt de sistema e as ferramentas do cliente e demora bem mais. Nesse servidor um pedido que estoura o prazo não é repetido: quem repete é o cliente.

As opções da linha de comando passam por cima do arquivo. O servidor escuta só em `127.0.0.1` e a extensão precisa apresentar o token (`gemfix status --token`). Só um `gemfix` por porta: um segundo avisa que a porta está em uso. Para ver os avisos internos da conexão, use `GEMFIX_LOG=warn`.

### Usar o Gemini do site no opencode

O `gemfix` também serve o Gemini do site como um provedor compatível com a API da OpenAI (`http://127.0.0.1:47834/v1`, só em `127.0.0.1`, exige o token). Com isso você usa a interface do **opencode** (o app/CLI v2 ou o 1.x) com o seu Gemini, sem chave de API.

```sh
cd /seu/projeto
gemfix opencode              # abre o opencode (prefere o v2) já ligado ao Gemini; nenhum arquivo seu é alterado
gemfix opencode run "me faça um resumo desse projeto"   # sem abrir a TUI
gemfix serve                 # só o servidor, em primeiro plano (mostra cada pedido)
gemfix opencode-config       # imprime a configuração (v2; use --v1 para o 1.x)
```

O `gemfix opencode` procura o opencode v2 (o `opencode-cli` do app Desktop) e, se não achar, o `opencode` do PATH; `GEMFIX_OPENCODE=/caminho` força um. A configuração vai pela variável `OPENCODE_CONFIG_CONTENT`, então o seu `opencode.jsonc` não é tocado. A extensão do Chrome precisa estar conectada (veja acima) e o Chrome aberto, com o Gemini logado.

**Para o app Desktop do opencode** (que não é aberto pelo `gemfix`): rode `gemfix serve` num terminal, cole o resultado de `gemfix opencode-config` no seu `~/.config/opencode/opencode.jsonc` (junte com o que já tiver lá) e escolha o modelo `gemfix/gemini-web`.

**Como as ferramentas funcionam.** O Gemini do site não tem chamada de funções. O `gemfix` descreve as ferramentas do opencode (`read`, `glob`, `grep`, `edit`, `write`, `shell`) ao Gemini num texto curto, e o Gemini as chama escrevendo blocos de código com JSON; o `gemfix` os converte em chamadas, o opencode as executa **com as permissões dele** e o resultado volta como a próxima mensagem. Se o Gemini errar o formato, o `gemfix` pede uma correção na mesma conversa (uma vez) antes de desistir.

- **Permissões:** ler (`read`, `glob`, `grep`) é livre; editar e rodar comandos pedem a sua aprovação no opencode; o resto é negado, e `.env`, `*.pem` e `*.key` nunca são lidos. Qualquer pedido com chave ou senha é recusado antes de chegar ao Gemini.
- **Tokens:** o agente do opencode é enxuto de propósito (o prompt padrão dele tem ~9 mil tokens, e o Gemini se perdia nele). O que o Gemini já recebeu não é reenviado: cada turno manda só o que é novo, na mesma conversa do Gemini; se o histórico mudar, abre uma conversa nova e manda tudo.
- **Limites:** uma pergunta por vez, resposta inteira (sem texto parcial), o Gemini pode errar o formato das ferramentas ou adivinhar arquivos que não existem (o erro volta e ele se corrige), e usar o site do Gemini de forma automática pode contrariar os termos do Google: use com volume humano.
- **Depurar:** `GEMFIX_DUMP=/pasta gemfix serve` grava cada pedido recebido (tem o seu código: apague depois).

### Conectar a extensão do Chrome ao gemfix

A extensão **Multi Chat Bridge 0.4** fala com o `gemfix` por WebSocket (`ws://127.0.0.1:47832`), além de continuar servindo o plugin do OpenIDEA. Uma vez só:

1. Se ainda não instalou a extensão: `bridge/install.sh` e, em `chrome://extensions`, **Carregar sem compactação** na pasta `bridge/extension`. Se já tinha, clique em **recarregar** (↻) na extensão para pegar a versão nova.
2. Abra `https://gemini.google.com` no Chrome, logado na sua conta.
3. Copie o token: `gemfix token | pbcopy`.
4. Clique no ícone da extensão, cole o token no campo **Agente gemfix** e em **Salvar**. A bolinha fica verde (*gemfix conectado*) quando o `gemfix` está aberto.

Depois é só rodar `gemfix` num projeto. A extensão reconecta sozinha (espera de 1 a 10 s entre as tentativas) se o `gemfix` for fechado e aberto de novo, responde ao `ping` e recusa nada além de `127.0.0.1`. A primeira pergunta de cada conexão abre uma conversa nova no Gemini; as seguintes continuam nela. Uma pergunta por vez: o plugin do OpenIDEA e o `gemfix` esperam a vez na mesma aba.

Quando o Gemini muda o HTML e algo para de funcionar (não acha a caixa de mensagem, não detecta o fim da resposta, não troca de modelo), **todos os seletores estão em `bridge/extension/seletores.js`**. O fim da resposta é detectado quando os botões de copiar/curtir aparecem e o texto fica parado por 0,7 s; sem isso, há limites de tempo (3 min para começar, 5 min parado, e o `timeout_s` do pedido).

**Não conecta?** Rode `/status` dentro do `gemfix`: ele diz se nada chegou na porta (porta errada no popup, extensão não recarregada, navegador fechado), se a conexão foi recusada por token errado ou se veio de uma origem não permitida. No popup, o rodapé mostra a versão (deve ser `v0.4.0`) e o campo *Agente gemfix* mostra para onde a extensão está tentando conectar. Para separar defeito do código de defeito do seu navegador, `node scripts/test-chrome-real.js` abre um Chrome temporário (perfil novo), carrega a extensão e faz uma pergunta de verdade ao Gemini pelo `gemfix`; se ele passar e o seu Chrome não conectar, o problema está na configuração do seu navegador.

`node scripts/test-chrome-real.js --opencode` faz o mesmo de ponta a ponta com o opencode no meio (uma pergunta real ao Gemini).

Testes sem Chrome: `node scripts/test-gemfix-ext.js` roda o `gemfix.js` real da extensão contra o binário real do `gemfix` (reconexão, falha de DOM repetida, sem login, timeout, token errado).

### Ver o ciclo funcionando agora

```sh
cd daemon
cargo run --example ask_mock                 # o bridge com a extensão simulada
cargo run --release -- --mock --dry-run -C /caminho/do/projeto fix   # o ciclo completo, com o Gemini de demonstração
cargo test                                   # inclui o ciclo fechado com cargo e WebSocket de verdade
```

### Iniciar tudo de uma vez

```sh
scripts/iniciar.sh                      # testa e compila o gemfix, atualiza o plugin e abre o Chrome com a ponte
scripts/iniciar.sh ~/meu-projeto-rust   # o mesmo e, no fim, abre a sessão interativa do gemfix nesse projeto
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
| `scripts/iniciar.sh [projeto] [--sem-plugin] [--sem-chrome]` | Inicia tudo: compila o gemfix, atualiza o plugin, abre o Chrome e espera a ponte. Com um projeto, abre a sessão do gemfix nele |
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

- O **relay** (`relay.js`) guarda as perguntas e respostas em memória e também em `$TMPDIR/multichat-relay-jobs-47831.json` (só o seu usuário lê), para que um reinício do relay não perca a resposta em andamento nem a fila. Se a extensão reinicia no meio de uma resposta, o relay percebe quando ela pede o próximo job e devolve ao plugin o erro *A resposta foi interrompida... Pergunte de novo.* Cada extensão (cada perfil do navegador) se identifica com um id próprio, e o relay só dá um job como perdido para o dono dele: dois navegadores com a extensão ao mesmo tempo não se atrapalham. Expõe `/ping`, `/ask`, `/result` e `/cancel` para o plugin, e `/hello`, `/job` e `/event` para a extensão. Escuta só em `127.0.0.1`, e o Chrome o inicia e para junto com ele (ao fechar a entrada `stdin`). Os jobs expiram em 30 minutos. O log fica em `$TMPDIR/multichat-relay.log`, com rotação de 256 KB.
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
