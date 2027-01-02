// 在临时配置中模拟新版本，并截获系统通知和新标签页。
import {chromium} from 'playwright-core';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'release-update-'));
const ext = path.resolve('extension');
const exe = process.env.CHROMIUM_PATH || path.join(os.homedir(), 'AppData/Local/ms-playwright/chromium-1255/chrome-win64/chrome.exe');
const ctx = await chromium.launchPersistentContext(root, {
  executablePath: exe, headless: true,
  args: ['--disable-extensions-except='+ext, '--load-extension='+ext, '--no-first-run']
});
try {
  const sw = ctx.serviceWorkers()[0] || await ctx.waitForEvent('serviceworker');
  const cur = await sw.evaluate(async () => {
    globalThis.notices = [];
    globalThis.opened = [];
    globalThis.nextVersion = '1.10.0';
    globalThis.fetch = async url => {
      if (!url.endsWith('/extension-version.json')) throw new Error('unexpected network request');
      return Response.json({version:nextVersion});
    };
    chrome.notifications.create = (id, opts, cb) => { notices.push({id, opts}); cb(id); };
    chrome.tabs.create = ({url}) => { opened.push(url); };
    await Promise.all([checkExtUpdate(true), checkExtUpdate(true)]);
    await checkExtUpdate(true);
    return chrome.runtime.getManifest().version;
  });
  const notices = await sw.evaluate(() => notices);
  assert.equal(notices.length, 1);
  assert.equal(notices[0].id, 'ghdl-release-update');
  assert.ok(notices[0].opts.title.includes('1.10.0'));
  assert.equal(await sw.evaluate(() => chrome.action.getBadgeText({})), '更新');
  assert.ok(await sw.evaluate(async () => !!(await chrome.alarms.get('ghdl-release-update'))));
  const page = await ctx.newPage();
  const base = 'chrome-extension://'+new URL(sw.url()).host+'/src/';
  await page.goto(base+'popup.html');
  await page.locator('#updBar').waitFor({state:'visible', timeout:5000});
  assert.ok((await page.locator('#updTxt').innerText()).includes('v1.10.0'));
  assert.ok((await page.locator('#updHint').innerText()).includes('v'+cur));
  if (process.env.UPDATE_SCREENSHOT) await page.screenshot({path:process.env.UPDATE_SCREENSHOT, clip:{x:0,y:0,width:400,height:596}});
  await page.locator('#updGo').click();
  for (let i=0; i<30 && !await sw.evaluate(() => opened.length); i++) await page.waitForTimeout(50);
  assert.deepEqual(await sw.evaluate(() => opened), ['https://ziyuanhuishequ.github.io/release-downloader/#download']);
  await sw.evaluate(async () => {
    await saveSettings({notifyUpdate:false});
    globalThis.nextVersion = '1.11.0';
    await checkExtUpdate(true);
  });
  await page.getByText('发现新版本 v1.11.0').waitFor({timeout:5000});
  assert.equal(await sw.evaluate(() => notices.length), 1);
  await sw.evaluate(async () => {
    await saveSettings({notifyUpdate:true});
    await checkExtUpdate(true);
    globalThis.nextVersion = chrome.runtime.getManifest().version;
    await checkExtUpdate(true);
  });
  assert.equal(await sw.evaluate(() => notices.length), 2);
  assert.equal(await sw.evaluate(() => chrome.action.getBadgeText({})), '');
  await page.locator('#updBar').waitFor({state:'hidden', timeout:5000});
  console.log('PASS badge, alarm, banner, link, notification deduplication, opt-out and clearing');
} finally {
  await ctx.close();
  fs.rmSync(root, {recursive:true,force:true,maxRetries:3});
}
