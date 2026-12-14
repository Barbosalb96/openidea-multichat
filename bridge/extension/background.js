// Multi Chat Bridge: script de fundo (service worker).
//
// 1. Pede ao Chrome para iniciar a ponte local (host de mensagens nativas "com.multichat.relay"). Manter essa conexão
//    aberta também mantém este service worker vivo.
// 2. Espera na ponte as perguntas do plugin Multi Chat no OpenIDEA.
// 3. Entrega cada uma ao script de conteúdo em gemini.google.com, que digita, envia e lê a resposta.
// 4. Devolve a resposta à ponte, aos poucos, junto com a FASE em que está (digitando, aguardando, escrevendo...).
// 5. Guarda as últimas 15 perguntas e respostas e, se ligado, baixa cada resposta como .md.
//
// Nada aqui lê cookies, tokens ou qualquer coisa fora da página do Gemini.

importScripts('modelo.js', 'gemfix.js'); // nomes de modelo (os mesmos do content.js) e o cliente WebSocket do gemfix

const PONTE = 'http://127.0.0.1:47831';
const HOST = 'com.multichat.relay';
const GEMINI = 'https://gemini.google.com/';
const MAX_HISTORICO = 15;

// Limites de tempo
// Modelos que pensam antes de escrever (raciocínio, pro) podem ficar minutos sem texto: os limites dão folga para isso.
const LIMITE_INICIO_MS = 3 * 60 * 1000; // o Gemini precisa começar a responder em até 3 minutos
const LIMITE_TRAVADO_MS = 5 * 60 * 1000; // gerando, mas sem nenhum texto novo por 5 minutos
const LIMITE_TOTAL_MS = 20 * 60 * 1000; // abaixo dos 30 minutos que a ponte guarda cada resposta
const SINAL_DE_VIDA_MS = 15 * 1000; // enquanto espera, avisa a ponte que segue viva (ela desiste de quem some por 40 s)
const ESTABILIDADE_MS = 700; // texto parado e botões de copiar visíveis por este tempo = terminou

const dormir = (ms) => new Promise((r) => setTimeout(r, ms));

// ------------------------------------------------------------------------------------------------ status para o popup

let portaNativa = null;
let rodando = false;

/** Grava o que o popup mostra. `parcial` é mesclado ao status anterior. */
async function definirStatus(parcial) {
  const { status = {} } = await chrome.storage.local.get('status');
  await chrome.storage.local.set({ status: { ...status, ...parcial, atualizadoEm: Date.now() } });
}

// Dicas para o usuário, por código de erro.
const DICAS = {
  sem_login: 'Entre na sua conta em gemini.google.com e tente de novo.',
  limite_de_uso: 'O Gemini informou um limite de uso. Espere um pouco, ou use outro modelo na própria página.',
  erro_do_gemini: 'O Gemini falhou ao responder. Tente de novo; se repetir, recarregue a aba do Gemini.',
  sem_editor: 'Não achei a caixa de mensagem. Confira se a página do Gemini terminou de carregar.',
  sem_pagina: 'A aba do Gemini não respondeu. Abra gemini.google.com no Chrome e tente de novo.',
  nao_iniciou: 'O Gemini não começou a responder. Veja se a aba pede algo (verificação, aceitar termos).',
  travou: 'O Gemini parou de escrever no meio da resposta.',
  tempo_esgotado: 'A resposta demorou mais que o limite.',
  aba_fechada: 'A aba do Gemini foi fechada ou recarregada durante a resposta.',
  texto: 'Não consegui colocar a pergunta na caixa do Gemini.',
};

// ------------------------------------------------------------------------------------------------ ponte local

function conectarHost() {
  if (portaNativa) return;
  try {
    portaNativa = chrome.runtime.connectNative(HOST);
    portaNativa.onMessage.addListener(() => {});
    portaNativa.onDisconnect.addListener(() => {
      void chrome.runtime.lastError; // lê o erro, para o Chrome não registrar "Unchecked runtime.lastError"
      portaNativa = null;
      // O host não está instalado, ou parou: tenta de novo daqui a pouco (ele também pode já estar rodando).
      setTimeout(conectarHost, 5000);
    });
  } catch (e) {
    portaNativa = null;
    setTimeout(conectarHost, 5000);
  }
}

async function ponte(caminho, opcoes = {}) {
  return fetch(PONTE + caminho, opcoes);
}

/** Identifica esta extensão (este perfil do navegador) para o relay: dois navegadores com a extensão não se confundem. */
let instanciaCache = null;
async function instancia() {
  if (instanciaCache) return instanciaCache;
  const { instanciaId } = await chrome.storage.local.get('instanciaId');
  if (instanciaId) return (instanciaCache = instanciaId);
  const novo = (crypto.randomUUID && crypto.randomUUID()) || String(Date.now()) + Math.random().toString(16).slice(2);
  await chrome.storage.local.set({ instanciaId: novo });
  return (instanciaCache = novo);
}

async function dizerOla() {
  try {
    await ponte('/hello', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ version: chrome.runtime.getManifest().version, instance: await instancia() }),
    });
    await definirStatus({ ponte: true });
  } catch (e) {
    await definirStatus({ ponte: false }); // a ponte ainda não subiu
  }
}

async function enviarEvento(evento) {
  // Pergunta do gemfix: os eventos vão pelo WebSocket dele, não pelo relay HTTP.
  const canal = gfCanal(evento.id);
  if (canal) return canal(evento);
  try {
    const resposta = await ponte('/event', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(evento),
    });
    if (resposta.ok) return await resposta.json();
  } catch (e) {
    /* ignora: o plugin percebe uma resposta parada */
  }
  return {};
}

// ------------------------------------------------------------------------------------------------ abas do Gemini

async function urlsDasConversas() {
  const { urls } = await chrome.storage.local.get('urls');
  return urls || {};
}

async function lembrarUrl(conv, url) {
  if (!conv || !/\/app\/[A-Za-z0-9]+/.test(url || '')) return;
  const urls = await urlsDasConversas();
  urls[conv] = url.split('?')[0];
  const chaves = Object.keys(urls);
  if (chaves.length > 200) delete urls[chaves[0]];
  await chrome.storage.local.set({ urls });
}

const mesmaUrl = (a, b) => (a || '').split('?')[0].split('#')[0] === (b || '').split('?')[0].split('#')[0];

async function esperarCarregar(abaId, limiteMs = 20000) {
  const inicio = Date.now();
  while (Date.now() - inicio < limiteMs) {
    const aba = await chrome.tabs.get(abaId);
    if (aba.status === 'complete') return;
    await dormir(250);
  }
}

/** A janela que a extensão criou só para o Gemini (se ainda existir). */
async function janelaDedicada() {
  const { janelaGemini } = await chrome.storage.local.get('janelaGemini');
  if (!janelaGemini) return null;
  try {
    return await chrome.windows.get(janelaGemini, { populate: true });
  } catch (e) {
    return null; // o usuário fechou a janela
  }
}

async function abaDoGemini(urlAlvo) {
  const cfg = await configuracoes();
  // 1) a janela dedicada; 2) qualquer aba do Gemini que o usuário já tenha; 3) cria uma.
  const janela = await janelaDedicada();
  let aba = janela && janela.tabs ? janela.tabs.find((t) => (t.url || '').startsWith(GEMINI)) || janela.tabs[0] : null;
  if (!aba) {
    const abas = await chrome.tabs.query({ url: GEMINI + '*' });
    aba = abas.find((a) => a.active) || abas[0] || null;
  }
  if (!aba) {
    if (cfg.segundoPlano) {
      // Minimizada: não aparece na sua janela e não tira o foco do que você está fazendo.
      const nova = await chrome.windows.create({ url: urlAlvo, state: 'minimized' });
      await chrome.storage.local.set({ janelaGemini: nova.id });
      aba = nova.tabs[0];
    } else {
      aba = await chrome.tabs.create({ url: urlAlvo, active: false });
    }
    await esperarCarregar(aba.id);
  } else if (!mesmaUrl(aba.url, urlAlvo)) {
    await chrome.tabs.update(aba.id, { url: urlAlvo });
    await dormir(300);
    await esperarCarregar(aba.id);
  }
  return chrome.tabs.get(aba.id);
}

/** Mostra a janela dedicada, sem foco, se ela estiver minimizada (uma página oculta pode ser pausada pelo Chrome). */
async function reexibirJanela(abaId) {
  try {
    const aba = await chrome.tabs.get(abaId);
    const { janelaGemini } = await chrome.storage.local.get('janelaGemini');
    if (aba.windowId !== janelaGemini) return false;
    const janela = await chrome.windows.get(aba.windowId);
    if (janela.state !== 'minimized') return false;
    await chrome.windows.update(aba.windowId, { state: 'normal', focused: false });
    return true;
  } catch (e) {
    return false;
  }
}

async function minimizarJanela(abaId) {
  try {
    const aba = await chrome.tabs.get(abaId);
    const { janelaGemini } = await chrome.storage.local.get('janelaGemini');
    if (aba.windowId === janelaGemini) await chrome.windows.update(aba.windowId, { state: 'minimized' });
  } catch (e) {
    /* a janela já foi fechada */
  }
}

/** Um passo imediato na página. O ritmo fica aqui porque uma aba em segundo plano tem temporizadores desacelerados. */
function passo(abaId, msg) {
  return chrome.tabs.sendMessage(abaId, { target: 'multichat-bridge', ...msg }).catch(() => ({ ok: false, motivo: 'sem_pagina' }));
}

async function esperarPagina(abaId) {
  // O script de conteúdo é injetado em páginas carregadas com a extensão instalada. Uma aba do Gemini que já estava
  // aberta quando a extensão foi instalada ou recarregada não o tem: injetamos nós mesmos.
  let r = await passo(abaId, { cmd: 'ping' });
  if (!(r && r.ok)) {
    try {
      await chrome.scripting.executeScript({ target: { tabId: abaId }, files: ['seletores.js', 'modelo.js', 'content.js'] });
    } catch (e) {
      /* a página pode ainda estar carregando: o laço abaixo tenta de novo */
    }
  }
  for (let i = 0; i < 40; i++) {
    r = await passo(abaId, { cmd: 'ping' });
    if (r && r.ok) return true;
    if (i === 20) {
      // Ainda nada (aba congelada ou descartada): recarrega uma vez e injeta de novo.
      try {
        await chrome.tabs.reload(abaId);
        await esperarCarregar(abaId);
        await chrome.scripting.executeScript({ target: { tabId: abaId }, files: ['seletores.js', 'modelo.js', 'content.js'] });
      } catch (e) {
        /* continua tentando */
      }
    }
    await dormir(500);
  }
  return false;
}

// O script de conteúdo avisa quando a página muda (MutationObserver): isso acorda o laço de espera na hora.
let acordar = null;
chrome.runtime.onMessage.addListener((msg) => {
  if (msg && msg.target === 'multichat-bridge-bg' && msg.tipo === 'pagina' && acordar) acordar();
  // O popup acordou este service worker (que dorme depois de ~30 s parado): conecta no gemfix agora, sem esperar o alarme.
  if (msg && msg.target === 'multichat-bridge-bg' && msg.tipo === 'gemfix') {
    if (msg.acao === 'reconectar') gfReconectar();
    else gfConectar();
  }
  return false;
});

/** Espera uma mudança na página ou, no máximo, `ms` (consulta de segurança: o observer pode perder um aviso). */
function esperarMudanca(ms) {
  return new Promise((resolver) => {
    const fim = () => {
      acordar = null;
      clearTimeout(t);
      resolver();
    };
    const t = setTimeout(fim, ms);
    acordar = fim;
  });
}

// ------------------------------------------------------------------------------------------------ histórico e download

async function guardarHistorico(registro) {
  const { historico = [] } = await chrome.storage.local.get('historico');
  historico.unshift(registro);
  await chrome.storage.local.set({ historico: historico.slice(0, MAX_HISTORICO) });
}

async function configuracoes() {
  const { config = {} } = await chrome.storage.local.get('config');
  // segundoPlano: o Gemini fica numa janela própria minimizada, em vez de uma aba na sua janela.
  return { baixarAuto: false, segundoPlano: true, ...config };
}

const doisDigitos = (n) => String(n).padStart(2, '0');

function nomeDoArquivo(registro) {
  const d = new Date(registro.ts);
  const data = `${d.getFullYear()}${doisDigitos(d.getMonth() + 1)}${doisDigitos(d.getDate())}-${doisDigitos(d.getHours())}${doisDigitos(d.getMinutes())}`;
  const base = (registro.titulo || registro.prompt || 'conversa')
    .normalize('NFD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40);
  return `Multi Chat/${data}-${base || 'conversa'}.md`;
}

function paraMarkdown(registro) {
  const quando = new Date(registro.ts).toLocaleString('pt-BR');
  const arquivos = registro.arquivos && registro.arquivos.length ? `\n**Arquivos enviados:** ${registro.arquivos.join(', ')}\n` : '';
  return `# ${registro.titulo || 'Conversa com o Gemini'}\n\n_${quando}_\n${arquivos}\n## Pergunta\n\n${registro.prompt}\n\n## Resposta do Gemini\n\n${registro.resposta || '_(sem resposta)_'}\n`;
}

async function baixarMarkdown(registro) {
  const url = 'data:text/markdown;charset=utf-8,' + encodeURIComponent(paraMarkdown(registro));
  return chrome.downloads.download({ url, filename: nomeDoArquivo(registro), conflictAction: 'uniquify', saveAs: false });
}

// O popup pede ações por mensagem.
chrome.runtime.onMessage.addListener((msg, _remetente, responder) => {
  if (!msg || msg.target !== 'multichat-bridge-bg' || msg.tipo !== 'popup') return false;
  (async () => {
    if (msg.acao === 'baixar') {
      const { historico = [] } = await chrome.storage.local.get('historico');
      const registro = historico.find((h) => h.id === msg.id);
      if (!registro) return responder({ ok: false, mensagem: 'Entrada não encontrada.' });
      await baixarMarkdown(registro);
      return responder({ ok: true });
    }
    if (msg.acao === 'testar') {
      await dizerOla();
      try {
        const r = await ponte('/ping', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' });
        const abas = await chrome.tabs.query({ url: GEMINI + '*' });
        return responder({ ok: r.ok, abaDoGemini: abas.length > 0 });
      } catch (e) {
        return responder({ ok: false, mensagem: 'A ponte local não respondeu.' });
      }
    }
    responder({ ok: false });
  })();
  return true; // resposta assíncrona
});

// ------------------------------------------------------------------------------------------------ uma pergunta

// ------------------------------------------------------------------------------------------------ modelo do Gemini

/** Espera o menu de modelos aparecer e devolve as opções (vazio se não aparecer). */
async function esperarOpcoes(abaId) {
  for (let i = 0; i < 16; i++) {
    await dormir(150);
    const r = await passo(abaId, { cmd: 'modelo-opcoes' });
    if (r && r.ok && r.opcoes && r.opcoes.length) return r.opcoes;
  }
  return [];
}

/** Abre o menu de modelos da página, lê as opções e fecha. Não envia nada ao Gemini. */
async function lerModelos(abaId) {
  const mostrou = await reexibirJanela(abaId); // numa janela minimizada o menu pode nem aparecer
  try {
    const estado = await passo(abaId, { cmd: 'modelo-estado' });
    // Quando não acha o seletor ou o menu vem vazio, devolve o que a página tem naquela região: sem isso, ajustar a busca
    // é adivinhar o HTML do Gemini.
    if (!estado.ok || !estado.achou) {
      return { ok: false, motivo: 'sem_seletor', atual: '', modelos: [], diagnostico: await passo(abaId, { cmd: 'modelo-diagnostico' }) };
    }
    const abriu = await passo(abaId, { cmd: 'modelo-abrir' });
    if (!abriu.ok) return { ok: false, motivo: 'sem_seletor', atual: estado.atual, modelos: [], diagnostico: await passo(abaId, { cmd: 'modelo-diagnostico' }) };
    const opcoes = await esperarOpcoes(abaId);
    const diagnostico = opcoes.length ? null : await passo(abaId, { cmd: 'modelo-diagnostico' });
    await passo(abaId, { cmd: 'modelo-fechar' });
    const modelos = MultichatModelo.limparOpcoes(opcoes.map((o) => o.rotulo));
    return { ok: modelos.length > 0, motivo: modelos.length ? '' : 'menu_vazio', atual: estado.atual, modelos, ...(diagnostico ? { diagnostico } : {}) };
  } finally {
    if (mostrou) await minimizarJanela(abaId);
  }
}

/**
 * Troca o modelo da página para `alvo`, se já não for ele. Nunca impede a pergunta: se não der, devolve uma nota que o
 * plugin mostra ao usuário, e a pergunta segue com o modelo que estava selecionado.
 */
async function trocarModelo(abaId, alvo) {
  const estado = await passo(abaId, { cmd: 'modelo-estado' });
  if (!estado.ok || !estado.achou) {
    return { ok: false, nota: 'Não achei o seletor de modelo na página do Gemini; usei o modelo que estava selecionado lá.' };
  }
  if (MultichatModelo.mesmoModelo(estado.atual, alvo)) return { ok: true };
  const mostrou = await reexibirJanela(abaId);
  try {
    const abriu = await passo(abaId, { cmd: 'modelo-abrir' });
    if (!abriu.ok) return { ok: false, nota: `Não consegui abrir o seletor de modelo; usei "${estado.atual}".` };
    const vistas = MultichatModelo.limparOpcoes((await esperarOpcoes(abaId)).map((o) => o.rotulo));
    const escolha = await passo(abaId, { cmd: 'modelo-escolher', alvo });
    if (!escolha.ok) {
      await passo(abaId, { cmd: 'modelo-fechar' });
      return { ok: false, nota: `Não consegui trocar para "${alvo}". Opções que vi na página: ${vistas.join(', ') || 'nenhuma'}. Usei "${estado.atual}".` };
    }
    await dormir(400);
    const depois = await passo(abaId, { cmd: 'modelo-estado' });
    await passo(abaId, { cmd: 'modelo-fechar' });
    if (depois.ok && MultichatModelo.mesmoModelo(depois.atual, estado.atual) && !MultichatModelo.mesmoModelo(depois.atual, alvo)) {
      return { ok: false, nota: `A página não trocou para "${alvo}"; usei "${estado.atual}".` };
    }
    return { ok: true };
  } finally {
    if (mostrou) await minimizarJanela(abaId);
  }
}

// A aba do Gemini é uma só: o plugin do OpenIDEA e o gemfix esperam a vez.
let filaDeJobs = Promise.resolve();
function emFila(tarefa) {
  const resultado = filaDeJobs.then(tarefa, tarefa);
  filaDeJobs = resultado.catch(() => {});
  return resultado;
}

async function executar(job) {
  const inicio = Date.now();
  const titulo = (job.meta && job.meta.title) || '';
  const registro = {
    id: job.id,
    ts: inicio,
    titulo,
    prompt: String(job.text || '').slice(0, 20000),
    arquivos: (job.meta && job.meta.files) || [],
    resposta: '',
    estado: 'executando',
    codigo: null,
    mensagem: '',
    duracaoMs: 0,
  };

  const fase = async (nome, extra = {}) => {
    await definirStatus({ fase: nome, jobId: job.id, codigo: null, mensagem: '', iniciouEm: inicio, ...extra });
    await enviarEvento({ id: job.id, type: 'phase', phase: nome });
  };

  const falhar = async (codigo, mensagem) => {
    const texto = mensagem || DICAS[codigo] || 'Erro desconhecido.';
    registro.estado = 'erro';
    registro.codigo = codigo;
    registro.mensagem = texto;
    registro.duracaoMs = Date.now() - inicio;
    await guardarHistorico(registro);
    await definirStatus({ fase: 'erro', jobId: job.id, codigo, mensagem: texto, dica: DICAS[codigo] || '' });
    await enviarEvento({ id: job.id, type: 'error', code: codigo, message: texto });
  };

  const concluir = async (texto) => {
    registro.estado = 'ok';
    registro.resposta = texto;
    registro.duracaoMs = Date.now() - inicio;
    await guardarHistorico(registro);
    await definirStatus({ fase: 'concluido', jobId: job.id, codigo: null, mensagem: '', duracaoMs: registro.duracaoMs });
    await enviarEvento({ id: job.id, type: 'done', text: texto });
    if ((await configuracoes()).baixarAuto) {
      try {
        await baixarMarkdown(registro);
      } catch (e) {
        await definirStatus({ avisoDownload: 'Não foi possível baixar o .md: ' + e.message });
      }
    }
  };

  // 1. A aba do Gemini
  await fase('abrindo');
  const urls = await urlsDasConversas();
  let alvo = GEMINI + 'app';
  if (!job.newChat && job.conv && urls[job.conv]) alvo = urls[job.conv];

  let aba;
  try {
    aba = await abaDoGemini(alvo);
  } catch (e) {
    return falhar('sem_pagina', 'Não consegui abrir gemini.google.com: ' + e.message);
  }
  if (!(await esperarPagina(aba.id))) return falhar('sem_pagina');

  // Pedido só para descobrir os modelos do seletor (botão de atualizar do plugin): não envia pergunta nenhuma.
  if (job.kind === 'models') {
    const lido = await lerModelos(aba.id);
    await definirStatus({ fase: 'concluido', jobId: job.id, codigo: null, mensagem: '' });
    await enviarEvento({ id: job.id, type: 'done', text: JSON.stringify(lido) });
    return;
  }

  // O modelo que o usuário escolheu no plugin. Se não der para trocar, a pergunta segue com o modelo da página.
  const modeloPedido = job.meta && job.meta.model ? String(job.meta.model) : '';
  if (modeloPedido) {
    await fase('modelo');
    const troca = await trocarModelo(aba.id, modeloPedido);
    if (!troca.ok && troca.nota) await enviarEvento({ id: job.id, type: 'note', message: troca.nota });
  }

  // 2. A pergunta na caixa de mensagem (a página pode ainda estar carregando)
  await fase('digitando');
  let inicioDaCaixa = { ok: false, motivo: 'sem_editor' };
  for (let i = 0; i < 60 && !inicioDaCaixa.ok && inicioDaCaixa.motivo === 'sem_editor'; i++) {
    inicioDaCaixa = await passo(aba.id, { cmd: 'begin', texto: job.text });
    if (!inicioDaCaixa.ok) await dormir(250);
  }
  if (!inicioDaCaixa.ok) {
    if (inicioDaCaixa.erro) return falhar(inicioDaCaixa.erro.codigo, inicioDaCaixa.erro.mensagem);
    return falhar(inicioDaCaixa.motivo === 'sem_editor' ? 'sem_editor' : 'texto');
  }

  // 2b. Conferir que a caixa tem exatamente a pergunta (o editor às vezes processa o texto colado só depois). Se não
  //     aparecer, digita pelo caminho mais lento. Nunca envia uma caixa com texto errado ou repetido.
  let conferido = !!inicioDaCaixa.conferido;
  for (let i = 0; i < 12 && !conferido; i++) {
    await dormir(150);
    conferido = !!(await passo(aba.id, { cmd: 'conferir', texto: job.text })).ok;
  }
  if (!conferido) {
    const segunda = await passo(aba.id, { cmd: 'begin', texto: job.text, modo: 'digitar' });
    conferido = !!(segunda.ok && segunda.conferido);
    for (let i = 0; i < 12 && !conferido; i++) {
      await dormir(150);
      conferido = !!(await passo(aba.id, { cmd: 'conferir', texto: job.text })).ok;
    }
  }
  if (!conferido) return falhar('texto');

  // 3. Enviar: o botão aparece quando há texto; Enter é a alternativa
  await fase('enviando');
  await dormir(250);
  let enviado = false;
  for (let i = 0; i < 40 && !enviado; i++) {
    enviado = !!(await passo(aba.id, { cmd: 'click-send' })).ok;
    if (!enviado) await dormir(150);
  }
  if (!enviado) await passo(aba.id, { cmd: 'press-enter' });

  // 4. Acompanhar a resposta. A página avisa das mudanças (MutationObserver); a cada segundo há também uma consulta
  //    de segurança, porque um aviso pode se perder.
  await fase('aguardando');
  await passo(aba.id, { cmd: 'watch', antes: inicioDaCaixa.antes });

  let retrato = { comecou: false };
  let ultimoTexto = '';
  let ultimaMudanca = Date.now();
  let cancelado = false;
  let transmitindo = false;
  let reexibida = false;

  let ultimoSinal = Date.now();
  try {
    for (;;) {
      await esperarMudanca(1000);
      // Sem isso, um modelo que pensa calado por mais de 40 s faz a ponte achar que a extensão sumiu, e a pergunta
      // seguinte, que espera na fila, seria cancelada.
      if (Date.now() - ultimoSinal > SINAL_DE_VIDA_MS) {
        ultimoSinal = Date.now();
        dizerOla();
      }
      retrato = await passo(aba.id, { cmd: 'state', antes: inicioDaCaixa.antes });
      const agora = Date.now();
      if (!retrato.ok) return falhar('aba_fechada');
      if (agora - inicio > LIMITE_TOTAL_MS || (job.expirado && job.expirado())) {
        // Desistiu, mas o Gemini segue escrevendo: sem parar, o próximo pedido cai numa aba ocupada e a resposta
        // antiga se mistura com a nova.
        await passo(aba.id, { cmd: 'stop' });
        return falhar('tempo_esgotado');
      }

      if (retrato.erro && (!retrato.comecou || !retrato.texto || retrato.texto === retrato.erro.mensagem)) {
        return falhar(retrato.erro.codigo, retrato.erro.mensagem);
      }

      if (!retrato.comecou) {
        // Oculta, a página pode ter sido pausada pelo Chrome: mostra a janela (sem foco) e segue esperando.
        if (!reexibida && agora - inicio > 15000) reexibida = await reexibirJanela(aba.id);
        if (agora - inicio > LIMITE_INICIO_MS + 20000) {
          // O que a página mostrava, para dizer onde travou: se a pergunta saiu e se o Gemini escreveu alguma coisa.
          const visto = `pergunta enviada: ${enviado ? 'sim' : 'não (botão de enviar não achado)'}; caixa de mensagem: ${retrato.editor ? 'achada' : 'NÃO achada'}; respostas na página: ${inicioDaCaixa.antes} antes, ${retrato.quantidade} agora; gerando: ${retrato.gerando ? 'sim' : 'não'}`;
          return falhar('nao_iniciou', `${DICAS.nao_iniciou}\n(${visto})`);
        }
        continue;
      }

      if (!transmitindo && retrato.texto) {
        transmitindo = true;
        await fase('escrevendo');
      }

      if (retrato.texto !== ultimoTexto) {
        ultimoTexto = retrato.texto;
        ultimaMudanca = agora;
        const resposta = await enviarEvento({ id: job.id, type: 'text', text: ultimoTexto });
        if (resposta.cancel) cancelado = true;
        const atual = await chrome.tabs.get(aba.id).catch(() => null);
        if (atual) lembrarUrl(job.conv, atual.url);
      } else if (agora - ultimaMudanca > 4000) {
        // Parado há um tempo: aproveita para perguntar se o usuário cancelou.
        const resposta = await enviarEvento({ id: job.id, type: 'text', text: ultimoTexto });
        if (resposta.cancel) cancelado = true;
      }

      if (cancelado) {
        await passo(aba.id, { cmd: 'stop' });
        await dormir(500);
        const final = await passo(aba.id, { cmd: 'state', antes: inicioDaCaixa.antes });
        if (final.ok && final.texto) ultimoTexto = final.texto;
        break;
      }
      if (retrato.terminou && agora - ultimaMudanca >= ESTABILIDADE_MS) break;
      if (retrato.gerando && agora - ultimaMudanca > LIMITE_TRAVADO_MS) {
        await passo(aba.id, { cmd: 'stop' });
        if (ultimoTexto) break; // entrega o que veio, em vez de perder tudo
        return falhar('travou');
      }
    }
  } finally {
    await passo(aba.id, { cmd: 'unwatch' });
    if (reexibida) await minimizarJanela(aba.id);
  }

  const atual = await chrome.tabs.get(aba.id).catch(() => null);
  if (atual) await lembrarUrl(job.conv, atual.url);
  return concluir(ultimoTexto);
}

async function laco() {
  if (rodando) return;
  rodando = true;
  let ultimoOla = 0;
  for (;;) {
    try {
      if (Date.now() - ultimoOla > 10000) {
        ultimoOla = Date.now();
        await dizerOla();
      }
      // POST, não GET: um POST sempre leva o Origin da extensão, que é como a ponte nos reconhece.
      const resposta = await ponte('/job?wait=20000', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ instance: await instancia() }) });
      if (resposta.status === 200) {
        const job = await resposta.json();
        try {
          await emFila(() => executar(job));
        } catch (e) {
          await enviarEvento({ id: job.id, type: 'error', code: 'interno', message: 'Erro interno da extensão: ' + ((e && e.message) || e) });
          await definirStatus({ fase: 'erro', codigo: 'interno', mensagem: String((e && e.message) || e) });
        }
      } else if (resposta.status !== 204) {
        await dormir(3000);
      }
    } catch (e) {
      await definirStatus({ ponte: false });
      await dormir(3000); // a ponte ainda não está rodando
    }
  }
}

chrome.runtime.onInstalled.addListener(() => {
  conectarHost();
  laco();
  gfIniciar();
});
chrome.runtime.onStartup.addListener(() => {
  conectarHost();
  laco();
  gfIniciar();
});
// O worker pode ser reiniciado a qualquer momento: garante que os dois estejam rodando sempre que ele acordar.
conectarHost();
laco();
gfIniciar();
