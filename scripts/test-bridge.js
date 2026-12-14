#!/usr/bin/env node
// Testes da ponte que não dependem do Gemini: as regras de nome de modelo (extension/modelo.js) e o protocolo do relay,
// com este script no papel do plugin e da extensão. Sem dependências: só o que vem com o Node.
//
//   node scripts/test-bridge.js

'use strict';
const assert = require('assert');
const http = require('http');
const path = require('path');
const { spawn } = require('child_process');
const fs = require('fs');
const os = require('os');

const raiz = path.join(__dirname, '..');
const modelo = require(path.join(raiz, 'bridge/extension/modelo.js'));

let passou = 0;
const casos = [];
const caso = (nome, fn) => casos.push([nome, fn]);

// ------------------------------------------------------------------------------------------------ nomes de modelo

caso('normalizar ignora acento, caixa e pontuação', () => {
  assert.strictEqual(modelo.normalizar('  Raciocínio '), 'raciocinio');
  assert.strictEqual(modelo.normalizar('2.5 Pro!'), '2.5 pro');
  assert.strictEqual(modelo.normalizar(null), '');
});

caso('o nome do item é a primeira linha, sem a descrição', () => {
  assert.strictEqual(modelo.rotuloDoItem('Pro\nRespostas mais profundas\n'), 'Pro');
  assert.strictEqual(modelo.rotuloDoItem('\n\n  Rápido  \nresto'), 'Rápido');
  assert.strictEqual(modelo.rotuloDoItem(''), '');
});

caso('as opções saem sem vazios, sem repetidos e sem textos enormes', () => {
  const lista = modelo.limparOpcoes(['Rápido', ' rapido ', '', 'Pro', 'x'.repeat(61), 'Raciocínio']);
  assert.deepStrictEqual(lista, ['Rápido', 'Pro', 'Raciocínio']);
});

caso('escolher: igual, depois o único parecido, e nunca adivinha entre dois', () => {
  const opcoes = ['Rápido', 'Raciocínio', 'Pro'];
  assert.strictEqual(modelo.escolher(opcoes, 'raciocinio'), 'Raciocínio');
  assert.strictEqual(modelo.escolher(opcoes, 'PRO'), 'Pro');
  assert.strictEqual(modelo.escolher(opcoes, 'racioc'), 'Raciocínio'); // o único que contém
  assert.strictEqual(modelo.escolher(opcoes, 'ultra'), null);
  assert.strictEqual(modelo.escolher(opcoes, ''), null);
  // "pro" combina com duas: ambíguo, então não troca.
  assert.strictEqual(modelo.escolher(['Pro', 'Pro Max'], 'pro'), 'Pro'); // igual exato vence
  assert.strictEqual(modelo.escolher(['2.5 Pro', 'Pro Max'], 'pro'), null);
});

caso('a página em inglês e o plugin em português são o mesmo modelo', () => {
  const pagina = ['Fast', 'Thinking', 'Pro'];
  assert.strictEqual(modelo.escolher(pagina, 'Rápido'), 'Fast');
  assert.strictEqual(modelo.escolher(pagina, 'Raciocínio'), 'Thinking');
  assert.strictEqual(modelo.escolher(['Rápido', 'Raciocínio', 'Pro'], 'fast'), 'Rápido');
  assert.strictEqual(modelo.mesmoModelo('Fast', 'Rápido'), true);
  assert.strictEqual(modelo.mesmoModelo('Thinking', 'Pro'), false);
  // Só o nome inteiro tem equivalente: "2.5 Pro" não é "Pro", e dois iguais é ambíguo.
  assert.strictEqual(modelo.escolher(['2.5 Pro', 'Fast'], 'pro'), '2.5 Pro'); // o único que contém
  assert.strictEqual(modelo.escolher(['Fast', 'Flash'], 'Rápido'), null);
});

caso('escolher devolve o próprio objeto da opção', () => {
  const itens = [{ rotulo: 'Rápido', el: 1 }, { rotulo: 'Pro', el: 2 }];
  assert.strictEqual(modelo.escolher(itens, 'pro').el, 2);
});

caso('mesmoModelo só aceita o mesmo nome, nunca "contém"', () => {
  assert.strictEqual(modelo.mesmoModelo('Pro', 'pro'), true);
  assert.strictEqual(modelo.mesmoModelo('Pro', 'Pro 2'), false);
  assert.strictEqual(modelo.mesmoModelo('', 'Pro'), false);
});

// ------------------------------------------------------------------------------------------------ protocolo do relay

const PORTA = 47900 + Math.floor(Math.random() * 90);
// Log e jobs do relay de teste ficam numa pasta própria: nada se mistura com a ponte de verdade.
const PASTA_TESTE = fs.mkdtempSync(path.join(os.tmpdir(), 'multichat-teste-'));
let relay = null;

function iniciarRelay() {
  relay = spawn(process.execPath, [path.join(raiz, 'bridge/relay/relay.js')], {
    env: {
      ...process.env,
      MULTICHAT_PORT: String(PORTA),
      MULTICHAT_STANDALONE: '1',
      MULTICHAT_LOG: path.join(PASTA_TESTE, 'relay.log'),
      MULTICHAT_STATE: path.join(PASTA_TESTE, 'jobs.json'),
    },
    stdio: 'ignore',
  });
  return esperarRelay();
}

function pararRelay() {
  return new Promise((resolve) => {
    if (!relay || relay.exitCode !== null) return resolve();
    relay.once('exit', resolve);
    relay.kill('SIGTERM');
  });
}

function pedir(metodo, caminho, { corpo, cabecalhos } = {}) {
  return new Promise((resolve, reject) => {
    const dados = corpo === undefined ? null : JSON.stringify(corpo);
    const req = http.request(
      { host: '127.0.0.1', port: PORTA, path: caminho, method: metodo, headers: { 'Content-Type': 'application/json', ...(cabecalhos || {}) } },
      (res) => {
        let texto = '';
        res.on('data', (c) => (texto += c));
        res.on('end', () => {
          let json = null;
          try {
            json = texto ? JSON.parse(texto) : null;
          } catch (e) {
            /* sem corpo JSON */
          }
          resolve({ status: res.statusCode, json });
        });
      },
    );
    req.on('error', reject);
    if (dados) req.write(dados);
    req.end();
  });
}

const plugin = (m, c, corpo) => pedir(m, c, { corpo, cabecalhos: { 'X-Multichat-Client': 'plugin' } });
const extensao = (m, c, corpo) => pedir(m, c, { corpo, cabecalhos: { Origin: 'chrome-extension://abcdefghijklmnopabcdefghijklmnop' } });

async function esperarRelay() {
  for (let i = 0; i < 50; i++) {
    try {
      const r = await plugin('GET', '/ping');
      if (r.status === 200) return;
    } catch (e) {
      /* ainda subindo */
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error('o relay não subiu');
}

caso('relay: o plugin pede os modelos sem texto e a extensão recebe um job "models"', async () => {
  const pedido = await plugin('POST', '/ask', { conv: 'c1', kind: 'models', newChat: false });
  assert.strictEqual(pedido.status, 200);
  const job = await extensao('POST', '/job', {});
  assert.strictEqual(job.status, 200);
  assert.strictEqual(job.json.kind, 'models');
  assert.strictEqual(job.json.id, pedido.json.id);

  const lido = { ok: true, atual: 'Rápido', modelos: ['Rápido', 'Raciocínio', 'Pro'] };
  await extensao('POST', '/event', { id: job.json.id, type: 'done', text: JSON.stringify(lido) });
  const resultado = await plugin('GET', `/result?id=${job.json.id}`);
  assert.strictEqual(resultado.json.done, true);
  assert.deepStrictEqual(JSON.parse(resultado.json.text), lido);
});

caso('relay: uma pergunta de chat sem texto continua sendo recusada', async () => {
  const r = await plugin('POST', '/ask', { conv: 'c2', text: '   ' });
  assert.strictEqual(r.status, 400);
  const sem = await plugin('POST', '/ask', { conv: 'c2' });
  assert.strictEqual(sem.status, 400);
});

caso('relay: o modelo escolhido vai no meta até a extensão', async () => {
  const pedido = await plugin('POST', '/ask', { conv: 'c3', text: 'oi', newChat: true, meta: { model: 'Raciocínio', title: 't' } });
  assert.strictEqual(pedido.status, 200);
  const job = await extensao('POST', '/job', {});
  assert.strictEqual(job.json.kind, 'chat');
  assert.strictEqual(job.json.text, 'oi');
  assert.strictEqual(job.json.meta.model, 'Raciocínio');
  await extensao('POST', '/event', { id: job.json.id, type: 'done', text: 'ok' });
});

caso('relay: sem meta, o modelo vem vazio (usa o que a página tem)', async () => {
  await plugin('POST', '/ask', { conv: 'c4', text: 'oi' });
  const job = await extensao('POST', '/job', {});
  assert.strictEqual(job.json.meta.model, '');
  await extensao('POST', '/event', { id: job.json.id, type: 'done', text: 'ok' });
});

caso('relay: a nota da extensão chega ao plugin e o texto da nota é limitado', async () => {
  await plugin('POST', '/ask', { conv: 'c5', text: 'oi', meta: { model: 'Pro' } });
  const job = await extensao('POST', '/job', {});
  await extensao('POST', '/event', { id: job.json.id, type: 'note', message: 'Não consegui trocar para "Pro". ' + 'x'.repeat(600) });
  const durante = await plugin('GET', `/result?id=${job.json.id}`);
  assert.ok(durante.json.note.startsWith('Não consegui trocar'));
  assert.strictEqual(durante.json.note.length, 400);
  assert.strictEqual(durante.json.done, false);
  await extensao('POST', '/event', { id: job.json.id, type: 'done', text: 'resposta' });
});

caso('relay: pergunta na fila atrás de outra lenta continua "na fila e extensão viva" enquanto ela dá sinal', async () => {
  const lenta = await plugin('POST', '/ask', { conv: 'c6', text: 'pense bastante' });
  const pega = await extensao('POST', '/job', {});
  assert.strictEqual(pega.json.id, lenta.json.id);
  const seguinte = await plugin('POST', '/ask', { conv: 'c6', text: 'e agora?' });
  await new Promise((r) => setTimeout(r, 30));
  await extensao('POST', '/hello', { version: 'teste' }); // o sinal de vida enquanto o Gemini pensa calado
  const fila = await plugin('GET', `/result?id=${seguinte.json.id}`);
  assert.strictEqual(fila.json.status, 'queued');
  assert.strictEqual(fila.json.extension, true);
  assert.ok(fila.json.waitedMs > 0);
  // A lenta termina; a seguinte é entregue em seguida.
  await extensao('POST', '/event', { id: lenta.json.id, type: 'done', text: 'pronto' });
  const proxima = await extensao('POST', '/job', {});
  assert.strictEqual(proxima.json.id, seguinte.json.id);
  await extensao('POST', '/event', { id: seguinte.json.id, type: 'done', text: 'ok' });
});

caso('relay: uma página da web não consegue usar a ponte', async () => {
  const semCabecalho = await pedir('POST', '/ask', { corpo: { text: 'oi' } });
  assert.strictEqual(semCabecalho.status, 403);
  const deSite = await pedir('POST', '/ask', { corpo: { text: 'oi' }, cabecalhos: { Origin: 'https://exemplo.com' } });
  assert.strictEqual(deSite.status, 403);
});

caso('relay: um job que estava "rodando" quando a extensão volta ociosa é dado como interrompido', async () => {
  const perdida = await plugin('POST', '/ask', { conv: 'c7', text: 'pergunta longa' });
  const pega = await extensao('POST', '/job', {});
  assert.strictEqual(pega.json.id, perdida.json.id);
  // A extensão foi recarregada no meio da resposta: o worker novo pede outro job.
  const vazio = await extensao('POST', '/job', {});
  assert.strictEqual(vazio.status, 204);
  const r = await plugin('GET', `/result?id=${perdida.json.id}`);
  assert.strictEqual(r.json.done, true);
  assert.ok(r.json.error.startsWith('A resposta foi interrompida'), r.json.error);
});

caso('relay: reiniciar o relay não perde a resposta em andamento nem a fila', async () => {
  const andando = await plugin('POST', '/ask', { conv: 'c8', text: 'primeira' });
  const naFila = await plugin('POST', '/ask', { conv: 'c8', text: 'segunda' });
  const pega = await extensao('POST', '/job', {});
  assert.strictEqual(pega.json.id, andando.json.id);
  await extensao('POST', '/event', { id: andando.json.id, type: 'text', text: 'metade da resp' });

  // O Chrome derruba e sobe o host de novo (é o que gerava "HTTP 404: unknown job").
  await pararRelay();
  await iniciarRelay();

  const durante = await plugin('GET', `/result?id=${andando.json.id}`);
  assert.strictEqual(durante.status, 200, 'o job continua conhecido depois do reinício');
  assert.strictEqual(durante.json.text, 'metade da resp');
  assert.strictEqual(durante.json.done, false);
  // A extensão que estava respondendo continua mandando eventos para o mesmo id.
  await extensao('POST', '/event', { id: andando.json.id, type: 'done', text: 'metade da resposta, inteira' });
  const fim = await plugin('GET', `/result?id=${andando.json.id}`);
  assert.strictEqual(fim.json.text, 'metade da resposta, inteira');
  assert.strictEqual(fim.json.done, true);
  // A pergunta que estava na fila é entregue depois.
  const proxima = await extensao('POST', '/job', {});
  assert.strictEqual(proxima.json.id, naFila.json.id);
  await extensao('POST', '/event', { id: naFila.json.id, type: 'done', text: 'ok' });
});

caso('relay: uma SEGUNDA extensão pedindo trabalho não derruba o job da primeira (o bug dos dois navegadores)', async () => {
  const pedido = await plugin('POST', '/ask', { conv: 'c9', text: 'pergunta da extensão A' });
  const pegaA = await extensao('POST', '/job', { instance: 'A' });
  assert.strictEqual(pegaA.json.id, pedido.json.id);
  // Outro navegador com a mesma extensão (um perfil, o Chrome de teste...) pergunta se há trabalho, várias vezes.
  for (let i = 0; i < 3; i++) {
    const vazio = await extensao('POST', '/job', { instance: 'B' });
    assert.strictEqual(vazio.status, 204);
  }
  const durante = await plugin('GET', `/result?id=${pedido.json.id}`);
  assert.strictEqual(durante.json.done, false, 'o job da extensão A continua em andamento');
  assert.strictEqual(durante.json.error, null);
  await extensao('POST', '/event', { id: pedido.json.id, type: 'done', text: 'resposta da A' });
  const fim = await plugin('GET', `/result?id=${pedido.json.id}`);
  assert.strictEqual(fim.json.text, 'resposta da A');
});

caso('relay: se a PRÓPRIA extensão volta pedindo trabalho com o job dela em andamento, aí sim ele é dado como interrompido', async () => {
  const pedido = await plugin('POST', '/ask', { conv: 'c10', text: 'pergunta' });
  await extensao('POST', '/job', { instance: 'A' });
  await extensao('POST', '/job', { instance: 'B' }); // outra: não conta
  assert.strictEqual((await plugin('GET', `/result?id=${pedido.json.id}`)).json.done, false);
  await extensao('POST', '/job', { instance: 'A' }); // a dona voltou ociosa: perdeu o job
  const r = await plugin('GET', `/result?id=${pedido.json.id}`);
  assert.strictEqual(r.json.done, true);
  assert.ok(r.json.error.startsWith('A resposta foi interrompida'));
});

caso('relay: duas extensões esperando ao mesmo tempo não se expulsam; o job vai para quem estiver esperando', async () => {
  const resolvido = { A: false, B: false };
  const esperaA = extensao('POST', '/job?wait=1500', { instance: 'A' }).then((r) => ((resolvido.A = true), r));
  await new Promise((r) => setTimeout(r, 80));
  const esperaB = extensao('POST', '/job?wait=1500', { instance: 'B' }).then((r) => ((resolvido.B = true), r));
  await new Promise((r) => setTimeout(r, 80));
  // Antes, a espera da B expulsava a da A (204 imediato) e as duas ficavam se expulsando em ciclo.
  assert.deepStrictEqual(resolvido, { A: false, B: false }, 'nenhuma foi expulsa pela outra');

  const pedido = await plugin('POST', '/ask', { conv: 'c11', text: 'quem pega?' });
  await new Promise((r) => setTimeout(r, 200));
  assert.strictEqual(Number(resolvido.A) + Number(resolvido.B), 1, 'só quem recebeu o job respondeu até agora');
  const [a, b] = await Promise.all([esperaA, esperaB]);
  const donos = [a, b].filter((r) => r.status === 200);
  assert.strictEqual(donos.length, 1, 'exatamente uma extensão recebe o job');
  assert.strictEqual(donos[0].json.id, pedido.json.id);
  assert.strictEqual([a, b].filter((r) => r.status === 204).length, 1, 'a outra só volta vazia quando o prazo dela acaba');
  await extensao('POST', '/event', { id: pedido.json.id, type: 'done', text: 'ok' });
});

// ------------------------------------------------------------------------------------------------ execução

(async () => {
  let falhas = 0;
  try {
    await iniciarRelay();
    for (const [nome, fn] of casos) {
      try {
        await fn();
        passou++;
        console.log(`  ok   ${nome}`);
      } catch (e) {
        falhas++;
        console.log(`  FALHOU ${nome}\n         ${(e && e.message) || e}`);
      }
    }
  } finally {
    await pararRelay();
    fs.rmSync(PASTA_TESTE, { recursive: true, force: true });
  }
  console.log(`\n${passou} de ${casos.length} testes da ponte passaram`);
  process.exit(falhas ? 1 : 0);
})();
