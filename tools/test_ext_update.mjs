/* 面板：默认不预勾 + 「全部下载」入口 + 新版本提醒
 *
 * 三件事最容易回归：
 *   1. loadAssets 里又冒出「自动勾上几个」的逻辑；
 *   2. 底部只剩一个按钮，想全下还得手点一遍全选；
 *   3. 有新版但用户根本看不到（面板顶部没横幅、图标上没有角标）。
 */
import fs from 'fs';
import { JSDOM } from 'jsdom';

const SRC = (f) => fs.readFileSync('extension/src/' + f, 'utf8');

const ASSETS = {
  release: {
    tag: 'v2.0.0',
    name: 'v2.0.0',
    assets: [
      { name: 'App-windows-x64.zip', size: 12 * 1024 * 1024, url: 'https://github.com/o/r/releases/download/v2.0.0/App-windows-x64.zip', downloads: 3 },
      { name: 'App-macos-arm64.dmg', size: 20 * 1024 * 1024, url: 'https://github.com/o/r/releases/download/v2.0.0/App-macos-arm64.dmg', downloads: 2 },
      { name: 'App-linux-amd64.AppImage', size: 30 * 1024 * 1024, url: 'https://github.com/o/r/releases/download/v2.0.0/App-linux-amd64.AppImage', downloads: 1 },
    ],
  },
};

let pass = 0, fail = 0;
function ok(name, cond, extra) {
  if (cond) { pass++; console.log('  ✓ ' + name); }
  else { fail++; console.log('  ✗ ' + name + (extra ? '  → ' + extra : '')); }
}

/* ---------- 1. 纯函数：版本比较 / 挑最新扩展包 ---------- */
console.log('\n[1] 版本比较与选包');
{
  const dom = new JSDOM('<body></body>', { url: 'https://github.com/o/r/releases', runScripts: 'outside-only' });
  dom.window.chrome = { runtime: { getManifest: () => ({ version: '1.6.0' }) }, storage: { local: { get: async () => ({}), set: async () => {} } } };
  dom.window.eval(SRC('common.js'));
  const w = dom.window;
  ok('1.10 比 1.9 新（不是字符串比较）', w.cmpVer(w.verNum('1.10.0'), w.verNum('1.9.9')) === 1);
  ok('1.6 与 1.6.0 视为同一版', w.cmpVer(w.verNum('1.6'), w.verNum('1.6.0')) === 0);
  ok('ext-v 前缀能被剥掉', w.verNum('v1.6.1')[1] === 6);

  const list = [
    { tag_name: 'v1.7.0', html_url: 'x' },                     // 桌面版，不能算扩展新版
    { tag_name: 'ext-v1.5.1', html_url: 'a' },
    { tag_name: 'ext-v1.10.0', html_url: 'b' },                // 数字最大的一版
    { tag_name: 'ext-v1.9.3', html_url: 'c' },
  ];
  const merged = w.pickExtRelease([{tag_name:'v1.9.0', assets:[
    {name:'GitHub-Release-Downloader-Ext-v1.8.0-chrome.zip'}
  ]}], '1.6.2');
  ok('合并的 Release 以扩展包版本为准', merged && merged.hasUpdate && merged.ver === '1.8.0');
  const best = w.pickExtRelease(list, '1.6.0');
  ok('挑出 1.10.0 而不是 1.9.3', best && best.tag === 'ext-v1.10.0', best && best.tag);
  ok('判定为有新版本', !!(best && best.hasUpdate));
  ok('桌面版 tag 不参与比较', !!best && best.url === 'b', best && best.url);
  ok('已是最新时 hasUpdate 为 false', w.pickExtRelease(list, '1.10.0').hasUpdate === false);
  ok('Releases 里没有扩展包时返回 null', w.pickExtRelease([{ tag_name: 'v1.7.0' }], '1.6.0') === null);
  dom.window.close();
}

/* ---------- 2. 面板：默认不勾、有「全部」、有新版横幅 ---------- */
console.log('\n[2] 内容面板');
const dom = new JSDOM('<!doctype html><html><body></body></html>', {
  url: 'https://github.com/o/r/releases/tag/v2.0.0',
  pretendToBeVisual: true, runScripts: 'outside-only',
});
const w = dom.window;
const calls = { enqueue: [], openUrl: [], storageSet: [] };
w.chrome = {
  runtime: {
    lastError: null, id: 'x',
    onMessage: { addListener: () => {} },
    getManifest: () => ({ version: '1.6.0' }),
    sendMessage: (msg, cb) => {
      let res = { ok: true };
      if (msg.type === 'list-assets') res = { release: ASSETS.release, via: '' };
      else if (msg.type === 'history') res = { hist: {}, ver: 0 };
      else if (msg.type === 'state') res = { tasks: [] };
      else if (msg.type === 'probe') res = { blocked: true, list: [] };
      else if (msg.type === 'enqueue') { calls.enqueue.push(msg.items || []); res = { added: (msg.items || []).length, blocked: 0 }; }
      else if (msg.type === 'open-url') { calls.openUrl.push(msg.url); res = { ok: true }; }
      else if (msg.type === 'check-ext-update') {
        res = { cur: '1.6.0', tag: 'ext-v1.6.1', ver: '1.6.1', hasUpdate: true, url: 'https://github.com/ziyuanhuishequ/release-downloader/releases/tag/ext-v1.6.1', site: 'https://ziyuanhuishequ.github.io/release-downloader/#download', ts: Date.now() };
      }
      setTimeout(() => cb && cb(res), 0);
    },
  },
  storage: {
    local: {
      get: async (k) => (typeof k === 'string' ? { [k]: (k === 'extUpdSkip' ? undefined : { subfolder: true }) } : {}),
      set: async (o) => { calls.storageSet.push(o); },
    },
  },
};
w.eval(SRC('common.js'));
w.eval(SRC('content.js'));

const tick = (ms) => new Promise((r) => setTimeout(r, ms || 120));
await tick(300);

const sr = w.document.getElementById('ghdl-host').shadowRoot;
const fab = sr.getElementById('fab');
ok('收起状态下图标上有「新」角标', !!(fab && fab.querySelector('.newv')), fab && fab.textContent.trim());

fab.dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(300);
const text = sr.textContent || '';
ok('面板顶部出现新版本横幅', /发现新版本/.test(text) && /v1\.6\.1/.test(text), text.slice(0, 120));

const rows = sr.querySelectorAll('.row');
ok('读到 3 个文件', rows.length === 3, String(rows.length));
const selRows = Array.from(sr.querySelectorAll('.row.sel'));
ok('一个都没预勾', selRows.length === 0, String(selRows.length));
const go = sr.getElementById('go');
ok('主按钮此时不可点', !!go && go.disabled === true);
ok('计数显示 0/3', /0\/3 已选/.test(text), (text.match(/\d+\/\d+ 已选/) || [''])[0]);

const goAll = sr.getElementById('goAll');
ok('有「全部 3 个」按钮', !!goAll && /全部 3 个/.test(goAll.textContent || ''), goAll && goAll.textContent);
ok('只有一个「下载全部」入口时不会误点', calls.enqueue.length === 0);

// 单个文件也能勾：点第一行
rows[0].dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(60);
ok('点一行就勾上', sr.querySelectorAll('.row.sel').length === 1);
ok('主按钮变成可点', sr.getElementById('go').disabled === false);
ok('计数变成 1/3', /1\/3 已选/.test(sr.textContent || ''));

// 「全选 / 清空」是同一个按钮：先全勾上，再点一下清空
const selToggle = sr.getElementById('selToggle');
ok('筛选栏有「全选」按钮', !!selToggle && selToggle.textContent === '全选', selToggle && selToggle.textContent);
selToggle.dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(80);
ok('点全选后 3 个都勾上', sr.querySelectorAll('.row.sel').length === 3, String(sr.querySelectorAll('.row.sel').length));
ok('按钮变成「清空」', sr.getElementById('selToggle').textContent === '清空', sr.getElementById('selToggle').textContent);
sr.getElementById('selToggle').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(80);
ok('再点一下全部取消', sr.querySelectorAll('.row.sel').length === 0, String(sr.querySelectorAll('.row.sel').length));

// 一键全部 → 先确认再入队（一次排一堆会把带宽摊平，所以不给一键直通）
sr.getElementById('goAll').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(120);
ok('第一次点「全部」只是进入确认态（不直接下）',
  calls.enqueue.length === 0 && /确认全下 3 个/.test(sr.getElementById('goAll').textContent || ''),
  sr.getElementById('goAll').textContent);
sr.getElementById('goAll').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(300);
ok('一键全部把 3 个都交给后台', calls.enqueue.length === 1 && calls.enqueue[0].length === 3,
  JSON.stringify((calls.enqueue[0] || []).map((i) => i.asset)));
ok('入队用的是 github 原地址', (calls.enqueue[0] || []).every((i) => /^https:\/\/github\.com\//.test(i.url)));

// 升级按钮 → 打开官网下载页
sr.getElementById('updGo').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(80);
ok('点「立即更新」打开官网下载页', calls.openUrl.length === 1 && /ziyuanhuishequ\.github\.io/.test(calls.openUrl[0]),
  JSON.stringify(calls.openUrl));

// 标题栏的 B 站图标 → 打开作者主页
sr.getElementById('bili').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(80);
ok('点小电视图标打开 B 站主页', /space\.bilibili\.com\/175870152/.test(calls.openUrl[1] || ''), JSON.stringify(calls.openUrl));

// 关掉横幅 → 记住这一版不再提醒
sr.getElementById('updX').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
await tick(80);
ok('关掉后横幅消失', !/发现新版本/.test(sr.textContent || ''));
ok('记住了跳过哪个版本', calls.storageSet.some((o) => o.extUpdSkip === 'ext-v1.6.1'), JSON.stringify(calls.storageSet));

console.log('\n' + (fail ? '❌ ' : '✅ ') + 'pass ' + pass + ' / fail ' + fail);
w.close();
process.exit(fail ? 1 : 0);
