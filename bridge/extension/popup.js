// Multi Chat Bridge: popup.
//
// Mostra o que a extensão está fazendo agora (fase, erro e dica), o histórico das últimas 15 perguntas e respostas, e a
// opção de baixar cada resposta como .md. Tudo vem de chrome.storage.local, que o script de fundo atualiza; o popup só
// reage às mudanças. Todo texto vindo do histórico entra no DOM como texto, nunca como HTML.

const $ = (id) => document.getElementById(id);

// O que cada fase significa para quem está olhando.
const FASES = {
  abrindo: { titulo: 'Abrindo o Gemini…', detalhe: 'Procurando a aba do Gemini ou abrindo uma nova.', ativa: true },
  digitando: { titulo: 'Digitando a pergunta…', detalhe: 'Colocando o texto na caixa de mensagem do Gemini.', ativa: true },
  enviando: { titulo: 'Enviando…', detalhe: 'Apertando o botão de enviar.', ativa: true },
  aguardando: { titulo: 'Aguardando o Gemini…', detalhe: 'Esperando as primeiras palavras da resposta.', ativa: true },
  escrevendo: { titulo: 'O Gemini está escrevendo…', detalhe: 'A resposta está chegando ao OpenIDEA.', ativa: true },
  concluido: { titulo: 'Resposta recebida', detalhe: 'Pronto. A resposta já está no OpenIDEA.', ativa: false },
  erro: { titulo: 'Algo deu errado', detalhe: '', ativa: false },
};

const formatarHora = (ts) => new Date(ts).toLocaleString('pt-BR', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit' });
const formatarDuracao = (ms) => (ms < 1000 ? `${ms} ms` : `${(ms / 1000).toFixed(1)} s`);

function pintarStatus(status = {}) {
  const fase = FASES[status.fase];
  $('estado').textContent = fase ? fase.titulo : 'Parado';
  $('estado').classList.toggle('erro', status.fase === 'erro');
  $('barra').classList.toggle('ativa', !!(fase && fase.ativa));
  let detalhe = fase ? fase.detalhe : 'Esperando uma pergunta do OpenIDEA.';
  if (status.fase === 'concluido' && status.duracaoMs) detalhe += ` (${formatarDuracao(status.duracaoMs)})`;
  $('detalhe').textContent = detalhe;

  const aviso = $('aviso');
  if (status.fase === 'erro' && status.mensagem) {
    aviso.textContent = status.mensagem;
    if (status.dica && status.dica !== status.mensagem) {
      const dica = document.createElement('small');
      dica.textContent = status.dica;
      aviso.appendChild(dica);
    }
    aviso.classList.add('show');
  } else {
    aviso.classList.remove('show');
  }

  const ponte = status.ponte;
  $('dotPonte').className = 'dot ' + (ponte === true ? 'ok' : ponte === false ? 'bad' : '');
  $('txtPonte').textContent = ponte === true ? 'ponte ligada' : ponte === false ? 'ponte desligada' : 'ponte';
  $('avisoDownload').textContent = status.avisoDownload || '';
}

async function pintarGemini() {
  const abas = await chrome.tabs.query({ url: 'https://gemini.google.com/*' });
  $('dotGemini').className = 'dot ' + (abas.length ? 'ok' : 'wait');
  $('txtGemini').textContent = abas.length ? 'Gemini aberto' : 'sem aba do Gemini';
}

function pintarHistorico(historico = []) {
  const lista = $('historico');
  lista.textContent = '';
  $('vazio').style.display = historico.length ? 'none' : 'block';
  for (const h of historico) {
    const item = document.createElement('div');
    item.className = 'item';

    const titulo = document.createElement('div');
    titulo.className = 'titulo';
    titulo.textContent = h.titulo || h.prompt.replace(/\s+/g, ' ').slice(0, 80) || '(sem texto)';
    if (h.estado === 'erro') {
      const tag = document.createElement('span');
      tag.className = 'tag erro';
      tag.textContent = 'erro';
      titulo.appendChild(tag);
    }
    titulo.onclick = () => item.classList.toggle('aberto');

    const meta = document.createElement('div');
    meta.className = 'meta';
    const arquivos = h.arquivos && h.arquivos.length ? ` · ${h.arquivos.length} arquivo${h.arquivos.length === 1 ? '' : 's'}` : '';
    meta.textContent = `${formatarHora(h.ts)} · ${formatarDuracao(h.duracaoMs || 0)}${arquivos}`;

    const corpo = document.createElement('div');
    corpo.className = 'corpo';
    const pergunta = document.createElement('pre');
    pergunta.textContent = 'Pergunta\n' + h.prompt.slice(0, 3000) + (h.prompt.length > 3000 ? '\n…' : '');
    const resposta = document.createElement('pre');
    resposta.textContent = h.estado === 'erro' ? 'Erro: ' + h.mensagem : 'Resposta\n' + (h.resposta || '(vazia)');

    const acoes = document.createElement('div');
    acoes.className = 'acoes';
    const copiar = document.createElement('button');
    copiar.textContent = 'Copiar resposta';
    copiar.disabled = !h.resposta;
    copiar.onclick = async () => {
      await navigator.clipboard.writeText(h.resposta);
      copiar.textContent = 'Copiado';
      setTimeout(() => (copiar.textContent = 'Copiar resposta'), 1200);
    };
    const baixar = document.createElement('button');
    baixar.textContent = 'Baixar .md';
    baixar.onclick = () => chrome.runtime.sendMessage({ target: 'multichat-bridge-bg', tipo: 'popup', acao: 'baixar', id: h.id });
    const apagar = document.createElement('button');
    apagar.className = 'danger';
    apagar.textContent = 'Apagar';
    apagar.onclick = async () => {
      const { historico: atual = [] } = await chrome.storage.local.get('historico');
      await chrome.storage.local.set({ historico: atual.filter((x) => x.id !== h.id) });
    };
    acoes.append(copiar, baixar, apagar);

    corpo.append(pergunta, resposta, acoes);
    item.append(titulo, meta, corpo);
    lista.appendChild(item);
  }
}

async function carregar() {
  const { status, historico, config = {} } = await chrome.storage.local.get(['status', 'historico', 'config']);
  pintarStatus(status);
  pintarHistorico(historico);
  $('baixarAuto').checked = !!config.baixarAuto;
  $('segundoPlano').checked = config.segundoPlano !== false;
  await pintarGemini();
}

// Reage às mudanças feitas pelo script de fundo, em tempo real.
chrome.storage.onChanged.addListener((mudancas, area) => {
  if (area !== 'local') return;
  if (mudancas.status) pintarStatus(mudancas.status.newValue);
  if (mudancas.historico) pintarHistorico(mudancas.historico.newValue);
});

$('baixarAuto').onchange = async (e) => {
  const { config = {} } = await chrome.storage.local.get('config');
  await chrome.storage.local.set({ config: { ...config, baixarAuto: e.target.checked } });
};

$('segundoPlano').onchange = async (e) => {
  const { config = {} } = await chrome.storage.local.get('config');
  await chrome.storage.local.set({ config: { ...config, segundoPlano: e.target.checked } });
};

$('limpar').onclick = () => chrome.storage.local.set({ historico: [] });
$('abrir').onclick = async () => {
  const abas = await chrome.tabs.query({ url: 'https://gemini.google.com/*' });
  if (abas.length) {
    await chrome.tabs.update(abas[0].id, { active: true });
    await chrome.windows.update(abas[0].windowId, { focused: true });
  } else {
    await chrome.tabs.create({ url: 'https://gemini.google.com/app' });
  }
};
$('testar').onclick = async () => {
  $('testar').textContent = 'Testando…';
  const r = await chrome.runtime.sendMessage({ target: 'multichat-bridge-bg', tipo: 'popup', acao: 'testar' }).catch(() => ({ ok: false }));
  $('testar').textContent = r && r.ok ? (r.abaDoGemini ? 'Tudo certo' : 'Ponte ok · abra o Gemini') : 'Ponte não respondeu';
  setTimeout(() => ($('testar').textContent = 'Testar conexão'), 2500);
  pintarGemini();
};

$('versao').textContent = 'v' + chrome.runtime.getManifest().version;
carregar();
setInterval(pintarGemini, 4000);


// ------------------------------------------------------------------------------------------------ agente gemfix

const GEMFIX_ESTADOS = {
  conectado: { classe: 'ok', texto: 'gemfix conectado' },
  desconectado: { classe: 'wait', texto: 'gemfix: aguardando' },
  sem_token: { classe: 'bad', texto: 'gemfix: falta o token' },
};

async function mostrarGemfix() {
  const { gemfix = {}, status = {} } = await chrome.storage.local.get(['gemfix', 'status']);
  const estado = GEMFIX_ESTADOS[status.gemfix] || (gemfix.token ? GEMFIX_ESTADOS.desconectado : GEMFIX_ESTADOS.sem_token);
  $('dotGemfix').className = 'dot ' + estado.classe;
  $('txtGemfix').textContent = estado.texto;
  $('gfDetalhe').textContent = status.gemfix === 'sem_token' || !gemfix.token ? 'Falta o token.' : status.gemfixDetalhe || '';
  // O token nunca volta para a tela: só se sabe que existe.
  if (document.activeElement !== $('gfToken')) $('gfToken').placeholder = gemfix.token ? '••••••••  (token salvo)' : 'token do gemfix';
  if (document.activeElement !== $('gfPorta')) $('gfPorta').value = gemfix.porta || '';
}

$('gfSalvar').addEventListener('click', async () => {
  const { gemfix = {} } = await chrome.storage.local.get('gemfix');
  const token = $('gfToken').value.trim() || gemfix.token || '';
  const porta = Number($('gfPorta').value) || 0;
  await chrome.storage.local.set({ gemfix: { token, porta: porta >= 1 && porta <= 65535 ? porta : 0 } });
  $('gfToken').value = '';
  mostrarGemfix();
});

chrome.storage.onChanged.addListener((mudancas, area) => {
  if (area === 'local' && (mudancas.gemfix || mudancas.status)) mostrarGemfix();
});
$('gfAgora').addEventListener('click', () => {
  chrome.runtime.sendMessage({ target: 'multichat-bridge-bg', tipo: 'gemfix', acao: 'reconectar' }).catch(() => {});
  setTimeout(mostrarGemfix, 800);
});
// Abrir o popup acorda o service worker e já tenta conectar.
chrome.runtime.sendMessage({ target: 'multichat-bridge-bg', tipo: 'gemfix', acao: 'conectar' }).catch(() => {});
mostrarGemfix();
