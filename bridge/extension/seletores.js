// Multi Chat Bridge: TODOS os seletores do DOM do Gemini, num arquivo só.
//
// O Gemini muda o HTML sem aviso. Quando algo parar de funcionar (não acha a caixa de mensagem, não detecta o fim da
// resposta, não troca de modelo), é aqui que se ajusta. Cada lista vai do seletor mais específico ao mais genérico:
// o content.js tenta na ordem e usa o primeiro que achar. Só seletores CSS; a lógica fica no content.js.
//
// Carregado antes do content.js (veja manifest.json) e exposto como `MC_SELETORES`.

self.MC_SELETORES = {
  // A caixa onde a pergunta é digitada.
  editor: [
    'rich-textarea .ql-editor[role="textbox"]',
    'rich-textarea [contenteditable="true"]',
    '.ql-editor[contenteditable="true"]',
    '[role="textbox"][contenteditable="true"]',
    'div[contenteditable="true"][aria-label]',
    'textarea[aria-label]',
  ],

  // Cada resposta do modelo, da mais específica à mais genérica.
  resposta: ['model-response', '[data-test-id="model-response"]', '.model-response', 'response-container', 'message-content'],

  // Os botões de copiar/curtir da resposta: só aparecem quando ela TERMINOU. É o sinal de fim da resposta.
  acoesDaResposta: 'message-actions, [data-test-id*="action"], [class*="response-actions"], .response-footer',

  // Avisos e erros da página (limite de uso, "algo deu errado").
  aviso:
    'mat-snack-bar-container, snack-bar-container, simple-snack-bar, [role="alert"], [role="status"], [class*="error-message"], [class*="error-container"], [class*="snackbar"], [class*="banner"]',

  // O botão que abre o menu de modelos, perto da caixa de mensagem.
  modelo: [
    '[data-test-id="bard-mode-menu-button"]',
    'button[data-test-id*="mode-menu"]',
    'button[data-test-id*="model-picker"]',
    'button[data-test-id*="model-selector"]',
    'button[data-test-id*="model-menu"]',
  ],

  // O menu aberto e os itens dele.
  painel: '[role="menu"], .mat-mdc-menu-panel, [role="listbox"], .cdk-overlay-pane, mat-bottom-sheet-container, [role="dialog"]',
  item: '[role="menuitem"], [role="menuitemradio"], [role="option"], button.mat-mdc-menu-item, mat-option, .mat-mdc-option, [data-test-id^="bard-mode-option"], [data-test-id*="mode-option"], [data-test-id*="model-option"]',

  // Qualquer coisa clicável (para achar o seletor de modelo pela posição e pelo texto).
  clicaveis: 'button, [role="button"], [role="combobox"], mat-select, [aria-haspopup], [tabindex="0"]',

  // As mensagens da conversa (do modelo e do usuário): o que NÃO conta como um botão da barra de entrada.
  mensagens: 'model-response, user-query',

  // A cortina que fica atrás de um menu aberto (clicar nela fecha o menu).
  fundoDoMenu: '.cdk-overlay-backdrop',

  // Ícone do Material dentro de um botão.
  icone: 'mat-icon, [fonticon], .material-symbols-outlined, .google-symbols',
};
