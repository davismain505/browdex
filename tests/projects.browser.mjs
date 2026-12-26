// Optional browser regression test. See README for the development-only dependency.
import { createRequire } from 'node:module';
const { chromium } = createRequire(new URL('../target/browser/package.json', import.meta.url))(
  'playwright-core',
);
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  copyFileSync,
  chmodSync,
  writeFileSync,
  rmSync,
} from 'node:fs';
import assert from 'node:assert/strict';
const root = realpathSync(mkdtempSync('/tmp/browdex-'));
const bin = process.cwd() + '/target/debug/browdex';
copyFileSync(new URL('./fixtures/mock-codex.cjs', import.meta.url), root + '/codex');
chmodSync(root + '/codex', 0o700);
const env = {
  ...process.env,
  PATH: root + ':' + process.env.PATH,
  RUN_LOG: root + '/log',
  XDG_STATE_HOME: root,
};
const alpha = root + '/alpha',
  beta = root + '/beta';
mkdirSync(alpha);
mkdirSync(beta);
const proc = spawn(bin, ['--no-open', '--port', '0'], {
  cwd: alpha,
  env,
  stdio: ['ignore', 'pipe', 'inherit'],
});
let url;
let browser;
const errors = [];
async function tab() {
  const page = await browser.newPage({ viewport: { width: 1340, height: 870 } });
  page.on('pageerror', (e) => errors.push(e));
  page.on('console', (m) => {
    if (m.type() === 'error') console.error(m.text());
  });
  page.setDefaultTimeout(5000);
  await page.goto(url.href);
  await page.waitForSelector('#status.online');
  return page;
}
let page;
const project = async (name) => {
  await page.click('#projects button:has-text("' + name + '")');
  await page.waitForSelector('#status.online');
};
const ask = async (p, text) => {
  await p.fill('#question', text);
  await p.press('#question', 'Enter');
};
const wait = async (text) => page.waitForSelector('.card:has-text("' + text + '")');
try {
  const [data] = await Promise.race([
    once(proc.stdout, 'data'),
    once(proc, 'exit').then(() => { throw new Error('Browdex exited before startup'); }),
  ]);
  url = new URL(data.toString().split(/\s+/)[1]);
  assert.equal(url.hash, '');
  for (const path of ['/', '/app.js', '/projects', '/session/test']) {
    const denied = await fetch(new URL(path, url), { headers: { Origin: 'https://other.example' } });
    assert.equal(denied.status, 403);
  }
  browser = await chromium.launch({ channel: 'chrome', headless: true });
  page = await tab();
  const question = page.locator('#question');
  for (const attr of ['autocomplete', 'autocorrect', 'autocapitalize']) {
    assert.equal(await question.getAttribute(attr), 'off');
  }
  for (const attr of ['spellcheck', 'writingsuggestions']) {
    assert.equal(await question.getAttribute(attr), 'false');
  }
  console.log('token-free login, origin checks and composer settings ok');
  for (let i = 0; i < 2; i++) {
    const reg = execFileSync(bin, ['--port', url.port, '--no-open'], { cwd: beta, env }).toString();
    assert(reg.includes('Registered'));
  }
  await page.waitForSelector('#projects button:has-text("beta")');
  assert.equal(await page.locator('#projects button').count(), 2);
  console.log('registered alpha and beta');

  await ask(page, 'slow');
  await project('beta');
  await ask(page, 'second');
  await wait('beta second 0');
  await page.click('.reply');
  await page.fill('#question', 'follow up');
  await page.selectOption('#access', 'write');
  writeFileSync(root + '/slow', '');
  await page.waitForSelector('#projects .unread');
  await project('alpha');
  await wait('alpha slow 0');
  assert.equal(await page.inputValue('#question'), '');
  assert.equal(await page.inputValue('#access'), 'read');
  await project('beta');
  assert.equal(await page.inputValue('#question'), 'follow up');
  assert.equal(await page.inputValue('#access'), 'write');
  await page.press('#question', 'Enter');
  await wait('beta follow up 1');
  await page.click('#servers');
  await page.waitForSelector('.server:has-text("beta")');
  await page.keyboard.press('Escape');
  console.log('concurrent chats, saved draft, access, reply, MCP ok');
  await page.click('.branch .reply');
  await ask(page,'detached');
  await page.waitForSelector('.thinking');
  await page.close();
  writeFileSync(root + '/detached','');
  page = await tab();
  await project('beta');
  await wait('beta detached 2');
  await page.reload();
  await wait('beta detached 2');
  assert.equal(await page.locator('.branch .branch .card').count(),1);
  console.log('detached branch recovered once in a fresh browser');
  await project('alpha');
  await ask(page,'approval');
  await page.waitForSelector('.thinking');
  await project('beta');
  writeFileSync(root + '/review', '');
  await page.waitForSelector('.project-marker.review');
  await page.close();
  page = await tab();
  const other = await tab();
  await Promise.all([page,other].map(p=>p.waitForSelector('dialog[open]')));
  await Promise.all([page,other].map(p=>p.keyboard.press('Escape')));
  await wait('alpha decline');
  await other.waitForSelector('.card:has-text("alpha decline")');
  assert.equal(readFileSync(env.RUN_LOG+'.decisions','utf8'),'alpha decline\n');
  await other.close();
  console.log('approval survives disconnect and resolves exactly once');
  await page.click('#create');
  await ask(page, 'cancel');
  await page.click('#submit');
  await page.waitForSelector('.error:has-text("Stopped")');
  await page.click('#history');
  await page.click('#chats button:not(.active):has-text("slow")');
  await project('beta');
  await page.reload();
  await wait('beta follow up 1');
  await page.setViewportSize({ width: 390, height: 844 });
  await page.click('#toggle');

  await project('alpha');
  await wait('alpha slow 0');
  assert.deepEqual(errors, []);
  console.log('cancel, history, reload, mobile ok');
} catch (e) {
  console.error(errors);
  await page?.screenshot({ path: 'target/project-failure.png' });
  throw e;
} finally {
  await browser?.close();
  if (proc.exitCode === null && proc.signalCode === null) {
    const exit = once(proc, 'exit');
    proc.kill('SIGINT');
    await exit;
  }
  rmSync(root, { recursive: true, force: true });
}
