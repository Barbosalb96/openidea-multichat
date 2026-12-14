#!/usr/bin/env node
// Multi Chat bridge relay.
//
// A tiny local HTTP server between two clients that cannot talk to each other directly:
//   - the Multi Chat plugin inside OpenIDEA (it can make HTTP requests but cannot listen), and
//   - the Multi Chat Chrome extension (it types the question on gemini.google.com and reads the answer back).
//
// Chrome starts this file as a native messaging host together with the extension (see install.sh), so it lives as
// long as Chrome does. It keeps everything in memory, listens on 127.0.0.1 only and exits when Chrome closes stdin.
//
// Who may call what:
//   plugin    -> /ping /ask /result /cancel   needs the header  X-Multichat-Client: plugin
//   extension -> /job /event /hello           needs an Origin of chrome-extension://...
// A web page cannot send either: a custom header triggers a CORS preflight this server refuses, and a page cannot
// forge the Origin header of an extension.

'use strict';
const http = require('http');
const crypto = require('crypto');

const fs = require('fs');
const os = require('os');
const path_ = require('path');
const LOG_FILE = process.env.MULTICHAT_LOG || path_.join(os.tmpdir(), 'multichat-relay.log');
function log(line) {
  try {
    fs.appendFileSync(LOG_FILE, `${new Date().toISOString()} ${line}\n`);
    // keep it small
    if (fs.statSync(LOG_FILE).size > 256 * 1024) fs.writeFileSync(LOG_FILE, '');
  } catch (e) {
    /* logging must never break the relay */
  }
}

const PORT = Number(process.env.MULTICHAT_PORT || 47831);
const HOST = '127.0.0.1';
const MAX_BODY = 8 * 1024 * 1024; // a pasted file can be large
const JOB_TTL_MS = 30 * 60 * 1000;

/** @type {Map<string, any>} */
const jobs = new Map();
const queue = []; // ids waiting for the extension

// Chrome restarts this process whenever the extension's native port drops (the extension is reloaded, its service
// worker restarts, Chrome restarts it). The jobs live on disk too, so a restart does not turn the plugin's next
// /result into "unknown job": the answer that was streaming, or the question still in the queue, survives.
const STATE_FILE = process.env.MULTICHAT_STATE || path_.join(os.tmpdir(), `multichat-relay-jobs-${PORT}.json`);
let saveTimer = null;

function saveNow() {
  if (saveTimer) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  try {
    const tmp = `${STATE_FILE}.${process.pid}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify({ jobs: [...jobs.values()], queue }), { mode: 0o600 });
    fs.renameSync(tmp, STATE_FILE);
  } catch (e) {
    log(`could not save the jobs: ${(e && e.message) || e}`);
  }
}

function scheduleSave() {
  if (!saveTimer) saveTimer = setTimeout(saveNow, 250);
}

function loadState() {
  let saved;
  try {
    saved = JSON.parse(fs.readFileSync(STATE_FILE, 'utf8'));
  } catch (e) {
    return 0; // first start, or nothing worth keeping
  }
  const now = Date.now();
  for (const job of Array.isArray(saved.jobs) ? saved.jobs : []) {
    if (job && typeof job.id === 'string' && now - Number(job.createdAt || 0) <= JOB_TTL_MS) jobs.set(job.id, job);
  }
  for (const id of Array.isArray(saved.queue) ? saved.queue : []) {
    const job = jobs.get(id);
    if (job && job.status === 'queued' && !queue.includes(id)) queue.push(id);
  }
  return jobs.size;
}

// The extension asks for a new job only when it is idle (it answers one question at a time). A job still "running"
// at that moment was lost with the extension (reloaded or restarted mid-answer): tell the plugin now, instead of
// letting it wait for an answer that will never come.
//
// Only the instance that OWNS the job can have lost it. More than one browser can run the extension at once (two
// profiles, Chrome and Brave, a test browser): a second instance asking for work says nothing about the first one's job.
// Instances that send no id (older extensions) share the owner "", which is the old single-extension behaviour.
function failOrphans(who) {
  for (const job of jobs.values()) {
    if (job.status !== 'running' || (job.owner || '') !== who) continue;
    job.error = 'A resposta foi interrompida: a extensão do Chrome reiniciou no meio dela (por exemplo, ao ser recarregada). Pergunte de novo.';
    job.code = 'interrompido';
    job.phase = 'error';
    job.status = 'done';
    job.done = true;
    log(`job ${job.id.slice(0, 8)} was running when the extension came back idle: marked as interrupted`);
    scheduleSave();
  }
}
const waiters = []; // pending long-polls from the extensions: {res, timer, who}
let extensionSeenAt = 0;
let extensionInfo = {};

function send(res, status, body, headers = {}) {
  const payload = body === undefined ? '' : JSON.stringify(body);
  res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store', ...headers });
  res.end(payload);
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    let size = 0;
    const chunks = [];
    req.on('data', (c) => {
      size += c.length;
      if (size > MAX_BODY) {
        reject(new Error('body too large'));
        req.destroy();
        return;
      }
      chunks.push(c);
    });
    req.on('end', () => {
      try {
        const raw = Buffer.concat(chunks).toString('utf8');
        resolve(raw ? JSON.parse(raw) : {});
      } catch (e) {
        reject(new Error('bad json'));
      }
    });
    req.on('error', reject);
  });
}

function fromExtension(req) {
  const ok = /^chrome-extension:\/\/[a-p]{32}$/.test(req.headers.origin || '');
  if (!ok) log(`refused ${req.method} ${req.url} as extension: origin=${JSON.stringify(req.headers.origin || null)}`);
  return ok;
}
function fromPlugin(req) {
  const ok = req.headers['x-multichat-client'] === 'plugin';
  if (!ok) log(`refused ${req.method} ${req.url} as plugin: header=${JSON.stringify(req.headers['x-multichat-client'] || null)}`);
  return ok;
}

function handOutJob(who) {
  while (queue.length) {
    const id = queue.shift();
    const job = jobs.get(id);
    if (job && job.status === 'queued') {
      job.status = 'running';
      job.owner = who;
      job.phase = 'picked';
      job.startedAt = Date.now();
      scheduleSave();
      return { id: job.id, conv: job.conv, text: job.text, newChat: job.newChat, kind: job.kind, meta: job.meta };
    }
  }
  return null;
}

function wake() {
  while (waiters.length) {
    const waiter = waiters[0];
    const job = handOutJob(waiter.who);
    if (!job) return;
    waiters.shift();
    log(`job ${job.id.slice(0, 8)} handed to the waiting extension`);
    clearTimeout(waiter.timer);
    send(waiter.res, 200, job, corsFor(waiter.res.req));
  }
}

function corsFor(req) {
  const origin = req && req.headers && req.headers.origin;
  return origin && fromExtension(req)
    ? { 'Access-Control-Allow-Origin': origin, Vary: 'Origin' }
    : {};
}

function cleanup() {
  const now = Date.now();
  let removed = false;
  for (const [id, job] of jobs) {
    if (now - job.createdAt > JOB_TTL_MS) {
      jobs.delete(id);
      removed = true;
    }
  }
  if (removed) scheduleSave();
}
setInterval(cleanup, 60 * 1000).unref();

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://${HOST}:${PORT}`);
  const path = url.pathname;

  // CORS preflight: only the extension is ever allowed.
  if (req.method === 'OPTIONS') {
    if (fromExtension(req)) {
      return send(res, 204, undefined, {
        'Access-Control-Allow-Origin': req.headers.origin,
        'Access-Control-Allow-Methods': 'GET, POST',
        'Access-Control-Allow-Headers': 'Content-Type',
        'Access-Control-Max-Age': '600',
        Vary: 'Origin',
      });
    }
    return send(res, 403, { error: 'forbidden' });
  }

  try {
    // ---------------- plugin side ----------------
    if (path === '/ping' && (req.method === 'GET' || req.method === 'POST')) {
      if (!(req.headers['x-multichat-client'] === 'plugin') && !fromExtension(req)) return send(res, 403, { error: 'forbidden' });
      return send(
        res,
        200,
        {
          ok: true,
          extension: Date.now() - extensionSeenAt < 40 * 1000,
          extensionSeenAgoMs: extensionSeenAt ? Date.now() - extensionSeenAt : null,
          info: extensionInfo,
        },
        corsFor(req),
      );
    }

    if (path === '/ask' && req.method === 'POST') {
      if (!fromPlugin(req)) return send(res, 403, { error: 'forbidden' });
      const body = await readBody(req);
      // A "models" job only reads the model picker of the page: it carries no question.
      const kind = body.kind === 'models' ? 'models' : 'chat';
      if (kind === 'chat' && (typeof body.text !== 'string' || !body.text.trim())) return send(res, 400, { error: 'empty text' });
      const id = crypto.randomUUID();
      jobs.set(id, {
        id,
        conv: String(body.conv || ''),
        kind,
        text: typeof body.text === 'string' ? body.text : '',
        newChat: !!body.newChat,
        // Free-form facts for the extension's history (file names, a title): never interpreted here.
        meta: body.meta && typeof body.meta === 'object' ? { files: Array.isArray(body.meta.files) ? body.meta.files.slice(0, 40).map(String) : [], title: String(body.meta.title || '').slice(0, 120), model: String(body.meta.model || '').slice(0, 80) } : { files: [], title: '', model: '' },
        status: 'queued',
        phase: 'queued',
        code: null,
        createdAt: Date.now(),
        events: [], // {type:'delta'|'replace', text}
        text_out: '',
        cancel: false,
        error: null,
        note: '',
        done: false,
      });
      queue.push(id);
      scheduleSave();
      wake();
      return send(res, 200, { id });
    }

    if (path === '/result' && req.method === 'GET') {
      if (!fromPlugin(req)) return send(res, 403, { error: 'forbidden' });
      const job = jobs.get(url.searchParams.get('id') || '');
      if (!job) return send(res, 404, { error: 'unknown job' });
      // The whole answer so far: the page may rewrite earlier text while it streams, so the plugin compares it itself.
      return send(res, 200, {
        status: job.status,
        phase: job.phase,
        code: job.code,
        text: job.text_out,
        done: job.done,
        error: job.error,
        note: job.note || '',
        extension: Date.now() - extensionSeenAt < 40 * 1000,
        waitedMs: job.status === 'queued' ? Date.now() - job.createdAt : 0,
      });
    }

    if (path === '/cancel' && req.method === 'POST') {
      if (!fromPlugin(req)) return send(res, 403, { error: 'forbidden' });
      const body = await readBody(req);
      const job = jobs.get(body.id || '');
      if (job) {
        job.cancel = true;
        if (job.status === 'queued') {
          job.status = 'done';
          job.done = true;
        }
        scheduleSave();
      }
      return send(res, 200, { ok: true });
    }

    // ---------------- extension side ----------------
    log(`${req.method} ${path} origin=${req.headers.origin ? 'extension-or-page' : 'none'}`);
    if (path === '/hello' && req.method === 'POST') {
      if (!fromExtension(req)) return send(res, 403, { error: 'forbidden' });
      extensionSeenAt = Date.now();
      extensionInfo = await readBody(req).catch(() => ({}));
      return send(res, 200, { ok: true }, corsFor(req));
    }

    if (path === '/job' && (req.method === 'GET' || req.method === 'POST')) {
      if (!fromExtension(req)) return send(res, 403, { error: 'forbidden' });
      extensionSeenAt = Date.now();
      const body = req.method === 'POST' ? await readBody(req).catch(() => ({})) : {};
      const who = String((body && body.instance) || '').slice(0, 64);
      failOrphans(who);
      const now = handOutJob(who);
      if (now) {
        log(`job ${now.id.slice(0, 8)} handed to the extension`);
        return send(res, 200, now, corsFor(req));
      }
      const waitMs = Math.min(Number(url.searchParams.get('wait') || 0), 25000);
      if (!waitMs) return send(res, 204, undefined, corsFor(req));
      // Uma espera por instância: a mesma extensão perguntando de novo troca a antiga; outra extensão não a expulsa.
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (waiters[i].who === who) {
          clearTimeout(waiters[i].timer);
          send(waiters[i].res, 204, undefined, corsFor(waiters[i].res.req));
          waiters.splice(i, 1);
        }
      }
      const waiter = { res, timer: null, who };
      waiter.timer = setTimeout(() => {
        const at = waiters.indexOf(waiter);
        if (at >= 0) waiters.splice(at, 1);
        extensionSeenAt = Date.now();
        send(res, 204, undefined, corsFor(req));
      }, waitMs);
      waiters.push(waiter);
      req.on('close', () => {
        const at = waiters.indexOf(waiter);
        if (at >= 0) {
          clearTimeout(waiter.timer);
          waiters.splice(at, 1);
        }
      });
      return;
    }

    if (path === '/event' && req.method === 'POST') {
      if (!fromExtension(req)) return send(res, 403, { error: 'forbidden' });
      extensionSeenAt = Date.now();
      const body = await readBody(req);
      const job = jobs.get(body.id || '');
      if (!job) return send(res, 404, { error: 'unknown job' }, corsFor(req));
      if (body.type === 'phase' && typeof body.phase === 'string') job.phase = body.phase.slice(0, 24);
      if (body.type === 'text' && typeof body.text === 'string') {
        job.text_out = body.text; // the whole answer so far
        if (job.phase !== 'streaming' && body.text) job.phase = 'streaming';
      }
      if (body.type === 'note' && typeof body.message === 'string') job.note = body.message.slice(0, 400);
      if (body.type === 'error') {
        job.error = String(body.message || 'error');
        job.code = String(body.code || 'error').slice(0, 32);
        job.phase = 'error';
        job.status = 'done';
        job.done = true;
      }
      if (body.type === 'done') {
        if (typeof body.text === 'string') job.text_out = body.text;
        job.phase = 'done';
        job.status = 'done';
        job.done = true;
      }
      scheduleSave();
      return send(res, 200, { cancel: job.cancel }, corsFor(req));
    }

    return send(res, 404, { error: 'not found' });
  } catch (e) {
    return send(res, 400, { error: String((e && e.message) || e) }, corsFor(req));
  }
});

server.on('error', (e) => {
  if (e.code === 'EADDRINUSE') {
    // Another copy is already serving (Chrome started two hosts, or the old one is still exiting). Stay alive until
    // Chrome closes stdin, so Chrome does not keep restarting us, and take the port over as soon as it is free: the
    // copy holding it may be on its way out, and then nobody would answer.
    setTimeout(() => server.listen(PORT, HOST), 2000).unref();
    return;
  }
  console.error(e);
  process.exit(1);
});

server.listen(PORT, HOST, () => {
  const restored = loadState();
  log(`relay started (pid ${process.pid}, port ${PORT}, ${restored} job(s) restored)`);
  if (process.env.MULTICHAT_DEBUG) console.error(`multichat relay on http://${HOST}:${PORT}`);
});
process.on('exit', () => {
  if (saveTimer) saveNow();
});
process.on('SIGTERM', () => process.exit(0));
process.on('SIGINT', () => process.exit(0));

// Chrome closes our stdin when the extension goes away: leave with it. (Skipped when run by hand for testing.)
if (!process.stdin.isTTY && !process.env.MULTICHAT_STANDALONE) {
  process.stdin.on('end', () => process.exit(0));
  process.stdin.on('error', () => process.exit(0));
  process.stdin.resume();
}
