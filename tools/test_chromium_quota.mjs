// 临时 Chromium 配置，模拟官方和镜像的独立额度。无需真实 Token。
import {chromium} from 'playwright-core';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'release-quota-'));
const ext = path.resolve(process.env.EXT_PATH || 'extension');
const exe = process.env.CHROMIUM_PATH || path.join(os.homedir(), 'AppData/Local/ms-playwright/chromium-1255/chrome-win64/chrome.exe');
const ctx = await chromium.launchPersistentContext(dir, {
  executablePath:exe, headless:true, args:['--disable-extensions-except='+ext,'--load-extension='+ext]
});
try {
  const sw = ctx.serviceWorkers()[0] || await ctx.waitForEvent('serviceworker');
  const base = 'chrome-extension://'+new URL(sw.url()).host+'/src/';
  await sw.evaluate(async () => {
    await apiReady;
    await saveSettings({autoProbe:false, notifyUpdate:false});
    globalThis.hits = [];
    globalThis.mode = 'ok';
    globalThis.fetch = async (url, opts) => {
      if (!url.includes(API_BASE)) throw new Error('offline test');
      const direct = url.startsWith(API_BASE);
      const auth = opts.headers.Authorization;
      if (url.includes('/ziyuanhuishequ/release-downloader/')) return Response.json([]);
      hits.push({url,direct,auth});
      if (url.endsWith('/rate_limit')) return Response.json({resources:{core:{
        remaining:38, limit:60, reset:Math.floor(Date.now()/1000)+3400
      }}});
      if (mode === 'denied') return Response.json({message:'Resource not accessible'}, {status:403});
      if (mode === 'primary') return Response.json({message:'API rate limit exceeded'}, {status:403, headers:{
        'X-RateLimit-Remaining':'0','X-RateLimit-Reset':String(Math.floor(Date.now()/1000)+1200)
      }});
      if (mode === 'secondary') return Response.json({message:'secondary rate limit'}, {status:429, headers:{
        'Retry-After':'90','X-RateLimit-Remaining':'42','X-RateLimit-Reset':String(Math.floor(Date.now()/1000)+2500)
      }});
      if (!direct) return new Response('mirror', {status:mode === 'mirror429' ? 429 : 403});
      await new Promise(r=>setTimeout(r,50));
      return Response.json(['v2','v1'].map(tag_name=>({tag_name, assets:[{name:tag_name+'.zip', size:123}]})));
    };
  });
  const hits = () => sw.evaluate(()=>hits);
  const mode = v => sw.evaluate(v => {globalThis.mode=v;}, v);
  const page = await ctx.newPage();
  page.setDefaultTimeout(4000);
  await page.goto(base+'popup.html');
  await page.locator('#repo').fill('Test/demo');
  await page.locator('#btnScan').click();
  await page.getByText('v2.zip',{exact:true}).waitFor();
  await page.locator('#rel').selectOption('1');
  await page.getByText('v1.zip',{exact:true}).waitFor();
  await page.locator('#btnScan').click();
  await page.getByText('v2.zip',{exact:true}).waitFor();
  await sw.evaluate(()=>listAssets('test/Demo','v1'));
  assert.equal((await hits()).length,1);
  await page.locator('#btnRe').click();
  await page.locator('.via').waitFor({state:'hidden'});
  assert.equal((await hits()).length,2);
  await sw.evaluate(()=>Promise.all([listReleases('a/b'),listAssets('A/B','v2'),listAssets('a/b','v1')]));
  assert.equal((await hits()).length,3);
  console.log('PASS one request for popup, version changes and panel, explicit refresh, concurrent scans');
  await sw.evaluate(()=>setApiChan(API_CHANNELS[1].base));
  await page.locator('#repo').fill('test/other');
  await page.locator('#btnScan').click();
  await page.waitForFunction(()=>document.querySelector('#btnScan').disabled===false);
  assert.equal((await hits()).length,5);
  assert.deepEqual((await hits()).slice(-2).map(h=>h.direct),[false,true]);
  assert.equal(await page.locator('.row').count(),1);
  await mode('mirror429');
  await sw.evaluate(async()=>{setApiChan(API_CHANNELS[1].base); await listReleases('test/mirror');});
  assert.ok(await sw.evaluate(()=>mirrorPauses.size===1 && !activeLimit(anonymousApi)));
  await mode('denied');
  await page.locator('#repo').fill('test/denied');
  await page.locator('#btnScan').click();
  await page.getByText(/未确认限流/).waitFor();
  assert.doesNotMatch(await page.locator('#body').innerText(),/请求太频繁|每小时 60 次|仓库名写错/);
  console.log('PASS independent mirror 403/429, official 403 permissions');
  await mode('primary');
  await page.locator('#repo').fill('test/limited');
  await page.locator('#btnScan').click();
  await page.getByText(/匿名出口.*本地时间/).waitFor();
  await sw.evaluate(()=>{chrome.tabs.create = opts => {globalThis.opened = opts.url;};});
  const button = page.locator('#openReleases');
  const box = await button.boundingBox();
  assert.ok(box.width > 130 && box.height <= 44 && Math.abs(box.x + box.width/2 - 200) < 10);
  if (process.env.QUOTA_SCREENSHOT) await page.screenshot({path:process.env.QUOTA_SCREENSHOT,clip:{x:0,y:0,width:400,height:596}});
  await button.click();
  await page.waitForTimeout(100);
  assert.equal(await sw.evaluate(()=>globalThis.opened),'https://github.com/test/limited/releases');
  const n = (await hits()).length;
  const notice = await sw.evaluate(async()=>{
    const data = await listAssets('test/demo','v1');
    await officialMetadata('/repos/test/demo',{});
    await listReleases('test/limited').catch(()=>{});
    return data.notice;
  });
  assert.match(notice,/本地时间.*缓存/);
  assert.equal((await hits()).length,n);
  assert.ok(await sw.evaluate(async()=>!!(await chrome.storage.session.get('apiLimit')).apiLimit));
  const opts = await ctx.newPage();
  opts.setDefaultTimeout(4000);
  await opts.goto(base+'options.html');
  await opts.locator('#btnQuota').click();
  await opts.getByText(/剩余 38 \/ 60/).waitFor();
  assert.ok((await hits()).at(-1).url==='https://api.github.com/rate_limit');
  assert.ok(await sw.evaluate(()=>!activeLimit(anonymousApi)));
  console.log('PASS primary cooldown, cached list, metadata suppression, manual quota check');
  await mode('secondary');
  const delay = await sw.evaluate(async()=>{
    try {await listReleases('test/surge');} catch(e) {return e.retryAt-Date.now();}
  });
  assert.ok(delay>88000 && delay<92000);
  await mode('ok');
  const beforeAuth = (await hits()).length;
  await sw.evaluate(async()=>{
    await saveSettings({token:'test-token'});
    await listReleases('private/one');
    await saveSettings({token:'other-token'});
    await listReleases('private/one');
    await saveSettings({token:''});
    await listReleases('test/surge').catch(()=>{});
  });
  assert.deepEqual((await hits()).slice(beforeAuth).map(x=>x.auth),['Bearer test-token','Bearer other-token']);
  assert.ok((await hits()).every(h=>!h.auth || h.direct));
  assert.doesNotMatch(await sw.evaluate(async()=>JSON.stringify(await chrome.storage.session.get(null))),/test-token|other-token|private\/one/);
  await sw.evaluate(async()=>{
    anonymousApi.limit.until = Date.now()-1;
    await listReleases('test/surge');
  });
  assert.equal((await hits()).length,beforeAuth+3);
  console.log('PASS secondary Retry-After, token isolation, automatic expiry');
} finally {
  await ctx.close();
  fs.rmSync(dir,{recursive:true,force:true,maxRetries:3});
}
