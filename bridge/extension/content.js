// Multi Chat Bridge: script de conteúdo para gemini.google.com.
//
// Faz o que você faria à mão, uma vez por pergunta vinda do OpenIDEA: coloca o texto na caixa de mensagem, envia e lê a
// resposta conforme ela aparece. Lê só o que está na página e entrega ao script de fundo desta extensão. Nunca toca em
// cookies, armazenamento ou requisições de rede da página.
//
// O Gemini muda o HTML sem aviso. Por isso cada elemento é procurado por VÁRIOS caminhos (seletores, ícones, rótulos em
// vários idiomas, posição na tela), do mais específico ao mais genérico. Se um deles quebrar, os outros seguram.

(() => {
  // ------------------------------------------------------------------------------------- utilitários

  const visivel = (el) => !!el && el.isConnected && (el.offsetParent !== null || el.getClientRects().length > 0);
  const todos = (seletor, raiz = document) => [...raiz.querySelectorAll(seletor)];
  const squash = (t) => t.replace(/\s+/g, ' ').trim();

  // O nome do ícone (Material Icons) não muda com o idioma da interface; o rótulo muda.
  function iconeDe(botao) {
    const icone = botao.querySelector('mat-icon, [fonticon], .material-symbols-outlined, .google-symbols');
    if (!icone) return '';
    return (icone.getAttribute('fonticon') || icone.textContent || '').trim();
  }
  const rotuloDe = (el) => `${el.getAttribute('aria-label') || ''} ${el.getAttribute('title') || ''} ${el.getAttribute('data-tooltip') || ''}`.trim();

  // ------------------------------------------------------------------------------------- localização de elementos

  const SELETORES_EDITOR = [
    'rich-textarea .ql-editor[role="textbox"]',
    'rich-textarea [contenteditable="true"]',
    '.ql-editor[contenteditable="true"]',
    '[role="textbox"][contenteditable="true"]',
    'div[contenteditable="true"][aria-label]',
    'textarea[aria-label]',
  ];

  function acharEditor() {
    for (const s of SELETORES_EDITOR) {
      const achados = todos(s).filter(visivel);
      if (achados.length) return achados[achados.length - 1];
    }
    // Último recurso: o campo editável visível mais baixo da tela que não esteja dentro de uma resposta.
    const candidatos = todos('[contenteditable="true"], textarea')
      .filter((el) => visivel(el) && !el.closest('model-response, user-query'))
      .sort((a, b) => b.getBoundingClientRect().top - a.getBoundingClientRect().top);
    return candidatos[0] || null;
  }

  const ICONES_ENVIAR = ['arrow_upward', 'send', 'send_spark', 'north'];
  const ROTULO_ENVIAR = /\b(enviar|send|submit|enviar mensagem|send message)\b/i;
  const NAO_ENVIAR = /arquivo|file|drive|upload|anexo|attach|ferramenta|tool/i;

  function acharBotaoEnviar() {
    const botoes = todos('button').filter(visivel);
    const livres = botoes.filter((b) => !NAO_ENVIAR.test(rotuloDe(b)));
    return (
      livres.find((b) => ICONES_ENVIAR.includes(iconeDe(b))) ||
      livres.find((b) => ROTULO_ENVIAR.test(rotuloDe(b))) ||
      livres.find((b) => /send/i.test(`${b.className} ${b.getAttribute('data-test-id') || ''}`)) ||
      livres.find((b) => b.type === 'submit') ||
      null
    );
  }

  const ICONES_PARAR = ['stop', 'stop_circle', 'stop_fill'];
  const ROTULO_PARAR = /\b(parar|interromper|stop|cancel|cancelar)\b/i;

  function acharBotaoParar() {
    const botoes = todos('button').filter(visivel);
    return (
      botoes.find((b) => ICONES_PARAR.includes(iconeDe(b))) ||
      botoes.find((b) => ROTULO_PARAR.test(rotuloDe(b)) && !NAO_ENVIAR.test(rotuloDe(b))) ||
      botoes.find((b) => /stop/i.test(`${b.className} ${b.getAttribute('data-test-id') || ''}`)) ||
      null
    );
  }

  const SELETORES_RESPOSTA = ['model-response', '[data-test-id="model-response"]', '.model-response', 'response-container', 'message-content'];

  // As respostas do modelo, da mais antiga para a mais nova.
  function respostas() {
    for (const s of SELETORES_RESPOSTA) {
      const achados = todos(s).filter((el) => !el.parentElement || !el.parentElement.closest(s));
      if (achados.length) return achados;
    }
    return [];
  }

  // Os botões de copiar/curtir só aparecem quando a resposta terminou.
  function temAcoes(resposta) {
    if (!resposta) return false;
    if (resposta.querySelector('message-actions, [data-test-id*="action"], [class*="response-actions"], .response-footer')) return true;
    return todos('button', resposta).some((b) => ['content_copy', 'thumb_up', 'thumb_down'].includes(iconeDe(b)));
  }

  // ------------------------------------------------------------------------------------- erros do Gemini

  const PADROES_ERRO = [
    { codigo: 'limite_de_uso', re: /limite de uso|atingiu (o|seu) limite|usage limit|reached (your|the|a) (usage )?limit|cota|quota|muitas solicita|too many requests|rate limit|volte mais tarde|come back later|exceeded/i },
    { codigo: 'erro_do_gemini', re: /algo deu errado|something went wrong|n[aã]o foi poss[ií]vel|couldn.?t (complete|process|generate)|ocorreu um erro|unexpected error|erro inesperado|tente novamente|try again/i },
  ];
  const SELETORES_AVISO = 'mat-snack-bar-container, snack-bar-container, simple-snack-bar, [role="alert"], [role="status"], [class*="error-message"], [class*="error-container"], [class*="snackbar"], [class*="banner"]';

  const classificar = (texto) => {
    for (const p of PADROES_ERRO) if (p.re.test(texto)) return p.codigo;
    return null;
  };

  // Procura um erro visível: avisos (snackbars, banners) e respostas curtas que são só uma mensagem de erro.
  function lerErro(ultimaResposta) {
    if (!acharEditor() && (location.hostname === 'accounts.google.com' || todos('button, a').some((b) => /^(fazer login|entrar|sign in|log in)$/i.test(squash(b.innerText || ''))))) {
      return { codigo: 'sem_login', mensagem: 'Você não está logado no Gemini. Entre na sua conta em gemini.google.com e tente de novo.' };
    }
    for (const aviso of todos(SELETORES_AVISO).filter(visivel)) {
      const texto = squash(aviso.innerText || '');
      const codigo = texto && texto.length < 400 && classificar(texto);
      if (codigo) return { codigo, mensagem: texto };
    }
    const texto = ultimaResposta ? squash(ultimaResposta.innerText || '') : '';
    if (texto && texto.length < 300) {
      const codigo = classificar(texto);
      if (codigo) return { codigo, mensagem: texto };
    }
    return null;
  }

  // ------------------------------------------------------------------------------------- DOM -> Markdown

  const SKIP = new Set(['BUTTON', 'MAT-ICON', 'SVG', 'STYLE', 'SCRIPT', 'GEM-ICON-BUTTON', 'GEM-ICON', 'MAT-MENU']);
  const SKIP_TAGS = new Set([
    'SOURCES-LIST',
    'MESSAGE-ACTIONS',
    'THINKING-OVERLAY',
    'ELECTION-INFO-DISCLAIMER',
    'FINANCE-INFO-DISCLAIMER',
    'SENSITIVE-MEMORIES-BANNER',
    'FREEMIUM-RAG-DISCLAIMER',
  ]);

  function inline(node) {
    let out = '';
    for (const n of node.childNodes) out += inlineNode(n);
    return out;
  }

  function inlineNode(n) {
    if (n.nodeType === Node.TEXT_NODE) return n.textContent.replace(/\s+/g, ' ');
    if (n.nodeType !== Node.ELEMENT_NODE) return '';
    const tag = n.tagName;
    if (SKIP.has(tag) || SKIP_TAGS.has(tag)) return '';
    switch (tag) {
      case 'STRONG':
      case 'B':
        return `**${inline(n).trim()}**`;
      case 'EM':
      case 'I':
        return `*${inline(n).trim()}*`;
      case 'CODE':
        return '`' + n.textContent + '`';
      case 'BR':
        return '\n';
      case 'ACTION': {
        // O Gemini renderiza <action .../> fora de um bloco de código como elemento HTML desconhecido, e o texto dele some.
        // Uma leitura não tem corpo, então dá para recriar a tag com segurança. (A tag <action ... /> não fecha em HTML: o
        // que vem depois fica dentro dela, por isso o texto interno volta logo após.) Escrever e editar arquivos só é
        // confiável dentro de um bloco de código, porque aqui os espaços do conteúdo seriam colapsados.
        if (n.getAttribute('type') === 'read_file') {
          const path = (n.getAttribute('path') || '').replace(/["<>]/g, '');
          return `\n<action type="read_file" path="${path}" />\n` + inline(n);
        }
        return inline(n);
      }
      case 'A': {
        const text = inline(n).trim();
        const href = n.getAttribute('href') || '';
        return /^https?:/.test(href) && text ? `[${text}](${href})` : text;
      }
      default:
        return inline(n);
    }
  }

  function codeBlock(el) {
    const label = el.querySelector('.code-block-decoration');
    // O Gemini rotula blocos sem linguagem como "Snippet de código": isso não é uma linguagem. E acentos ou espaços na
    // etiqueta quebram a cerca ``` no Markdown, então só ficam letras ASCII, números e + # . -
    const bruto = ((label && label.innerText) || '').trim().toLowerCase();
    const lang = /snippet|c[oó]digo|code|texto|plain/.test(bruto) && !/^[a-z0-9+#.-]+$/.test(bruto)
      ? ''
      : bruto.replace(/[^a-z0-9+#.-]/g, '');
    const code = el.querySelector('pre code') || el.querySelector('pre') || el.querySelector('code');
    const text = (code ? code.textContent : el.textContent).replace(/\n+$/, '');
    return '```' + lang + '\n' + text + '\n```';
  }

  function list(el, depth) {
    const ordered = el.tagName === 'OL';
    let i = Number(el.getAttribute('start') || 1);
    const lines = [];
    for (const li of el.children) {
      if (li.tagName !== 'LI') continue;
      const bullet = ordered ? `${i++}. ` : '- ';
      const pad = '  '.repeat(depth);
      const parts = blocks(li, depth + 1).split('\n\n').filter(Boolean);
      const first = (parts.shift() || '').replace(/\n/g, '\n' + pad + '  ');
      lines.push(pad + bullet + first);
      for (const p of parts) lines.push(p.split('\n').map((l) => pad + '  ' + l).join('\n'));
    }
    return lines.join('\n');
  }

  function table(el) {
    const rows = [...el.querySelectorAll('tr')].map((tr) =>
      [...tr.children].map((c) => inline(c).trim().replace(/\|/g, '\\|').replace(/\n/g, ' ')),
    );
    if (!rows.length) return '';
    const width = Math.max(...rows.map((r) => r.length));
    const pad = (r) => '| ' + Array.from({ length: width }, (_, i) => r[i] || '').join(' | ') + ' |';
    return [pad(rows[0]), '| ' + Array(width).fill('---').join(' | ') + ' |', ...rows.slice(1).map(pad)].join('\n');
  }

  function blocks(el, depth = 0) {
    const out = [];
    let run = '';
    const flush = () => {
      const t = run.trim();
      if (t) out.push(t);
      run = '';
    };
    for (const n of el.childNodes) {
      if (n.nodeType === Node.ELEMENT_NODE) {
        const tag = n.tagName;
        if (SKIP.has(tag) || SKIP_TAGS.has(tag)) continue;
        if (tag === 'CODE-BLOCK' || (tag === 'PRE' && !n.closest('code-block'))) {
          flush();
          out.push(codeBlock(n));
          continue;
        }
        if (/^H[1-6]$/.test(tag)) {
          flush();
          out.push('#'.repeat(Number(tag[1])) + ' ' + inline(n).trim());
          continue;
        }
        if (tag === 'P') {
          flush();
          out.push(inline(n).trim());
          continue;
        }
        if (tag === 'UL' || tag === 'OL') {
          flush();
          out.push(list(n, depth));
          continue;
        }
        if (tag === 'BLOCKQUOTE') {
          flush();
          out.push(blocks(n, depth).split('\n').map((l) => '> ' + l).join('\n'));
          continue;
        }
        if (tag === 'TABLE') {
          flush();
          out.push(table(n));
          continue;
        }
        if (tag === 'HR') {
          flush();
          out.push('---');
          continue;
        }
        if (['DIV', 'SECTION', 'RESPONSE-ELEMENT', 'STRUCTURED-CONTENT-CONTAINER', 'MESSAGE-CONTENT', 'MODEL-RESPONSE-CONTENT', 'RESPONSE-CONTAINER', 'LI'].includes(tag) || tag.includes('-')) {
          flush();
          const inner = blocks(n, depth);
          if (inner) out.push(inner);
          continue;
        }
      }
      run += inlineNode(n);
    }
    flush();
    return out.join('\n\n');
  }

  function respostaEmMarkdown(response) {
    const root = response.querySelector('.markdown') || response.querySelector('message-content') || response;
    return blocks(root).trim();
  }

  // ------------------------------------------------------------------------------------- passos
  //
  // Cada passo é imediato e não usa temporizadores: uma aba do Gemini em segundo plano é desacelerada pelo Chrome, então
  // o ritmo (esperar, tentar de novo) fica com o script de fundo, que não é desacelerado.

  // Esvazia a caixa de mensagem. Numa aba que não está na frente, focus() e selectAll podem não pegar, e isso já deixou
  // texto antigo na caixa e enviou a pergunta várias vezes: por isso confere e, se preciso, reconstrói o conteúdo.
  function limparEditor(editor) {
    editor.focus();
    const sel = window.getSelection();
    sel.removeAllRanges();
    const faixa = document.createRange();
    faixa.selectNodeContents(editor);
    sel.addRange(faixa);
    document.execCommand('delete');
    if (squash(editor.innerText || editor.value || '') !== '') {
      if ('value' in editor && editor.tagName === 'TEXTAREA') {
        editor.value = '';
        editor.dispatchEvent(new Event('input', { bubbles: true }));
      } else {
        editor.innerHTML = '<p><br></p>';
        editor.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'deleteContent' }));
      }
    }
    return squash(editor.innerText || editor.value || '') === '';
  }

  const conteudoDe = (editor) => squash(editor.innerText || editor.value || '');

  // A caixa deve conter exatamente a pergunta antes de enviar, nunca algo a mais. Devolvem se a caixa JÁ contém o texto:
  // o editor do Gemini às vezes só processa o texto colado um instante depois, e então o script de fundo confere de novo
  // (comando "conferir") em vez de supor que deu certo ou errado.
  function colarTexto(editor, texto) {
    if (!limparEditor(editor)) return false;
    // Um evento de colar é como o editor aceita texto grande, de várias linhas, rapidamente e mantendo as quebras.
    const dados = new DataTransfer();
    dados.setData('text/plain', texto);
    editor.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dados, bubbles: true, cancelable: true }));
    return conteudoDe(editor) === squash(texto);
  }

  // Alternativa mais lenta: digitar o texto pelo comando de inserção.
  function digitarTexto(editor, texto) {
    if (!limparEditor(editor)) return false;
    editor.focus();
    document.execCommand('insertText', false, texto);
    return conteudoDe(editor) === squash(texto);
  }

  function apertarEnter() {
    const editor = acharEditor();
    if (!editor) return false;
    editor.focus();
    for (const tipo of ['keydown', 'keypress', 'keyup']) {
      editor.dispatchEvent(new KeyboardEvent(tipo, { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true }));
    }
    return true;
  }

  // Retrato do estado da página para o script de fundo decidir o que fazer.
  function retrato(antes) {
    const lista = respostas();
    const atual = lista[lista.length - 1];
    const gerando = !!acharBotaoParar();
    return {
      ok: true,
      editor: !!acharEditor(),
      quantidade: lista.length,
      comecou: lista.length > Number(antes || 0),
      texto: atual ? respostaEmMarkdown(atual) : '',
      terminou: !!atual && temAcoes(atual) && !gerando,
      gerando,
      erro: lerErro(atual),
    };
  }

  // MutationObserver: em vez de perguntar a cada instante, a página avisa quando algo muda. Os callbacks de
  // MutationObserver não são desacelerados em abas em segundo plano como os temporizadores.
  let observador = null;
  let ultimoAviso = 0;
  let pendente = false;
  let antesObservado = 0;

  function avisar() {
    const agora = Date.now();
    if (agora - ultimoAviso < 120) {
      pendente = true; // o próximo aviso, ou a consulta de segurança do script de fundo, pega esta mudança
      return;
    }
    ultimoAviso = agora;
    pendente = false;
    try {
      chrome.runtime.sendMessage({ target: 'multichat-bridge-bg', tipo: 'pagina', retrato: retrato(antesObservado) }).catch(() => {});
    } catch (e) {
      /* contexto da extensão invalidado (extensão recarregada): o script novo assume */
    }
  }

  function observar(antes) {
    pararObservacao();
    antesObservado = antes;
    observador = new MutationObserver(avisar);
    observador.observe(document.body, { childList: true, subtree: true, characterData: true, attributes: true, attributeFilter: ['class', 'disabled', 'aria-label', 'aria-disabled'] });
    avisar();
  }

  function pararObservacao() {
    if (observador) observador.disconnect();
    observador = null;
    pendente = false;
  }

  function tratar(msg) {
    switch (msg && msg.cmd) {
      case 'ping':
        return { ok: true };
      case 'begin': {
        const editor = acharEditor();
        if (!editor) return { ok: false, motivo: 'sem_editor', erro: lerErro(null) };
        const antes = respostas().length;
        const texto = String(msg.texto || '');
        const conferido = msg.modo === 'digitar' ? digitarTexto(editor, texto) : colarTexto(editor, texto);
        return { ok: true, antes, conferido };
      }
      case 'conferir': {
        const editor = acharEditor();
        return { ok: !!editor && conteudoDe(editor) === squash(String(msg.texto || '')) };
      }
      case 'click-send': {
        const botao = acharBotaoEnviar();
        if (!botao || botao.disabled || botao.getAttribute('aria-disabled') === 'true') return { ok: false, motivo: 'sem_botao' };
        botao.click();
        return { ok: true };
      }
      case 'press-enter':
        return { ok: apertarEnter() };
      case 'state':
        return retrato(msg.antes);
      case 'watch':
        observar(Number(msg.antes || 0));
        return { ok: true };
      case 'unwatch':
        pararObservacao();
        return { ok: true };
      case 'stop': {
        const parar = acharBotaoParar();
        if (parar) parar.click();
        return { ok: !!parar };
      }
      default:
        return { ok: false, motivo: 'comando_desconhecido' };
    }
  }

  // Se a extensão foi recarregada ou instalada sobre uma aba aberta, injetamos de novo: tira o ouvinte anterior antes
  // (ele pode pertencer a um contexto morto, então isso pode lançar erro).
  const ouvinte = (msg, _remetente, responder) => {
    if (!msg || msg.target !== 'multichat-bridge') return false;
    try {
      responder(tratar(msg));
    } catch (e) {
      responder({ ok: false, motivo: 'excecao', mensagem: String((e && e.message) || e) });
    }
    return false;
  };
  try {
    if (window.__multichatOuvinte) chrome.runtime.onMessage.removeListener(window.__multichatOuvinte);
    if (window.__multichatParar) window.__multichatParar();
  } catch (e) {
    /* contexto morto */
  }
  window.__multichatOuvinte = ouvinte;
  window.__multichatParar = pararObservacao;
  chrome.runtime.onMessage.addListener(ouvinte);

  // Exposto só para conferir o conversor e os seletores pelo console da página durante o desenvolvimento.
  window.__multichatBridgeTest = { respostaEmMarkdown, acharEditor, acharBotaoEnviar, acharBotaoParar, respostas, temAcoes, lerErro, retrato, tratar };
})();
