// A headless Chrome or Edge, driven through its debugging port.
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

export async function launch({ scale } = {}) {
  const browser = [
    process.env.BROWSER_PATH,
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    '/usr/bin/google-chrome', '/usr/bin/chromium',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  ].find((p) => p && existsSync(p));
  if (!browser) throw new Error('no browser found: set BROWSER_PATH');

  const profile = await mkdtemp(join(tmpdir(), 'queria-site-'));
  const child = spawn(browser, ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-first-run', ...(scale ? [`--force-device-scale-factor=${scale}`] : []), ...(process.env.CI ? ['--no-sandbox'] : []),
    '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows', '--disable-background-timer-throttling', 'about:blank']);
  const address = await new Promise((done, fail) => {
    let log = '';
    child.stderr.on('data', (d) => {
      const found = (log += d).match(/ws:\/\/\S+/);
      if (found) done(found[0]);
    });
    child.on('error', fail);
    child.on('exit', () => fail(new Error(log)));
  });
  const socket = new WebSocket(address);
  await new Promise((done) => (socket.onopen = done));

  let last = 0;
  const waiting = new Map();
  const tabs = new Map();
  socket.onmessage = ({ data }) => {
    const m = JSON.parse(data);
    if (m.id) return waiting.get(m.id)?.(m);
    const problems = tabs.get(m.sessionId)?.problems;
    if (!problems) return;
    if (m.method === 'Runtime.exceptionThrown') problems.push(m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text);
    if (m.method === 'Runtime.consoleAPICalled' && m.params.type === 'error') problems.push(m.params.args.map((a) => a.value ?? a.description).join(' '));
    if (m.method === 'Network.responseReceived' && m.params.response.status >= 400) problems.push(`${m.params.response.status} ${m.params.response.url}`);
  };
  const send = (method, params = {}, sessionId) => new Promise((done, fail) => {
    const id = ++last;
    waiting.set(id, (m) => (waiting.delete(id), m.error ? fail(new Error(`${method}: ${m.error.message}`)) : done(m.result)));
    socket.send(JSON.stringify({ id, method, params, sessionId }));
  });

  async function tab() {
    const { targetId } = await send('Target.createTarget', { url: 'about:blank', newWindow: true });
    const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
    const own = {
      problems: [],
      send: (method, params) => send(method, params, sessionId),
      async run(expression) {
        const { result, exceptionDetails } = await own.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
        return result.value;
      },
      async open(url) {
        own.problems.length = 0;
        await own.send('Page.navigate', { url });
        for (let i = 0; i < 400; i++) {
          if (await own.run(`document.readyState === 'complete' && location.href !== 'about:blank'`).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 25));
        }
        throw new Error(`${url} did not load`);
      },
    };
    tabs.set(sessionId, own);
    await Promise.all(['Page', 'Runtime', 'Network'].map((d) => own.send(`${d}.enable`)));
    await own.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    return own;
  }

  return {
    tab,
    /** Does `work(tab, job)` for every job, a few at a time. */
    async each(jobs, work, tabs = 4) {
      const left = [...jobs];
      await Promise.all(Array.from({ length: Math.min(tabs, left.length) }, async () => {
        const own = await tab();
        while (left.length) await work(own, left.shift());
      }));
    },
    async close() {
      await send('Browser.close').catch(() => {});
      await new Promise((done) => (child.exitCode === null ? child.on('exit', done) : done()));
      await rm(profile, { recursive: true, force: true, maxRetries: 5 }).catch(() => {});
    },
  };
}
