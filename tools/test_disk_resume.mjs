// 在独立配置目录里真实关闭并重开 Chromium，验证 OPFS 断点不重复下载。
import { chromium } from 'playwright-core';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import os from 'node:os';

const profile=fs.mkdtempSync(path.join(os.tmpdir(),'ghdl-disk-'));
const dir=path.join(profile,'downloads');
const ext=path.resolve(process.env.EXT_DIR || 'extension');
fs.mkdirSync(dir);
fs.mkdirSync(path.join(profile,'Default'));
fs.writeFileSync(path.join(profile,'Default','Preferences'),JSON.stringify({download:{default_directory:dir,prompt_for_download:false}}));
const MiB=1048576;
const size=(Number(process.env.TEST_MB)||40)*MiB+217;
const url='https://github.com/example/disk/releases/download/v1/big.zip';
const block=Buffer.alloc(MiB);
for(let i=0;i<block.length;i++)block[i]=i%239;
const hash=createHash('sha256');
for(let j=0;j<size;j+=MiB)hash.update(block.subarray(0,Math.min(MiB,size-j)));
const digest=hash.digest('hex');
let stopped=true;
const hits=[];
const srv=http.createServer((req,res)=>{
  const match=req.headers.range?.match(/^bytes=(\d+)-(\d+)$/);
  if(!match){res.writeHead(500);res.end();return;}
  const a=+match[1],b=+match[2];
  hits.push([a,b]);
  if(stopped && hits.length>2)return;
  res.writeHead(206,{'Content-Type':'application/octet-stream','Content-Range':'bytes '+a+'-'+b+'/'+size,
    'Content-Length':b-a+1,'Access-Control-Allow-Origin':'*','Access-Control-Expose-Headers':'Content-Range'});
  for(let pos=a;pos<=b;){
    const slice=block.subarray(pos%MiB, Math.min(MiB,pos%MiB+b-pos+1));
    res.write(slice);pos+=slice.length;
  }
  res.end();
});
await new Promise(resolve=>srv.listen(0,'127.0.0.1',resolve));
const prefix='http://127.0.0.1:'+srv.address().port+'/';
let ctx,sw,page;
async function launch(){
  ctx=await chromium.launchPersistentContext(profile,{
    executablePath:process.env.CHROMIUM_PATH||path.join(os.homedir(),'AppData/Local/ms-playwright/chromium-1255/chrome-win64/chrome.exe'),
    headless:true,args:['--disable-extensions-except='+ext,'--load-extension='+ext,'--no-first-run']
  });
  sw=ctx.serviceWorkers()[0]||await ctx.waitForEvent('serviceworker');
  page=await ctx.newPage();
  await (await ctx.newCDPSession(page)).send('Browser.setDownloadBehavior',{behavior:'default'});
  await page.goto('chrome-extension://'+new URL(sw.url()).host+'/src/popup.html');
  await sw.evaluate(async prefix=>{
    await saveSettings({autoProbe:false,projectInfo:false,notify:false,segEnabled:true,segMaxMB:32,diskSegments:true,threads:2});
    globalThis.routesForFile=async()=>[{name:'local',prefix}];
    globalThis.officialMetadata=async()=>null;
  },prefix);
}
async function waitFor(predicate){
  let task;
  for(let n=0;n<600;n++){
    task=await sw.evaluate(()=>tasks[0]);
    if(predicate(task))return task;
    if(task?.status==='failed')break;
    await page.waitForTimeout(150);
  }
  throw Error(JSON.stringify([task,hits.slice(-4)]));
}
try{
  await launch();
  if (size>512*MiB) await sw.evaluate(()=>saveSettings({segMaxMB:512}));
  await sw.evaluate(async it=>{await enqueue([it]);},{url,size,digest});
  const first=await waitFor(t=>t?.committed>4*MiB);
  assert.ok(first.disk && first.segmented);
  await sw.evaluate(async()=>{await pauseTask(tasks[0]);await persist()});
  if (process.env.SCREENSHOT) {
    await page.locator('[data-rs]').waitFor({timeout:8000});
    await page.screenshot({path:process.env.SCREENSHOT,clip:{x:0,y:0,width:400,height:596}});
  }
  const saved=hits.slice(0,2);
  console.log('OPFS committed',first.committed,'of',size);
  await ctx.close();
  hits.length=0;stopped=false;
  await launch();
  const paused=await waitFor(t=>t?.status==='paused');
  assert.equal(paused.id,first.id);
  assert.equal(hits.length,0);
  await sw.evaluate(async()=>{await resumeTask(tasks[0]);});
  const done=await waitFor(t=>t?.status==='done');
  assert.equal(done.check,'SHA-256 通过');
  for(const [start] of saved)assert.ok(!hits.some(([a])=>a===start));
  assert.equal(hits.reduce((n,[a,b])=>n+b-a+1,0),size-first.committed);
  const final=path.join(dir,'disk','big.zip');
  const got=createHash('sha256');
  for await(const b of fs.createReadStream(final))got.update(b);
  assert.equal(got.digest('hex'),digest);
  await page.waitForTimeout(800);
  assert.deepEqual(await page.evaluate(async()=>{let names=[];for await(const key of (await navigator.storage.getDirectory()).keys()) names.push(key);return names}),[]);
  assert.equal(await sw.evaluate(async()=> (await chrome.storage.local.get('diskQueue')).diskQueue.length),0);
  // 持久化任务恢复后取消，释放磁盘缓存。
  const recovered=hits.length;
  hits.length=0;stopped=true;
  await sw.evaluate(async it=>{await enqueue([it]);},{url:url.replace('big.zip','cancel.zip'),size,digest});
  for(let i=0;i<120;i++){
    if(await sw.evaluate(()=>tasks[1]?.committed>0)) break;
    await page.waitForTimeout(100);
  }
  assert.ok(await sw.evaluate(()=>tasks[1]?.committed>0));
  await sw.evaluate(()=>cancelTask(tasks[1]));
  await page.waitForTimeout(900);
  assert.deepEqual(await page.evaluate(async()=>{let names=[];for await(const key of (await navigator.storage.getDirectory()).keys()) names.push(key);return names}),[]);
  console.log('PASS cancel cleanup');
  const ranks=await sw.evaluate(async prefix=>{
    const stats=await loadStats();
    const data=stats[prefix];
    if (!data || !(data.evening || data.day)) throw new Error('missing timing data');
    const samples={one:{day:{speed:1000,ts:Date.now(),reliability:1},
      evening:{speed:10,ts:Date.now(),reliability:1}}};
    return [eveningMode({},18),eveningMode({},19),eveningMode({},23),eveningMode({},0),
      eveningMode({smartPeak:false},20),timedSpeed(samples,'one',200,false)>200,
      timedSpeed(samples,'one',200,true)<200];
  },prefix);
  assert.deepEqual(ranks,[false,true,true,false,false,true,true]);
  console.log('PASS evening boundaries, opt out, real lane sample and ranking');
  // 模拟无可用磁盘配额。只验证回退选择，拦截实际的单连接，避免重复传输。
  const cdp=await ctx.newCDPSession(page);
  await cdp.send('Storage.overrideQuotaForOrigin',{origin:'chrome-extension://'+new URL(sw.url()).host,quotaSize:1024});
  hits.length=0;
  await sw.evaluate(async it=>{
    const start=startSegmented;
    globalThis.startSegmented=function(t,...rest){
      if(t.whole){ globalThis.fallback=[t.segFailed,t.disk,t.whole,!!t.expectedHash]; return true; }
      return start(t,...rest);
    };
    await enqueue([it]);
  },{url:url.replace('big.zip','quota.zip'),size,digest});
  for(let n=0;n<45;n++){
    if(await sw.evaluate(()=>globalThis.fallback))break;
    await page.waitForTimeout(100);
  }
  assert.deepEqual(await sw.evaluate(()=>globalThis.fallback),[true,false,true,true]);
  console.log('PASS quota fallback preserves digest verification');
  console.log('PASS profile restart, exact missing ranges, file SHA-256, OPFS cleanup',recovered);
}finally{
  await ctx?.close(); srv.closeAllConnections();srv.close();
  fs.rmSync(profile,{recursive:true,force:true,maxRetries:5});
}
