#!/usr/bin/env node
// Teste de ponta a ponta do gemfix com a extensão: o `gemfix.js` REAL da extensão fala por WebSocket com o binário REAL
// do gemfix (`gemfix ask`). Só o Gemini é simulado: o `executar()` do background é trocado por um roteiro.
//
//   node scripts/test-gemfix-ext.js        (precisa do binário: cd daemon && cargo build --release)

'use strict';
const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const net = require('net');
const vm = require('vm');
const { spawn } = require('child_process');

const raiz = path.join(__dirname, '..');
const binario = ['daemon/target/release/gemfix', 'daemon/target/debug/gemfix'].map((p) => path.join(raiz, p)).find((p) => fs.existsSync(p));
if (!binario) {
  console.log('pulado: compile o gemfix primeiro (cd daemon && cargo build --release)');
  process.exit(0);
}

const PORTA = 47950 + Math.floor(Math.random() * 40);
const TOKEN = 'abcdef0123456789abcdef0123456789';
const pasta = fs.mkdtempSync(path.join(os.tmpdir(), 'gemfix-ext-'));
const config = path.join(pasta, 'config.json');
fs.writeFileSync(config, JSON.stringify({ port: PORTA, token: TOKEN, ask_timeout_s: 20 }));

// ------------------------------------------------------------------------------------------ a extensão, em um sandbox

function criarExtensao({ token = TOKEN, porta = PORTA } = {}) {
  const chamadas = [];
  const status = [];
  const sockets = [];
  const sandbox = {
    self: null,
    console,
    setTimeout,
    clearTimeout,
    JSON,
    Date,
    Math,
    Map,
    Promise,
    // Conta os WebSockets abertos: com o gemfix fechado, não deve haver nenhum (cada um que falha vira erro no Chrome).
    WebSocket: class extends WebSocket {
      constructor(url) {
        super(url);
        sockets.push(url);
      }
    },
    fetch,
    encodeURIComponent,
    chrome: {
      storage: {
        local: { get: async () => ({ gemfix: { token, porta } }) },
        onChanged: { addListener() {} },
      },
    },
    definirStatus: async (s) => status.push(s),
    // O que o background.js faz: eventos de uma pergunta do gemfix vão ao canal dela.
    enviarEvento: async (evento) => {
      const canal = sandbox.gfCanal(evento.id);
      return canal ? canal(evento) : {};
    },
    emFila: (tarefa) => tarefa(),
    // O Gemini simulado: o texto do pedido escolhe o que acontece.
    executar: async (job) => {
      chamadas.push(job);
      const n = chamadas.filter((c) => c.text === job.text).length;
      await new Promise((r) => setTimeout(r, 20));
      const evento = (e) => sandbox.enviarEvento({ id: job.id, ...e });
      if (job.text.includes('FALHA_DOM') && n === 1) return evento({ type: 'error', code: 'sem_editor', message: 'não achei a caixa de mensagem' });
      if (job.text.includes('SEM_LOGIN')) return evento({ type: 'error', code: 'sem_login', message: 'Entre na sua conta' });
      if (job.text.includes('SEM_FIM')) return evento({ type: 'error', code: 'tempo_esgotado', message: 'demorou' });
      return evento({ type: 'done', text: 'ECO: ' + job.text });
    },
  };
  sandbox.self = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(fs.readFileSync(path.join(raiz, 'bridge/extension/gemfix.js'), 'utf8'), sandbox, { filename: 'gemfix.js' });
  // `const` do script não vira propriedade do sandbox: pega o estado pelo nome.
  sandbox.gf = vm.runInContext('gf', sandbox);
  return { sandbox, chamadas, status, sockets };
}

// ------------------------------------------------------------------------------------------ o gemfix, de verdade

function perguntar(texto) {
  return new Promise((resolve) => {
    const proc = spawn(binario, ['ask', texto], { env: { ...process.env, GEMFIX_CONFIG: config, NO_COLOR: '1' }, cwd: pasta });
    let saida = '';
    let erro = '';
    proc.stdout.on('data', (d) => (saida += d));
    proc.stderr.on('data', (d) => (erro += d));
    const limite = setTimeout(() => proc.kill(), 40000);
    proc.on('exit', (codigo) => {
      clearTimeout(limite);
      resolve({ codigo, saida: saida.trim(), erro: erro.trim() });
    });
  });
}

const casos = [];
const caso = (nome, fn) => casos.push([nome, fn]);

caso('pergunta e resposta de ponta a ponta (a extensão conecta DEPOIS do daemon, reconectando sozinha)', async () => {
  const { sandbox, chamadas, status } = criarExtensao();
  // A extensão sobe primeiro: o gemfix ainda não existe, a conexão falha e ela tenta de novo.
  await sandbox.gfIniciar();
  const r = await perguntar('olá, gemini');
  assert.strictEqual(r.saida, 'ECO: olá, gemini', JSON.stringify(r));
  assert.strictEqual(r.codigo, 0);
  assert.strictEqual(chamadas.length, 1);
  assert.strictEqual(chamadas[0].conv, 'gemfix');
  assert.strictEqual(chamadas[0].newChat, true, 'a primeira pergunta da conexão abre uma conversa nova');
  assert.ok(status.some((s) => s.gemfix === 'conectado'));
  sandbox.gfParar(); // encerra a conexão deste caso
});

caso('falha de leitura do DOM é dom_error: o gemfix repete e a segunda tentativa funciona', async () => {
  const { sandbox, chamadas } = criarExtensao();
  await sandbox.gfIniciar();
  const r = await perguntar('FALHA_DOM por favor');
  assert.strictEqual(r.saida, 'ECO: FALHA_DOM por favor', JSON.stringify(r));
  assert.strictEqual(chamadas.length, 2, 'uma falha e uma repetição');
  assert.strictEqual(chamadas[1].newChat, false, 'a repetição continua a mesma conversa');
  sandbox.gfParar();
});

caso('sem login não é repetido: vira erro da extensão', async () => {
  const { sandbox, chamadas } = criarExtensao();
  await sandbox.gfIniciar();
  const r = await perguntar('SEM_LOGIN');
  assert.notStrictEqual(r.codigo, 0);
  assert.ok(r.erro.includes('erro da extensão') && r.erro.includes('Entre na sua conta'), r.erro);
  assert.strictEqual(chamadas.length, 1);
  sandbox.gfParar();
});

caso('tempo esgotado vira status timeout e esgota as tentativas', async () => {
  const { sandbox, chamadas } = criarExtensao();
  await sandbox.gfIniciar();
  const r = await perguntar('SEM_FIM');
  assert.notStrictEqual(r.codigo, 0);
  assert.ok(r.erro.includes('não terminou de responder no prazo'), r.erro);
  assert.strictEqual(chamadas.length, 3, '1 tentativa + 2 repetições');
  sandbox.gfParar();
});

caso('token errado: o gemfix nunca vê a extensão', async () => {
  const { sandbox, chamadas } = criarExtensao({ token: 'errado-errado-errado-errado-12' });
  await sandbox.gfIniciar();
  const proc = await new Promise((resolve) => {
    const p = spawn(binario, ['ask', 'oi'], { env: { ...process.env, GEMFIX_CONFIG: config, NO_COLOR: '1' }, cwd: pasta });
    let erro = '';
    p.stderr.on('data', (d) => (erro += d));
    setTimeout(() => {
      p.kill();
      resolve(erro);
    }, 3000);
  });
  assert.ok(proc.includes('aguardando a extensão'), proc);
  assert.strictEqual(chamadas.length, 0);
  sandbox.gfParar();
});

caso('gemfix fechado: a extensão confere a porta com /ping e não abre WebSocket (que viraria erro no chrome://extensions)', async () => {
  const fechada = net.createServer();
  await new Promise((r) => fechada.listen(0, '127.0.0.1', r));
  const porta = fechada.address().port;
  await new Promise((r) => fechada.close(r));
  const { sandbox, status, sockets } = criarExtensao({ porta });
  await sandbox.gfIniciar();
  await new Promise((r) => setTimeout(r, 1500)); // passa da primeira nova tentativa (1 s)
  assert.deepStrictEqual(sockets, []);
  assert.ok(status.some((s) => s.gemfix === 'desconectado' && String(s.gemfixDetalhe).includes('não está aberto')), JSON.stringify(status));
  sandbox.gfParar();
});

caso('sem token salvo, a extensão avisa e não tenta conectar', async () => {
  const { sandbox, status } = criarExtensao({ token: '' });
  await sandbox.gfIniciar();
  assert.ok(status.some((s) => s.gemfix === 'sem_token'));
  assert.strictEqual(sandbox.gf.ws, null);
});

caso('ping vira pong e lixo na linha é ignorado; pedido inválido vira error', async () => {
  const { sandbox } = criarExtensao();
  const enviados = [];
  sandbox.gf.ws = { readyState: 1, send: (t) => enviados.push(JSON.parse(t)) };
  sandbox.gfRecebeu('{"type":"ping"}');
  sandbox.gfRecebeu('isto não é json');
  sandbox.gfRecebeu('{"type":"desconhecido"}');
  sandbox.gfRecebeu('{"type":"ask","id":"x","prompt":"   ","timeout_s":5}');
  assert.deepStrictEqual(enviados, [{ type: 'pong' }, { type: 'error', id: 'x', message: 'pedido inválido' }]);
});

caso('o timeout_s do pedido vira o prazo do job', async () => {
  const { sandbox, chamadas } = criarExtensao();
  sandbox.gf.ws = { readyState: 1, send() {} };
  sandbox.gfPergunta({ id: 'a1', prompt: 'x', timeout_s: 1 });
  await new Promise((r) => setTimeout(r, 50));
  assert.strictEqual(chamadas[0].expirado(), false);
  await new Promise((r) => setTimeout(r, 1100));
  assert.strictEqual(chamadas[0].expirado(), true);
});

caso('toda injeção do content.js leva o seletores.js antes (aba aberta antes de a extensão ser recarregada)', async () => {
  const fonte = fs.readFileSync(path.join(raiz, 'bridge/extension/background.js'), 'utf8');
  const listas = [...fonte.matchAll(/files:\s*\[([^\]]*)\]/g)].map((m) => m[1].match(/'([^']+)'/g).map((x) => x.slice(1, -1)));
  const comContent = listas.filter((l) => l.includes('content.js'));
  assert.ok(comContent.length >= 2, 'esperava as injeções de emergência do background.js');
  for (const l of comContent) assert.ok(l.indexOf('seletores.js') !== -1 && l.indexOf('seletores.js') < l.indexOf('content.js'), `falta seletores.js antes do content.js em [${l}]`);
  const manifesto = JSON.parse(fs.readFileSync(path.join(raiz, 'bridge/extension/manifest.json'), 'utf8'));
  const js = manifesto.content_scripts[0].js;
  assert.ok(js.indexOf('seletores.js') !== -1 && js.indexOf('seletores.js') < js.indexOf('content.js'));
});

(async () => {
  let falhas = 0;
  for (const [nome, fn] of casos) {
    try {
      await fn();
      console.log(`  ok   ${nome}`);
    } catch (e) {
      falhas++;
      console.log(`  FALHOU ${nome}\n         ${(e && e.message) || e}`);
    }
  }
  fs.rmSync(pasta, { recursive: true, force: true });
  console.log(`\n${casos.length - falhas} de ${casos.length} testes do gemfix com a extensão passaram`);
  process.exit(falhas ? 1 : 0);
})();
