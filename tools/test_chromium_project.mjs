// Chromium 使用临时下载目录，GitHub 页面和延迟加载的附件列表由本机模拟。
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';

const root = fs.mkdtempSync(path.join(os.tmpdir(),'ghdl-project-'));
const downloads = path.join(root,'downloads');
const ext = path.resolve(process.env.EXT_PATH || 'extension');
const exe = process.env.CHROMIUM_PATH || path.join(os.homedir(),'AppData/Local/ms-playwright/chromium-1255/chrome-win64/chrome.exe');
fs.mkdirSync(path.join(root,'Default'));
fs.mkdirSync(downloads);
fs.writeFileSync(path.join(root,'Default','Preferences'),JSON.stringify({
  download:{default_directory:downloads,prompt_for_download:false}
}));
let ctx;
const base = 'https://github.com/example/demo';
const launch = async () => {
  ctx = await chromium.launchPersistentContext(root,{
    executablePath:exe,headless:true,args:['--disable-extensions-except='+ext,'--load-extension='+ext]
  });
  const sw = ctx.serviceWorkers()[0] || await ctx.waitForEvent('serviceworker');
  const page = ctx.pages()[0] || await ctx.newPage();
  await (await ctx.newCDPSession(page)).send('Browser.setDownloadBehavior',{behavior:'default'});
  await sw.evaluate(async () => {
    globalThis.requests = [];
    globalThis.fetch = async url => {
      requests.push(url);
      if (url.endsWith('/extension-version.json')) return Response.json({version:chrome.runtime.getManifest().version});
      throw new Error('No API in this test');
    };
    globalThis.probeRoutes = async () => ({list:[]});
    await saveSettings({autoProbe:false,notify:false});
  });
  page.setDefaultTimeout(4500);
  return {page,sw};
};
const row = (tag,file) => '<li><a href="/example/demo/releases/download/'+tag+'/'+file+'">'+file+'</a>'+
  '<span>sha256:'+'a'.repeat(64)+'</span><span>12 MB</span></li>';
async function save(sw) {
  await sw.evaluate(async () => {
    await Promise.all(['Windows','Linux','macOS','Android'].map((os,i)=>saveProjectInfo({
      url:'https://github.com/example/demo/releases/download/v'+i+'/file'+i+'.zip',
      path:'demo/'+os+'/file'+i+'.zip',fromPage:true,intro:'仓库简介'
    }, '/mock/downloads/demo/'+os+'/file'+i+'.zip')));
  });
  for (let i=0;i<40;i++) {
    const items = await sw.evaluate(()=>chrome.downloads.search({}));
    if (items.length>=2 && items.every(d=>d.state==='complete')) return;
    await new Promise(r=>setTimeout(r,100));
  }
  throw new Error('project documents not complete');
}
try {
  const {page,sw} = await launch();
  let fragments = 0;
  await page.route('https://github.com/**', r=>{
    const url = r.request().url();
    let body = '<meta property="og:description" content="仓库简介">';
    if (url === base) body += '<a href="/example/demo/releases/tag/v9">Latest</a>';
    else if (url === base+'/releases/expanded_assets/v9') { fragments++; body+=row('v9','from-home.zip'); }
    else body += row('v2','app.zip')+row('v1','old.zip')+'<a href="/other/demo/releases/download/v2/no.zip">no.zip</a>';
    return r.fulfill({body,contentType:'text/html'});
  });
  await page.goto(base+'/releases');
  await page.locator('#fab').click();
  await page.locator('.row[data-name="app.zip"]').waitFor();
  assert.equal(await page.locator('.row').count(),1);
  const tab = await sw.evaluate(async()=> (await chrome.tabs.query({active:true,currentWindow:true}))[0]);
  const popup = await ctx.newPage();
  popup.setDefaultTimeout(4500);
  // 让独立测试页模拟工具栏弹窗，其余消息走真实的 Chrome 扩展通信。
  await popup.addInitScript(tab=>{ chrome.tabs.query=async()=>[tab]; },tab);
  const popupUrl='chrome-extension://'+new URL(sw.url()).host+'/src/popup.html';
  await popup.goto(popupUrl);
  await popup.locator('.row[data-name="app.zip"]').waitFor();
  await popup.selectOption('#rel','1');
  await popup.locator('.row[data-name="old.zip"]').waitFor();
  await page.goto(base);
  await popup.reload();
  await popup.locator('.row[data-name="from-home.zip"]').waitFor();
  assert.equal(fragments,1);
  await sw.evaluate(async()=>{
    await checkExtUpdate(false);
    await prepareAsset({url:'https://github.com/example/demo/releases/download/v1/file.zip',
      digest:'a'.repeat(64),size:0,fromPage:true},{verify:true});
  });
  await save(sw);
  await save(sw);
  const assertPair = async worker => {
    assert.deepEqual(fs.readdirSync(path.join(downloads,'demo')).sort(),['example-demo-仓库.html','example-demo-项目说明.txt'].sort());
    assert.match(fs.readFileSync(path.join(downloads,'demo','example-demo-项目说明.txt'),'utf8'),/仓库简介/);
    assert.equal(await worker.evaluate(async()=> (await chrome.downloads.search({})).length),2);
    const requests = await worker.evaluate(()=>requests);
    assert.equal(requests.filter(u=>u.includes('api.github.com')).length,0,requests.join(','));
  };
  await assertPair(sw);
  console.log('PASS automatic Release tab and repo homepage, version switching, zero REST requests, concurrent project files');
  await ctx.close();
  const second = await launch();
  await save(second.sw);
  await assertPair(second.sw);
  console.log('PASS browser restart keeps one pair');
  await second.sw.evaluate(async()=>{
    await saveProjectInfo({url:'https://github.com/other/demo/releases/download/v1/app.zip',path:'demo/Windows/app.zip',fromPage:true});
    await saveProjectInfo({url:'https://github.com/example/demo/releases/download/v1/flat.zip',path:'flat.zip',fromPage:true});
    await saveProjectInfo({url:'https://github.com/example/demo/releases/download/v2/flat.zip',path:'flat.zip',fromPage:true});
  });
  await second.page.waitForTimeout(700);
  assert.equal(fs.readdirSync(path.join(downloads,'demo')).length,4);
  assert.equal(fs.readdirSync(downloads).length,3);
  console.log('PASS forks and flat mode');
} finally {
  await ctx?.close();
  fs.rmSync(root,{recursive:true,force:true,maxRetries:3});
}
