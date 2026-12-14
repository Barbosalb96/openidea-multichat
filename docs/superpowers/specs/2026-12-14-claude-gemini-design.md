# claude-gemini: o Claude Code usando o Gemini do site

## Intenção
Manter a interface e as ferramentas do Claude Code, mas com o Gemini do site (a conta do usuário) no lugar do modelo, sem gastar tokens do Claude e gastando pouco da cota do site.

## Metas
- `gemfix claude [args]` (e o atalho `claude-gemini`) sobe o servidor do gemfix e abre o `claude` apontado para ele (`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`).
- O servidor ganha `POST /v1/messages` (formato Messages da Anthropic: texto, `tool_use`, `tool_result`, streaming SSE) e `POST /v1/messages/count_tokens`, reaproveitando o miolo que já existe (`complete`).
- Opção A, decidida pelo usuário: o prompt de sistema do Claude Code é trocado por um curto (`--system-prompt` do lançador); o gateway ainda corta o `system` recebido em 4.000 caracteres.
- Chamadas de segundo plano (modelo pequeno) respondidas localmente, sem Gemini: `ANTHROPIC_DEFAULT_HAIKU_MODEL`/`ANTHROPIC_SMALL_FAST_MODEL` = `gemfix-local`.

## Não metas
- Não é suportado oficialmente pela Anthropic rotear o Claude Code para modelos que não sejam Claude (a documentação diz isso); o README avisa.
- Sem imagens, sem thinking, sem cache de prompt, sem descoberta de modelos.
- Não mexer no caminho `/v1/chat/completions` (opencode).

## Antimetas
- Gastar tokens do Claude (nada é enviado à Anthropic: `ANTHROPIC_API_KEY` é removida do ambiente do filho).
- Cada tarefa de segundo plano virar uma mensagem no Gemini.
- Enviar segredos ao Gemini (as proteções atuais valem).

## Regras
- Ferramentas: o lançador limita às `Read,Write,Edit,Bash,Glob,Grep`; o servidor as comprime (`tools_prompt`) e converte blocos ```tool em `tool_use`. Quem executa e pede permissão é o Claude Code.
- A busca de `Write` por nome ignora maiúsculas (o Claude Code usa `Write`), para a conversão de heredoc e de bloco com caminho funcionar.
- Variáveis do filho: `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`, `DISABLE_TELEMETRY=1`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CODE_ATTRIBUTION_HEADER=0`, `CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT=1`.
- Cabeçalho `Authorization: Bearer` (já validado); `x-api-key` não é aceito.

## Abordagens consideradas
1. **Endpoint `/v1/messages` no próprio servidor (escolhida):** reaproveita sessão, prompt compacto e proteções.
2. Tradutor externo (LiteLLM, claude-code-router): menos código meu, mas manda o prompt grande ao Gemini e perde o controle da cota.
3. Só slash command/MCP: o Claude continua conduzindo e gastando tokens dele.

## Fica para o construtor
Formato exato dos eventos SSE; resposta local do modelo pequeno (texto curto); o que fazer com `HEAD /api/hello` (404 é tolerado).
