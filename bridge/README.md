# Multi Chat Bridge: Gemini on the website, answered inside OpenIDEA

> Visão geral do projeto, scripts e requisitos: veja o [README principal](../README.md). Este arquivo detalha só a ponte.

This lets the **Multi Chat** plugin ask *your own* conversation on `gemini.google.com` (your account and plan, no API
key) and show the answer in the OpenIDEA panel, without you switching to Chrome, copying or pasting.

```
OpenIDEA plugin ──HTTP──▶ local relay ◀──HTTP── Chrome extension ──types/reads──▶ gemini.google.com
 (Multi Chat)            127.0.0.1:47831         (Multi Chat Bridge)
```

* **Extension** (`extension/`): runs on `gemini.google.com` only. For each question it puts the text in the message
  box, presses send and reads the answer from the page. It does not read cookies, tokens or network traffic.
* **Relay** (`relay/relay.js`): a small Node program on `127.0.0.1`. Chrome starts it together with the extension and
  stops it when Chrome closes. It needs Node.js.
* **Plugin**: choose the provider **Gemini — site automático (extensão)**.

## Install (once)

1. Register the relay with Chrome (writes one JSON file and one launcher script, see `install.sh`):

   ```sh
   ./install.sh
   ```

2. In Chrome open `chrome://extensions`, turn on **Developer mode**, click **Load unpacked** and pick the
   `bridge/extension` folder.
3. Open `https://gemini.google.com` in Chrome and make sure you are signed in. Keep Chrome open.
4. In OpenIDEA, reload the plugin and choose **Gemini — site automático (extensão)** in the provider list.

Undo: remove the extension in `chrome://extensions` and run `./install.sh --uninstall`.

## How to know it works

* `curl -H 'X-Multichat-Client: plugin' http://127.0.0.1:47831/ping` answers `"extension": true` while Chrome and the
  extension are up.
* In OpenIDEA the first question opens or reuses a Gemini tab (in the background), and the answer streams into the chat.
  Follow-up questions continue the same Gemini conversation.

## Things to know

* **Terms of use.** This automates the Gemini web page with your own account, one question at a time and only when you
  send it from OpenIDEA. Google's terms are about automated use of its services; keep the volume human, and know the
  risk is on your account. Use the Gemini API if you need volume.
* **It depends on Gemini's page.** If Google changes the page, the extension may stop finding the message box or the
  answer. The selectors are in `extension/content.js` (`SELETORES_EDITOR`, `acharBotaoEnviar`, `respostaEmMarkdown`, and `acharSeletorModelo` for the model picker).
* **Security.** The relay only listens on `127.0.0.1`. The plugin must send a custom header and the extension is
  recognised by its `chrome-extension://` origin, so a web page cannot call it (browsers refuse the preflight and cannot
  forge that origin). Anything already running on your computer as you can still reach it.
* **Chrome must be open** with the extension enabled and a signed-in Gemini tab available.
