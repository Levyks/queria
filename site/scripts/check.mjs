// Checks the built site: that no link leads nowhere, and in a real browser, wide and
// narrow, that no page logs an error or scrolls sideways. Then that the queries on the home
// page can be chosen.
//   node scripts/check.mjs                          dist, served here
//   node scripts/check.mjs http://localhost:4321/   a running server, without the links
//   ... [--shots folder path...]                    also keeps pictures of those pages
import { existsSync } from 'node:fs';
import { mkdir, readFile, readdir, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { dirname, extname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { launch } from './browser.mjs';

const site = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dist = join(site, 'dist');
const args = process.argv.slice(2);
const shots = args.indexOf('--shots');
const folder = shots >= 0 ? args[shots + 1] : null;
let paths = shots >= 0 ? args.slice(shots + 2) : [];
let root = args[0]?.startsWith('http') ? args[0] : null;
let failed = 0;
let server;

/** The folder the site was built for, such as `/queria/`. */
const base = async () => (await readFile(join(dist, 'index.html'), 'utf8')).match(/class="home" href="([^"]*)"/)[1].replace(/\/?$/, '/');
const inDist = (path, at) => {
  const file = resolve(dist, './' + decodeURIComponent(path.slice(at.length)));
  if (!path.startsWith(at) && path + '/' !== at) return null;
  if (file !== dist && !file.startsWith(dist + sep)) return null;
  return extname(file) ? file : join(file, 'index.html');
};

async function links(at) {
  const pages = new Map();
  for (const entry of await readdir(dist, { recursive: true })) {
    if (entry.endsWith('.html')) pages.set(join(dist, entry), await readFile(join(dist, entry), 'utf8'));
  }
  const wrong = new Set();
  let count = 0;
  for (const [page, text] of pages) {
    const from = page.slice(dist.length + 1).replaceAll(sep, '/');
    for (const [, found] of text.matchAll(/(?:href|src)="([^"]+)"/g)) {
      const url = found.replaceAll('&amp;', '&');
      const ours = url.match(/^https:\/\/github\.com\/Levyks\/queria\/(?:blob|tree)\/main\/([^#]*)/);
      if (/^[a-z]+:/.test(url) && !ours) continue;
      count++;
      const [path, anchor] = url.split('#');
      const file = ours ? join(site, '..', ours[1]) : path ? inDist(path, at) : page;
      if (!file || !existsSync(file)) wrong.add(`${from}: ${url} leads nowhere`);
      else if (!ours && anchor && !pages.get(file)?.includes(`id="${anchor}"`)) wrong.add(`${from}: ${url} has no such heading`);
    }
  }
  for (const line of wrong) console.log(line);
  failed += wrong.size;
  console.log(`${count} links on ${pages.size} pages, ${wrong.size} wrong`);
}

if (!root) {
  const at = await base();
  await links(at);
  const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.woff2': 'font/woff2' };
  server = createServer(async (request, response) => {
    const file = inDist(new URL(request.url, 'http://x').pathname, at);
    if (!file || !existsSync(file)) return response.writeHead(404).end();
    response.writeHead(200, { 'Content-Type': types[extname(file)] ?? 'application/octet-stream' });
    response.end(await readFile(file));
  });
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  root = `http://127.0.0.1:${server.address().port}${at}`;
}
if (folder) await mkdir(folder, { recursive: true });

const visit = `(async () => {
  await new Promise((r) => setTimeout(r, 50));
  const page = document.documentElement;
  return page.scrollWidth - page.clientWidth;
})()`;

/** Chooses each query on each database, with the keyboard once, and looks at what is shown. */
async function explorer(tab, root) {
  const problems = [];
  await tab.send('Emulation.setDeviceMetricsOverride', { width: 1360, height: 900, deviceScaleFactor: 1, mobile: false });
  await tab.open(root);
  const count = await tab.run(`[document.querySelectorAll('.explorer [data-query]').length, document.querySelectorAll('.explorer [data-choose]').length]`);
  const seen = new Set();
  for (let q = 0; q < count[0]; q++) for (let d = 0; d < count[1]; d++) {
    await tab.run(`document.querySelectorAll('.explorer [data-query]')[${q}].click(); document.querySelectorAll('.explorer [data-choose]')[${d}].click()`);
    const sql = await tab.run(`[...document.querySelectorAll('.explorer .sql pre')].filter((e) => e.offsetParent).map((e) => e.textContent)`);
    const rust = await tab.run(`[...document.querySelectorAll('.explorer .rust pre')].filter((e) => e.offsetParent).map((e) => e.textContent)`);
    if (sql.length !== 1 || rust.length !== 1) problems.push(`query ${q} on database ${d} shows ${rust.length} programs and ${sql.length} statements`);
    else seen.add(`${q} ${sql[0]}`);
    if (d >= 1 !== rust[0]?.includes('.await')) problems.push(`query ${q} on database ${d} is wrong about .await`);
  }
  if (seen.size < count[0] * count[1]) problems.push(`only ${seen.size} different statements`);
  const before = await tab.run('document.documentElement.dataset.theme');
  await tab.run(`document.getElementById('theme').click()`);
  if (before === (await tab.run('document.documentElement.dataset.theme'))) problems.push('the theme does not change');
  await tab.run(`(() => { const first = document.querySelector('.explorer [data-query]'); first.click(); first.focus(); })()`);
  await tab.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'ArrowRight', code: 'ArrowRight' });
  if (!(await tab.run(`document.querySelectorAll('.explorer [data-query]')[1].getAttribute('aria-selected') === 'true'`))) problems.push('the arrow keys do not choose a query');
  return problems;
}

const browser = await launch();
try {
  if (!paths.length) {
    const index = await (await fetch(new URL('search.json', root))).json();
    const home = new URL(root).pathname;
    paths = [...new Set(['', 'performance/', ...index.map((e) => e.href.split('#')[0].slice(home.length))])];
  }
  const sizes = [['wide', 1360, 900], ['phone', 390, 844]];
  const jobs = sizes.flatMap((size) => paths.map((path) => [path, ...size]));
  await browser.each(jobs, async (tab, [path, name, width, height]) => {
    await tab.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: name === 'phone' });
    await tab.open(new URL(path, root).href);
    const wide = await tab.run(visit);
    const problems = [...tab.problems];
    if (wide > 0) problems.push(`scrolls ${wide}px sideways`);
    if (problems.length) (failed++, console.log(`${name} /${path}\n  ${problems.join('\n  ')}`));
    if (folder) {
      const tall = Math.min(await tab.run('document.documentElement.scrollHeight'), 5000);
      const { data } = await tab.send('Page.captureScreenshot', { captureBeyondViewport: true, clip: { x: 0, y: 0, width, height: tall, scale: 1 } });
      await writeFile(join(folder, `${name}-${path.replaceAll('/', '_') || 'home'}.png`), Buffer.from(data, 'base64'));
    }
  });
  if (!folder) {
    await browser.each([0], async (tab) => {
      const problems = await explorer(tab, root);
      for (const problem of problems) (failed++, console.log(`home page: ${problem}`));
      if (!problems.length) console.log('the query and the database can be chosen, and the theme too');
    });
  }
} finally {
  await browser.close();
  server?.close();
}
console.log(failed ? `${failed} problems` : `${paths.length} pages are fine, wide and on a phone`);
process.exit(failed ? 1 : 0);
