/* 文件名回归测试（用户反馈：下载下来叫 7250d322-7d4e-4150-b692-c2121e18b8fe，没有后缀）
 *
 * 根因：Chrome 规定「只要有任意扩展注册了 onDeterminingFilename，
 * downloads.download() 的 filename 就被忽略」。分片下载交出去的是 blob: 地址，
 * blob 不带文件名，浏览器只能拿地址里的 UUID 当名字 —— 于是没有后缀、双击打不开。
 *
 * 这里验证三件事：
 *   1. 我们自己注册了 onDeterminingFilename，能把自己的文件名抢回来；
 *   2. 别人的下载原样放行，不去干扰（不提交文件名建议）；
 *   3. blob 按后缀给对 MIME，路径没扩展名时自动补。
 */
import vm from 'node:vm';
import fs from 'node:fs';
import path from 'node:path';

const SRC = path.resolve('extension/src');
const manifest = JSON.parse(fs.readFileSync('extension/manifest.json', 'utf8'));
const read = (f) => fs.readFileSync(path.join(SRC, f), 'utf8');
const noop = () => {};

let pass = 0, fail = 0;
function ok(name, cond, extra) {
  if (cond) { pass++; console.log('  ✓ ' + name); }
  else { fail++; console.log('  ✗ ' + name + (extra ? '  → ' + extra : '')); }
}

const detListeners = [];     // 捕获我们注册的 onDeterminingFilename
const dlCalls = [];          // 捕获 downloads.download 的参数

const mem = () => {
  const bucket = {};
  return {
    get: async (k) => (k == null ? { ...bucket } : { [k]: bucket[k] }),
    set: async (o) => { Object.assign(bucket, o); },
    remove: async (k) => { delete bucket[k]; },
    clear: async () => { for (const x of Object.keys(bucket)) delete bucket[x]; }
  };
};

const chromeApi = {
  runtime: {
    lastError: null, id: 'selfext',
    onMessage: { addListener: noop }, onInstalled: { addListener: noop },
    onStartup: { addListener: noop }, onSuspend: { addListener: noop },
    getManifest: () => manifest,
    getURL: (p) => 'chrome-extension://selfext/' + p,
    sendMessage: noop, openOptionsPage: noop, getPlatformInfo: noop
  },
  storage: { local: mem(), session: mem(), onChanged: { addListener: noop } },
  downloads: {
    onCreated: { addListener: noop }, onChanged: { addListener: noop },
    onDeterminingFilename: { addListener: (fn) => detListeners.push(fn) },
    download: (opts, cb) => { dlCalls.push(opts); if (cb) cb(7); },
    cancel: noop, erase: noop, search: noop, pause: noop, resume: noop, open: noop
  },
  tabs: { query: noop, sendMessage: noop, create: noop, update: noop },
  action: { setBadgeText: noop, setBadgeBackgroundColor: noop, setTitle: noop },
  contextMenus: { removeAll: (cb) => cb && cb(), create: noop, onClicked: { addListener: noop } },
  notifications: { create: noop },
  scripting: {
    registerContentScripts: async () => {}, getRegisteredContentScripts: async () => [],
    unregisterContentScripts: async () => {}, executeScript: async () => []
  },
  declarativeNetRequest: { updateDynamicRules: async () => {}, getDynamicRules: async () => [] },
  permissions: { contains: async () => true, request: async () => true, remove: async () => true },
  alarms: { create: noop, onAlarm: { addListener: noop } },
  offscreen: { hasDocument: async () => true, createDocument: async () => {} }
};

const ctx = vm.createContext({
  chrome: chromeApi,
  console,
  setTimeout, clearTimeout, setInterval, clearInterval,
  fetch: async () => ({ ok: true, status: 200, text: async () => '' }),
  URL, TextDecoder, TextEncoder, AbortController, Blob
});
ctx.globalThis = ctx;

console.log('\n[1] 后台脚本加载');
let fatal = '';
try {
  vm.runInContext(read('common.js'), ctx, { filename: 'common.js' });
  vm.runInContext(read('bg.js'), ctx, { filename: 'bg.js' });
} catch (e) {
  fatal = e.message;
}
ok('bg.js 能在 Chrome 桩里跑起来', !fatal, fatal);
ok('注册了 onDeterminingFilename（抢回文件名用）', detListeners.length === 1, 'listeners=' + detListeners.length);

/* 触发我们那份监听器，返回它建议的文件名 */
function fire(item) {
  let out = null;
  const fn = detListeners[0];
  if (!fn) return '（没有监听器）';
  fn(item, (arg) => { out = arg; });
  return out;
}

console.log('\n[2] 路径补后缀 pathWithExt');
if (!fatal) {
  const cases = [
    ['KuroCat/Windows/KuroCat-5.1.3-x64-setup.exe', 'KuroCat-5.1.3-x64-setup.exe', 'KuroCat/Windows/KuroCat-5.1.3-x64-setup.exe'],
    ['KuroCat/Windows/KuroCat-5.1.3-x64-setup', 'KuroCat-5.1.3-x64-setup.exe', 'KuroCat/Windows/KuroCat-5.1.3-x64-setup.exe'],
    ['', 'KuroCat-v5.1.3-android.apk', 'KuroCat-v5.1.3-android.apk'],
    ['', '', 'download.bin'],
    ['KuroCat/macOS/x', 'KuroCat-v5.1.3-macos-universal.dmg', 'KuroCat/macOS/x.dmg']
  ];
  for (const [p, n, want] of cases) {
    const got = ctx.pathWithExt(p, n);
    ok('pathWithExt(' + JSON.stringify(p) + ', ' + JSON.stringify(n) + ')', got === want, 'got ' + got);
  }
  ok('已有后缀不重复追加', ctx.pathWithExt('a/b.zip', 'b.zip') === 'a/b.zip');
}

console.log('\n[3] 自己的下载：把文件名抢回来');
if (!fatal) {
  const blobUrl = 'blob:chrome-extension://selfext/7250d322-7d4e-4150-b692-c2121e18b8fe';
  ctx.markOurDownload(blobUrl, 'KuroCat/Windows/KuroCat-5.1.3-x64-setup.exe', 'uniquify');
  const s1 = fire({ id: 1, url: blobUrl, filename: '7250d322-7d4e-4150-b692-c2121e18b8fe' });
  ok('blob 下载建议名 = 真实文件名', s1 && s1.filename === 'KuroCat/Windows/KuroCat-5.1.3-x64-setup.exe',
    JSON.stringify(s1));
  ok('冲突策略跟着任务走', s1 && s1.conflictAction === 'uniquify', JSON.stringify(s1));

  ctx.markOurDownload('https://ghfast.top/https://github.com/o/r/releases/download/t/file.zip',
    'r/Windows/file.zip', 'overwrite');
  const s2 = fire({ id: 2, byExtensionId: 'selfext', url: 'https://ghfast.top/https://github.com/o/r/releases/download/t/file.zip', filename: 'file.zip' });
  ok('直连下载也带归档路径', s2 && s2.filename === 'r/Windows/file.zip', JSON.stringify(s2));
  ok('重试时用 overwrite', s2 && s2.conflictAction === 'overwrite', JSON.stringify(s2));

  /* Service Worker 重启后登记表是空的：靠 byExtensionId + downloadId 兜 */
  ctx.tasks.push({ id: 't9', downloadId: 99, path: 'KuroCat/macOS/KuroCat.dmg', name: 'KuroCat.dmg', tries: 0 });
  const s3 = fire({ id: 99, url: 'blob:chrome-extension://selfext/another-uuid', byExtensionId: 'selfext' });
  ok('登记表丢了也能按 downloadId 找回名字', s3 && s3.filename === 'KuroCat/macOS/KuroCat.dmg', JSON.stringify(s3));
}

console.log('\n[4] 别人的下载：原样放行');
if (!fatal) {
  const s4 = fire({ id: 3, url: 'https://example.com/some/other-file.pdf', filename: 'other-file.pdf' });
  ok('不抢别人的文件名', !s4, JSON.stringify(s4));
  ok('不加 conflictAction 干预', s4 === undefined, JSON.stringify(s4));
}

console.log('\n[5] blob 的 MIME（后缀兜底）');
{
  const offCtx = vm.createContext({ chrome: { runtime: { onMessage: { addListener: noop } } }, console, URL, Blob, setTimeout, clearTimeout, setInterval, clearInterval });
  offCtx.globalThis = offCtx;
  let offFatal = '';
  try { vm.runInContext(read('off.js'), offCtx, { filename: 'off.js' }); } catch (e) { offFatal = e.message; }
  ok('off.js 能加载', !offFatal, offFatal);
  if (!offFatal) {
    const cases = [
      ['GitHub-Release-Downloader-Desktop-v1.7.1.exe', 'application/vnd.microsoft.portable-executable'],
      ['KuroCat-v5.1.3-win7-x64-portable.zip', 'application/zip'],
      ['KuroCat-v5.1.3-macos-universal.dmg', 'application/x-apple-diskimage'],
      ['KuroCat-v5.1.3-android.apk', 'application/vnd.android.package-archive'],
      ['KuroCat-v5.1.3-linux-amd64.AppImage', 'application/octet-stream'],
      ['noext', 'application/octet-stream']
    ];
    for (const [n, want] of cases) {
      const got = offCtx.mimeOf(n);
      ok('mimeOf(' + n + ')', got === want, 'got ' + got);
    }
  }
}

console.log('\n[6] 源码接线');
{
  const bg = read('bg.js');
  const off = read('off.js');
  ok('seg-start 带上了 name', /name:\s*task\.name/.test(bg));
  ok('拼 blob 用 mimeOf(job.name)', /new Blob\(blobs,\s*\{\s*type:\s*mimeOf\(job\.name\)/.test(off));
  ok('两处下载都用 pathWithExt', (bg.match(/filename:\s*(dlName|wantName)/g) || []).length === 2,
    JSON.stringify(bg.match(/filename:\s*\w+/g)));
  ok('清单与扩展内置版本一致', manifest.version === ctx.APP_INFO.version && ctx.cmpVer(manifest.version, '1.9.1') >= 0);
}

console.log('\n结果：' + pass + ' 通过，' + fail + ' 失败');
process.exit(fail ? 1 : 0);
