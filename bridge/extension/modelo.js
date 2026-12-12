// Multi Chat Bridge: escolha de modelo no gemini.google.com.
//
// Só lógica pura (texto entra, texto sai), sem tocar na página. Fica separada do content.js para poder ser testada no
// Node (scripts/test-bridge.js) e para o script de fundo usar as mesmas regras. A parte que mexe na página, que depende do
// HTML do Gemini, está no content.js.

(function (raiz) {
  // "Pró", "PRO " e "pro" são o mesmo nome; acentos, pontuação e espaços extras não contam.
  function normalizar(texto) {
    return String(texto || '')
      .normalize('NFD')
      .replace(/[̀-ͯ]/g, '')
      .toLowerCase()
      .replace(/[^a-z0-9.+]+/g, ' ')
      .trim();
  }

  // A página pode estar em inglês e o plugin em português: "Fast" e "Rápido" são o mesmo modelo. Só vale para o nome
  // inteiro, nunca para parte dele ("2.5 Pro" não vira "Pro").
  const SINONIMOS = { rapido: 'rapido', fast: 'rapido', flash: 'rapido', raciocinio: 'raciocinio', thinking: 'raciocinio', think: 'raciocinio', pro: 'pro' };
  function canonico(texto) {
    const n = normalizar(texto);
    return SINONIMOS[n] || n;
  }

  // Um item do menu mostra o nome e, abaixo, uma descrição ("Respostas rápidas para..."): o nome é a primeira linha.
  function rotuloDoItem(textoBruto) {
    const linhas = String(textoBruto || '')
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean);
    return linhas[0] || '';
  }

  // Tira o que não é um modelo (vazio, texto enorme) e repetidos, mantendo a ordem da página.
  function limparOpcoes(rotulos) {
    const vistos = new Set();
    const saida = [];
    for (const r of rotulos || []) {
      const rotulo = String(r || '').trim();
      const chave = normalizar(rotulo);
      if (!rotulo || rotulo.length > 60 || vistos.has(chave)) continue;
      vistos.add(chave);
      saida.push(rotulo);
    }
    return saida;
  }

  // Qual opção o usuário quis? Igual (sem acento ou caixa); senão, a única que contém o pedido ou que ele contém.
  // Nunca adivinha entre duas: "pro" ao lado de "pro 2" e "pro max" é ambíguo, e trocar pelo modelo errado é pior que avisar.
  function escolher(opcoes, alvo) {
    const quero = normalizar(alvo);
    if (!quero) return null;
    const lista = (opcoes || []).map((o) => {
      const rotulo = typeof o === 'string' ? o : o.rotulo;
      return { o, n: normalizar(rotulo), c: canonico(rotulo) };
    });
    const igual = lista.filter((x) => x.n === quero || x.c === canonico(alvo));
    if (igual.length === 1) return igual[0].o;
    if (igual.length > 1) return null;
    const parecido = lista.filter((x) => x.n && (x.n.includes(quero) || quero.includes(x.n)));
    return parecido.length === 1 ? parecido[0].o : null;
  }

  // O botão do seletor mostra o modelo atual ("Pro"). Já está no que o usuário quer? Só se for exatamente o mesmo nome:
  // "Pro" não é "Pro 2", e na dúvida é melhor abrir o menu (clicar numa opção já marcada não muda nada).
  function mesmoModelo(atual, alvo) {
    const a = canonico(atual);
    return !!a && a === canonico(alvo);
  }

  const api = { normalizar, canonico, rotuloDoItem, limparOpcoes, escolher, mesmoModelo };
  raiz.MultichatModelo = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
