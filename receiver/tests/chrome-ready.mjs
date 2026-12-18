import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const portFileLimit = 256;
const pagePath = /^\/devtools\/page\/[a-z0-9-]+$/i;

export function parsePortFile(text) {
  if (text.length > portFileLimit) return null;
  const match = /^(\d{1,5})\r?\n\/devtools\/browser\/[a-z0-9-]+(?:\r?\n)?$/i.exec(text);
  const port = Number(match?.[1]);
  return port >= 1 && port <= 65535 ? port : null;
}

// Keep only recognized diagnostic classes, not paths, URLs or arbitrary stderr.
export function chromiumLifecycle(child) {
  let status;
  const seen = new Set();
  let tail = '';
  child.stderr.on('data', chunk => {
    const text = tail + chunk.toString();
    for (const [label, pattern] of [
      ['dbus', /dbus\//i], ['sandbox', /sandbox/i],
      ['fatal', /\bFATAL\b/], ['display', /Missing X server|cannot open display/i],
    ]) if (pattern.test(text)) seen.add(label);
    tail = text.slice(-128);
  });
  const ended = new Promise(resolve => {
    const finish = value => { if (!status) { status = value; resolve(value); } };
    child.once('error', error => finish(`spawn error ${/^[A-Z][A-Z0-9_]*$/.test(error.code) ? error.code : 'unknown'}`));
    child.once('exit', (code, signal) => finish(`exit code=${code} signal=${signal}`));
  });
  return {ended, status: () => status, diagnostics: () => [...seen].sort().join(',') || 'none'};
}

export async function connectChromium(profile, life, {timeout = 30000, interval = 75} = {}) {
  const start = performance.now();
  const abort = new AbortController();
  let phase = 'port file missing';
  let socket;
  const overall = setTimeout(() => abort.abort(), timeout);
  const fail = () => new Error(`Chromium startup failed after ${Math.round(performance.now() - start)}ms: ${phase}; child=${life.status() ?? 'running'}; stderr classes=${life.diagnostics()}`);
  const stopped = new Promise((_, reject) => {
    abort.signal.addEventListener('abort', () => reject(fail()), {once:true});
  });
  // A child exit interrupts the same deadline, including a pending HTTP or WS handshake.
  life.ended.then(() => abort.abort());
  const readiness = async () => {
    while (!abort.signal.aborted) {
      let data;
      try { data = await readFile(join(profile,'DevToolsActivePort'), {encoding:'utf8',signal:abort.signal}); }
      catch (error) {
        if (error.code !== 'ENOENT') { phase = 'port file unreadable'; throw fail(); }
      }
      if (abort.signal.aborted) throw fail();
      const port = data === undefined ? null : parsePortFile(data);
      phase = port ? 'page discovery' : data === undefined ? 'port file missing' : 'port file incomplete or invalid';
      if (port) {
        const origin = `127.0.0.1:${port}`;
        let page;
        try {
          const response = await fetch(`http://${origin}/json/list`, {signal:abort.signal,redirect:'error'});
          if (response.ok) {
            const targets = await response.json();
            page = Array.isArray(targets) && targets.find(target => target?.type === 'page' && target.url === 'about:blank');
          } else {
            await response.body?.cancel();
          }
        } catch {
          // Chrome can publish the port before the page discovery listener is ready.
        }
        if (abort.signal.aborted) throw fail();
        if (page) {
          phase = 'page endpoint invalid';
          const path = `/devtools/page/${page.id}`;
          if (!pagePath.test(path) || page.webSocketDebuggerUrl !== `ws://${origin}${path}`) throw fail();
          phase = 'WebSocket connection';
          socket = new WebSocket(`ws://${origin}${path}`);
          await new Promise((resolve, reject) => {
            const listeners = new AbortController();
            const options = {signal:listeners.signal};
            const complete = error => { listeners.abort(); error ? reject(error) : resolve(); };
            const failed = () => complete(fail());
            abort.signal.addEventListener('abort', failed, options);
            socket.addEventListener('error', failed, options);
            socket.addEventListener('close', failed, options);
            socket.addEventListener('open', () => {
              phase = 'DevTools handshake';
              socket.send(JSON.stringify({id:0,method:'Browser.getVersion'}));
            }, options);
            socket.addEventListener('message', event => {
              let message;
              try { message = JSON.parse(event.data); } catch { return failed(); }
              if (message.id === 0) complete(message.result?.product ? null : fail());
            }, options);
          });
          return socket;
        }
      }
      try { await delay(interval, undefined, {signal:abort.signal}); }
      catch { throw fail(); }
    }
    throw fail();
  };
  try {
    return await Promise.race([stopped, readiness()]);
  } catch (error) {
    socket?.close();
    throw error;
  } finally {
    clearTimeout(overall);
  }
}

export async function stopChromium(child, life, grace = 2000) {
  if (!life.status()) child.kill('SIGTERM');
  const wait = async () => {
    const abort = new AbortController();
    try { return await Promise.race([life.ended, delay(grace, false, {signal:abort.signal})]); }
    finally { abort.abort(); }
  };
  if (await wait()) return true;
  child.kill('SIGKILL');
  return Boolean(await wait());
}
