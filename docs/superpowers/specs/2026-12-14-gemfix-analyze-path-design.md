# gemfix opencode: analisar o caminho citado e editar sem copiar e colar

## Intenção
Quem usa o `gemfix opencode` cita um caminho na mensagem ("analise ~/projetos/loja") e quer que o Gemini já receba o que há ali, e que as mudanças sejam aplicadas direto nos arquivos, sem copiar e colar. Gastar o mínimo da cota do Gemini do site (cada ida e volta conta).

## Metas
- O servidor (`api.rs`) acha caminhos existentes na última mensagem do usuário e anexa ao pedido um resumo local: árvore de pastas até 2 níveis, manifestos e README (pasta) ou o começo do conteúdo (arquivo). Teto de 6.000 caracteres no total, com aviso de corte.
- O texto das ferramentas manda aplicar mudanças com `edit`/`write` e nunca pedir copiar e colar.
- Rede de segurança: um bloco de código com o caminho de um arquivo **novo** (comentário na 1ª linha, ou linha `arquivo: caminho` antes) vira chamada `write`.

## Não metas
- Não gravar nada no servidor: quem grava é o opencode, com as permissões dele.
- Não converter blocos de código em arquivos que já existem (um trecho parcial poderia substituir o arquivo inteiro); nesses casos vale a regra do prompt.
- Não mudar `gemfix` puro nem `/fix`.

## Antimetas
- Enviar `.env`, chaves ou conteúdo com credenciais ao Gemini.
- Anexar mais do que o teto, ou repetir o resumo em toda mensagem.

## Regras
- Só caminhos que existem; no máximo 3 por mensagem; fora do projeto só se o usuário os digitou, só leitura.
- Arquivo secreto (`is_secret_path`) ou conteúdo com `find_secret`: omitido, com aviso.
- O resumo vai só na mensagem nova do usuário (não nas já enviadas).

## Abordagens consideradas
1. **Resumo local anexado no servidor (escolhida):** zero idas e voltas extras.
2. Só instruir o Gemini a explorar com `read`/`glob`: simples, mas 5 a 10 mensagens por pedido.
3. Comando `gemfix analisar`: não resolve o fluxo dentro do opencode.

## Fica para o construtor
Formato exato do resumo e da árvore; a raiz do projeto é a pasta onde o `gemfix opencode` abriu.
