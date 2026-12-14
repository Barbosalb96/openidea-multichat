// Multi Chat Bridge: cliente do agente gemfix (WebSocket em 127.0.0.1).
//
// O gemfix abre um servidor em ws://127.0.0.1:PORTA/?token=TOKEN e a extensão conecta nele (o token e a porta ficam no
// popup). Protocolo, uma mensagem JSON por frame:
//
//   gemfix -> extensão   {"id","type":"ask","prompt","timeout_s"}      uma pergunta para o Gemini
//   extensão -> gemfix   {"id","type":"answer","status":"complete|timeout|dom_error","text"}
//   gemfix -> extensão   {"type":"ping"}        extensão -> gemfix   {"type":"pong"}
//   extensão -> gemfix   {"type":"error","id","message"}               falha que não adianta repetir
//
// Cada `ask` roda no mesmo `executar()` do plugin do OpenIDEA (digita, envia, espera o fim da resposta); só o
// transporte muda: os eventos que iriam ao relay HTTP viram a mensagem `answer`. Falha de leitura do DOM é uma resposta
// `dom_error` (o gemfix repete), nunca uma exceção. Reconecta sozinha, com espera crescente, e só abre o WebSocket
// depois que `GET /ping` responde (o gemfix fechado não enche chrome://extensions de erros).

'use strict';

const GF_PORTA_PADRAO = 47832;
const GF_ATRASO_MIN_MS = 1000;
const GF_ATRASO_MAX_MS = 10000;

const gf = {
  /** A conexão aberta. */
  ws: null,
  /** A conexão atual, aberta ou ainda conectando: só os eventos dela contam. */
  atual: null,
  conectando: false,
  /** Desligado de propósito: não reconecta. */
  parado: false,
  /** Quantas vezes tentou conectar desde que o token foi salvo (aparece no popup). */
  tentativas: 0,
  timer: null,
  atraso: GF_ATRASO_MIN_MS,
  /** A primeira pergunta de cada conexão abre uma conversa nova no Gemini; as seguintes continuam nela. */
  primeiro: true,
  /** id da pergunta -> função que recebe os eventos do executar() no lugar do relay HTTP. */
  canais: new Map(),
};

/** Código de erro do executar() -> o `status` do protocolo (ou 'erro', que o gemfix não repete). */
function gfStatusDoErro(codigo) {
  if (['tempo_esgotado', 'travou', 'nao_iniciou'].includes(codigo)) return 'timeout';
  // Sem login ou limite de uso: repetir na hora não resolve.
  if (['sem_login', 'limite_de_uso'].includes(codigo)) return 'erro';
  return 'dom_error';
}

function gfEnviar(objeto) {
  const ws = gf.ws;
  if (!ws || ws.readyState !== 1) return false;
  ws.send(JSON.stringify(objeto));
  return true;
}

/** O canal de uma pergunta: recebe os eventos do executar() e devolve `{cancel}` como o relay faria. */
function gfCriarCanal(id) {
  return async (evento) => {
    if (evento.type === 'done') {
      gf.canais.delete(id);
      gfEnviar({ id, type: 'answer', status: 'complete', text: String(evento.text || '') });
    } else if (evento.type === 'error') {
      gf.canais.delete(id);
      const status = gfStatusDoErro(evento.code);
      if (status === 'erro') gfEnviar({ type: 'error', id, message: String(evento.message || evento.code || 'erro') });
      else gfEnviar({ id, type: 'answer', status, text: status === 'dom_error' ? String(evento.message || evento.code || '') : '' });
    }
    // 'phase', 'text' e 'note' são só do plugin: o gemfix quer a resposta inteira, no fim.
    return { cancel: false };
  };
}

/** Despacha o que o `enviarEvento` do background deve fazer com um evento: devolve o canal, se for de uma pergunta do gemfix. */
function gfCanal(id) {
  return gf.canais.get(id) || null;
}

function gfPergunta(msg) {
  if (typeof msg.id !== 'string' || typeof msg.prompt !== 'string' || !msg.prompt.trim()) {
    gfEnviar({ type: 'error', id: typeof msg.id === 'string' ? msg.id : undefined, message: 'pedido inválido' });
    return;
  }
  const limite = Date.now() + Math.max(1, Number(msg.timeout_s) || 120) * 1000;
  const job = {
    id: msg.id,
    // `conv` e `new_chat` vêm do gemfix quando ele mesmo controla a conversa (servidor para o opencode); sem eles, a
    // conversa padrão, nova na primeira pergunta de cada conexão.
    conv: typeof msg.conv === 'string' && msg.conv ? msg.conv.slice(0, 80) : 'gemfix',
    text: msg.prompt,
    newChat: typeof msg.new_chat === 'boolean' ? msg.new_chat : gf.primeiro,
    kind: 'chat',
    meta: { title: 'gemfix', files: [], model: '' },
    // O executar() confere isso a cada segundo: passou do prazo do gemfix, desiste com `tempo_esgotado`.
    expirado: () => Date.now() > limite,
  };
  if (typeof msg.new_chat !== 'boolean') gf.primeiro = false;
  const canal = gfCriarCanal(msg.id);
  gf.canais.set(msg.id, canal);
  // Uma pergunta por vez: a aba do Gemini é uma só (e o plugin do OpenIDEA usa a mesma fila).
  emFila(() => executar(job)).catch((e) => canal({ type: 'error', code: 'interno', message: 'Erro interno da extensão: ' + ((e && e.message) || e) }));
}

function gfRecebeu(texto) {
  let msg;
  try {
    msg = JSON.parse(texto);
  } catch (e) {
    return; // lixo na linha: ignora
  }
  if (!msg || typeof msg !== 'object') return;
  if (msg.type === 'ping') gfEnviar({ type: 'pong' });
  else if (msg.type === 'ask') gfPergunta(msg);
}

async function gfConfig() {
  const { gemfix = {} } = await chrome.storage.local.get('gemfix');
  return { token: String(gemfix.token || '').trim(), porta: Number(gemfix.porta) || GF_PORTA_PADRAO };
}

function gfAgendar() {
  if (gf.timer) return;
  gf.timer = setTimeout(() => {
    gf.timer = null;
    gfConectar();
  }, gf.atraso);
  gf.atraso = Math.min(gf.atraso * 2, GF_ATRASO_MAX_MS);
}

async function gfConectar() {
  if (gf.ws || gf.conectando || gf.parado) return;
  const cfg = await gfConfig();
  if (!cfg.token) {
    await definirStatus({ gemfix: 'sem_token' });
    return; // sem token não há o que tentar; salvar o token no popup chama gfReconectar()
  }
  gf.conectando = true;
  gf.tentativas += 1;
  const tentativa = gf.tentativas;
  // Confere a porta antes: um WebSocket que falha vira um erro na página chrome://extensions a cada tentativa (o
  // Chrome registra, não dá para capturar), e um fetch que falha, não. O gemfix responde `/ping` com 204.
  const vivo = await fetch(`http://127.0.0.1:${cfg.porta}/ping`, { mode: 'no-cors', cache: 'no-store' }).then(
    () => true,
    () => false,
  );
  if (gf.tentativas !== tentativa || gf.parado) return; // um gfReconectar()/gfParar() chegou durante a conferência
  if (!vivo) {
    gf.conectando = false;
    await definirStatus({ gemfix: 'desconectado', gemfixDetalhe: `o gemfix não está aberto na porta ${cfg.porta} (tentativa ${tentativa})` });
    if (!gf.parado) gfAgendar();
    return;
  }
  let ws;
  try {
    ws = new WebSocket(`ws://127.0.0.1:${cfg.porta}/?token=${encodeURIComponent(cfg.token)}`);
    gf.atual = ws;
  } catch (e) {
    gf.conectando = false;
    await definirStatus({ gemfix: 'desconectado' });
    gfAgendar();
    return;
  }
  ws.onopen = () => {
    if (gf.atual !== ws) return;
    gf.ws = ws;
    gf.conectando = false;
    gf.atraso = GF_ATRASO_MIN_MS;
    gf.primeiro = true;
    gf.tentativas = 0;
    definirStatus({ gemfix: 'conectado', gemfixDetalhe: `ws://127.0.0.1:${cfg.porta}` });
  };
  ws.onmessage = (e) => gfRecebeu(typeof e.data === 'string' ? e.data : '');
  const caiu = (evento) => {
    if (gf.atual !== ws) return; // uma conexão antiga, já substituída
    gf.atual = null;
    gf.ws = null;
    gf.conectando = false;
    // O navegador não diz se foi porta errada, token errado ou origem recusada (código 1006 para todos): o gemfix
    // diz isso do lado dele (`/status`). Aqui fica o que a extensão sabe: para onde tentou e quantas vezes.
    definirStatus({ gemfix: 'desconectado', gemfixDetalhe: `tentando ws://127.0.0.1:${cfg.porta} (tentativa ${tentativa}, código ${evento && evento.code != null ? evento.code : '?'})` });
    if (!gf.parado) gfAgendar();
  };
  ws.onclose = (e) => caiu(e);
  ws.onerror = () => {
    try {
      ws.close();
    } catch (e) {
      /* já fechado */
    }
  };
}

/** Token ou porta mudaram: fecha a conexão atual e conecta de novo. */
function gfReconectar() {
  gf.parado = false;
  if (gf.timer) {
    clearTimeout(gf.timer);
    gf.timer = null;
  }
  gf.atraso = GF_ATRASO_MIN_MS;
  const ws = gf.atual;
  gf.atual = null;
  gf.ws = null;
  gf.conectando = false;
  if (ws) {
    try {
      ws.close();
    } catch (e) {
      /* já fechado */
    }
  }
  return gfConectar();
}

/** Desliga a conexão e não reconecta mais (até um `gfReconectar()`). */
function gfParar() {
  gf.parado = true;
  if (gf.timer) {
    clearTimeout(gf.timer);
    gf.timer = null;
  }
  const ws = gf.atual;
  gf.atual = null;
  gf.ws = null;
  gf.conectando = false;
  if (ws) {
    try {
      ws.close();
    } catch (e) {
      /* já fechado */
    }
  }
}

/** Liga tudo: conecta, reconecta quando o token mudar e acorda o service worker a cada 30 s para conferir a conexão. */
function gfIniciar() {
  chrome.storage.onChanged.addListener((mudancas, area) => {
    if (area === 'local' && mudancas.gemfix) gfReconectar();
  });
  if (chrome.alarms) {
    chrome.alarms.create('gemfix', { periodInMinutes: 0.5 });
    chrome.alarms.onAlarm.addListener((alarme) => {
      if (alarme.name === 'gemfix') gfConectar();
    });
  }
  return gfConectar();
}

if (typeof module !== 'undefined') module.exports = { gf, gfStatusDoErro, gfCriarCanal, gfCanal, gfPergunta, gfRecebeu, gfConectar, gfReconectar, gfParar, gfIniciar };
