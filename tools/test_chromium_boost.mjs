// Chromium 真正编译 DNR 规则，验证旧标签页恢复和两种镜像的下载入口。
import {chromium} from 'playwright-core';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';

const dir = fs.mkdtempSync(path.join(os.tmpdir(),'ghdl-boost-'));
const ext = path.resolve(process.env.EXT_PATH || 'extension');
const exe = process.env.CHROMIUM_PATH || path.join(os.homedir(),'AppData/Local/ms-playwright/chromium-1255/chrome-win64/chrome.exe');
const ctx = await chromium.launchPersistentContext(dir,{
  executablePath:exe, headless:true,ignoreDefaultArgs:['--disable-extensions'],args:['--enable-unsafe-extension-debugging']
});
try {
  const page = ctx.pages()[0] || await ctx.newPage();
  page.setDefaultTimeout(6500);
  const main = 'https://github.com/example/demo';
  const mirror = 'https://gh-proxy.at9.net';
  const prefix = 'https://cors.isteed.cc/';
  let sw;
  const mock = () => sw.evaluate(async () => {
    globalThis.refreshPoolLazy = globalThis.siteProbeLazy = () => {};
    globalThis.probeRoutes = async () => ({list:[]});
    globalThis.fetch = async () => { throw Error('offline'); };
    await saveSettings({autoProbe:false,ghSite:'https://gh-proxy.at9.net'});
  });
  await page.route('**/*',route=>route.fulfill({contentType:'text/html',body:
    '<meta name="octolytics-dimension-repository_nwo" content="example/demo">'+
    '<li><a href="https://github.com/example/demo/releases/download/v1/app.zip">app.zip</a></li>'}));
  const fab = page.locator('#ghdl-host #fab');
  const checkPanel = async () => {
    await fab.waitFor({state:'visible'});
    assert.equal(await page.locator('#ghdl-host').count(),1);
    await fab.click();
    await page.locator('#ghdl-host .row[data-name="app.zip"]').waitFor({state:'visible'});
  };
  await page.goto(main+'/releases');
  // 先打开网页，再安装扩展，模拟升级后旧标签页缺少内容脚本、仍保留旧面板的状态。
  await page.evaluate(()=>{
    const host = document.createElement('div');
    host.id = 'ghdl-host';
    host.attachShadow({mode:'open'}).innerHTML = '<div id="app">stale</div>';
    document.documentElement.appendChild(host);
  });
  const session = await ctx.browser().newBrowserCDPSession();
  const unpacked = path.join(dir,'unpacked');
  for (const name of ['src','manifest.json','icons']) {
    fs.cpSync(path.join(ext,name),path.join(unpacked,name),{recursive:true});
  }
  await session.send('Extensions.loadUnpacked',{path:unpacked});
  sw = ctx.serviceWorkers()[0] || await ctx.waitForEvent('serviceworker',{timeout:6000});
  await mock();
  await fab.waitFor();
  await page.evaluate(()=>document.getElementById('ghdl-host').remove());
  await checkPanel();
  await page.goto(main);
  await fab.waitFor();
  await page.evaluate(()=>{ history.pushState({},'', '/example/demo/issues'); });
  await fab.waitFor({state:'hidden'});
  await page.evaluate(()=>{ history.pushState({},'', '/example/demo/releases'); });
  await checkPanel();
  console.log('OK restored after installation, removed host and SPA navigation');
  const on = await sw.evaluate(()=>setBoost(true));
  assert.equal(on.on,true,JSON.stringify(on));
  const rules = await sw.evaluate(()=>chrome.declarativeNetRequest.getDynamicRules());
  assert.ok(rules.find(r=>r.id===9102).condition.urlFilter);
  const outcome = (url, type='main_frame') => sw.evaluate(async ([url,type])=>{
    const data = await chrome.declarativeNetRequest.testMatchOutcome({url,type});
    return data.matchedRules.map(r=>r.ruleId);
  },[url,type]);
  for (const p of ['login?return_to=%2F','logout','join','settings/profile','account','session','signup',
    'example/demo/releases/download/v1/app.zip','example/demo?ghdl_original=1','example/demo?x=2&ghdl_original=1']) {
    const ids = await outcome('https://github.com/'+p);
    assert.ok(ids.length && ids.every(id=>id>=9102),p+JSON.stringify(ids));
  }
  assert.deepEqual(await outcome(main+'/releases'),[9101]);
  assert.deepEqual(await outcome(main+'/releases','xmlhttprequest'),[]);
  assert.deepEqual(await outcome('https://example.org/'),[]);
  console.log('OK direct links, account pages and redirect priorities');
  await page.goto(mirror+'/example/demo/releases');
  await checkPanel();
  await sw.evaluate(async base=>{
    await saveSettings({ghSite:base});
    if (!(await setBoost(true)).on) throw Error('switch failed');
  },prefix);
  await page.goto(prefix+main+'/releases/tag/v1');
  await checkPanel();
  assert.deepEqual(await sw.evaluate(()=>setBoost(false)),{on:false});
  assert.deepEqual(await sw.evaluate(()=>chrome.declarativeNetRequest.getDynamicRules()),[]);
  assert.deepEqual(await sw.evaluate(()=>chrome.scripting.getRegisteredContentScripts()),[]);
  console.log('OK mirror switch, both panels and clean disable');
} finally {
  await ctx.close();
  fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
}
