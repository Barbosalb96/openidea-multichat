#!/usr/bin/env node
// Testa o painel do plugin (web/index.html) num Chrome headless de verdade, com o IDE simulado: realce de sintaxe, botões
// e, principalmente, a rolagem durante o streaming. Perfil temporário; nada do seu navegador é tocado.
//
//   node scripts/test-painel.js [caminho/do/index.html] [--shots pasta]    (precisa do Google Chrome em /Applications)

'use strict';
const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');

const CHROME = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
if (!fs.existsSync(CHROME)) { console.log('pulado: precisa do Google Chrome em /Applications'); process.exit(0); }
const args = process.argv.slice(2);
const shotsAt = args.includes('--shots') ? args[args.indexOf('--shots') + 1] : null;
const page = path.resolve(args.find((a, i) => !a.startsWith('--') && args[i - 1] !== '--shots') || path.join(__dirname, '../web/index.html'));
const DEBUG = 9400 + Math.floor(Math.random() * 90);
const pasta = fs.mkdtempSync(path.join(os.tmpdir(), 'painel-'));
const dormir = (ms) => new Promise((r) => setTimeout(r, ms));

const RUST = 'use std::collections::HashMap;\n\n/// Soma dois números.\n#[derive(Debug, Clone)]\npub struct Conta<\'a> { nome: &\'a str, saldo: u64 }\n\nimpl<\'a> Conta<\'a> {\n    pub fn novo(nome: &\'a str) -> Self {\n        let mut m: HashMap<String, i32> = HashMap::new(); // mapa\n        println!("olá {}", nome);\n        Self { nome, saldo: 0xFF }\n    }\n}';
const JSON_ = '{\n  "name": "gemfix",\n  "version": "0.1.0",\n  "ok": true,\n  "n": null,\n  "deps": ["a", 2]\n}';
const PY = '@app.route("/x")\ndef f(a: int = 1) -> str:\n    """doc"""\n    return f"{a}"  # c';
const HTML = '<div class="a" id="b">\n  <!-- c -->\n  <p>Olá &amp; <b>mundo</b></p>\n</div>';
const SH = 'cargo build --release\nfor f in *.rs; do echo "$f"; done # c';
const DIFF = '-    let a = 1;\n+    let a: u32 = 2;\n     println!("{}", a);';
const PATCH = '<<<<<<< SEARCH\nfn a() -> u8 { 1 }\n=======\nfn a() -> u8 { 2 }\n>>>>>>> REPLACE';
const fence = (lang, code) => '```' + lang + '\n' + code + '\n```';
const ANSWER = ['Aqui está o código:', fence('rust', RUST), 'E a configuração:', fence('json', JSON_), fence('python', PY), fence('html', HTML), fence('bash', SH), 'Uma alteração:', fence('agent-src/main.rs', DIFF), fence('', PATCH)].join('\n\n');
const BLOCKS = [RUST, JSON_, PY, HTML, SH, DIFF, PATCH];

const casos = [];
const caso = (nome, fn) => casos.push([nome, fn]);
let cdp = null;
const ev = (expression) => cdp('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }).then((r) => {
  if (r.exceptionDetails) throw new Error('no painel: ' + (r.exceptionDetails.exception && r.exceptionDetails.exception.description || r.exceptionDetails.text));
  return r.result.value;
});

async function conectar() {
  const chrome = spawn(CHROME, ['--headless=new', `--user-data-dir=${path.join(pasta, 'perfil')}`, `--remote-debugging-port=${DEBUG}`, '--no-first-run', '--no-default-browser-check', '--window-size=460,760', 'about:blank'], { stdio: 'ignore' });
  let alvo;
  for (let i = 0; i < 60 && !alvo; i++) {
    await dormir(300);
    alvo = await fetch(`http://127.0.0.1:${DEBUG}/json/list`).then((r) => r.json()).then((l) => l.find((t) => t.type === 'page')).catch(() => null);
  }
  if (!alvo) throw new Error('o Chrome não abriu');
  const ws = new WebSocket(alvo.webSocketDebuggerUrl);
  await new Promise((r) => (ws.onopen = r));
  let id = 0; const pend = new Map(); const erros = [];
  ws.onmessage = (e) => {
    const m = JSON.parse(e.data);
    if (m.id && pend.has(m.id)) { pend.get(m.id)(m.error ? Promise.reject(new Error(JSON.stringify(m.error))) : m.result); pend.delete(m.id); }
    if (m.method === 'Runtime.exceptionThrown') erros.push(m.params.exceptionDetails.exception ? m.params.exceptionDetails.exception.description : m.params.exceptionDetails.text);
  };
  cdp = (method, params = {}) => new Promise((resolve) => { const i = ++id; pend.set(i, resolve); ws.send(JSON.stringify({ id: i, method, params })); }).then((r) => r);
  cdp.erros = erros; cdp.fechar = () => { ws.close(); chrome.kill(); };
  await cdp('Page.enable'); await cdp('Runtime.enable');
  await cdp('Emulation.setDeviceMetricsOverride', { width: 460, height: 760, deviceScaleFactor: 1, mobile: false });
  // O IDE simulado: guarda o que a página envia e deixa o teste empurrar mensagens.
  await cdp('Page.addScriptToEvaluateOnNewDocument', { source: `window.__sent = []; window.openidea = { postMessage(m){ window.__sent.push(JSON.parse(m)); }, onMessage(cb){ window.__push = (o) => cb(JSON.stringify(o)); } };` });
  await cdp('Page.navigate', { url: 'file://' + page });
  for (let i = 0; i < 40 && !(await ev('typeof window.__push === "function"').catch(() => false)); i++) await dormir(100);
}

const estado = (extra) => ({ op: 'state', locale: 'pt', providers: [{ id: 'p1', name: 'Gemini', hasKey: true, models: [{ id: 'm1', name: 'M1' }] }], provider: 'p1', model: 'm1', conversations: [], awaiting: false, targets: [{ name: 'main.rs', text: RUST }], busy: false, ...extra });
const push = (o) => ev(`window.__push(${JSON.stringify(o)})`);
const mensagens = (n) => Array.from({ length: n }, (_, i) => [{ role: 'user', text: `pergunta ${i}` }, { role: 'assistant', text: `resposta ${i}\n\n` + 'linha de texto comprida para ocupar espaço. '.repeat(8), provider: 'p1', model: 'm1' }]).flat();
const topo = () => ev('document.querySelector("#messages").scrollTop');
const fim = () => ev('(() => { const m = document.querySelector("#messages"); return m.scrollHeight - m.clientHeight; })()');
let acumulado = '';
const delta = (texto) => { acumulado += texto; return push({ op: 'delta', text: texto }); };
const roda = (dy) => cdp('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 200, y: 300, deltaX: 0, deltaY: dy });

caso('o texto de cada bloco de código continua EXATAMENTE igual (Copiar e Aplicar leem textContent)', async () => {
  await push(estado({ chat: { id: 'c1', messages: [{ role: 'user', text: 'mostre' }, { role: 'assistant', text: ANSWER, provider: 'p1', model: 'm1' }] } }));
  await dormir(150);
  await ev('document.querySelector("[data-expand=\\"1\\"]").click()'); await dormir(150);
  const textos = await ev('[...document.querySelectorAll(".pre code")].map((c) => c.textContent)');
  assert.strictEqual(textos.length, BLOCKS.length, `esperava ${BLOCKS.length} blocos, achei ${textos.length}`);
  textos.forEach((t, i) => assert.strictEqual(t, BLOCKS[i], `bloco ${i} mudou:\n${t}`));
});

caso('o código fica colorido: palavras-chave, strings, números, comentários, funções, tipos e macros', async () => {
  const cont = (cls) => ev(`document.querySelectorAll(".pre code .t-${cls}").length`);
  for (const cls of ['kw', 'str', 'num', 'com', 'fn', 'typ', 'mac', 'attr', 'prop', 'tag', 'atr', 'var']) assert.ok((await cont(cls)) > 0, `nenhum .t-${cls}`);
  const cor = (sel) => ev(`getComputedStyle(document.querySelector(${JSON.stringify(sel)})).color`);
  const kw = await cor('.pre code .t-kw'), str = await cor('.pre code .t-str'), com = await cor('.pre code .t-com');
  assert.ok(new Set([kw, str, com]).size === 3, `as cores precisam ser diferentes: ${kw} ${str} ${com}`);
  assert.strictEqual(await ev('getComputedStyle(document.querySelector(".pre code .t-com")).fontStyle'), 'italic');
});

caso('o realce chega aos PIXELS: a captura da tela tem texto roxo, verde e laranja, não só branco', async () => {
  await ev('document.querySelector("#messages").scrollTop = 0'); await dormir(150);
  const shot = await cdp('Page.captureScreenshot', { format: 'png' });
  const cores = await ev(`(async () => {
    const img = new Image(); img.src = 'data:image/png;base64,${shot.data}'; await img.decode();
    const c = document.createElement('canvas'); c.width = img.width; c.height = img.height; const g = c.getContext('2d'); g.drawImage(img, 0, 0);
    const d = g.getImageData(0, 0, c.width, c.height).data, conta = { roxo: 0, verde: 0, laranja: 0, ciano: 0 };
    for (let i = 0; i < d.length; i += 4) {
      const [r, gr, b] = [d[i], d[i + 1], d[i + 2]];
      if (Math.abs(r - 198) < 40 && Math.abs(gr - 120) < 40 && Math.abs(b - 221) < 40) conta.roxo++;
      else if (Math.abs(r - 152) < 40 && Math.abs(gr - 195) < 40 && Math.abs(b - 121) < 40) conta.verde++;
      else if (Math.abs(r - 209) < 36 && Math.abs(gr - 154) < 36 && Math.abs(b - 102) < 36) conta.laranja++;
      else if (Math.abs(r - 86) < 36 && Math.abs(gr - 182) < 36 && Math.abs(b - 194) < 36) conta.ciano++;
    }
    return conta; })()`);
  assert.ok(cores.roxo > 20 && cores.verde > 5 && cores.laranja > 5, 'só ' + JSON.stringify(cores) + ' pixels coloridos na captura');
});

caso('diff, prévia e patch ganham linhas verdes e vermelhas de largura inteira', async () => {
  assert.ok((await ev('document.querySelectorAll(".dl-add").length')) >= 2 && (await ev('document.querySelectorAll(".dl-del").length')) >= 2);
  const bg = (cls) => ev(`getComputedStyle(document.querySelector(".${cls}")).backgroundColor`);
  const [add, del] = [await bg('dl-add'), await bg('dl-del')];
  assert.notStrictEqual(add, del); assert.notStrictEqual(add, 'rgba(0, 0, 0, 0)');
  assert.strictEqual(await ev('document.querySelectorAll(".dl-dm").length'), 3, 'os 3 marcadores do patch');
  // Cada linha ocupa a largura do bloco (não só o texto).
  assert.ok(await ev('(() => { const l = document.querySelector(".dl-add"), p = l.closest("pre"); return p.clientWidth > 200 && l.getBoundingClientRect().width >= p.clientWidth - 2; })()'), 'a linha precisa estar visível e ocupar a largura do bloco');
});

caso('o tema claro troca a paleta (lido do fundo que o IDE pinta)', async () => {
  assert.strictEqual(await ev('document.documentElement.getAttribute("data-theme")'), 'dark');
  const escuro = await ev('getComputedStyle(document.querySelector(".pre code .t-str")).color');
  await ev('document.documentElement.style.setProperty("--openidea-bg", "#ffffff"); document.documentElement.style.setProperty("--openidea-fg", "#1f2328"); document.documentElement.style.setProperty("--openidea-bg-elevated", "#f3f4f6")');
  await dormir(150);
  assert.strictEqual(await ev('document.documentElement.getAttribute("data-theme")'), 'light');
  assert.notStrictEqual(await ev('getComputedStyle(document.querySelector(".pre code .t-str")).color'), escuro);
  if (shotsAt) await tirarFoto('claro');
  await ev('["--openidea-bg","--openidea-fg","--openidea-bg-elevated"].forEach((k) => document.documentElement.style.removeProperty(k))');
  await dormir(150);
  assert.strictEqual(await ev('document.documentElement.getAttribute("data-theme")'), 'dark');
});

caso('os botões são grandes, têm ícone e cor própria (aplicar, aceitar, rejeitar)', async () => {
  const caixa = (sel) => ev(`(() => { const b = document.querySelector(${JSON.stringify(sel)}); if (!b) return null; const r = b.getBoundingClientRect(), c = getComputedStyle(b); return { h: r.height, w: r.width, bg: c.backgroundColor, color: c.color, weight: c.fontWeight, before: getComputedStyle(b, "::before").content }; })()`);
  const apply = await caixa('.pre .acts button.apply'), copy = await caixa('.pre .acts button[data-copy]');
  assert.ok(apply && apply.h >= 24 && apply.weight >= 600, JSON.stringify(apply));
  assert.notStrictEqual(apply.bg, copy.bg, 'Aplicar precisa se destacar do Copiar');
  assert.ok(copy.before.includes('⧉') && apply.before.includes('✓'), 'ícones: ' + copy.before + apply.before);
  // As propostas do agente: aceitar verde, rejeitar vermelho.
  await push({ op: 'proposals', items: [{ index: 0, path: 'src/main.rs', status: 'pending', created: false }], notes: [] });
  await dormir(120);
  const ok = await caixa('.proposals button[data-papply], .pre .acts button[data-papply]'), no = await caixa('.proposals button[data-preject], .pre .acts button[data-preject]');
  if (ok && no) { assert.notStrictEqual(ok.bg, no.bg); assert.ok(ok.before.includes('✓') && no.before.includes('✕')); }
});

caso('ROLAGEM: quem está no fim acompanha o streaming', async () => {
  await push(estado({ chat: { id: 'c2', messages: mensagens(14) } }));
  await dormir(200);
  assert.ok((await fim()) > 400, 'a conversa precisa ser mais alta que a tela');
  assert.ok(Math.abs((await topo()) - (await fim())) <= 2, 'abre no fim');
  await push(estado({ busy: true, partial: 'começando', chat: { id: 'c2', messages: mensagens(14) } }));
  acumulado = 'começando';
  for (let i = 0; i < 30; i++) { await delta(`\nlinha ${i} do streaming com um texto razoavelmente comprido para quebrar linha.`); await dormir(20); }
  await dormir(120);
  assert.ok(Math.abs((await topo()) - (await fim())) <= 2, `deveria seguir o fim: topo=${await topo()} fim=${await fim()}`);
  assert.strictEqual(await ev('document.querySelector("#jump").hidden'), true, 'sem botão quando já está no fim');
});

caso('ROLAGEM: quem subiu para ler NÃO é puxado de volta enquanto a resposta chega', async () => {
  await roda(-400); await dormir(150); await roda(-400); await dormir(200);
  const lendo = await topo();
  assert.ok(lendo < (await fim()) - 100, `precisava ter subido: ${lendo} de ${await fim()}`);
  for (let i = 0; i < 40; i++) { await delta(`\nmais ${i}: o Gemini continua escrevendo enquanto você lê o que ficou para trás.`); await dormir(15); }
  await dormir(200);
  assert.ok(Math.abs((await topo()) - lendo) <= 2, `a posição de leitura mudou: ${lendo} -> ${await topo()}`);
  assert.strictEqual(await ev('document.querySelector("#jump").hidden'), false, 'o botão de ir para o fim aparece');
  assert.ok((await ev('document.querySelector("#jumptxt").textContent')).includes('chegando'), 'avisa que a resposta ainda chega');
});

caso('ROLAGEM: outros redesenhos (propostas, anexos) não jogam o leitor para o fim', async () => {
  const lendo = await topo();
  for (let i = 0; i < 5; i++) { await push({ op: 'proposals', items: [], notes: [] }); await dormir(40); }
  await dormir(150);
  assert.ok(Math.abs((await topo()) - lendo) <= 2, `um redesenho moveu a leitura: ${lendo} -> ${await topo()}`);
});

caso('ROLAGEM: o botão leva ao fim e volta a acompanhar', async () => {
  await ev('document.querySelector("#jump").click()'); await dormir(200);
  assert.ok(Math.abs((await topo()) - (await fim())) <= 2, 'foi para o fim');
  assert.strictEqual(await ev('document.querySelector("#jump").hidden'), true);
  await delta('\nmais um trecho depois de voltar ao fim, comprido o bastante para ocupar mais de uma linha na tela.'); await dormir(150);
  assert.ok(Math.abs((await topo()) - (await fim())) <= 2, 'voltou a acompanhar');
});

caso('ROLAGEM: descer com a roda até o fim volta a acompanhar sozinho', async () => {
  await roda(-300); await dormir(150);
  assert.ok((await topo()) < (await fim()) - 50);
  for (let i = 0; i < 6; i++) { await roda(600); await dormir(60); }
  await dormir(200);
  await delta('\nlinha nova depois de descer'); await dormir(150);
  assert.ok(Math.abs((await topo()) - (await fim())) <= 2, `deveria acompanhar de novo: ${await topo()} / ${await fim()}`);
});

caso('ROLAGEM: terminar a resposta não puxa quem está lendo', async () => {
  await roda(-500); await dormir(200);
  const lendo = await topo();
  // O texto final é o que foi transmitido (como no uso real): o conteúdo não encolhe.
  await push({ op: 'done', text: acumulado, provider: 'p1', model: 'm1', usage: { input: 10, output: 20 } });
  await dormir(250);
  assert.ok(Math.abs((await topo()) - lendo) <= 2, `o fim da resposta moveu a leitura: ${lendo} -> ${await topo()}`);
});

caso('poucos blocos curtos já aparecem abertos (o código colorido é o ponto); longos ficam recolhidos', async () => {
  const curto = fence('rust', 'fn a() {}\nfn b() {}');
  const longo = fence('rust', Array.from({ length: 40 }, (_, i) => `let x${i} = ${i};`).join('\n'));
  await push(estado({ chat: { id: 'c9', messages: [{ role: 'user', text: 'x' }, { role: 'assistant', text: `${curto}\n\n${fence('json', '{"a": 1}')}\n\n${longo}`, provider: 'p1', model: 'm1' }] } }));
  await dormir(150);
  const abertos = await ev('[...document.querySelectorAll(".pre")].map((p) => p.getAttribute("data-open"))');
  assert.deepStrictEqual(abertos, ['1', '1', '0']);
});

caso('sem erros de JavaScript durante todo o teste', async () => { assert.deepStrictEqual(cdp.erros, []); });

async function tirarFoto(nome) {
  fs.mkdirSync(shotsAt, { recursive: true });
  const r = await cdp('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(path.join(shotsAt, `painel-${nome}.png`), Buffer.from(r.data, 'base64'));
}

caso('CAIXA DE MENSAGEM: cresce com o texto, sem cortar nem barra horizontal, em qualquer largura e zoom', async () => {
  await push(estado({ chat: { id: 'c9', messages: [] } }));
  const medir = () => ev(`(() => { const i = document.querySelector("#input"), c = getComputedStyle(i); return { h: i.clientHeight, sh: i.scrollHeight, w: i.clientWidth, sw: i.scrollWidth, oy: c.overflowY }; })()`);
  const texto = 'linha de texto comprida para quebrar várias vezes dentro da caixa de mensagem '.repeat(4) + '\nsegunda\nterceira';
  await ev(`(() => { const i = document.querySelector("#input"); i.value = ${JSON.stringify(texto)}; i.dispatchEvent(new Event("input")); })()`);
  await dormir(100);
  for (const [largura, zoom] of [[460, 1], [300, 1], [460, 1.3], [380, 0.9]]) {
    await cdp('Emulation.setDeviceMetricsOverride', { width: largura, height: 760, deviceScaleFactor: 1, mobile: false });
    await ev(`document.documentElement.style.zoom = ${zoom}; window.dispatchEvent(new Event("resize"))`);
    await dormir(200);
    const m = await medir();
    assert.ok(m.sw <= m.w + 1, `barra horizontal em ${largura}px zoom ${zoom}: ${JSON.stringify(m)}`);
    assert.ok(m.oy === 'auto' || m.sh <= m.h + 2, `texto cortado em ${largura}px zoom ${zoom}: ${JSON.stringify(m)}`);
  }
  await ev(`(() => { const i = document.querySelector("#input"); i.value = ""; i.dispatchEvent(new Event("input")); document.documentElement.style.zoom = 1; })()`);
  await cdp('Emulation.setDeviceMetricsOverride', { width: 460, height: 760, deviceScaleFactor: 1, mobile: false });
  const vazio = await medir();
  assert.ok(vazio.h <= 44, `vazia, a caixa volta a uma linha: ${JSON.stringify(vazio)}`);
});

(async () => {
  let falhas = 0;
  try {
    await conectar();
    console.log(`painel: ${page}`);
    for (const [nome, fn] of casos) {
      try { await fn(); console.log(`  ok   ${nome}`); }
      catch (e) { falhas++; console.log(`  FALHOU ${nome}\n         ${String((e && e.message) || e).split('\n').slice(0, 4).join('\n         ')}`); }
      if (shotsAt && nome.startsWith('o código fica colorido')) { await ev('document.querySelector("#messages").scrollTop = 0'); await dormir(100); await tirarFoto('escuro'); }
    }
  } catch (e) { falhas++; console.log('FALHOU: ' + e.message); }
  finally { if (cdp) cdp.fechar(); setTimeout(() => { fs.rmSync(pasta, { recursive: true, force: true }); console.log(`\n${casos.length - falhas} de ${casos.length} testes do painel passaram`); process.exit(falhas ? 1 : 0); }, 600); }
})();
