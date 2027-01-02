// 使用本机 Chromium 的独立配置测试真实下载。所有测试资源由回环地址提供。
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import os from 'node:os';
import { pathToFileURL } from 'node:url';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'release-e2e-'));
const downloads = path.join(root, 'downloads');
const ext = path.resolve('extension');
fs.mkdirSync(path.join(root, 'Default'));
fs.mkdirSync(downloads);
fs.writeFileSync(path.join(root, 'Default', 'Preferences'), JSON.stringify({
  download: {default_directory: downloads, prompt_for_download: false}
}));
const payload = Buffer.alloc(2 * 1024 * 1024 + 23, 71);
const digest = createHash('sha256').update(payload).digest('hex');
const hits = [];
let offline = true;
const server = http.createServer((req, res) => {
  hits.push([req.url, req.headers.range]);
  if (req.url.startsWith('/stuck/')) return;
  if (req.url.startsWith('/busy/')) { res.writeHead(503); res.end(); return; }
  res.setHeader('Access-Control-Allow-Origin', '*');
  res.setHeader('Access-Control-Expose-Headers', 'Content-Range');
  res.setHeader('Content-Type', 'application/octet-stream');
  if ((req.url.startsWith('/recover/') && hits.length <= 4) || (req.url.startsWith('/hold/') && offline)) {
    if (hits.length > 1) { res.writeHead(503); res.end(); return; }
    res.writeHead(206, {'Content-Range': 'bytes 0-699057/'+payload.length});
    res.end(payload.subarray(0,1024));
    return;
  }
  const range = req.headers.range?.match(/bytes=(\d+)-(\d+)/);
  if (range) {
    const start = Number(range[1]), end = Number(range[2]);
    res.writeHead(206, {'Content-Range': 'bytes '+start+'-'+end+'/'+payload.length});
    const send = () => res.end(payload.subarray(start, end + 1));
    if (req.url.startsWith('/slow/')) setTimeout(send, 9000);
    else send();
  } else res.end(payload);
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const prefix = 'http://127.0.0.1:' + server.address().port + '/';
const exe = process.env.CHROMIUM_PATH || path.join(os.homedir(), 'AppData/Local/ms-playwright/chromium-1255/chrome-win64/chrome.exe');
const ctx = await chromium.launchPersistentContext(root, {
  executablePath: exe, headless: true,
  args: ['--disable-extensions-except='+ext, '--load-extension='+ext, '--no-first-run']
});
try {
  const sw = ctx.serviceWorkers()[0] || await ctx.waitForEvent('serviceworker');
  const page = await ctx.newPage();
  // Playwright 默认把文件改成 UUID，恢复 Chromium 原生目录和命名逻辑。
  const session = await ctx.newCDPSession(page);
  await session.send('Browser.setDownloadBehavior', {behavior:'default'});
  page.setDefaultTimeout(8000);
  page.on('pageerror', e => console.error(e));
  const url = 'https://github.com/example/demo/releases/download/v1/test.zip';
  await sw.evaluate(async ({prefix, url, size, digest}) => {
    await saveSettings({autoProbe:false, notify:false});
    globalThis.routesForFile = async () => [{name:'local', prefix}];
    globalThis.officialMetadata = async () => ({description:'测试项目'});
    globalThis.ghFetch = async () => [{tag_name:'v1', assets:[
      {name:'test.zip', size, digest:'sha256:'+digest, browser_download_url:url}
    ]}];
  }, {prefix, url, size:payload.length, digest});
  await page.goto('chrome-extension://' + new URL(sw.url()).host + '/src/popup.html');
  const toggle = page.getByRole('button',{name:'暂停接管 15 分钟'});
  await toggle.click();
  await page.reload();
  await page.getByRole('button',{name:'恢复接管'}).click();
  await toggle.waitFor();
  await page.locator('#repo').fill('example/demo');
  await page.locator('#btnScan').click();
  await page.locator('.row [data-source=copy]').waitFor();
  await page.evaluate(() => Object.defineProperty(navigator,'clipboard',{value:{
    writeText: async value => { window.copied = value; }
  }}));
  await page.getByRole('button',{name:'复制仓库地址'}).click();
  assert.equal(await page.evaluate(() => window.copied),'https://github.com/example/demo');
  await page.locator('.row [data-source=copy]').click();
  assert.equal(await page.evaluate(() => window.copied),url);
  assert.equal(await page.locator('.row.sel').count(),0);
  await page.locator('.row .nm').click();
  if (process.env.SCREENSHOT) await page.screenshot({path:process.env.SCREENSHOT,clip:{x:0,y:0,width:400,height:596}});
  await page.locator('#btnGo').click();
  async function waitTask(i) {
    for (let n=0;n<160;n++) {
      const task = await sw.evaluate(i => tasks[i], i);
      if (['done','failed'].includes(task?.status)) return task;
      await page.waitForTimeout(150);
    }
    throw Error(JSON.stringify([hits,await sw.evaluate(i => tasks[i],i)]));
  }
  const first = await waitTask(0);
  assert.equal(first.status,'done',first.error);
  assert.equal(first.check,'SHA-256 通过');
  await page.waitForTimeout(900);
  const items = await sw.evaluate(async () => (await chrome.downloads.search({})).map(d => [d.filename,d.state,d.error]));
  console.log(items);
  assert.equal(items.length,3);
  const dir = path.join(downloads,'demo');
  assert.deepEqual(fs.readFileSync(path.join(dir,'test.zip')),payload);
  assert.match(fs.readFileSync(path.join(dir,'example-demo-项目说明.txt'),'utf8'),/测试项目/);
  const shortcut = await ctx.newPage();
  await shortcut.route('https://github.com/example/demo*', r => r.fulfill({body:'GitHub repository',contentType:'text/html'}));
  await shortcut.goto(pathToFileURL(path.join(dir,'example-demo-仓库.html')).href);
  await shortcut.waitForURL('https://github.com/example/demo');
  assert.equal(await shortcut.locator('body').innerText(),'GitHub repository');
  await shortcut.close();
  console.log('PASS shortcut opened original repository without a second click');
  await sw.evaluate(async ({url,size,digest}) => {
    await saveSettings({segEnabled:false});
    await enqueue([{url:url.replace('test.zip','bad.zip'),size,digest:'0'.repeat(64)},
      {url:url.replace('test.zip','good.zip'),size,digest}]);
  }, {url, size:payload.length,digest});
  const bad = await waitTask(1);
  assert.equal(bad.status,'failed');
  assert.match(bad.error,/SHA-256/);
  assert.equal(fs.existsSync(path.join(dir,'bad.zip')),false);
  assert.equal((await waitTask(2)).check,'SHA-256 通过');
  assert.deepEqual(fs.readFileSync(path.join(dir,'good.zip')),payload);
  await page.waitForTimeout(300);
  assert.equal((await sw.evaluate(()=>chrome.downloads.search({}))).length,4,'同一项目只生成一次说明和链接');
  async function simulate(index, name, paths) {
    hits.length = 0;
    const started = Date.now();
    await sw.evaluate(async ({url, name, paths, prefix, size, digest}) => {
      await saveSettings({segEnabled:true});
      globalThis.routesForFile = async () => paths.map(path => ({name:path, prefix: prefix+path+'/'}));
      await enqueue([{url:url.replace('test.zip',name),size,digest}]);
    }, {url,name,paths,prefix,size:payload.length,digest});
    const task = await waitTask(index);
    console.log(name, Date.now() - started, 'ms', hits.length, 'requests', task.status);
    assert.equal(task.status,'done',task.error);
    assert.equal(task.check,'SHA-256 通过');
    assert.deepEqual(fs.readFileSync(path.join(dir,name)),payload);
  }
  await simulate(3,'delayed.zip',['slow','slow/2']);
  assert.equal(hits.length,3,'首包 9 秒的请求不应被提前打断');
  await simulate(4,'stalled.zip',['stuck/1','stuck/2','stuck/3','stuck/4','stuck/5','reserve']);
  assert.ok(hits.some(([u])=>u.startsWith('/reserve/')));
  await simulate(5,'recover.zip',['recover']);
  assert.ok(hits.some(([,range])=>range?.startsWith('bytes=1024-')),'只重新请求缺少的字节');
  hits.length = 0;
  await sw.evaluate(async ({url, prefix, size, digest}) => {
    globalThis.routesForFile = async () => [{name:'hold', prefix:prefix+'hold/'}];
    await enqueue([{url:url.replace('test.zip','hold.zip'),size,digest}]);
  }, {url,prefix,size:payload.length,digest});
  for (let n=0;n<220;n++) {
    if (await sw.evaluate(() => tasks[6]?.held)) break;
    await page.waitForTimeout(250);
  }
  const paused = await sw.evaluate(async () => {
    const t = tasks[6];
    if (!t.held) throw Error('未进入保留分片状态 ' + JSON.stringify(t));
    await persist();
    // 模拟 SW 被回收，隐藏文档和 storage.session 仍在。
    tasks = [];
    segTasks.clear();
    await restoreTasks();
    return [tasks[6].status, tasks[6].received, tasks[6].held, segTasks.has(t.id)];
  });
  assert.deepEqual(paused,['paused',1024,true,true]);
  offline = false;
  hits.length = 0;
  await sw.evaluate(() => resumeTask(tasks[6]));
  assert.equal((await waitTask(6)).check,'SHA-256 通过');
  assert.ok(hits.some(([,range])=>range?.startsWith('bytes=1024-')));
  assert.ok(!hits.some(([,range])=>range?.startsWith('bytes=0-')));
  assert.deepEqual(fs.readFileSync(path.join(dir,'hold.zip')),payload);
  console.log('PASS held across queue restore, resumed from 1024 after both retries');
  console.log('PASS popup, takeover, copy, segments, whole-file, SHA-256, project info');
} finally {
  await ctx.close();
  server.close();
  fs.rmSync(root,{recursive:true,force:true});
}
