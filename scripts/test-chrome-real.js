#!/usr/bin/env node
// Teste com o Chrome e o Gemini DE VERDADE: abre um Chrome temporário (perfil novo, não toca no seu), carrega a
// extensão, grava o token e roda `gemfix ask` até a resposta voltar do gemini.google.com.
//
//   node scripts/test-chrome-real.js ["pergunta"]            pelo `gemfix ask`
//   node scripts/test-chrome-real.js --opencode ["pergunta"]   pelo opencode (`gemfix opencode run`), com as sessões dele isoladas
//
// Serve para saber, sem adivinhar, se o problema é o código (este teste falha) ou a configuração do seu navegador
// (este teste passa e o seu não). Faz UMA pergunta ao Gemini, sem login. Precisa do Google Chrome em /Applications e do
// binário do gemfix (cd daemon && cargo build --release).

'use strict';
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');

const raiz = path.join(__dirname, '..');
const CHROME = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const binario = ['daemon/target/release/gemfix', 'daemon/target/debug/gemfix'].map((p) => path.join(raiz, p)).find((p) => fs.existsSync(p));
if (!fs.existsSync(CHROME) || !binario) {
  console.log('pulado: precisa do Google Chrome em /Applications e do gemfix compilado (cd daemon && cargo build --release)');
  process.exit(0);
}

const argumentos = process.argv.slice(2);
const viaOpencode = argumentos.includes('--opencode');
const pergunta = argumentos.find((a) => a !== '--opencode') || 'Responda só com a palavra: pronto';
const DEBUG = 9340 + Math.floor(Math.random() * 50);
const PORTA = 47990 + Math.floor(Math.random() * 40);
const TOKEN = [...Array(32)].map(() => Math.floor(Math.random() * 16).toString(16)).join('');
const pasta = fs.mkdtempSync(path.join(os.tmpdir(), 'gemfix-chrome-'));
const config = path.join(pasta, 'config.json');
const PORTA_API = PORTA + 100;
fs.writeFileSync(config, JSON.stringify({ port: PORTA, api_port: PORTA_API, token: TOKEN, ask_timeout_s: 90 }));

const dormir = (ms) => new Promise((r) => setTimeout(r, ms));
let chrome;

// A extensão deste teste NÃO pode falar com o seu relay (127.0.0.1:47831) nem iniciar o host nativo: o relay entregaria
// a ela as perguntas que você fez no OpenIDEA. Por isso o Chrome de teste carrega uma CÓPIA da extensão em que o endereço
// do relay aponta para uma porta fechada e o nome do host nativo não existe. O resto do código é o mesmo.
function copiaIsolada() {
  const destino = path.join(pasta, 'extensao');
  fs.cpSync(path.join(raiz, 'bridge/extension'), destino, { recursive: true });
  const arquivo = path.join(destino, 'background.js');
  let codigo = fs.readFileSync(arquivo, 'utf8');
  const trocado = codigo.replace(/const PONTE = 'http:\/\/127\.0\.0\.1:47831';/, "const PONTE = 'http://127.0.0.1:9';").replace(/const HOST = 'com\.multichat\.relay';/, "const HOST = 'com.multichat.isolado.inexistente';");
  if (trocado === codigo || !trocado.includes('127.0.0.1:9') || !trocado.includes('isolado.inexistente')) throw new Error('não consegui isolar a extensão de teste do relay: o background.js mudou?');
  fs.writeFileSync(arquivo, trocado);
  return destino;
}

async function cdp(url, method, params) {
  const ws = new WebSocket(url);
  await new Promise((r, j) => ((ws.onopen = r), (ws.onerror = j)));
  return new Promise((resolve, reject) => {
    ws.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.id === 1) {
        ws.close();
        m.error ? reject(new Error(JSON.stringify(m.error))) : resolve(m.result);
      }
    };
    ws.send(JSON.stringify({ id: 1, method, params }));
  });
}

async function principal() {
  chrome = spawn(CHROME, ['--headless=new', `--user-data-dir=${path.join(pasta, 'perfil')}`, `--remote-debugging-port=${DEBUG}`, '--enable-unsafe-extension-debugging', '--no-first-run', '--no-default-browser-check', 'about:blank'], { stdio: 'ignore' });
  let versao;
  for (let i = 0; i < 60 && !versao; i++) {
    await dormir(500);
    versao = await fetch(`http://127.0.0.1:${DEBUG}/json/version`).then((r) => r.json()).catch(() => null);
  }
  if (!versao) throw new Error('o Chrome não abriu');
  console.log(`Chrome ${versao.Browser}`);

  const { id } = await cdp(versao.webSocketDebuggerUrl, 'Extensions.loadUnpacked', { path: copiaIsolada() });
  console.log(`extensão carregada (${id})`);

  let sw;
  for (let i = 0; i < 40 && !sw; i++) {
    await dormir(250);
    const alvos = await fetch(`http://127.0.0.1:${DEBUG}/json/list`).then((r) => r.json());
    sw = alvos.find((t) => t.type === 'service_worker' && t.url.includes(id));
  }
  if (!sw) throw new Error('o service worker da extensão não subiu');
  const salvar = `chrome.storage.local.set({gemfix:{token:'${TOKEN}',porta:${PORTA}}}).then(()=>'ok')`;
  await cdp(sw.webSocketDebuggerUrl, 'Runtime.evaluate', { expression: salvar, awaitPromise: true });
  console.log(`token salvo; ${viaOpencode ? 'gemfix opencode run' : 'gemfix ask'} (extensão na porta ${PORTA}${viaOpencode ? `, API na ${PORTA_API}` : ''}): "${pergunta}"`);

  const resposta = await new Promise((resolve) => {
    const comando = viaOpencode ? ['opencode', 'run', '-m', 'gemfix/gemini-web', pergunta] : ['ask', pergunta];
    // As sessões do opencode ficam numa pasta temporária: o seu histórico não é tocado.
    const ambiente = { ...process.env, GEMFIX_CONFIG: config, NO_COLOR: '1', XDG_DATA_HOME: path.join(pasta, 'dados') };
    const p = spawn(binario, comando, { env: ambiente, cwd: pasta });
    let saida = '';
    let erro = '';
    p.stdout.on('data', (d) => (saida += d));
    p.stderr.on('data', (d) => (erro += d));
    const limite = setTimeout(() => p.kill(), 180000);
    p.on('exit', (codigo) => {
      clearTimeout(limite);
      resolve({ codigo, saida: saida.trim(), erro: erro.trim() });
    });
  });
  if (resposta.codigo !== 0) throw new Error(`o gemfix falhou: ${resposta.erro}`);
  console.log(`\nresposta do Gemini:\n${resposta.saida}\n\nOK: extensão, WebSocket, gemfix${viaOpencode ? ', opencode' : ''} e página do Gemini funcionam neste Chrome.`);
}

principal()
  .catch((e) => {
    console.log(`\nFALHOU: ${e.message}`);
    process.exitCode = 1;
  })
  .finally(() => {
    if (chrome) chrome.kill();
    setTimeout(() => {
      fs.rmSync(pasta, { recursive: true, force: true });
      process.exit(process.exitCode || 0);
    }, 800);
  });
