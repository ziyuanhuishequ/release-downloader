/* 后台：GitHub API、线路测速、下载队列、中断自动换线
 * MV3 Service Worker（Firefox 走 background.scripts，同一份代码）。
 */
/* Chrome MV3 的 Service Worker 要自己引入公共脚本；
 * Firefox 走 background.scripts，manifest 里已经把 common.js 排在前面，
 * 而且 Firefox 里没有 importScripts —— 无条件调用会让整个后台脚本在顶层抛错，
 * 表现就是点任何按钮都报「Could not establish connection. Receiving end does not exist.」 */
if (typeof importScripts === 'function' && typeof APP_INFO === 'undefined') {
  importScripts('common.js');
}

/* 最先注册的探活通道：只要后台脚本被执行到，这里的监听器就已经在，
 * popup 至少能拿到明确答复（在线/版本），不会卡在「没有接收端」上。 */
try {
  EXT.runtime.onMessage.addListener(function (msg, sender, respond) {
    if (!msg || msg.type !== 'ping') return false;
    respond({ ok: true, ver: (typeof APP_INFO !== 'undefined' ? APP_INFO.version : '') });
    return false;
  });
} catch (e) {}

var tasks = [];              // 全部任务（含已完成，最多保留 50 条）
var activeIds = new Map();   // downloadId -> task
var pumping = false;
var badUntil = new Map();    // routePrefix -> 时间戳，短时间不再用
var slowUntil = new Map();   // routePrefix -> 时间戳，不是坏了，只是「刚才下得慢」，暂时排后面
var probeCache = null;       // {key, ts, list}
var segTasks = new Map();    // taskId -> task，正在分片下载的
var settingsCache = null;    // 事件回调里不反复读 storage

/* 下载历史：url -> {ts, size}，用来在列表里把「已下载」标出来。
 * 只存在本机 storage.local，不上传任何地方；超过 400 条丢最旧的。 */
var dlHist = null;
var histVer = 0;
var HIST_MAX = 400;

async function loadHist() {
  if (dlHist) return dlHist;
  try {
    dlHist = (await EXT.storage.local.get('dlHist')).dlHist || {};
  } catch (e) {
    dlHist = {};
  }
  return dlHist;
}

function markDownloaded(task) {
  loadHist().then(function (h) {
    if (!h || typeof h !== 'object') return;
    h[task.url] = { ts: Date.now(), size: task.total || task.size || 0, name: task.name };
    var keys = Object.keys(h);
    if (keys.length > HIST_MAX) {
      keys.sort(function (a, b) { return (h[a].ts || 0) - (h[b].ts || 0); })
        .slice(0, keys.length - HIST_MAX)
        .forEach(function (k) { delete h[k]; });
    }
    histVer++;
    try { EXT.storage.local.set({ dlHist: h }); } catch (e) {}
  });
}

var SLOW_JUDGE_MS = 9000;    // 速度一直上不去，持续这么久就标记「慢」
var AUTO_SWITCH_MS = 16000;  // 而且几乎没下多少，就自动换一条线重来
var FAST_SWITCH_MS = 5500;   // 一上来就慢得离谱（几十 KB/s）：先给 5.5 秒，不行立刻换线
var MAX_ROUTE_TRIES = 6;     // 单个任务最多自动换 6 次线路，别在 20 条死线里无限绕
var ROUTE_GOOD_BPS = 96 * 1024;   // 实测 ≥96KB/s 才算「快的线路」，低于它的要排到「测不出速度」的后面
/* 分片下载换线不需要重来：剩余区间换条线路接着要，已下的字节一个不丢。
 * 所以给它比单连接宽松得多的时间和次数 —— 从 0 下到 90% 发现被限速也能救回来。 */
var SEG_ROTATE_MS = 6500;    // 连续 6.5 秒低于阈值就换一条线路
var MAX_SEG_ROTATIONS = 12;  // 整个任务最多换 12 次，够把池子轮两轮
/* 「不算慢，但也没跑起来」：低于 480KB/s 就主动去试一条测速明显更快的线路。
 * 用户的感受是「能跑 1MB/s 的线路，现在只用 200KB/s」—— 光靠 40KB/s 的慢阈值永远发现不了。 */
var SEG_TRY_BPS = 480 * 1024;
var SEG_TRY_MS = 8000;

/* 事件回调里用缓存，避免每次 onChanged 都读一遍 storage */
async function settingsNow() {
  if (!settingsCache) settingsCache = await getSettings();
  return settingsCache;
}
try {
  EXT.storage.onChanged.addListener(function (changes, area) {
    if (area !== 'local' || !changes.settings) return;
    // 直接重建成新值，而不是清空：清空后同步代码会退回默认值，
    // 用户刚改的「慢速阈值」「线程数」在本次下载里就不生效了。
    var raw = changes.settings.newValue || {};
    var next = {};
    Object.keys(DEFAULT_SETTINGS).forEach(function (k) {
      next[k] = (raw[k] === undefined || raw[k] === null) ? DEFAULT_SETTINGS[k] : raw[k];
    });
    settingsCache = next;
    if ((next.token || '') !== accountToken) {
      accountToken = next.token || '';
      accountApi = newApiScope();
    }
  });
} catch (e) {}

/* ---------------- GitHub API ---------------- */

var API_STAGGER_MS = 650;
var RELEASE_TTL = 5 * 60000;
var RELEASE_STALE = 3600000;

// 仅匿名列表可暂存在浏览器会话内。切换 Token 后不能复用旧账号的请求或数据。
function newApiScope() {
  return { pages: new Map(), pending: new Map(), metadata: new Map(), limit: null };
}
var anonymousApi = newApiScope();
var accountApi = newApiScope();
var accountToken = '';
var mirrorPauses = new Map();
function apiScope(settings) {
  var token = (settings && settings.token) || '';
  if (!token) return anonymousApi;
  if (token !== accountToken) {
    accountToken = token;
    accountApi = newApiScope();
  }
  return accountApi;
}

var apiReady = (async function () {
  try {
    var saved = await EXT.storage.session.get(['releasePages', 'apiLimit', 'mirrorPauses']);
    anonymousApi.limit = saved.apiLimit || null;
    mirrorPauses = new Map(saved.mirrorPauses || []);
    (saved.releasePages || []).forEach(function (pair) {
      if (Date.now() - pair[1].ts < RELEASE_STALE) anonymousApi.pages.set(pair[0], pair[1]);
    });
  } catch (e) {} // 不支持 session 的浏览器只用内存
})();

async function saveApiSession(values) {
  try { await EXT.storage.session.set(values); } catch (e) {}
}

function localTime(ms) {
  return new Date(ms).toLocaleTimeString('zh-CN', {hour12:false});
}

function apiError(msg, status, retryAt) {
  var err = new Error(msg);
  err.status = status;
  err.retryAt = retryAt || 0;
  return err;
}

function limitError(limit) {
  return apiError(limit.reason + '，请在本地时间 ' + localTime(limit.until) + ' 后重试。', limit.status, limit.until);
}

function activeLimit(scope) {
  return scope.limit && scope.limit.until > Date.now() ? scope.limit : null;
}

function recordLimit(scope, limit) {
  scope.limit = limit;
  if (scope === anonymousApi) saveApiSession({apiLimit:limit});
}

// 403 还可能是权限、组织策略或镜像拦截。只有明确的限流信号才进入等待。
async function checkApiResponse(res, ch, scope) {
  var direct = ch.base === API_BASE;
  var status = res.status;
  var get = function (key) { return res.headers && res.headers.get ? res.headers.get(key) : null; };
  var exhausted = get('x-ratelimit-remaining') === '0';
  var retry = get('retry-after');
  var reset = Number(get('x-ratelimit-reset')) * 1000;
  var msg = '';
  if (status === 403 || status === 429) {
    try { msg = String((await res.json()).message || ''); } catch (e) {}
  }
  var throttled = status === 429 || (status === 403 &&
    (exhausted || retry || /rate.limit|abuse detection|too many requests/i.test(msg)));
  if (throttled || (res.ok && exhausted)) {
    var now = Date.now();
    var wait = retry ? (/^\d+$/.test(retry) ? now + Number(retry) * 1000 : Date.parse(retry)) : 0;
    var until = Math.max(wait || 0, exhausted && reset || 0);
    if (!Number.isFinite(until) || until <= now) until = now + 60000;
    var who = direct ? (scope === anonymousApi ? 'GitHub 匿名出口' : 'GitHub 已登录账号') : '镜像 ' + ch.name;
    var limit = { until:until + 1000, status:res.ok ? 403 : status, primary:exhausted && !retry,
      reason:who + (exhausted ? '的 API 额度已用完' : '暂时限制了请求频率') };
    if (direct) recordLimit(scope, limit);
    else {
      mirrorPauses.set(ch.base, limit);
      saveApiSession({mirrorPauses:Array.from(mirrorPauses)});
    }
    if (!res.ok) throw limitError(limit);
  }
  if (res.ok) return;
  if (!direct) throw apiError('镜像 ' + ch.name + ' 返回 HTTP ' + status, status);
  if (status === 401) throw apiError('GitHub Token 无效或已过期，请在设置中检查。', status);
  if (status === 403) throw apiError('GitHub 拒绝访问（403），未确认限流。请检查仓库权限、组织策略或网络访问限制。', status);
  if (status === 404) throw apiError('仓库或版本不存在，或当前账号没有访问权限。', status);
  throw apiError('GitHub API 返回 HTTP ' + status, status);
}

function apiHeaders(settings, direct) {
  var headers = { Accept:'application/vnd.github+json' };
  if (direct && settings && settings.token) headers.Authorization = 'Bearer ' + settings.token;
  return headers;
}

async function ghFetch(path, settings, info) {
  await apiReady;
  var scope = apiScope(settings);
  if (activeLimit(scope)) throw limitError(scope.limit);
  var token = settings && settings.token;
  var list = (token ? API_CHANNELS.slice() : apiOrder()).filter(function (ch) {
    var pause = mirrorPauses.get(ch.base);
    return !pause || pause.until <= Date.now();
  });
  // 认证请求先等待官方答复，避免镜像的匿名响应覆盖私有仓库结果。
  var errors = [], controls = [], stagger;
  var index = 0, running = 0, done = false;
  return new Promise(function (resolve, reject) {
    function finish(err, data) {
      done = true;
      clearTimeout(stagger);
      controls.forEach(function (c) { c.abort(); });
      if (err) reject(err); else resolve(data);
    }
    async function next() {
      if (done || index >= list.length) return;
      if (activeLimit(scope)) return finish(limitError(scope.limit));
      var ch = list[index++];
      var direct = ch.base === API_BASE;
      var ctrl = new AbortController();
      controls.push(ctrl);
      running++;
      var timeout = setTimeout(function () { ctrl.abort(); }, token && direct ? 7000 : token ? 5000 : 10000);
      clearTimeout(stagger);
      if (index < list.length && !(token && direct)) stagger = setTimeout(next, API_STAGGER_MS);
      try {
        var res = await fetch(ch.base + path, {headers:apiHeaders(settings, direct),
          cache:'no-store', signal:ctrl.signal, redirect:direct ? 'error' : 'follow'});
        if (done) return;
        await checkApiResponse(res, ch, scope);
        var data = await res.json();
        if (done) return;
        if (/\/releases\?/.test(path) && !Array.isArray(data)) throw apiError('版本列表格式异常', 0);
        if (info) info.via = direct ? '' : ch.name;
        setApiChan(ch.base);
        finish(null, data);
      } catch (e) {
        if (done) return;
        // 官方的权限和限流结果必须遵守。镜像自身的 403/429 不能代表官方。
        if (e.status === 404 || (direct && e.status >= 400 && e.status < 500)) return finish(e);
        if (e.status) errors.push(e);
        if (index < list.length && running === 1) next();
        else if (index >= list.length && running === 1) {
          finish(errors.find(function (x) { return x.retryAt; }) || errors[0] ||
            apiError('GitHub API 连不上，请检查网络或稍后再试。', 0));
        }
      } finally {
        clearTimeout(timeout);
        running--;
      }
    }
    next();
  });
}

async function checkQuota() {
  await apiReady;
  var settings = await getSettings();
  var scope = apiScope(settings);
  // /rate_limit 不计入主额度。用户切换网络后可以手动重新确认，二级限流仍需等待。
  if (activeLimit(scope) && !scope.limit.primary) throw limitError(scope.limit);
  var ctrl = new AbortController();
  var timeout = setTimeout(function () { ctrl.abort(); }, 8000);
  try {
    // 只在设置页主动点击时查询，绝不将身份信息发往镜像。
    var res = await fetch(API_BASE + '/rate_limit', {headers:apiHeaders(settings, true),
      redirect:'error', cache:'no-store', signal:ctrl.signal});
    await checkApiResponse(res, API_CHANNELS[0], scope);
    var core = (await res.json()).resources.core;
    if (!core || !Number.isFinite(core.remaining) || !core.limit || !core.reset) throw new Error();
    if (core.remaining > 0 && scope.limit && scope.limit.primary) recordLimit(scope, null);
    if (core.remaining === 0 && core.reset * 1000 > Date.now()) {
      recordLimit(scope, {status:403, primary:true, until:core.reset * 1000 + 1000,
        reason:(settings.token ? 'GitHub 已登录账号' : 'GitHub 匿名出口') + '的 API 额度已用完'});
    }
    return {text:'GitHub 直连 · ' + (settings.token ? '已认证' : '匿名出口') +
      ' · 剩余 ' + core.remaining + ' / ' + core.limit + ' · 本地时间 ' + localTime(core.reset * 1000) + ' 重置'};
  } catch (err) {
    if (err.status) throw err;
    throw new Error('无法直连 GitHub 查询额度，请稍后再试。');
  } finally { clearTimeout(timeout); }
}

/* 记住上次成功的 API 通道：下次同一条先试，省掉一次失败等待 */
var apiChanCache = '';
function setApiChan(base) {
  if (apiChanCache === base) return;
  apiChanCache = base;
  try { EXT.storage.local.set({ apiChan: base }); } catch (e) {}
}
function apiOrder() {
  var list = API_CHANNELS.slice();
  if (!apiChanCache) return list;
  var idx = -1;
  list.forEach(function (c, i) { if (c.base === apiChanCache) idx = i; });
  if (idx > 0) list.unshift(list.splice(idx, 1)[0]);
  return list;
}
/* 给界面用：这次的数据是不是从镜像拿的（直连正常时不需要提示） */
function apiVia() {
  if (!apiChanCache) return '';
  return apiChanCache === API_BASE ? '' : (new URL(apiChanCache).host);
}

/* ---------------- 扩展自身版本检查 ----------------
 * 用户装的扩展不会自己升级（尤其从官网 zip 手动装的），所以后台主动查一次，
 * 有新版就在图标上挂个角标、在面板顶部挂条横幅，点了直接去官网下载页。 */

var EXT_UPD_TTL = 6 * 3600e3;    // 6 小时内本机缓存，不重复打 API
var EXT_DL_SITE = 'https://ziyuanhuishequ.github.io/release-downloader/#download';
var extUpdate = null;            // {cur, tag, ver, url, hasUpdate, ts}

function extRepoPath() {
  return String(APP_INFO.repo || '').replace(/^https?:\/\/github\.com\//, '').replace(/\/+$/, '');
}

var updatePending = null;
var UPDATE_NOTICE = 'ghdl-release-update';

function checkExtUpdate(force) {
  if (!updatePending) {
    updatePending = loadUpdate(force).finally(function () { updatePending = null; });
  }
  return updatePending;
}

async function announceUpdate(info) {
  paintUpdBadge();
  if (!info.hasUpdate || !info.ver || !EXT.notifications) return;
  try {
    var seen = await EXT.storage.local.get(['notifiedVersion','extUpdSkip']);
    if (seen.notifiedVersion === info.ver || seen.extUpdSkip === info.tag) return;
    if ((await getSettings()).notifyUpdate === false) return;
    var shown = await new Promise(function (resolve) {
      callExt(EXT.notifications.create, EXT.notifications, [UPDATE_NOTICE, {
        type: 'basic', iconUrl: EXT.runtime.getURL('icons/icon128.png'),
        title: 'Release 下载助手发布了 v' + info.ver,
        message: '当前版本 v' + info.cur + '。点击打开官网下载页，获取新版扩展。'
      }], function(err) { resolve(!err); });
    });
    if (shown) await EXT.storage.local.set({notifiedVersion:info.ver});
  } catch (e) {}
}

try {
  EXT.notifications.onClicked.addListener(function (id) {
    if (id !== UPDATE_NOTICE) return;
    callExt(EXT.tabs.create, EXT.tabs, [{url:EXT_DL_SITE}]);
    callExt(EXT.notifications.clear, EXT.notifications, [id]);
  });
} catch (e) {}

try {
  // MV3 后台会被回收，定期检查由浏览器唤醒，不依赖常驻定时器。
  EXT.alarms.onAlarm.addListener(function (alarm) {
    if (alarm.name === UPDATE_NOTICE) checkExtUpdate(false).catch(function () {});
  });
  callExt(EXT.alarms.get, EXT.alarms, [UPDATE_NOTICE], function (err, alarm) {
    if (!alarm) EXT.alarms.create(UPDATE_NOTICE, {periodInMinutes:60});
  });
} catch (e) {}

// 常规更新只读官网的静态版本文件，不消耗 REST API 额度。
async function publishedExtension(cur, force) {
  var urls = [EXT_DL_SITE.split('#')[0] + 'extension-version.json',
    'https://raw.githubusercontent.com/' + extRepoPath() + '/gh-pages/extension-version.json'];
  for (var url of urls) {
    var ctrl = new AbortController();
    var timer = setTimeout(function () { ctrl.abort(); }, 3500);
    try {
      var response = await fetch(url, {cache:'no-store', credentials:'omit', signal:ctrl.signal});
      if (!response.ok) continue;
      var ver = (await response.json()).version;
      if (typeof ver !== 'string' || !/^\d+\.\d+\.\d+$/.test(ver)) continue;
      return {ver:ver, tag:'ext-v' + ver, url:EXT_DL_SITE, hasUpdate:cmpVer(ver,cur)>0};
    } catch (e) {} finally { clearTimeout(timer); }
  }
  // 仅手动检测时，静态源都不可用才回退到 Release 接口。
  if (!force) throw new Error('暂时无法读取官网版本信息');
  var list = await ghFetch('/repos/' + extRepoPath() + '/releases?per_page=30', await getSettings());
  return pickExtRelease(list, cur);
}

async function loadUpdate(force) {
  var cur = extVersion();
  if (!force && extUpdate && Date.now() - (extUpdate.ts || 0) < (extUpdate.error ? 900000 : EXT_UPD_TTL)) return extUpdate;
  if (!force) {
    try {
      var cached = (await EXT.storage.local.get('extUpd')).extUpd;
      if (cached && cached.cur === cur && Date.now() - (cached.ts || 0) < (cached.error ? 900000 : EXT_UPD_TTL)) {
        extUpdate = cached;
        await announceUpdate(cached);
        return cached;
      }
    } catch (e) {}
  }
  var out = { cur: cur, hasUpdate: false, ts: Date.now(), site: EXT_DL_SITE };
  try {
    var best = await publishedExtension(cur, force);
    if (best) {
      out.tag = best.tag;
      out.ver = best.ver;
      out.url = best.url;
      out.hasUpdate = best.hasUpdate;
    }
  } catch (e) {
    // 查不到就安静地算了：这只是提醒，不该弹错误框打扰下载
    out.error = (e && e.message) || String(e);
  }
  if (out.error && extUpdate && extUpdate.hasUpdate) return force ? out : extUpdate;
  extUpdate = out;
  try { await EXT.storage.local.set({ extUpd: out }); } catch (e) {}
  await announceUpdate(out);
  return out;
}

/* 有下载任务时保留数量，并标出版本更新。 */
function paintUpdBadge() {
  updateBadge();
}

function normRelease(r, repo) {
  return {
    tag: r.tag_name,
    name: r.name || r.tag_name,
    prerelease: !!r.prerelease,
    draft: !!r.draft,
    published: r.published_at,
    body: r.body || '',
    assets: (r.assets || []).map(function (a) {
      return {
        name: a.name,
        size: a.size,
        digest: a.digest || '',
        type: a.content_type,
        downloads: a.download_count,
        url: a.browser_download_url || ('https://github.com/' + repo + '/releases/download/' + r.tag_name + '/' + a.name)
      };
    }),
    html: r.html_url
  };
}

async function releasePage(clean, settings, force, allowStale) {
  await apiReady;
  var scope = apiScope(settings);
  var key = clean.toLowerCase();
  var cached = scope.pages.get(key);
  if (cached && !force && !activeLimit(scope) && Date.now() - cached.ts < RELEASE_TTL) {
    return Object.assign({}, cached, {notice:'最近 5 分钟的缓存 · 可在扩展弹窗点 ↻ 刷新'});
  }
  if (!scope.pending.has(key)) {
    var request = (async function () {
      var source = {};
      var rows = await ghFetch('/repos/' + clean + '/releases?per_page=30', settings, source);
      var page = {repo:clean, ts:Date.now(), via:source.via || '',
        releases:rows.filter(function (r) { return !r.draft; }).map(function (r) { return normRelease(r, clean); })};
      scope.pages.delete(key);
      scope.pages.set(key, page);
      if (scope.pages.size > 8) scope.pages.delete(scope.pages.keys().next().value);
      if (scope === anonymousApi) {
        // 限制会话缓存的总大小，不挤占下载队列空间。
        var budget = 320000;
        var pages = Array.from(scope.pages).reverse().filter(function (pair) {
          var n = JSON.stringify(pair).length;
          if (n > budget || Date.now() - pair[1].ts >= RELEASE_STALE) return false;
          budget -= n;
          return true;
        }).reverse();
        await saveApiSession({releasePages:pages});
      }
      return page;
    })().finally(function () { scope.pending.delete(key); });
    scope.pending.set(key, request);
  }
  try { return await scope.pending.get(key); }
  catch (e) {
    if (!allowStale || !cached || !cached.releases.length || Date.now() - cached.ts >= RELEASE_STALE ||
        !(e.retryAt || e.status === 0 || e.status >= 500)) throw e;
    return Object.assign({}, cached, {notice:e.message + ' 正在显示 ' + localTime(cached.ts) + ' 的缓存。'});
  }
}

async function listReleases(repo, perPage, force) {
  var settings = await getSettings();
  var clean = String(repo || '').trim().replace(/^https?:\/\/github\.com\//i, '').replace(/\/+$/, '').replace(/\.git$/i, '');
  if (!/^[\w.-]+\/[\w.-]+$/.test(clean) || clean.split('/').some(function (s) { return /^\.+$/.test(s); })) {
    throw new Error('仓库地址要写成 owner/repo，例如 sharkdp/bat');
  }
  try {
    var page = await releasePage(clean, settings, force, true);
  } catch (err) {
    if (err.retryAt) err.releaseUrl = 'https://github.com/' + clean + '/releases';
    throw err;
  }
  return {repo:page.repo, via:page.via, notice:page.notice || '',
    releases:page.releases.slice(0, perPage || 30)};
}

async function listAssets(repo, tag) {
  var out = await listReleases(repo, 30);
  if (!out.releases.length) {
    // 仓库只有 tag 没有 Release 时，退一步用 tags 列表拼下载地址不现实，直接说明
    throw new Error('这个仓库还没有发布 Release');
  }
  var rel;
  if (tag && tag !== 'latest') {
    rel = out.releases.filter(function (r) { return r.tag === tag; })[0];
    if (!rel) throw new Error('找不到版本 ' + tag);
  } else {
    rel = out.releases.filter(function (r) { return !r.prerelease; })[0] || out.releases[0];
  }
  return { repo: out.repo, via: out.via, notice: out.notice, release: rel, releases: out.releases.map(function (r) { return { tag: r.tag, name: r.name, prerelease: r.prerelease }; }) };
}

/* ---------------- 线路池 + 线路健康度 ---------------- */

var routeStats = null;        // prefix -> {ok, fail, sumBps, last}
var statsDirty = false;
var STATS_VER = 2;            // 1 = 旧版（把「测速失败」也算成一次失败，数据被污染）

async function loadStats() {
  if (routeStats) return routeStats;
  try {
    var got = await EXT.storage.local.get(['routeStats', 'routeStatsVer']);
    if ((got.routeStatsVer || 0) < STATS_VER) {
      /* 旧版每次测速都会给连不上的线路记一次「失败」，于是「3败」其实是 3 次测速，
       * 并不是用户下载失败 3 次，还会把线路一路冷却下去。这里清一次，重新开始记。 */
      routeStats = {};
      try { await EXT.storage.local.set({ routeStats: {}, routeStatsVer: STATS_VER }); } catch (e) {}
      return routeStats;
    }
    routeStats = got.routeStats || {};
  } catch (e) {
    routeStats = {};
  }
  return routeStats;
}

function saveStats() {
  if (!statsDirty) return;
  statsDirty = false;
  try { EXT.storage.local.set({ routeStats: routeStats || {} }); } catch (e) {}
}

/* 成功：记速度，慢速会自然把分数拉下来；失败：记次数，连着失败就冷却一段时间 */
function noteRoute(prefix, ok, bps) {
  if (prefix === undefined) return;
  loadStats().then(function (s) {
    var e = s[prefix] || { ok: 0, fail: 0, sumBps: 0 };
    if (ok) {
      e.ok++;
      e.sumBps += Math.max(0, bps || 0);
      e.failStreak = 0;
      badUntil.delete(prefix);
    } else {
      e.fail++;
      e.failStreak = (e.failStreak || 0) + 1;
      // 真下载连挂两次才冷却：5 分钟起，最多 10 分钟（不会因为几次抖动就把线路锁半天）
      if (e.failStreak >= 2) {
        var ms = Math.min(10 * 60 * 1000, 5 * 60 * 1000 * Math.pow(2, e.failStreak - 2));
        badUntil.set(prefix, Date.now() + ms);
      }
    }
    e.last = Date.now();
    s[prefix] = e;
    statsDirty = true;
    setTimeout(saveStats, 1500);
  });
}

/* 最近一次测速结果：prefix -> 实测速度（只取成功的） */
function probeBps() {
  var m = {};
  var list = (probeCache && probeCache.list) || [];
  list.forEach(function (r) { if (r && r.ok) m[r.prefix] = r.bps || 0; });
  return m;
}

/* 慢 ≠ 坏。
 * 下载慢自动换线是对的，但别把它记成「失败」：以前换一次线就 badUntil 3 分钟 + noteRoute(false)，
 * 连续换两次这条线路直接被锁 5-10 分钟。用一阵子之后 20 条线路里只剩 5 条「可测速」，
 * 能挑的池子越用越小，速度自然越来越差。这里只做「暂时排后面」，不动历史成功率。 */
function demoteRoute(prefix, ms) {
  if (prefix === undefined || prefix === null) return;
  slowUntil.set(prefix, Date.now() + (ms || 90 * 1000));
}

var lastSiteSig = '';
async function refreshPool(force) {
  var r = await loadRoutePool(force);
  if (r && r.pool) {
    // 只有镜像名单真的变了才作废探活结果。
    // 原来每次都清，导致 Service Worker 一重启弹窗就显示「检测中」。
    var sig = POOL_SITES.map(function (x) { return x.base; }).join(',');
    if (sig !== lastSiteSig) {
      lastSiteSig = sig;
      probeCache = null;
      siteProbe = null;
      try { await EXT.storage.local.remove('siteProbe'); } catch (e) {}
    }
  }
  return {
    info: POOL_INFO,
    from: r && r.from,
    count: POOL_INFO ? POOL_INFO.count : 0,
    sites: POOL_SITES.length
  };
}

/* 后台刷池：5 分钟内不重复，不挡任何用户操作 */
var refreshingPool = null;
function refreshPoolLazy(force) {
  if (refreshingPool) return refreshingPool;
  refreshingPool = (async function () {
    try {
      var meta = (await EXT.storage.local.get('poolMeta')).poolMeta || {};
      if (!force && meta.lastForce && Date.now() - meta.lastForce < ROUTE_POOL_FORCE_GAP) return null;
      var r = await refreshPool(true);
      await EXT.storage.local.set({ poolMeta: { lastForce: Date.now() } });
      return r;
    } catch (e) {
      return null;
    } finally {
      refreshingPool = null;
    }
  })();
  return refreshingPool;
}

/* ---------------- GitHub 国内访问：整站镜像 ---------------- */

var DNR_REDIRECT_ID = 9101;
var DNR_ALLOW_ID = 9102;
var MIRROR_SCRIPT_ID = 'gh-mirror';
var SITE_PROBE_TTL = 10 * 60 * 1000;
var siteProbe = null;         // {ts, list:[{name,base,ok,ms}]}

/* 怎么判断「这个响应真的是 GitHub 页面」：
 * GitHub 的 HTML 必定带 <html data-color-mode>、fluid-icon 或 octolytics，
 * 而镜像自己的落地页 / Cloudflare 错误页都不带。三个特征里命中一个就算过，
 * 比只看 data-color-mode 少漏判。 */
var LOOKS_GITHUB = /data-color-mode|fluid-icon|octolytics|<title>[^<]*GitHub/i;

// Chrome 限制的是每个正则编译后的内存。直连例外使用独立 URL 过滤器，避免整批规则被拒绝。
var BOOST_DIRECT_FILTERS = DIRECT_GITHUB_PATHS.map(function (path) {
  return '||github.com/' + path + '^';
}).concat(['||github.com/*/releases/download^', '||github.com/*?ghdl_original=1', '||github.com/*&ghdl_original=1']);
var BOOST_RULE_IDS = [DNR_REDIRECT_ID].concat(BOOST_DIRECT_FILTERS.map(function (_, i) {
  return DNR_ALLOW_ID + i;
}));

/* 规则只匹配 main_frame（页面导航）：
 * - 页面里点链接、地址栏输入都会跳镜像
 * - 下载请求（扩展发起 / xmlhttprequest / other）完全不受影响，仍走线路池
 */
function boostRules(site) {
  // 裸路径型：镜像域名 + 原路径；前缀型：镜像域名 + 完整 github 地址
  var sub = site.kind === 'prefix'
    ? site.base + 'https://github.com/\\1'
    : site.base + '/\\1';
  return BOOST_DIRECT_FILTERS.map(function (filter, i) {
    return {
      id: DNR_ALLOW_ID + i,
      priority: 3,
      action: { type: 'allow' },
      condition: { urlFilter: filter, resourceTypes: ['main_frame'] }
    };
  }).concat([
    {
      id: DNR_REDIRECT_ID,
      priority: 2,
      action: { type: 'redirect', redirect: { regexSubstitution: sub } },
      condition: {
        regexFilter: '^https?://(?:www\\.)?github\\.com/(.*)$',
        resourceTypes: ['main_frame']
      }
    }
  ]);
}

async function applyBoost(enabled, site) {
  var api = EXT.declarativeNetRequest;
  if (!api || !api.updateDynamicRules) {
    return { error: '此浏览器不支持请求重定向（Firefox 需 113 以上）' };
  }
  var s = site ? (typeof site === 'string' ? siteOfBase(site, null) : site) : null;
  try {
    await api.updateDynamicRules({
      removeRuleIds: BOOST_RULE_IDS,
      addRules: (enabled && s) ? boostRules(s) : []
    });
    return { ok: true };
  } catch (e) {
    return { error: '规则写入失败：' + ((e && e.message) || e) };
  }
}

/* 镜像域名是动态的，manifest 里的 content_scripts 写不死，注册/换站时动态注入。
 * 注入 content.js 是为了让下载面板在镜像页上照样出现（路径结构和 github.com 一致）。 */
async function syncMirrorScript(site) {
  if (!EXT.scripting || !EXT.scripting.registerContentScripts) return false;
  var reg = function (opt) { return EXT.scripting.registerContentScripts(opt); };
  var base = site ? (typeof site === 'string' ? site : site.base) : '';
  try {
    var cur = await EXT.scripting.getRegisteredContentScripts({ ids: [MIRROR_SCRIPT_ID] });
    if (!base) {
      if (cur.length) await EXT.scripting.unregisterContentScripts({ ids: [MIRROR_SCRIPT_ID] });
      return true;
    }
    var spec = {
      id: MIRROR_SCRIPT_ID,
      matches: [siteBase(base) + '/*'],
      js: ['src/common.js', 'src/content.js', 'src/mirror.js'],
      runAt: 'document_idle'
    };
    if (cur.length) {
      if (String(cur[0].matches) === String(spec.matches) && String(cur[0].js) === String(spec.js)) return true;
      if (EXT.scripting.updateContentScripts) {
        await EXT.scripting.updateContentScripts([spec]);
        return true;
      }
      await EXT.scripting.unregisterContentScripts({ ids: [MIRROR_SCRIPT_ID] });
    }
    try {
      await reg([Object.assign({ persistAcrossSessions: true }, spec)]);
    } catch (e) {
      await reg([spec]);   // 老版本 Firefox 不认 persistAcrossSessions
    }
    return true;
  } catch (e) {
    return false;
  }
}

// 先让镜像页可以挂载下载面板，再启用重定向。规则写入失败时恢复原注册。
async function enableMirror(site, settings) {
  if (!await syncMirrorScript(site)) return { error: '无法加载镜像页下载面板，请检查扩展的网站访问权限' };
  var result = await applyBoost(true, site);
  if (result.error) await syncMirrorScript(settings.ghBoost && settings.ghSiteCache || '');
  return result;
}

/* 探活一个镜像：打一个真实仓库页，边读边判定，命中特征就断开。
 * 判定用 GitHub 页面 <html data-color-mode=...> —— 它出现在前 200 字节里，
 * 比找 <title> 稳（GitHub 页面开头有一大段空行和样式，title 可能靠后）。
 * 镜像自己的落地页 / Cloudflare 错误页都不带这个标记，不会误判成可用。 */
async function probeOneSite(site) {
  var t0 = Date.now();
  var ctrl = new AbortController();
  var timer = setTimeout(function () { ctrl.abort(); }, 4500);
  try {
    var res = await fetch(siteUrl(site, 'https://github.com/octocat/Hello-World'), {
      cache: 'no-store',
      credentials: 'omit',
      signal: ctrl.signal
    });
    var head = '';
    var ok = false;
    if (res.ok) {
      if (res.body && res.body.getReader) {
        var rd = res.body.getReader();
        var dec = new TextDecoder();
        for (var i = 0; i < 3; i++) {            // 最多读 3 块，通常第一块就命中
          var chunk = await rd.read();
          if (!chunk || chunk.done || !chunk.value) break;
          head += dec.decode(chunk.value, { stream: true });
          if (LOOKS_GITHUB.test(head)) { ok = true; break; }
        }
        try { rd.cancel(); } catch (e) {}
      } else {
        head = String(await res.text()).slice(0, 8192);
        ok = LOOKS_GITHUB.test(head);
      }
    }
    clearTimeout(timer);
    return { name: site.name, base: site.base, kind: site.kind, ok: ok, ms: Date.now() - t0 };
  } catch (e) {
    clearTimeout(timer);
    return { name: site.name, base: site.base, kind: site.kind, ok: false, ms: 0 };
  }
}

async function probeSites(force) {
  if (!force) {
    if (!siteProbe) {
      try { siteProbe = (await EXT.storage.local.get('siteProbe')).siteProbe || null; } catch (e) {}
    }
    if (siteProbe && Date.now() - (siteProbe.ts || 0) < SITE_PROBE_TTL) return siteProbe;
  }
  var st = await getSettings();
  var list = allSites(st);
  var res = await Promise.all(list.map(probeOneSite));
  res.sort(function (a, b) {
    if (a.ok !== b.ok) return a.ok ? -1 : 1;
    return a.ms - b.ms;
  });
  siteProbe = { ts: Date.now(), list: res };
  try { await EXT.storage.local.set({ siteProbe: siteProbe }); } catch (e) {}
  return siteProbe;
}

/* 只读缓存，永不阻塞：界面先拿上次的结论把 UI 画出来 */
async function siteProbeCached() {
  if (siteProbe) return siteProbe;
  try { siteProbe = (await EXT.storage.local.get('siteProbe')).siteProbe || null; } catch (e) {}
  return siteProbe;
}

/* 后台探活，同一时刻只跑一份；完成后顺手把挂掉的镜像换掉 */
var probingSites = null;
function siteProbeLazy(force) {
  if (probingSites) return probingSites;
  probingSites = probeSites(!!force)
    .then(function (p) { healBoost(p); return p; })
    .catch(function () { return null; })
    .then(function (p) { probingSites = null; return p; });
  return probingSites;
}

/* 当前正在用的镜像挂了就静默换一个还能用的。
 * 放在后台做（不是等用户打开弹窗才做），下次开页面就不会白屏。 */
async function healBoost(probe) {
  try {
    var s = await getSettings();
    if (!s.ghBoost) return;
    var raw = s.ghSite || s.ghSiteCache;
    if (!raw) return;
    var cur = siteOfBase(raw, s);
    var list = (probe && probe.list) || [];
    var hit = list.filter(function (x) { return x.base === cur.base; })[0];
    if (!hit || hit.ok) return;                    // 没测到 / 还活着
    var next = list.filter(function (x) { return x.ok && x.base !== cur.base; })[0];
    if (!next) return;                             // 全挂：保持现状，用户至少还能手点
    var site = { name: next.name, base: next.base, kind: next.kind };
    var r = await enableMirror(site, s);
    if (r.error) return;
    await saveSettings({ ghSiteCache: site.base });
  } catch (e) { /* 静默 */ }
}

/* 首次开启用：谁先探通就用谁，不必等全部 9 个都超时 */
async function pickSiteFast(settings) {
  var sub = settings || await getSettings();
  if (sub.ghSite) {
    var pin = siteOfBase(sub.ghSite, sub);
    if (pin) return { site: pin, pinned: true };
  }
  var list = allSites(sub);
  var cached = sub.ghSiteCache;
  // 上次用过的那台排最前：多数情况下它还活着，能立刻返回
  list = list.slice().sort(function (a, b) {
    return (b.base === cached ? 1 : 0) - (a.base === cached ? 1 : 0);
  });
  return new Promise(function (resolve) {
    var settled = false;
    var left = list.length;
    var results = [];
    if (!left) { resolve({ site: null }); return; }
    list.forEach(function (site) {
      probeOneSite(site).then(function (r) {
        results.push(r);
        if (!settled && r.ok) {
          settled = true;
          resolve({ site: { name: r.name, base: r.base, kind: r.kind }, ms: r.ms });
        }
        if (--left <= 0 && !settled) { settled = true; resolve({ site: null }); }
      }, function () {
        if (--left <= 0 && !settled) { settled = true; resolve({ site: null }); }
      });
    });
  });
}

/* 选镜像：手动固定 > 上次用的（还活着就继续用，避免每次换域名）> 最快可用 */
async function pickSite(settings, force) {
  var s = settings || await getSettings();
  if (s.ghSite) {
    var pin = siteOfBase(s.ghSite, s);
    if (pin) return { site: pin, pinned: true, probe: siteProbe };
  }
  var probe = await probeSites(force);
  var ok = probe.list.filter(function (x) { return x.ok; });
  if (!ok.length) return { site: null, probe: probe };
  var cached = s.ghSiteCache;
  var keep = ok.filter(function (x) { return cached && x.base === cached; })[0];
  var pick = keep || ok[0];
  return { site: { name: pick.name, base: pick.base, kind: pick.kind }, probe: probe };
}

/* 状态面板：只用缓存立刻回，过期就在后台补一次，绝不让弹窗卡在探测上 */
async function boostState() {
  var s = await getSettings();
  var probe = await siteProbeCached();
  if (!probe || Date.now() - (probe.ts || 0) > SITE_PROBE_TTL) siteProbeLazy(false);

  var raw = s.ghSite || s.ghSiteCache;
  var site = null;
  if (raw) {
    var st = siteOfBase(raw, s);
    var hit = ((probe && probe.list) || []).filter(function (x) {
      return x.base === st.base || x.name === st.name;
    })[0];
    site = {
      name: st.name,
      base: st.base,
      kind: st.kind,
      ok: hit ? hit.ok : null,
      ms: hit ? hit.ms : 0
    };
  }
  return {
    on: !!s.ghBoost,
    site: site,
    pinned: s.ghSite || '',
    sites: (probe && probe.list) || [],
    checking: !probe || Date.now() - (probe.ts || 0) > SITE_PROBE_TTL
  };
}

async function setBoost(on) {
  var s = await getSettings();
  if (!on) {
    var off = await applyBoost(false, '');
    if (off.error) return off;
    await syncMirrorScript('');
    await saveSettings({ ghBoost: false });
    return { on: false };
  }

  // 线路池刷新放后台：等它跑完再开开关，用户会以为按钮坏了
  refreshPoolLazy();

  // 快路径：有上次用过的镜像就直接生效，通常 100ms 内完成，后台再复核换线
  var quick = s.ghSite ? siteOfBase(s.ghSite, s)
    : (s.ghSiteCache ? siteOfBase(s.ghSiteCache, s) : null);
  if (quick) {
    await ensureSitePerms([quick]);
    var rq = await enableMirror(quick, s);
    if (!rq.error) {
      await saveSettings({ ghBoost: true, ghSiteCache: quick.base });
      siteProbeLazy(true);                       // 后台确认它还活着，挂了自动换
      return { on: true, site: quick, quick: true };
    }
  }

  // 首次开启（或上次那个写规则失败）：探到第一个能用的就上
  var picked = await pickSiteFast(s);
  if (!picked.site) {
    await new Promise(function (r) { setTimeout(r, 700); });
    picked = await pickSiteFast(s);
  }
  if (!picked.site) {
    var pr = await siteProbeCached();
    return {
      error: '镜像全部连不上，先保持直连。可在设置里填一个能用的镜像地址，或稍后再试（镜像会随线路池实时更新）。',
      sites: (pr && pr.list) || []
    };
  }
  await ensureSitePerms([picked.site]);
  var r = await enableMirror(picked.site, s);
  if (r.error) return r;
  await saveSettings({ ghBoost: true, ghSiteCache: picked.site.base });
  siteProbeLazy(true);
  return { on: true, site: picked.site, ms: picked.ms };
}

/* ---------------- 线路测速 ---------------- */

function cacheKeyOf(url) {
  var p = parseAssetUrl(url);
  return p ? p.owner + '/' + p.repo + '@' + p.tag : url;
}

/* fetch 被拦时只会丢一个 TypeError，光凭它分不清两种情况：
 *   ① 镜像没开跨域 —— 只是浏览器不让我们读响应，downloads 下载完全没问题；
 *   ② 域名/网络真不通 —— 下载也一定失败。
 * 用 no-cors 再问一次就能区分：能拿到响应说明网络可达（①），仍失败才是②。
 * 这一步很关键：之前把②也当成①，还让「直连 518B/s」抢在所有镜像前面，
 * 结果一直在最慢的那条线路上硬爬。 */
async function reachableNoCors(url, timeoutMs) {
  var ctrl = new AbortController();
  var timer = setTimeout(function () { ctrl.abort(); }, timeoutMs || 3000);
  try {
    await fetch(url, { mode: 'no-cors', cache: 'no-store', redirect: 'follow', signal: ctrl.signal });
    try { ctrl.abort(); } catch (e) {}    // 只确认可达，别把整个文件拖下来
    return true;
  } catch (e) {
    return false;
  } finally {
    clearTimeout(timer);
  }
}

/* 试拉一小段估速度。
 *
 * 两个关键点，都是被「早上很快、用一阵就慢」教出来的：
 * 1) 到点还没读完不判「超时」，直接按已经拿到的字节算速度。
 *    以前慢线路（比如 30KB/s）在 5.5 秒里读不完 96KB，会被记成「测不出速度」，
 *    排到「跨域受限」那一档后面，于是永远轮不到它 —— 可它其实能下。
 * 2) 速度取「最后一段」的窗口值，而不是整段平均。
 *    镜像典型行为是首包爆发几 MB/s、随后限速到几十 KB/s，整段平均会把这段限速抹平，
 *    于是每次都挑中那条被限速的线路。 */
async function probeOne(route, fileUrl, timeoutMs) {
  var limit = timeoutMs || MIRROR_TIMEOUT_MS;
  var ctrl = new AbortController();
  var timer = setTimeout(function () { ctrl.abort(); }, limit);
  var t0 = performance.now();
  var got = 0;
  var ttfb = 0;
  var status = 0;
  var samples = [];             // {t, b} 最近若干次读取，用来算尾窗速度
  var reader = null;

  function measure(endAt) {
    if (!got) return 0;
    var dur = Math.max(0.05, (endAt - t0) / 1000);
    var bps = got / dur;
    if (got < PROBE_BYTES && samples.length > 1) {
      // 没读满：说明还在限速中，取最后 1.2 秒的窗口速度
      for (var i = samples.length - 1; i >= 0; i--) {
        var span = (endAt - samples[i].t) / 1000;
        if (span >= 0.6) {
          var w = (got - samples[i].b) / span;
          if (w > 0) bps = Math.min(bps, w);   // 尾窗更慢就以尾窗为准
          break;
        }
      }
    }
    return Math.round(bps);
  }

  try {
    var res = await fetch(routeUrl(route, fileUrl), {
      headers: { Range: 'bytes=0-' + (PROBE_BYTES - 1), Accept: 'application/octet-stream' },
      cache: 'no-store',
      redirect: 'follow',
      signal: ctrl.signal
    });
    ttfb = performance.now() - t0;
    status = res.status;
    if (res.status !== 200 && res.status !== 206) {
      try { res.body && res.body.cancel(); } catch (e) {}
      return { ok: false, code: res.status, ms: Math.round(ttfb) };
    }
    var ct = (res.headers.get('content-type') || '').toLowerCase();
    if (ct.indexOf('text/html') >= 0) {
      try { res.body && res.body.cancel(); } catch (e) {}
      return { ok: false, code: 'html', ms: Math.round(ttfb) };
    }
    if (!res.body || !res.body.getReader) {
      var buf = await res.arrayBuffer();
      got = buf.byteLength;
      return { ok: got > 0, code: res.status, bytes: got, ms: Math.round(ttfb), bps: measure(performance.now()) };
    }
    reader = res.body.getReader();
    while (got < PROBE_BYTES) {
      var r = await reader.read();
      if (r.done) break;
      got += r.value.byteLength;
      samples.push({ t: performance.now(), b: got });
      if (samples.length > 24) samples.shift();
    }
    try { await reader.cancel(); } catch (e) {}
    return {
      ok: got > 0, code: status, bytes: got, ms: Math.round(ttfb),
      bps: measure(performance.now()), partial: got < PROBE_BYTES
    };
  } catch (e) {
    // 超时被 abort：已经读到的字节照样能算速度，比一律记「超时」有用得多
    if (got > 0) {
      return {
        ok: true, code: status, bytes: got, ms: Math.round(ttfb || limit),
        bps: measure(performance.now()), partial: true, note: (e && e.name) || 'stop'
      };
    }
    var nm = (e && e.name) || '';
    if (nm === 'AbortError') return { ok: false, err: 'timeout', ms: Math.round(performance.now() - t0) };
    // TypeError：可能是跨域被拦，也可能压根连不上，再确认一次
    var reach = await reachableNoCors(routeUrl(route, fileUrl), 2500);
    return { ok: false, err: reach ? 'cors' : 'dead', ms: Math.round(performance.now() - t0) };
  } finally {
    clearTimeout(timer);
  }
}

/* 全线路并行试拉一小段，按实测速度排好序 */
async function probeRoutes(probeUrl, cacheKey, force) {
  var settings = await getSettings();
  var key = cacheKey || cacheKeyOf(probeUrl);
  if (!force) {
    if (probeCache && probeCache.key === key && Date.now() - probeCache.ts < ttlOf(probeCache)) return probeCache;
    if (!probeCache) {
      var saved = (await EXT.storage.local.get('routeCache')).routeCache;
      if (saved && saved.key === key && Date.now() - saved.ts < ttlOf(saved)) {
        probeCache = saved;
        return saved;
      }
    }
  }
  var routes = allRoutes(settings);
  var list = await Promise.all(routes.map(async function (r) {
    var got = await probeOne(r, probeUrl);
    return Object.assign({ name: r.name, prefix: r.prefix }, got);
  }));
  list.sort(function (a, b) {
    if (a.ok !== b.ok) return a.ok ? -1 : 1;
    if (a.ok) return (b.bps || 0) - (a.bps || 0);
    return (a.ms || 99999) - (b.ms || 99999);
  });
  var okCount = list.filter(function (r) { return r.ok; }).length;
  var blocked = list.filter(function (r) { return !r.ok && r.err === 'cors'; }).length;
  /* 测速结果只用于这一次的排序，不再写进「历史成功率」：
   * 测速失败不等于这条线路下载会失败（比如域名被浏览器拦、或者只是这次超时），
   * 记进去会让「0成/3败」这种数字看起来像用户下载失败了 3 次，还会把线路一路冷却掉。
   * 历史成绩只由真实下载结果（noteRoute）来记。 */
  var out = { key: key, ts: Date.now(), list: list, probeUrl: probeUrl, okCount: okCount, blocked: blocked };
  probeCache = out;
  try { await EXT.storage.local.set({ routeCache: out }); } catch (e) {}
  return out;
}

/* 全失败的结果不长期缓存：镜像抖动/网络抖动过去后能很快重新测到 */
function ttlOf(cached) {
  var ok = typeof cached.okCount === 'number'
    ? cached.okCount
    : (cached.list || []).filter(function (r) { return r.ok; }).length;
  return ok > 0 ? PROBE_TTL_MS : PROBE_TTL_FAIL_MS;
}

/* 给某个文件排好要依次尝试的线路 */
/* 线路分档：决定「先试谁」。这里最容易犯的错是只看「测速成功」——
 * 直连被测到 518B/s 也算成功，于是它排第一，所有镜像永远轮不到。
 *  0 实测够快      → 按速度从高到低
 *  1 测不出速度（跨域/未知）→ 网络可达，下载照样能走，排第二
 *  2 测得出来但很慢（直连 518B/s 这种）→ 排第三
 *  3 连不上/超时/HTTP 错 → 最后才试
 */
function routeTier(p) {
  if (!p) return 1;
  if (p.ok && (p.bps || 0) >= ROUTE_GOOD_BPS) return 0;
  if (!p.ok && p.err === 'cors') return 1;
  if (p.ok) return 2;
  return 3;
}

// 分时学习只使用每条线路真正传输的字节与用时，不能把多线总速度算在第一条上。
async function rememberLanes(task, samples) {
  if (!Array.isArray(samples) || !samples.length) return;
  var stats = await loadStats();
  samples.forEach(function (m) {
    if (!(task.segPool || []).some(function (r) { return r.prefix === m.prefix; })) return;
    var s = stats[m.prefix] || (stats[m.prefix] = {ok:0,fail:0,sumBps:0});
    var period = task.evening ? 'evening' : 'day';
    var old = s[period];
    var rate = m.ms ? m.bytes * 1000 / m.ms : 0;
    var good = m.hits / Math.max(1,m.hits+m.fails);
    s[period] = {
      ts: Date.now(), first: m.hits ? Math.round(m.first / m.hits) : 0,
      speed: old ? 0.65*old.speed + 0.35*rate : rate,
      reliability: old ? 0.65*old.reliability + 0.35*good : good
    };
    noteRoute(m.prefix, m.hits > 0, rate);
  });
  statsDirty = true;
  saveStats();
}

async function routesForFile(url, settings) {
  var probed = null;
  if (settings.autoProbe) {
    try { probed = await probeRoutes(url); } catch (e) { probed = null; }
  } else {
    probed = probeCache || (await EXT.storage.local.get('routeCache')).routeCache || null;
  }
  var all = allRoutes(settings);
  var stats = await loadStats();
  var pmap = {};
  if (probed && probed.list) probed.list.forEach(function (r) { pmap[r.prefix] = r; });
  var decorated = all.map(function (r) {
    var p = pmap[r.prefix] || null;
    return { name: r.name, prefix: r.prefix, _p: p, _tier: routeTier(p) };
  });
  decorated.sort(function (a, b) {
    if (a._tier !== b._tier) return a._tier - b._tier;
    var ab = (a._p && a._p.ok) ? (a._p.bps || 0) : 0;
    var bb = (b._p && b._p.ok) ? (b._p.bps || 0) : 0;
    var night = eveningMode(null);
    var sa = timedSpeed(stats, a.prefix, ab, night);
    var sb = timedSpeed(stats, b.prefix, bb, night);
    if (sa !== sb) return sb - sa;
    return routeScore(stats, b.prefix) - routeScore(stats, a.prefix);   // 再按历史健康度
  });
  var order = decorated.map(function (r) { return { name: r.name, prefix: r.prefix }; });
  var now = Date.now();
  var fresh = order.filter(function (r) {
    return (badUntil.get(r.prefix) || 0) < now && (slowUntil.get(r.prefix) || 0) < now;
  });
  var soft = order.filter(function (r) {
    return (badUntil.get(r.prefix) || 0) < now && (slowUntil.get(r.prefix) || 0) >= now;
  });
  var cooling = order.filter(function (r) { return (badUntil.get(r.prefix) || 0) >= now; });
  var list = fresh.concat(soft, cooling);   // 真失败的排最后；「刚才慢」的排在中后，都还能兜底
  // 手动指定的线路优先（'@direct' 代表直连）
  var want = prefPrefix(settings && settings.preferRoute);
  if (want !== null) {
    var pi = -1;
    list.forEach(function (r, i) { if (r.prefix === want) pi = i; });
    if (pi > 0) {
      var pick = list.splice(pi, 1)[0];
      list.unshift(pick);
    }
  }
  return list;
}

/* 真正开下之前先探一字节：确认这条线路给的是文件而不是错误页 */
async function preflight(route, url) {
  var ctrl = new AbortController();
  var timer = setTimeout(function () { ctrl.abort(); }, 10000);
  try {
    var res = await fetch(routeUrl(route, url), {
      headers: { Range: 'bytes=0-0' },
      cache: 'no-store',
      redirect: 'follow',
      signal: ctrl.signal
    });
    var ct = (res.headers.get('content-type') || '').toLowerCase();
    try { res.body && res.body.cancel(); } catch (e) {}
    if (res.status !== 200 && res.status !== 206) return { ok: false, code: res.status };
    if (ct.indexOf('text/html') >= 0) return { ok: false, code: 'html' };
    return { ok: true };
  } catch (e) {
    return { ok: false, code: (e && e.name) || 'fail' };
  } finally {
    clearTimeout(timer);
  }
}

/* 从镜像页点文件名、右键菜单进来的任务只有地址、没有大小。
 * 分片判断依赖 size，取不到就会被当成「小文件」直接走单连接 —— 这正是
 * 「开了国内访问后下载反而只有单线程」的原因。这里用 Range 先问一次总大小。 */
async function probeFileSize(route, url) {
  var ctrl = new AbortController();
  var timer = setTimeout(function () { ctrl.abort(); }, 3500);
  try {
    var res = await fetch(routeUrl(route, url), {
      headers: { Range: 'bytes=0-0' },
      cache: 'no-store',
      redirect: 'follow',
      signal: ctrl.signal
    });
    var cr = res.headers.get('content-range') || '';
    var m = cr.match(/\/(\d+)/);
    var total = m ? Number(m[1]) : 0;
    if (!total && res.status === 200) {
      var len = Number(res.headers.get('content-length') || 0);
      if (len > 0) total = len;
    }
    try { res.body && res.body.cancel(); } catch (e) {}
    return total;
  } catch (e) {
    return 0;
  } finally {
    clearTimeout(timer);
  }
}

/* ---------------- 下载队列 ---------------- */

var ERR_TEXT = {
  NETWORK_FAILED: '网络中断',
  NETWORK_TIMEOUT: '连接超时',
  NETWORK_INVALID_REQUEST: '请求被拒绝',
  SERVER_BAD_CONTENT: '线路返回的内容不对',
  SERVER_UNAUTHORIZED: '线路要求鉴权',
  SERVER_FORBIDDEN: '线路返回 403',
  SERVER_UNREACHABLE: '线路连不上',
  FILE_NO_SPACE: '磁盘空间不足',
  FILE_ACCESS_DENIED: '没有写入权限',
  FILE_NAME_TOO_LONG: '文件名太长',
  FILE_TOO_LARGE: '文件超过系统限制',
  USER_CANCELED: '已取消'
};

function badRequest(code) {
  return code === 'html' || code === 404 || code === 403 || code === 410 || code === 429;
}

function notifyDone(title, message) {
  try {
    EXT.notifications.create({
      type: 'basic',
      iconUrl: 'icons/icon128.png',
      title: title,
      message: message
    }, function () { void EXT.runtime.lastError; });
  } catch (e) { /* ignore */ }
}

function pendingCount() {
  return tasks.filter(function (t) { return t.status === 'queued' || t.status === 'downloading' || t.status === 'probing'; }).length;
}

function updateBadge() {
  var n = pendingCount();
  try {
    if (!EXT.action || !EXT.action.setBadgeText) return;   // 老浏览器没有 action 也不该拖垮后台
    var newer = extUpdate && extUpdate.hasUpdate;
    if (EXT.action.setTitle) EXT.action.setTitle({title:newer ?
      'Release 下载助手 · 发现新版本 v' + extUpdate.ver + '，点此更新' : APP_INFO.name});
    if (newer || n) {
      EXT.action.setBadgeText({text:newer ? (n ? '↑' + n : '更新') : String(n)});
      EXT.action.setBadgeBackgroundColor({color:newer ? '#BC3125' : '#FF6A3D'});
      return;
    }
    EXT.action.setBadgeText({ text: '' });
  } catch (e) {}
}

function saveDiskQueue() {
  // 不保存令牌、测速 URL、Cookie 或带查询参数的临时下载地址。
  var rows = tasks.filter(function (t) {
    return t.disk && /^https:\/\/github\.com\/[^?#]+$/.test(t.url) &&
      ['paused','probing','queued','downloading'].includes(t.status);
  }).map(function (t) {
    return {id:t.id,url:t.url,name:t.name,path:t.path,size:t.size,digest:t.digest || '',
      total:t.size,status:'paused',disk:true,committed:t.committed || 0,
      received:t.committed || 0,tries:0,routeIdx:0,speed:0};
  });
  return EXT.storage.local.set({diskQueue:rows});
}

async function persist() {
  try {
    await saveDiskQueue();
    var active = tasks.filter(function (t) {return !['failed','done','canceled'].includes(t.status);});
    var recent = tasks.filter(function (t) {return ['failed','done','canceled'].includes(t.status);}).slice(-50);
    await EXT.storage.session.set({ tasks: tasks.filter(function(t){return active.includes(t) || recent.includes(t);}) });
  } catch (e) {}
}

function pushTask(t) {
  tasks.push(t);
  if (tasks.length > 60) {
    var old = tasks.findIndex(function (x) { return ['done','failed','canceled'].includes(x.status); });
    if (old >= 0) tasks.splice(old,1);
  }
}

/* 按两次事件之间的增量算瞬时速度，再做一次平滑，避免数字乱跳 */
function sampleSpeed(task, received) {
  var now = Date.now();
  if (task._lastByteAt) task._lastByteAt = now;
  task.stalled = false;
  var prev = task._sp;
  if (!prev) { task._sp = { b: received, t: now }; return; }
  var dt = (now - prev.t) / 1000;
  if (dt < 0.35) return;
  var inst = Math.max(0, (received - prev.b) / dt);
  task.speed = Math.round(task.speed ? task.speed * 0.45 + inst * 0.55 : inst);
  if (!task.bestSpeed || task.speed > task.bestSpeed) task.bestSpeed = task.speed;
  task._sp = { b: received, t: now };
  maybeBoost(task);
  judgeSlow(task);
}

/* 自动「暂停→继续」提速：
 * 单连接靠 downloads 的 pause/resume，等于让浏览器换一条连接重新要剩余字节；
 * 分片下载则把慢掉的分片重连，已经下好的部分不丢。
 * 扩展触发条件：掉到本次峰值 45% 以下、连着两次、间隔 25 秒、最多 5 次。 */
function maybeBoost(task) {
  if (task.status !== 'downloading') return false;   // 暂停/排队时别乱重连
  var total = task.total || task.size || 0;
  if (!total) return false;
  if (task.whole || task.verifying || task.blobUrl) return false;
  if ((task.boostCount || 0) >= 5) return false;
  if (total - task.received < 1024 * 1024) return false;    // 尾巴就不折腾了
  var now = Date.now();
  if (now - (task.lastBoostAt || 0) < 25000) return false;
  var th = Math.max(5, (settingsCache || DEFAULT_SETTINGS).lowSpeedKB || 40) * 1024;
  // 两种情况都值得重连：掉到本次峰值一半以下，或者本身就慢得可怜
  var dip = task.bestSpeed && task.speed < task.bestSpeed * 0.45;
  var absSlow = task.speed > 0 && task.speed < th;
  if (!dip && !absSlow) {
    task.slowStreak = 0;
    return false;
  }
  task.slowStreak = (task.slowStreak || 0) + 1;
  if (task.slowStreak < 2) return false;
  task.slowStreak = 0;
  task.boostCount = (task.boostCount || 0) + 1;
  task.lastBoostAt = now;
  task.boosting = true;
  setTimeout(function () { task.boosting = false; }, 1800);
  if (task.segmented) {
    segSend({ type: 'seg-boost', id: task.id });
    /* 同一地址重连两次还没起色，说明不是「连接走霉运」，而是这条线路被限速了 ——
     * 这时候原地重连多少次都一样，换线路才有用。 */
    if ((task.segLanes || 0) < 2 && (task.boostCount || 0) >= 2 && (task.routeRotations || 0) < MAX_SEG_ROTATIONS) {
      rotateSeg(task, null);
    }
  } else if (task.downloadId) {
    try {
      callExt(EXT.downloads.pause, EXT.downloads, [task.downloadId], function () {
        setTimeout(function () {
          callExt(EXT.downloads.resume, EXT.downloads, [task.downloadId]);
        }, 400);
      });
    } catch (e) {}
  }
  return true;
}

/* 慢速判定：连续 SLOW_JUDGE_MS 低于阈值就把任务标成 slow，界面据此提示换线路 */
// 多线同时变慢时，最多补测两条未在使用的线路。只替换最慢的一条，保留其余连接。
async function tryFasterLane(task) {
  var now = Date.now();
  if (!task.segmented || task.whole || !task.segActive || task.segActive.length < 1 ||
      now - (task.lastExtraProbe || 0) < 45000 || (task.extraRounds || 0) >= 3) return;
  var settings = settingsCache || DEFAULT_SETTINGS;
  if (!settings.autoProbe || settings.preferRoute) return;
  var candidates = (task.segPool || []).filter(function (r) {
    return task.segActive.indexOf(r.prefix) < 0 && (badUntil.get(r.prefix) || 0) < now &&
      (slowUntil.get(r.prefix) || 0) < now;
  });
  if (!candidates.length) return;
  task.lastExtraProbe = now;
  var offset = 2 * (task.extraRounds || 0) % candidates.length;
  task.extraRounds = (task.extraRounds || 0) + 1;
  var tested = await Promise.all(candidates.slice(offset, offset + 2).map(async function (r) {
    var result = await probeOne(r, task.url, 3000);
    return { route: r, speed: result.ok && result.code === 206 ? result.bps : 0 };
  }));
  var best = tested.sort(function (a, b) { return b.speed - a.speed; })[0];
  if ((!task.busy && !(task.peak && task.busySince)) || task.status !== 'downloading' || !task.segmented || task.whole ||
      task.segActive.indexOf(best.route.prefix) >= 0 || !task.laneRates) return;
  var worst = task.segActive.slice().sort(function (a, b) {
    return (task.laneRates[a] || 0) - (task.laneRates[b] || 0);
  })[0];
  if (!(best.speed > Math.max(64 * 1024, (task.laneRates[worst] || 0) * 1.5))) return;
  segSend({ type: 'seg-replace', id: task.id, old: worst, urls: [best.route] });
  task.segActive[task.segActive.indexOf(worst)] = best.route.prefix;
  demoteRoute(worst, 90000);
  if (task.routePrefix === worst) {
    task.routePrefix = best.route.prefix;
    task.route = best.route.name;
  }
}

function judgeSlow(task) {
  if (task.status !== 'downloading') return;         // 暂停时速度本来就是 0，别误判成慢
  if (task.blobUrl || task.verifying) return;
  var s = settingsCache || DEFAULT_SETTINGS;
  var th = Math.max(5, s.lowSpeedKB || 40) * 1024;
  var total = task.total || task.size || 0;
  var now = Date.now();
  var nearEnd = total && task.received > total * 0.92;
  if (!nearEnd && task.speed > 0 && task.speed < Math.max(th, 200 * 1024)) {
    task.busySince = task.busySince || now;
    task.busy = now - task.busySince >= 12000;
    if (task.busy || (task.peak && now - task.busySince >= 6000)) tryFasterLane(task).catch(function () {});
  } else {
    task.busy = false;
    task.busySince = 0;
  }
  if (task.whole || (!task.segmented && task.busy)) return;
  /* 分片任务多一条判据：掉到本次峰值的 35% 以下也算「变慢」。
   * 用户感受就是「刚才还有 800KB/s，现在只剩 100KB/s」——
   * 只看 40KB/s 这个绝对阈值的话，这种情况永远不会触发换线。
   * 峰值要超过 128KB/s 才算数，免得一上来就是慢线时反复比来比去。 */
  var dip = !!task.segmented && (task.bestSpeed || 0) > 128 * 1024 &&
    task.speed > 0 && task.speed < task.bestSpeed * 0.35;
  var absSlow = task.speed > 0 && task.speed <= th * 1.6;
  /* 「不算慢，但也没跑起来」（<480KB/s）值得去试更快的线路。
   * 但现在多线路并发时，这个速度已经是几条线加起来的总吞吐，
   * 片级调度每秒都在把慢片挪走 —— 整池重建反而会把已经热起来的连接全打断。
   * 所以只在「只剩一条线」时才用这条判据。 */
  var multiLane = (task.segLanes || 0) >= 2;
  var mediocre = !!task.segmented && !multiLane && task.speed > 0 && task.speed < SEG_TRY_BPS;
  if (!task.speed || nearEnd || (!absSlow && !dip && !mediocre)) {
    task.slowSince = 0;
    task.slow = false;
    return;
  }
  if (!task.slowSince) { task.slowSince = now; return; }
  var spent = now - task.slowSince;
  // 「速度慢」这个角标只在真的慢（或比峰值掉太多）时亮，200~400KB/s 不算
  if (spent >= SLOW_JUDGE_MS && (absSlow || dip)) task.slow = true;

  /* 分片任务：不重来，把剩余区间换到下一条线路。
   * 这是「用一阵就慢」的主要解法 —— 镜像被限速后，换条线路往往立刻回到几百 KB/s，
   * 而已经下好的部分一个字节都不浪费。 */
  if (task.segmented) {
    // 多条线路仍然有进度时，让上面的补测只替换最慢的一条，避免打断其余连接。
    if (multiLane) return;
    if ((task.routeRotations || 0) >= MAX_SEG_ROTATIONS) return;
    if ((absSlow || dip) && spent >= SEG_ROTATE_MS) {
      var prev = task.routePrefix;
      if (rotateSeg(task, null)) {
        demoteRoute(prev, 90 * 1000);   // 慢就暂时排后面，但不算「坏」
        task.slowSince = 0;
        task.slow = false;
        return;
      }
    }
    /* 速度「不算慢，但也没跑起来」（200KB/s 这种）：去看有没有实测更快的线路。
     * 换线不丢字节，试错成本就是几百毫秒的重连；没有明显更快的就不折腾。 */
    if (spent >= SEG_TRY_MS && task.speed > 0 && task.speed < SEG_TRY_BPS) {
      if (rotateSeg(task, null, { beat: Math.round(task.speed * 1.35) })) {
        task.slowSince = 0;
        return;
      }
    }
    return;
  }

  // 换线次数有上限；已经下了不少也不换（换线等于把这部分白扔）
  if ((task.routeTries || 0) >= MAX_ROUTE_TRIES) return;
  if (total && task.received > total * 0.08) return;
  // 一上来就慢到没救（直连被限成几十 KB/s）：给它 5.5 秒，不行立刻换下一条，
  // 不再等「暂停→继续」折腾两轮 —— 以前要 50 秒以上才换，而且还是只允许换一次。
  var hopeless = spent >= FAST_SWITCH_MS && (task.bestSpeed || 0) < th * 2;
  var overdue = spent >= AUTO_SWITCH_MS;
  if (hopeless || overdue) switchRoute(task, null, true);
}

/* 换线路：停掉当前这条，从下一条（或指定线路）重新开始 */
async function switchRoute(task, prefix, auto) {
  if (!task || task.switching) return false;      // 换线期间别被反复触发
  task.switching = true;
  try {
    return await doSwitchRoute(task, prefix, auto);
  } finally {
    task.switching = false;
  }
}

async function doSwitchRoute(task, prefix, auto) {
  if (!task) return false;

  /* 分片任务：换线不用把文件重下。
   * 直接让 off.js 把剩余区间换到下一条线路，已下的 chunks 全部保留。
   * 手点「换线路」也走这条路 —— 下到一半换线不再从头开始。 */
  if (task.segmented && !task.whole) {
    var prevPrefix = task.routePrefix;
    if (rotateSeg(task, prefix === undefined ? null : prefix)) {
      if (auto) {
        task.routeTries = (task.routeTries || 0) + 1;
        demoteRoute(prevPrefix, 90 * 1000);
      }
      updateBadge();
      return true;
    }
  }

  var settings = await settingsNow();
  var order = await routesForFile(task.url, settings);
  if (!order.length || (auto && task.status !== 'downloading') ||
      task.status === 'canceled' || task.status === 'failed' || task.status === 'done') return false;

  // 记住这个任务试过哪些线路，避免换线绕一圈又回到刚放弃的那条
  var tried = (task.triedRoutes || []).slice();
  if (task.routePrefix !== undefined && tried.indexOf(task.routePrefix) < 0) tried.push(task.routePrefix);
  task.triedRoutes = tried;

  var idx;
  if (prefix) {
    idx = 0;
    order.forEach(function (r, i) { if (r.prefix === prefix) idx = i; });
  } else {
    var start = (Number(task.routeIdx) || 0) + 1;
    idx = -1;
    for (var k = 0; k < order.length; k++) {
      var cand = (start + k) % order.length;
      if (tried.indexOf(order[cand].prefix) < 0) { idx = cand; break; }
    }
    if (idx < 0) idx = start % order.length;      // 兜底：全试过了就从下一条重来
  }

  /* 自动换线说明这条线路这一轮不适合作业，但它没坏：只做临时降权（90 秒内排到后面），
   * 不再记「失败」+ 锁 3 分钟。慢和坏是两回事，混在一起就会把能用的线路越锁越少。 */
  if (auto && task.routePrefix !== undefined) {
    task.routeTries = (task.routeTries || 0) + 1;
    demoteRoute(task.routePrefix, 90 * 1000);
  }

  var dlId = task.downloadId;
  if (dlId) {
    activeIds.delete(dlId);          // 先摘掉，cancel 触发的 interrupted 就不会走失败重试
    callExt(EXT.downloads.cancel, EXT.downloads, [dlId]);
  }
  if (task.segmented) abortSeg(task);
  task.downloadId = 0;
  task.segmented = false;
  if (task.blobUrl) { revokeBlob(task.blobUrl); task.blobUrl = ''; }
  // 暂停中的任务换线路：保持暂停，等用户点「继续」再在新线路上重新开始
  var wasPaused = task.status === 'paused';
  task.status = wasPaused ? 'paused' : 'queued';
  task.routeIdx = idx;
  task.received = 0;
  task.speed = 0;
  task.slow = false;
  task.slowSince = 0;
  task._sp = null;
  task.error = '';
  task.bestSpeed = 0;              // 新线路重新计峰值，别拿上一条线的成绩判断它
  task.boostCount = 0;
  task.slowStreak = 0;
  var r = order[idx];
  if (r) task.route = r.name + (r.prefix ? '' : '（直连）');
  persist();
  updateBadge();
  pump();
  return true;
}

function forgetDisk(task) {
  task.disk = false;
  task.committed = 0;
  ensureOffscreen().then(function (ready) {
    if (ready) segSend({type:'seg-discard',id:task.id});
  });
}

function cancelTask(task) {
  if (!task) return;
  var dlId = task.downloadId;
  if (dlId) {
    activeIds.delete(dlId);
    callExt(EXT.downloads.cancel, EXT.downloads, [dlId]);
  }
  if (task.segmented) abortSeg(task);
  if (task.blobUrl) { revokeBlob(task.blobUrl); task.blobUrl = ''; }
  task.segmented = false;
  task.downloadId = 0;
  if (task.disk) forgetDisk(task);
  task.status = 'canceled';
  task.error = '已取消';
  task.speed = 0;
  finishOne();
}

/* ---------------- 暂停 / 继续 ----------------
 * 分片下载：掐断在飞连接，chunks 全留着，继续时只补剩余区间（真正的暂停续传）。
 * 单连接：交给 downloads.pause/resume，浏览器自己保住已下的字节。
 * 还没轮到（排队/选线中）的直接挂起，pump 就不会取它。
 */
async function pauseTask(task) {
  if (!task) return { ok: false, error: '任务不存在' };
  if (task.status === 'paused') return { ok: true };
  if (task.status === 'queued' || task.status === 'probing') {
    task.status = 'paused';
    task.speed = 0;
    task.boosting = false;
    persist(); updateBadge(); pump();
    return { ok: true };
  }
  if (task.status !== 'downloading') return { ok: false, error: '这个任务已经结束' };

  if (task.segmented) {
    segSend({ type: 'seg-pause', id: task.id });
    task.status = 'paused';
    task.speed = 0;
    task.boosting = false;
    task.slow = false;
    task.slowSince = 0;
    task._sp = null;
    persist(); updateBadge(); pump();
    return { ok: true };
  }

  var id = task.downloadId;
  if (!id) {
    // downloads.download() 是异步的：刚点下载的那几百毫秒里还没有 downloadId。
    // 先记下「想暂停」，连接一建好马上停，别让用户看到「没有可暂停的连接」。
    task.pauseWanted = true;
    task.status = 'paused';
    task.speed = 0;
    task.boosting = false;
    task.slow = false;
    persist(); updateBadge(); pump();
    return { ok: true, deferred: true };
  }
  return new Promise(function (resolve) {
    callExt(EXT.downloads.pause, EXT.downloads, [id], function (err) {
      if (err) {
        resolve({ ok: false, error: '这条线路不支持暂停，可以「换线路」或「取消」后重来' });
        return;
      }
      task.status = 'paused';
      task.speed = 0;
      task.boosting = false;
      task.slow = false;
      task.slowSince = 0;
      task._sp = null;
      persist(); updateBadge(); pump();
      resolve({ ok: true });
    });
  });
}

async function resumeTask(task) {
  if (!task) return { ok: false, error: '任务不存在' };
  task.busySince = 0;
  task.busy = false;
  if (task.status !== 'paused') return { ok: false, error: '这个任务没有暂停' };

  if (task.segmented) {
    task.status = 'downloading';
    task.speed = 0;
    task.slow = false;
    task.slowSince = 0;
    task._sp = null;
    task.retryAt = 0;
    task.held = false;
    task.error = '';
    task.stalled = false;
    task._lastByteAt = Date.now();   // 暂停期间不算「卡住」，继续后重新计时
    segSend({ type: 'seg-resume', id: task.id });
    persist(); updateBadge();
    return { ok: true };
  }

  if (task.downloadId) {
    return new Promise(function (resolve) {
      callExt(EXT.downloads.resume, EXT.downloads, [task.downloadId], function (err) {
        if (err) {
          // 连接已经被浏览器回收，只能重新排一次
          task.status = 'queued';
          task.downloadId = 0;
          task.received = 0;
          task.speed = 0;
          task.error = '';
          persist(); pump();
          resolve({ ok: true, requeued: true });
          return;
        }
        task.status = 'downloading';
        task.speed = 0;
        task.slow = false;
        task.slowSince = 0;
        task._sp = null;
        persist(); updateBadge();
        resolve({ ok: true });
      });
    });
  }

  // 后台被回收过，下载对象已经不在：重新排队，从头要（浏览器那边的临时文件可能也没了）
  task.status = 'queued';
  task.received = 0;
  task.speed = 0;
  task.segmented = false;
  task.error = '';
  persist(); pump();
  return { ok: true, requeued: true };
}

/* ---------------- 分片下载（多线程） ---------------- */

var offCreating = null;

/* Firefox 没有 offscreen 文档，但它本来就有常驻的后台页面：
 * 构建 Firefox 包时把 off.js 一起放进 background.scripts，分片逻辑直接跑在后台里，
 * 两边共用同一套 seg-* 消息。 */
var SEG_INLINE = IS_FF;

async function hasOffscreen() {
  if (SEG_INLINE) return true;
  try {
    if (EXT.offscreen && EXT.offscreen.hasDocument) return await EXT.offscreen.hasDocument();
    var ctxs = await EXT.runtime.getContexts({ contextTypes: ['OFFSCREEN_DOCUMENT'] });
    return !!(ctxs && ctxs.length);
  } catch (e) {
    return false;
  }
}

async function ensureOffscreen() {
  if (SEG_INLINE) return true;        // Firefox：off.js 已经在后台页里跑着
  if (!EXT.offscreen) return false;
  if (await hasOffscreen()) return true;
  if (!offCreating) {
    offCreating = EXT.offscreen.createDocument({
      url: 'src/off.html',
      reasons: ['BLOBS'],
      justification: '多线程分片下载后拼装成文件，再交给浏览器保存'
    }).catch(function () {}).then(function () { offCreating = null; });
  }
  await offCreating;
  return await hasOffscreen();
}

/* 一次同时用几条线路。浏览器对单个域名最多 6 条连接，所以「线路数 × 每线连接」
 * 才是真正的总并发：4 条线 × 4 连接 ≈ 16 路并发。单条线路被限速时，
 * 只有多线路并行才能把带宽叠加起来。 */
var LANE_POOL_MAX = 5;
var LANE_CONC_DEFAULT = 4;

/* 线路评分：优先用这条线在「本任务」里真跑出来的峰值，没跑过才退回预探测速。
 * 换线的依据只有这一个数 —— 谁快选谁，不是按名单顺序轮着试。 */
function segScore(task, prefix) {
  var key = prefix === undefined || prefix === null ? '' : prefix;
  var live = (task && task.segLive && task.segLive[key]) || 0;
  var probe = probeBps()[key] || 0;
  var s = Math.max(live, probe);
  if (!s) return 0;
  var now = Date.now();
  /* 降权只是打折，不是拉黑：真要是实测最快，打完折照样能排前面 */
  if ((badUntil.get(key) || 0) > now) return s * 0.1;
  if ((slowUntil.get(key) || 0) > now) return s * 0.4;
  return s;
}

/* 把一个线路列表变成 off.js 认识的泳道（带上实测速度，用来决定谁多分点连接） */
function laneUrls(list, max, task) {
  return (list || []).slice(0, max || LANE_POOL_MAX).map(function (r) {
    return { url: r.url, name: r.name, prefix: r.prefix, bps: segScore(task, r.prefix) };
  });
}

/* 换线时重排泳道：纯按实测速度从快到慢，取前几条一起并发。
 * 这里不做「轮流试」——把慢线路排前面只会白占一个并发配额，
 * 真正省时间的做法是永远让最快的几条线同时干活。 */
function laneSetFor(task, head, max) {
  var seen = {};
  var out = [];
  function take(r) {
    if (!r) return;
    var k = r.prefix === undefined || r.prefix === null ? '' : r.prefix;
    if (seen[k]) return;
    seen[k] = 1;
    out.push(r);
  }
  take(head);   // 手动指定的线路优先保留
  (task.segPool || []).slice().sort(function (a, b) {
    return segScore(task, b.prefix) - segScore(task, a.prefix);
  }).forEach(take);
  return laneUrls(out, max || LANE_POOL_MAX, task);
}

async function startSegmented(task, route, settings, order) {
  try {
    if (!(await ensureOffscreen())) return false;
    task.segmented = true;
    task.status = 'downloading';
    task.received = 0;
    task.speed = 0;
    task.bestSpeed = 0;
    task.boostCount = 0;
    task.slow = false;
    task._sp = null;
    task.routeRotations = 0;
    task._lastByteAt = Date.now();
    task._lastRecv = 0;
    task.segLanes = 0;
    task.retryAt = 0;
    task.held = false;
    task.stalled = false;
    task.busy = false;
    task.busySince = 0;
    task.verifying = false;
    segTasks.set(task.id, task);
    /* 线路池：主线路排最前，其余按测速结果（order 已经排好序）。
     * 去重很重要 —— 同一条线路出现两次等于白占一个并发配额。 */
    var seen = {};
    var pool = [];
    function take(r) {
      if (!r) return;
      var key = r.prefix === undefined || r.prefix === null ? '' : r.prefix;
      if (seen[key]) return;
      seen[key] = 1;
      pool.push(r);
    }
    take(route);
    (order || []).forEach(take);
    if (!pool.length) pool = [route];
    /* 换线/换池时的候选：download 中途要能把「剩余区间」整体挪到别的线路，
     * 所以这里连名字和地址一起留给后台用（off.js 那边只有地址，报不出线路名）。 */
    task.segPool = pool.map(function (r) {
      return { name: r.name, prefix: r.prefix, url: routeUrl(r, task.url) };
    });
    task.segTried = [];
    /* 每条线路在本任务里的实测峰值（prefix -> B/s）。换线只看这个，
     * 不再靠「没试过就排前面」轮换 —— 轮换会把刚证明很慢的线路又请回来。 */
    task.segLive = {};
    /* 每线连接数：Chrome 同域上限 6，设 4 留两条给页面/接口，4 条线并行就是 16 路。 */
    task.segThreads = Math.max(2, Math.min(task.peak ? 2 : 6, settings.threads || LANE_CONC_DEFAULT));
    var lanes = laneUrls(task.segPool, task.whole ? 1 : (task.peak ? 5 : 3), task);
    // 只有前面的线路不可用时才用备用池，直连即使测速慢也保留一次机会。
    var reserve = task.segPool.slice(lanes.length);
    var direct = reserve.findIndex(function (r) { return r.prefix === ''; });
    if (direct > 0) reserve.unshift(reserve.splice(direct, 1)[0]);
    task.segActive = lanes.map(function (x) { return x.prefix; });
    segSend({
      type: 'seg-start',
      id: task.id,
      /* 资源名一起带过去：off.js 拼 blob 时要按后缀给 MIME，
       * 不然 blob 是 octet-stream，浏览器连后缀都推不出来。 */
      name: task.name || '',
      url: lanes[0] && lanes[0].url ? lanes[0].url : routeUrl(route, task.url),
      urls: lanes,
      reserves: task.whole ? [] : reserve.slice(0, 7),
      size: task.size || 0,
      digest: task.expectedHash || '',
      whole: task.whole, disk: !!task.disk,
      threads: task.segThreads
    });
    persist();
    return true;
  } catch (e) {
    task.segmented = false;
    return false;
  }
}

/* 分片换线（保留已下字节）
 * 以前换线 = abortSeg + 重新 startSegmented，已经下好的几 MB 全扔，
 * 所以只敢在下到 8% 之前换。现在只让 off.js 把「剩余区间」换到下一条线路，
 * chunks 一个不丢，下到 90% 发现被限速也救得回来。 */
/* 换线选路：在所有候选里挑「实测最快」的那条，而不是按名单顺序轮下一个。
 *
 * 为什么不做轮换：轮换的隐含假设是「每条线都一样，轮流用人人都有份」。
 * 实际镜像差别是 10 倍级的 —— 一条 2MB/s、一条 80KB/s，轮换等于每下几秒
 * 就把快线让给慢线跑一阵，平均速度被生生拉低一半。
 * 所以这里只有一个判据：segScore 最高的胜出。
 *
 * opt.beat：要求候选至少要比这个速度（B/s）快，否则宁可不折腾（原地重连更划算）。
 * opt.force：无条件换（手动点「换线路」时用）。
 */
function pickSegNext(task, targetPrefix, opt) {
  var pool = (task && task.segPool) || [];
  if (!pool.length) return null;
  if (targetPrefix !== undefined && targetPrefix !== null) {
    for (var i = 0; i < pool.length; i++) if (pool[i].prefix === targetPrefix) return pool[i];
  }
  if (pool.length < 2) return null;

  var curPrefix = task.routePrefix;
  var cands = pool.filter(function (c) { return c.prefix !== curPrefix; })
    .map(function (c) { return { r: c, s: segScore(task, c.prefix) }; });
  if (!cands.length) return null;

  /* 试过并且实测不如当前线路的，只在没有别的选择时才回头 */
  var tried = task.segTried || [];
  var curLive = (task.segLive && task.segLive[curPrefix === undefined ? '' : curPrefix]) || 0;
  var fresh = cands.filter(function (x) {
    if (tried.indexOf(x.r.prefix) < 0) return true;
    var live = (task.segLive && task.segLive[x.r.prefix]) || 0;
    return live > curLive;
  });
  if (fresh.length) cands = fresh;

  cands.sort(function (a, b) { return b.s - a.s; });
  var best = cands[0];
  if (opt && opt.force) return best.r;
  if (opt && opt.beat) {
    /* 要求「明显更快」才换：没测速数据也算没把握，宁可原地重连 */
    if (!best.s || best.s < opt.beat) return null;
  }
  /* 全部线路都还没测过（都是 0）时，best 就是线路池里的第一条，
   * 至少比死守一条疑似被限速的线路强。 */
  return best.r;
}

function rotateSeg(task, targetPrefix, opt) {
  if (!task || !task.segmented || task.whole) return false;
  var prevPrefix = task.routePrefix;
  var next = pickSegNext(task, targetPrefix, opt);
  if (!next) return false;
  /* 把这条线路的实测值写回泳道表，下次比较才有依据 */
  var prevLive = (task.segLive && task.segLive[prevPrefix === undefined ? '' : prevPrefix]) || 0;
  if (prevPrefix !== undefined && prevLive > 0) {
    task.segLive = task.segLive || {};
    task.segLive[prevPrefix === null ? '' : prevPrefix] = prevLive;
  }
  if (prevPrefix !== undefined) {
    task.segTried = task.segTried || [];
    if (task.segTried.indexOf(prevPrefix) < 0) task.segTried.push(prevPrefix);
  }
  /* 换的是「接下来去哪些线路要数据」，不是把已下内容重来：
   * 用 seg-rebuild 重排泳道（快的排前面），off.js 里的 chunks 原样保留。
   * 也没有整池轮换这回事 —— 只是把最快的几条线重新排一遍序。 */
  var lanes = laneSetFor(task, next, LANE_POOL_MAX);
  segSend({
    type: 'seg-rebuild',
    id: task.id,
    urls: lanes,
    threads: task.segThreads || LANE_CONC_DEFAULT
  });
  task.segActive = lanes.map(function (x) { return x.prefix; });
  task.routePrefix = next.prefix;
  task.route = next.name + (next.prefix ? '' : '（直连）');
  task.routeRotations = (task.routeRotations || 0) + 1;
  task.slow = false;
  task.slowSince = 0;
  task._sp = null;
  task.boostCount = 0;
  task.bestSpeed = 0;   // 峰值按新线路重新算，别拿上一条的峰值说它「掉速」
  persist();
  return true;
}

function segSend(payload) {
  var m = Object.assign({ target: 'offscreen' }, payload);
  /* Firefox 没有 offscreen 文档，off.js 就加载在本页面里；
   * 同页面自收不到 sendMessage，所以直接调用它的入口。 */
  if (SEG_INLINE && typeof globalThis.__segDispatch === 'function') {
    try { globalThis.__segDispatch(m); } catch (e) {}
    return;
  }
  callExt(EXT.runtime.sendMessage, EXT.runtime, [m]);
}

function abortSeg(task) {
  segTasks.delete(task.id);
  segSend({ type: 'seg-abort', id: task.id });
}

function revokeBlob(url, keep) {
  segSend({ type: 'seg-revoke', url: url, keep:!!keep });
}

function onSegProgress(m) {
  var task = segTasks.get(m.id);
  if (!task) return;
  if ((m.received || 0) > (task._lastRecv || 0)) {
    task._lastRecv = m.received;
    task._lastByteAt = Date.now();
  }
  task.received = m.received || 0;
  if (task.disk && m.committed > (task.committed || 0)) {
    task.committed = m.committed;
    if (!task.lastCheckpoint || Date.now() - task.lastCheckpoint > 1500) {
      task.lastCheckpoint = Date.now();
      saveDiskQueue().catch(function () {});
    }
  }
  if (m.held && task.status === 'downloading') {
    task.status = 'paused';
    task.held = true;
    task.retryAt = 0;
    task.stalled = false;
    task.speed = 0;
    task.error = task.disk ? '线路暂不可用，已保留磁盘分片' : '线路暂不可用，已保留分片。稍后点继续，请勿关闭浏览器。';
    persist();
    updateBadge();
    pump();
    return;
  }
  task.retryAt = m.retryAt || 0;
  task.stalled = !!task.retryAt || Date.now() - task._lastByteAt >= 12000;
  if (m.total) { task.total = m.total; if (!task.size) task.size = m.total; }
  if (m.verifying) {
    task.verifying = true;
    task.busy = false;
    task.stalled = false;
    task.speed = 0;
    return;
  }
  /* 多线路并发的实时状态：界面要能看出「现在是 4 条线一起跑」，
   * 而不是像以前那样只能看到一个线路名、以为另外几条没在干活。 */
  if (m.lanes && m.lanes.length) {
    var live = m.lanes.filter(function (x) { return !x.dead; });
    task.segLanes = live.length;
    task.segActive = m.lanes.map(function (x) { return x.p; });
    if (live.length && !live.some(function (x) { return x.p === task.routePrefix; })) {
      task.routePrefix = live[0].p;
      task.route = live[0].n;
    }
    task.segLaneInfo = live.map(function (x) {
      return { name: x.n, bps: x.bps || 0, on: x.on || 0 };
    });
    /* 记每条线路的真实速度：换线时按这个排序选最快的，不再按名单轮换。
     * 记「峰值」但不迷信峰值 —— 掉到峰值的 40% 以下就把旧峰值作废
     * （镜像经常是首包爆发几 MB/s、随后被限到几十 KB/s，那种峰值不能当依据）。 */
    task.segLive = task.segLive || {};
    task.laneRates = {};
    m.lanes.forEach(function (x) {
      if (typeof x.p !== 'string') return;
      var v = x.bps || 0;
      task.laneRates[x.p] = v;
      if (!v) return;
      var pv = task.segLive[x.p] || 0;
      if (v > pv || v < pv * 0.4) task.segLive[x.p] = v;
    });
  }
  if (task.stalled || task.held) {
    task.busy = true;
    task.speed = 0;
    return;
  }
  if (typeof m.speed === 'number' && m.speed > 0) {
    task.speed = m.speed;
    if (!task.bestSpeed || m.speed > task.bestSpeed) task.bestSpeed = m.speed;
  }
  maybeBoost(task);
  judgeSlow(task);
}

async function onSegDone(m) {
  var task = segTasks.get(m.id);
  if (!task) { revokeBlob(m.url); return; }
  segTasks.delete(m.id);
  task.segmented = false;
  if ((task.expectedHash && m.hash !== task.expectedHash) || (task.size && m.total !== task.size)) {
    revokeBlob(m.url);
    task.status = 'failed';
    task.error = '文件校验失败，未保存，请换线重试';
    finishOne();
    return;
  }
  if (task.expectedHash) task.check = 'SHA-256 通过';
  task.measuredLanes = !!(m.samples && m.samples.length);
  await rememberLanes(task, m.samples);
  task.verifying = false;
  task.blobUrl = m.url;
  if (m.total) { task.total = m.total; task.size = task.size || m.total; }
  try {
    var wantName = pathWithExt(task.path, task.name);
    var wantConflict = task.tries > 0 ? 'overwrite' : 'uniquify';
    markOurDownload(m.url, wantName, wantConflict);   // blob: 地址，登记名字 + 防误杀
    var id = await extDownload({
      url: m.url,
      filename: wantName,
      conflictAction: wantConflict,
      saveAs: false
    });
    task.downloadId = id;
    task.received = task.total || task.size || task.received;
    activeIds.set(id, task);
    persist();
  } catch (e) {
    revokeBlob(m.url, task.disk);
    task.blobUrl = '';
    if (task.disk) {
      task.status = 'paused';
      task.speed = 0;
      task.error = '保存失败，分片已保留。检查磁盘后点继续';
      persist(); updateBadge(); pump();
      return;
    }
    if (task.expectedHash) {
      task.status = 'failed';
      task.error = '校验通过但浏览器未能保存文件';
      finishOne();
      return;
    }
    task.segFailed = true;          // 这个文件以后走单连接，别反复折腾
    task.status = 'queued';
    task.received = 0;
    task.error = '';
    pump();
  }
}

// 分片超时由 off.js 按连接处理，后台不再在慢首包期间反复重建整池。
setInterval(function () {
  var now = Date.now();
  segTasks.forEach(function (task) {
    if (task.status !== 'downloading' || task.verifying || !task._lastByteAt ||
        (task.total && task.received >= task.total)) return;
    var idle = now - task._lastByteAt;
    if (idle >= 8000 && !task.retryAt && !task.whole) {
      task.busy = true;
      tryFasterLane(task).catch(function () {});
    }
    if (idle >= 12000) {
      task.stalled = task.busy = true;
      task.speed = 0;
    }
    if (task.whole && idle >= 30000) {
      // 单连接校验模式不能拼接两次响应，沿用断线重试上限并重选线路。
      segSend({ type: 'seg-abort', id: task.id });
      onSegError({ id: task.id, message: '单连接长时间无响应，请改用客户端或稍后重试' });
    }
  });
}, 2000);

function onSegError(m) {
  var task = segTasks.get(m.id);
  if (!task) return;
  segTasks.delete(m.id);
  task.segmented = false;
  task.verifying = false;
  rememberLanes(task,m.samples).catch(function () {});
  if (task.disk && !m.integrity && (m.committed || (task.committed && m.diskFailure))) {
    task.status = 'paused';
    task.speed = 0;
    task.received = task.committed = m.committed || task.committed;
    task.error = m.diskFailure ? '暂存空间不足，清理后继续' : '磁盘分片已保留，稍后继续';
    persist(); updateBadge(); pump();
    return;
  }
  if (task.disk) forgetDisk(task);
  if (task.whole && !m.integrity && ++task.tries < ((settingsCache || DEFAULT_SETTINGS).maxRetries || 4)) {
    task.routeIdx++;
    task.status = 'queued';
    task.received = 0;
    task.speed = 0;
    pump();
    return;
  }
  if (m.integrity || task.whole) {
    task.status = 'failed';
    task.speed = 0;
    task.error = m.message || '文件校验失败，未保存，请换线重试';
    if (m.integrity && (settingsCache || DEFAULT_SETTINGS).notify) {
      notifyDone('校验失败，未保存', task.name + ' · ' + task.error);
    }
    noteRoute(task.routePrefix, false, 0);
    finishOne();
    return;
  }
  task.segFailed = true;           // 镜像不支持 Range 之类，退回单连接
  noteRoute(task.routePrefix, false, 0);
  task.status = 'queued';
  task.received = 0;
  task.speed = 0;
  task._sp = null;
  task.error = '分片失败，改用单连接';
  pump();
}

/* ---------------- 兜底：下载绝不落到镜像上 ---------------- */

/* 扩展自己发起的下载先登记（地址做一次解码归一，浏览器可能把 %xx 等重新编码），
 * onCreated 里据此跳过，绝不误杀自己的任务。 */
var ourDownloadUrls = new Set();
/* 文件名登记表：normUrl -> { name, conflict, ts }
 *
 * 为什么需要它：Chrome 的规矩是「只要有任意扩展注册了 onDeterminingFilename，
 * downloads.download() 里传的 filename 就一律被忽略」。分片下载最后交出去的是
 * blob: 地址，blob 本身不带文件名，于是浏览器只能拿地址里那串 UUID 当名字 ——
 * 用户看到的就是「7250d322-7d4e-4150-b692-c2121e18b8fe」，没有后缀，双击打不开。
 * 下载管理器类扩展（IDM / 迅雷 / 各种「接管下载」）都会无条件注册这个事件，
 * 所以我们也注册一份（见下方 onDeterminingFilename），只替自己的下载重新报一次
 * 文件名，别人的下载原样放行。 */
var wantNames = new Map();
function normDlUrl(u) {
  try { return decodeURI(new URL(u).href); } catch (e) { return String(u || ''); }
}
function markOurDownload(url, name, conflict) {
  var k = normDlUrl(url);
  if (!k) return;
  ourDownloadUrls.add(k);
  if (name) wantNames.set(k, { name: String(name), conflict: conflict || 'uniquify', ts: Date.now() });
  setTimeout(function () {
    ourDownloadUrls.delete(k);
    var v = wantNames.get(k);
    if (v && Date.now() - v.ts >= 25000) wantNames.delete(k);
  }, 30000);
}

/* 判断是不是真·扩展名：KuroCat-5.1.3-x64-setup 里的「.3」不是后缀，
 * 所以「点后面 2~10 位且不全是数字」才算，避免把版本号当类型。 */
function hasFileExt(base) {
  var m = String(base || '').match(/\.([A-Za-z0-9]{2,10})$/);
  return !!m && !/^\d+$/.test(m[1]);
}

/* 路径补后缀：正常情况下 task.path 末尾就是资源名（自带 .exe/.zip），
 * 但老队列、右键菜单、特殊资源名都可能给出没有扩展名的路径。
 * 没有后缀的文件 Windows 会当成未知类型，用户还得自己改 —— 这里兜一下。 */
function pathWithExt(path, name) {
  var p = String(path || '').trim();
  var n = String(name || '').trim();
  if (!p) p = n || 'download.bin';
  var base = p.split('/').pop() || '';
  if (!hasFileExt(base)) {
    var m = n.match(/\.[A-Za-z0-9]{1,10}$/);
    if (m) p += m[0];
  }
  return p;
}

/* 文件名的最后一道保险：别的扩展能改我们的名字，我们也能把自己的名字改回来。
 * 只认自己发起的下载（地址登记表或 byExtensionId === 本扩展），其余一律
 * suggest() 原样放行，不去干扰别人的下载。 */
try {
  if (EXT.downloads && EXT.downloads.onDeterminingFilename) {
    EXT.downloads.onDeterminingFilename.addListener(function (item, suggest) {
      if (!item || (item.byExtensionId && item.byExtensionId !== EXT.runtime.id) ||
          (takeoverPaused() && item.byExtensionId !== EXT.runtime.id && !/^blob:|^data:/.test(item.url))) {
        suggest(); return false;
      }
      var rec = wantNames.get(normDlUrl(item.url || '')) || null;
      if (!rec && item.byExtensionId && item.byExtensionId === EXT.runtime.id) {
        var t = null;
        for (var i = 0; i < tasks.length; i++) {
          if (tasks[i].downloadId && tasks[i].downloadId === item.id) { t = tasks[i]; break; }
        }
        if (t && t.path) rec = { name: t.path, conflict: t.tries > 0 ? 'overwrite' : 'uniquify' };
      }
      if (rec && rec.name) {
        suggest({ filename: rec.name, conflictAction: rec.conflict || 'uniquify' });
      } else {
        suggest();
      }
      return false;
    });
  }
} catch (e) {}
function isOurRouteUrl(u) {
  var key = normDlUrl(u);
  return tasks.some(function (t) {
    if (t.status !== 'downloading' && t.status !== 'probing') return false;
    if (!t.routePrefix) return false;
    return normDlUrl(routeUrl({ prefix: t.routePrefix }, t.url)) === key;
  });
}

/* 镜像域名上的 Release 文件地址 → github.com 原地址（其它地址返回空） */
async function mirrorAssetToGithub(u) {
  try {
    var url = new URL(u);
    if (!/^https?:$/.test(url.protocol)) return '';
    if (!/\/releases\/download\//i.test(url.pathname)) return '';
    var s = await getSettings();
    if ((await EXT.storage.local.get('takeoverUntil')).takeoverUntil > Date.now()) return '';
    if (!isMirrorHost(url.host, s)) return '';
    var gh = ghCanonical(url.href);
    if (!gh || gh === url.href) return '';
    return gh;
  } catch (e) {
    return '';
  }
}

/* 通知当前标签的内容脚本：打开面板，并把这个文件直接加进下载队列 */
function notifyAutoDownload(gh) {
  callExt(EXT.tabs.query, EXT.tabs, [{ active: true, currentWindow: true }], function (err, tabs) {
    var t = !err && tabs && tabs[0];
    if (!t || !t.id) return;
    try {
      /* Firefox 的 browser.tabs.sendMessage 只返回 Promise，第三个回调参数会被忽略，
       * 这里统一按返回值处理，两种浏览器都不会漏掉异常。 */
      var ps = EXT.tabs.sendMessage(t.id, { type: 'open-panel', auto: gh });
      if (ps && ps.catch) ps.catch(function () {});
    } catch (e) {}
  });
}

/* 浏览器自己从镜像开始了下载（新标签打开、脚本没拦住、镜像页面的直链等）：
 * 立刻取消，改由扩展按线路池 + 分片重下 —— 镜像直连又慢又不能续传。
 * 只认「镜像域名 + /releases/download/」，扩展自己的下载已在上面登记，不会误伤。 */
try {
  if (EXT.downloads && EXT.downloads.onCreated) {
    EXT.downloads.onCreated.addListener(function (item) {
      if (!item || !item.url || item.id == null || item.byExtensionId) return;
      var key = normDlUrl(item.url);
      if (ourDownloadUrls.has(key)) return;
      if (isOurRouteUrl(item.url)) return;
      mirrorAssetToGithub(item.url).then(function (gh) {
        if (!gh || takeoverPaused()) return;
        callExt(EXT.downloads.cancel, EXT.downloads, [item.id]);
        callExt(EXT.downloads.erase, EXT.downloads, [{ id: item.id }]);
        enqueue([{ url: gh }]);
        notifyAutoDownload(gh);
      }).catch(function () {});
    });
  }
} catch (e) {}

/* Chrome 的 downloads.download() 只给回调、不返回 Promise，
 * 直接 await 拿到的是 undefined，下载编号就丢了（进度、暂停、换线全跟着失效）。
 * 统一走 callExt，两种浏览器都能拿到 id。 */
function extDownload(opts) {
  return new Promise(function (resolve, reject) {
    callExt(EXT.downloads.download, EXT.downloads, [opts], function (err, id) {
      if (err) { reject(err instanceof Error ? err : new Error(String(err))); return; }
      if (id == null) { reject(new Error('浏览器没有返回下载编号')); return; }
      resolve(id);
    });
  });
}

function normalizedDigest(value) {
  var m = /^(?:sha256:)?([a-f0-9]{64})$/i.exec(value || '');
  return m ? m[1].toLowerCase() : '';
}

// 直接点击文件、右键菜单和旧队列可能没有经过 Release 列表。
async function officialMetadata(path, settings) {
  await apiReady;
  var scope = apiScope(settings);
  var requests = scope.metadata;
  var prev = requests.get(path);
  if (prev && Date.now() - prev.ts < RELEASE_TTL) return prev.promise;
  if (activeLimit(scope)) return null;
  var ctrl = new AbortController();
  var timer = setTimeout(function () { ctrl.abort(); }, 4500);
  var promise = fetch(API_BASE + path, {headers:apiHeaders(settings, true), signal:ctrl.signal, redirect:'error'})
    .then(async function (r) {
      await checkApiResponse(r, API_CHANNELS[0], scope);
      return r.json();
    }).catch(function () {
      requests.delete(path);
      return null;
    }).finally(function () { clearTimeout(timer); });
  if (requests.size >= 32) requests.delete(requests.keys().next().value);
  requests.set(path, {ts:Date.now(), promise:promise});
  return promise;
}

function assetInfo(task) {
  var p = parseAssetUrl(task.url);
  if (!p || ![p.owner, p.repo].every(function (v) {
    return /^[a-zA-Z0-9_.-]+$/.test(v) && v !== '.' && v !== '..';
  })) return null;
  p.slug = p.owner + '/' + p.repo;
  return p;
}

async function prepareAsset(task, settings) {
  var p = assetInfo(task);
  if (!p || task.metadataReady) return;
  if (settings.verify !== false && !task.digest) {
    var rel = await officialMetadata('/repos/' + p.slug + '/releases/tags/' + encodeURIComponent(p.tag), settings);
    var asset = rel && (rel.assets || []).find(function (a) { return a.name === p.asset; });
    if (asset) {
      task.digest = normalizedDigest(asset.digest) || task.digest;
      task.size = asset.size || task.size;
      task.total = task.size;
    }
    if (rel) task.intro = String(rel.body || '').slice(0, 600);
  }
  task.metadataReady = true;
}

// 平台目录、版本和附件名不参与去重。记录下载编号，后台被回收后也能复用。
var projectWrites = new Map();
function projectFilePresent(id) {
  if (id == null) return Promise.resolve(false);
  return new Promise(function (resolve) {
    callExt(EXT.downloads.search, EXT.downloads, [{id:id}], function (err, list) {
      var item = !err && list && list[0];
      // 清空下载历史不代表用户删除了文件。只在明确失败或删除时补齐。
      resolve(!item || item.state === 'in_progress' || (item.state === 'complete' && item.exists !== false));
    });
  });
}

// 升级前可能已在项目根目录保存过同名链接，按实际下载目录匹配，避免产生 (1)。
function findProjectFile(filename) {
  return new Promise(function (resolve) {
    callExt(EXT.downloads.search, EXT.downloads, [{filename:filename, state:'complete'}], function (err, list) {
      var match = !err && (list || []).find(function (d) {
        return d.exists !== false && d.filename === filename && /^data:text\//i.test(d.url);
      });
      resolve(match ? match.id : null);
    });
  });
}

async function saveProjectInfo(task, actualFile) {
  var p = assetInfo(task);
  if (!p) return;
  var settings = await getSettings();
  if (settings.projectInfo === false) return;
  var dir = task.path.includes('/') ? sanitizeSeg(p.repo) + '/' : '';
  var key = 'projectDocs:' + (dir ? 'folder:' : 'flat:') + p.slug.toLowerCase();
  // 不把绝对路径写进本地设置，切换默认下载目录时仍能分别保存。
  var sep = actualFile && actualFile.includes('\\') ? '\\' : '/';
  var parent = actualFile && actualFile.split(sep).slice(0, -task.path.split('/').length).join(sep);
  if (parent) {
    var hash = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(parent));
    key += ':' + Array.from(new Uint8Array(hash, 0, 12)).join('.');
  }
  if (projectWrites.has(key)) return projectWrites.get(key);
  var work = (async function () {
    var files = (await EXT.storage.local.get(key))[key] || {};
    var home = 'https://github.com/' + p.slug;
    var stem = dir + p.owner + '-' + p.repo + '-';
    async function present(kind, suffix) {
      if (await projectFilePresent(files[kind])) return true;
      if (!parent) return false;
      var id = await findProjectFile(parent + sep + (stem + suffix).split('/').join(sep));
      if (id == null) return false;
      files[kind] = id;
      await EXT.storage.local.set({[key]:files});
      return true;
    }
    async function save(kind, filename, type, data) {
      var url = 'data:text/' + type + ';charset=utf-8,' + encodeURIComponent(data);
      // 不覆盖下载目录中用户自己的同名文件。
      markOurDownload(url, filename, 'uniquify');
      files[kind] = await extDownload({filename:filename, url:url, conflictAction:'uniquify', saveAs:false});
      await EXT.storage.local.set({[key]:files});
    }
    if (!await present('html', '仓库.html')) {
      var target = home + (settings.ghBoost ? '?ghdl_original=1' : '');
      var shortcut = '<!doctype html><meta charset="utf-8"><meta name="referrer" content="no-referrer">' +
        '<meta http-equiv="refresh" content="0;url=' + target + '"><title>' + p.slug +
        '</title><a href="' + target + '">打开 ' + p.slug + '</a>';
      await save('html', stem + '仓库.html', 'html', shortcut);
    }
    if (!await present('txt', '项目说明.txt')) {
      var intro = task.intro;
      if (!task.fromPage) {
        var repo = await officialMetadata('/repos/' + p.slug, settings);
        intro = (repo && repo.description) || intro;
      }
      var text = [p.slug, intro || '请打开仓库查看 README。', '', '仓库：' + home,
        '发布页：' + home + '/releases', ''].join('\r\n');
      await save('txt', stem + '项目说明.txt', 'plain', '\uFEFF' + text);
    }
  })().finally(function () { projectWrites.delete(key); });
  projectWrites.set(key, work);
  return work;
}

async function enqueue(items) {
  var settings = await getSettings();
  var added = 0;
  items.forEach(function (it) {
    if (!it || !it.url) return;
    /* 队列里的地址一律是 github.com 原地址：
     * 线路池是「前缀 + github 地址」拼出来的，如果这里混进镜像地址，
     * 就会拼成 https://gh-proxy.com/https://gh-proxy.at9.net/... 这种套娃，又慢又容易失败。 */
    var url = ghCanonical(it.url);
    var dup = tasks.some(function (t) {
      return t.url === url && (t.status === 'queued' || t.status === 'downloading' ||
        t.status === 'probing' || t.status === 'paused');
    });
    if (dup) return;
    var p = parseAssetUrl(url) || {};
    pushTask({
      id: 't' + Date.now().toString(36) + Math.random().toString(36).slice(2, 6),
      url: url,
      name: it.asset || p.asset || 'download.bin',
      path: it.path || buildPath({
        owner: it.owner || p.owner,
        repo: it.repo || p.repo,
        tag: it.tag || p.tag,
        asset: it.asset || p.asset
      }, settings),
      digest: normalizedDigest(it.digest),
      intro: it.intro || "",
      fromPage: !!it.fromPage,
      size: it.size || 0,
      received: 0,
      total: it.size || 0,
      status: 'queued',
      route: '',
      routeIdx: 0,
      tries: 0,
      error: ''
    });
    added++;
  });
  updateBadge();
  persist();
  pump();
  return { added: added, blocked: items.length - added, pending: pendingCount() };
}

async function pump() {
  if (pumping) return;
  pumping = true;
  try {
    var settings = await getSettings();
    var limit = eveningMode(settings) ? 1 : Math.max(1, Math.min(6, settings.concurrency || 2));
    while (true) {
      if (tasks.some(function (t) { return t.status === 'downloading' && t.busy; })) limit = 1;
      var running = tasks.filter(function (t) { return t.status === 'downloading' || t.status === 'probing'; }).length;
      if (running >= limit) break;
      var next = tasks.filter(function (t) { return t.status === 'queued'; })[0];
      if (!next) break;
      next.status = 'probing';
      startTask(next, settings);   // 不 await：并发跑
    }
  } finally {
    pumping = false;
    updateBadge();
  }
}

async function startTask(task, settings) {
  try {
    var oldSize = task.size, oldDigest = task.digest;
    var results = await Promise.all([routesForFile(task.url, settings), prepareAsset(task, settings)]);
    if (task.disk && (oldSize !== task.size || (oldDigest && oldDigest !== task.digest))) {
      forgetDisk(task);
      task.status = 'failed';
      task.error = '文件版本发生变化，请重新扫描后下载';
      finishOne();
      return;
    }
    var order = results[0];
    task.expectedHash = settings.verify !== false ? task.digest : '';
    task.check = settings.verify === false ? '已关闭哈希校验' : '无 SHA-256 摘要';
    if (!order.length) throw new Error('没有可用线路');
    // 选线期间用户可能点了暂停/取消：别把它又拽回「下载中」
    if (task.status !== 'probing') { updateBadge(); pump(); return; }
    var route = order[task.routeIdx % order.length];
    // 没有大小就先探一次（镜像页点链接 / 右键菜单 / 老队列），不然多线程永远用不上
    if (!task.size && !task.total) {
      var probed = await probeFileSize(route, task.url);
      if (probed) task.size = probed;
      if (task.status !== 'probing') { updateBadge(); pump(); return; }
    }
    var size0 = task.size || task.total || 0;
    var segCap0 = (settings.segMaxMB || 512) * 1024 * 1024;
    task.evening = eveningMode(null);
    task.peak = eveningMode(settings);
    var segmented = settings.segEnabled !== false && !task.segFailed && size0 > 1024 * 1024;
    task.disk = !!task.disk || (segmented && size0 > segCap0 && settings.diskSegments !== false &&
      size0 <= 256 * 1024 * 1024 * 1024 && /^https:\/\/github\.com\/[^?#]+$/.test(task.url));
    var willSeg = task.disk || (segmented && size0 <= segCap0);
    // 非分片任务同样给 GitHub 直连一次机会，避免重试次数用尽仍只访问镜像。
    if (!willSeg && task.tries > 0 && task.tries + 1 >= (settings.maxRetries || 4) && !task.triedDirect) {
      route = order.find(function (r) { return r.prefix === ''; }) || route;
    }
    if (route.prefix === '') task.triedDirect = true;
    // 分片下载自带失败回退（发不出 Range 会自动改单连接），不必再单独探一字节；
    // 省掉这次往返，批量下载的启动能快好几百毫秒。
    var check = (settings.autoProbe && !willSeg && !task.expectedHash) ? await preflight(route, task.url) : { ok: true };
    if (task.status !== 'probing') { updateBadge(); pump(); return; }
    if (!check.ok) {
      task.error = '线路 ' + route.name + '：' + (check.code === 'html' ? '返回网页而非文件' : check.code);
      task.routeIdx++;
      task.tries++;
      if (badRequest(check.code)) badUntil.set(route.prefix, Date.now() + 3 * 60 * 1000);
      // 两条不同的线路都说 404，基本可以断定文件真不在，别让用户白等 20 条线路
      if (check.code === 404 || check.code === 410) task.nf404 = (task.nf404 || 0) + 1;
      if (task.nf404 >= 2) {
        task.status = 'failed';
        task.error = '文件不存在（404），确认版本号和文件名仍然有效';
        finishOne();
        return;
      }
      if (task.tries >= (settings.maxRetries || 4)) {
        task.status = 'failed';
        task.error = '所有线路都没能取到文件，稍后再试或换个线路';
        finishOne();
        return;
      }
      task.status = 'queued';
      pump();
      return;
    }
    task.route = route.name + (route.prefix ? '' : '（直连）');
    task.routePrefix = route.prefix;
    task.status = 'downloading';
    task.slow = false;
    task.error = '';
    task.slowSince = 0;
    task._sp = null;
    // 能分片就分片：多线程拉同一文件，小文件走浏览器单连接就好
    task.stalled = false;
    task.retryAt = 0;
    task.whole = !!task.expectedHash && !willSeg;
    if (willSeg || task.expectedHash) {
      if (await startSegmented(task, route, settings, order)) {
        if (task.pauseWanted) {
          task.pauseWanted = false;
          task.status = 'downloading';
          pauseTask(task);
        }
        updateBadge();
        return;
      }
    }
    if (task.disk || task.expectedHash) throw new Error('无法启动分片或校验，请重新加载扩展或使用客户端');
    var dlUrl = routeUrl(route, task.url);
    task._lastByteAt = Date.now();
    var dlName = pathWithExt(task.path, task.name);
    var dlConflict = task.tries > 0 ? 'overwrite' : 'uniquify';
    markOurDownload(dlUrl, dlName, dlConflict);   // 这条是我们自己发起的：onCreated 兜底千万别拦
    var id = await extDownload({
      url: dlUrl,
      filename: dlName,
      conflictAction: dlConflict,
      saveAs: false
    });
    task.downloadId = id;
    activeIds.set(id, task);
    // 下载按钮点下后、连接建好前用户就点了暂停：这里补上
    if (task.pauseWanted) {
      task.pauseWanted = false;
      task.status = 'downloading';
      pauseTask(task);
    }
    updateBadge();
    persist();
  } catch (e) {
    task.status = 'failed';
    task.error = (e && e.message) || String(e);
    finishOne();
  }
}

var doneSince = 0;
function finishOne() {
  updateBadge();
  persist();
  var live = pendingCount();
  if (live === 0 && doneSince > 0) {
    getSettings().then(function (s) {
      if (s.notify) notifyDone('下载完成', '本批 ' + doneSince + ' 个文件已交给浏览器下载');
      doneSince = 0;
    });
  }
  pump();
}

/* 单连接下载的进度兜底：onChanged 的 bytesReceived 在部分环境（含无头 Chrome）
 * 给得很稀甚至不给，光靠事件会出现「进度一直 0、结束时突然 100%」。
 * 这里每隔一会儿用 downloads.search 主动同步一次，一次调用覆盖所有在下的任务。 */
function syncProgress() {
  if (!activeIds.size) return;
  callExt(EXT.downloads.search, EXT.downloads, [{ state: 'in_progress' }], function (err, list) {
    if (err) return;
    (list || []).forEach(function (d) {
      var task = activeIds.get(d.id);
      if (!task || task.status !== 'downloading') return;
      if (d.totalBytes > 0) {
        task.total = d.totalBytes;
        if (!task.size) task.size = d.totalBytes;
      }
      if (typeof d.bytesReceived === 'number' && d.bytesReceived !== task.received) {
        task.received = d.bytesReceived;
        sampleSpeed(task, task.received);
      } else if (!task.blobUrl && task._lastByteAt && Date.now() - task._lastByteAt >= 15000) {
        task.speed = 0;
        task.busy = task.stalled = true;
        // 浏览器托管的任务换线会丢进度，只有 0 字节时才自动切换。
        if (!task.received && !d.paused && !task.switching && (task.routeTries || 0) < MAX_ROUTE_TRIES) {
          task._lastByteAt = Date.now();
          switchRoute(task, null, true);
        }
      }
    });
  });
}
setInterval(syncProgress, 1200);

function handleChange(delta) {
  var task = activeIds.get(delta.id);
  if (!task) return;
  if (delta.bytesReceived) {
    task.received = delta.bytesReceived.current || 0;
    sampleSpeed(task, task.received);
  }
  if (delta.totalBytes && delta.totalBytes.current > 0) {
    task.total = delta.totalBytes.current;
    if (!task.size) task.size = task.total;
  }
  if (delta.state && delta.state.current === 'complete') {
    activeIds.delete(delta.id);
    task.downloadId = 0;
    task.speed = 0;
    task.slow = false;
    task.busy = false;
    if (task.blobUrl) { revokeBlob(task.blobUrl); task.blobUrl = ''; }
    // 浏览器单连接可能只报告 complete，没有推送最后的字节数。
    callExt(EXT.downloads.search, EXT.downloads, [{ id: delta.id }], function (err, list) {
      if (task.status === 'canceled') return;
      var file = !err && list && list[0];
      var actual = file && file.fileSize >= 0 ? file.fileSize :
        (file && file.bytesReceived > 0 ? file.bytesReceived : task.total);
      if (task.size && (actual > 0 || (file && file.fileSize === 0)) && actual !== task.size) {
        task.status = 'failed';
        task.error = '文件长度不符，请删除不完整文件并换线重试';
        noteRoute(task.routePrefix, false, 0);
        finishOne();
        return;
      }
      task.status = 'done';
      task.received = actual || task.total || task.size;
      if (!task.measuredLanes) noteRoute(task.routePrefix, true, task.bestSpeed || 0);
      saveProjectInfo(task, file && file.filename).catch(function () {
        task.error = '附档保存失败';
        persist();
      });
      markDownloaded(task);
      doneSince++;
      finishOne();
    });
    return;
  }
  if (delta.state && delta.state.current === 'interrupted') {
    var err = (delta.error && delta.error.current) || 'NETWORK_FAILED';
    // 用户点暂停时 Chrome 也会报 interrupted(USER_PAUSED)：保留映射，继续时还要用同一个 id
    if (err === 'USER_PAUSED') {
      task.status = 'paused';
      task.speed = 0;
      task.slow = false;
      task._sp = null;
      persist();
      updateBadge();
      return;
    }
    activeIds.delete(delta.id);
    task.downloadId = 0;
    var keepDisk = task.disk && err !== 'USER_CANCELED';
    if (task.blobUrl) { revokeBlob(task.blobUrl, keepDisk); task.blobUrl = ''; }
    if (keepDisk) {
      task.status = 'paused';
      task.speed = 0;
      task.error = '保存中断，分片已保留。检查目录后点继续';
      persist(); updateBadge(); pump();
      return;
    }
    var settingsP = getSettings();
    settingsP.then(function (settings) {
      // 用户主动取消 / 磁盘满，重试没意义
      if (err === 'USER_CANCELED') {
        task.status = 'canceled';
        task.error = '已取消';
        finishOne();
        return;
      }
      if (err === 'FILE_NO_SPACE' || err === 'FILE_ACCESS_DENIED' || err === 'FILE_NAME_TOO_LONG') {
        task.status = 'failed';
        task.error = ERR_TEXT[err] || err;
        finishOne();
        return;
      }
      // 清掉失败的下载记录，否则重试会留下 (1)(2) 副本
      callExt(EXT.downloads.erase, EXT.downloads, [{ id: delta.id }]);
      task.tries++;
      // 把刚才这条线路冷却 3 分钟，下次从下一条开始
      if (task.routePrefix !== undefined) {
        badUntil.set(task.routePrefix, Date.now() + 3 * 60 * 1000);
        noteRoute(task.routePrefix, false, 0);
      }
      task.routeIdx = (task.routeIdx || 0) + 1;
      if (task.tries >= (settings.maxRetries || 4)) {
        task.status = 'failed';
        task.error = (ERR_TEXT[err] || err) + '，已试过 ' + task.tries + ' 条线路';
      } else {
        task.status = 'queued';
        task.error = '';
        task.received = 0;
      }
      finishOne();
    });
  }
}

try {
  EXT.downloads.onChanged.addListener(handleChange);
} catch (e) {}

/* ---------------- 消息路由 ---------------- */

function bgDispatch(msg, sender, respond) {
  if (msg && msg.target === 'offscreen') return false;   // 发给隐藏文档的，后台不处理
  (async function () {
    try {
      switch (msg.type) {
        case 'restore-panel':
          if (sender.tab || !Number.isInteger(msg.tabId)) { respond(false); break; }
          respond(await restorePanel(await EXT.tabs.get(msg.tabId), await getSettings()));
          break;
        case 'list-releases':
          respond(await listReleases(msg.repo, msg.perPage, !!msg.force));
          break;
        case 'check-quota':
          respond(await checkQuota());
          break;
        case 'list-assets':
          respond(await listAssets(msg.repo, msg.tag));
          break;
        case 'probe':
          respond(await probeRoutes(msg.url, msg.key, msg.force));
          break;
        case 'check-ext-update':
          respond(await checkExtUpdate(!!msg.force));
          break;
        case 'routes': {
          var s = await getSettings();
          var stats0 = await loadStats();
          var now0 = Date.now();
          respond({
            routes: allRoutes(s).map(function (r) {
              var e = stats0[r.prefix] || {};
              return {
                name: r.name,
                prefix: r.prefix,
                ok: e.ok || 0,
                fail: e.fail || 0,
                score: Math.round(routeScore(stats0, r.prefix)),
                cooling: (badUntil.get(r.prefix) || 0) > now0,
                coolUntil: badUntil.get(r.prefix) || 0,
                slowUntil: slowUntil.get(r.prefix) || 0,
              };
            }),
            pool: POOL_INFO,
            prefer: s.preferRoute || '',
            cached: probeCache || (await EXT.storage.local.get('routeCache')).routeCache || null
          });
          break;
        }
        case 'refresh-pool': {
          var rp = await refreshPool(msg.force !== false);
          respond(rp);
          break;
        }
        case 'boost-state':
          respond(await boostState());
          break;
        case 'boost-set':
          respond(await setBoost(!!msg.on));
          break;
        case 'boost-probe':
          respond({ list: (await probeSites(true)).list });
          break;
        case 'boost-site': {
          var s3a = await getSettings();
          var want3 = String(msg.base || '').trim();
          var site3 = want3 ? siteOfBase(want3, s3a) : null;
          await saveSettings({ ghSite: site3 ? site3.base : '' });
          var s3 = await getSettings();
          var info = { ok: true };
          if (s3.ghBoost) {
            var p3 = site3 ? { site: site3 } : await pickSite(s3, true);
            if (p3.site) {
              await ensureSitePerms([p3.site]);
              var r3 = await enableMirror(p3.site, s3a);
              if (r3.error) {
                info.error = r3.error;
              } else {
                await saveSettings({ ghSiteCache: p3.site.base });
                info.site = p3.site;
              }
            } else {
              info.error = '这个镜像连不上';
            }
          }
          if (info.error) await saveSettings({ ghSite: s3a.ghSite || '' });
          info.state = await boostState();
          respond(info);
          break;
        }
        /* 开关刚打开时，把当前这个 github.com 标签直接换到镜像，用户不用手动刷新 */
        case 'boost-current': {
          var s4 = await getSettings();
          var site4 = s4.ghSiteCache ? siteOfBase(s4.ghSiteCache, s4)
            : (s4.ghSite ? siteOfBase(s4.ghSite, s4) : null);
          if (!s4.ghBoost || !site4) { respond({ ok: false, reason: 'off' }); break; }
          var tabs4 = await EXT.tabs.query({ active: true, lastFocusedWindow: true });
          var t4 = tabs4 && tabs4[0];
          if (!t4 || !t4.url) { respond({ ok: false, reason: 'no-tab' }); break; }
          if (!/^https?:\/\/(www\.)?github\.com\//i.test(t4.url)) {
            respond({ ok: false, reason: 'not-github' });
            break;
          }
          if (keepGithubDirect(t4.url)) { respond({ ok: false, reason: 'direct' }); break; }
          var target = siteUrl(site4, t4.url);
          // 刚注册的镜像 content script 需要一拍才生效，等一下再跳，否则这个标签
          // 会缺右下角面板（新开的标签不受影响）
          await new Promise(function (r) { setTimeout(r, 400); });
          await EXT.tabs.update(t4.id, { url: target });
          respond({ ok: true, url: target, site: site4 });
          break;
        }
        case 'enqueue':
          respond(await enqueue(msg.items || []));
          break;
        case 'state':
          syncProgress();       // 打开界面时顺手刷一次单连接进度
          respond({
            tasks: tasks.filter(function(t,i){return i>=tasks.length-50 || !['failed','done','canceled'].includes(t.status);}).map(function (t) {
              return {
                id: t.id, name: t.name, path: t.path, url: t.url, size: t.size, received: t.received,
                total: t.total, status: t.status, route: t.route, error: t.error,
                peak:!!t.peak, disk:!!t.disk, committed:t.committed || 0, held: !!t.held, stalled: !!t.stalled, retryAt: t.retryAt || 0,
                whole: !!t.whole, verifying: !!t.verifying, busy: !!t.busy, check: t.status === 'done' ? t.check : '',
                speed: t.speed || 0, slow: !!t.slow, segmented: !!t.segmented,
                boosting: !!t.boosting, boostCount: t.boostCount || 0,
                routeRotations: t.routeRotations || 0,
                segLanes: t.segLanes || 0,
                segLaneInfo: t.segLaneInfo || null,
                paused: t.status === 'paused',
                routePrefix: t.routePrefix || ''
              };
            }),
            histVer: histVer,
            pending: pendingCount(),
            probe: probeCache ? { ts: probeCache.ts, list: probeCache.list.slice(0, 6) } : null
          });
          break;
        case 'history': {
          var hh = await loadHist();
          var sub = {};
          (msg.urls || []).forEach(function (u) {
            if (u && hh[u]) sub[u] = hh[u].ts || 0;
          });
          respond({ hist: sub, ver: histVer, total: Object.keys(hh).length });
          break;
        }
        case 'clear-history':
          dlHist = {};
          histVer++;
          try { await EXT.storage.local.set({ dlHist: {} }); } catch (e) {}
          respond({ ok: true });
          break;
        case 'pause-task': {
          var pt = tasks.filter(function (x) { return x.id === msg.id; })[0];
          respond(await pauseTask(pt));
          break;
        }
        case 'resume-task': {
          var rt = tasks.filter(function (x) { return x.id === msg.id; })[0];
          respond(await resumeTask(rt));
          break;
        }
        case 'switch-route': {
          var st = tasks.filter(function (x) { return x.id === msg.id; })[0];
          respond({ ok: await switchRoute(st, msg.prefix || '', false) });
          break;
        }
        case 'cancel-task': {
          var ct = tasks.filter(function (x) { return x.id === msg.id; })[0];
          cancelTask(ct);
          respond({ ok: !!ct });
          break;
        }
        case 'seg-progress':
          onSegProgress(msg);
          respond({ ok: true });
          break;
        case 'seg-done':
          await onSegDone(msg);
          respond({ ok: true });
          break;
        case 'seg-error':
          onSegError(msg);
          respond({ ok: true });
          break;
        case 'cancel-all':
          tasks.forEach(function (t) {
            if (t.disk && ['queued','probing','downloading','paused'].includes(t.status)) forgetDisk(t);
            if (t.status === 'queued' || t.status === 'probing') { t.status = 'canceled'; t.error = '已取消'; }
            if (t.status === 'downloading' || t.status === 'paused') {
              if (t.segmented) abortSeg(t);
              if (t.downloadId) {
                callExt(EXT.downloads.cancel, EXT.downloads, [t.downloadId]);
                t.downloadId = 0;
              }
              t.status = 'canceled';
              t.error = '已取消';
            }
          });
          updateBadge();
          respond({ ok: true });
          break;
        case 'open-options':
          try { EXT.runtime.openOptionsPage(); } catch (e) {}
          respond({ ok: true });
          break;
        case 'open-url':
          // 内容脚本在页面里够不着 tabs API，跳转统一走后台
          try {
            if (msg.url) EXT.tabs.create({ url: msg.url });
            respond({ ok: true });
          } catch (e) {
            respond({ error: String(e && e.message || e) });
          }
          break;
        case 'notify':
          notifyDone(msg.title || 'GitHub Release 下载助手', msg.message || '');
          respond({ ok: true });
          break;
        default:
          respond({ error: 'unknown message: ' + msg.type });
      }
    } catch (e) {
      respond({error:(e && e.message) || String(e), releaseUrl:e && e.releaseUrl});
    }
  })();
  return true;
}

onMessage(bgDispatch);
/* Firefox：分片器就在同一个后台页面里，它发消息给自己收不到，直接走这个入口 */
try { globalThis.__bgDispatch = bgDispatch; } catch (e) {}

/* ---------------- 右键菜单 ---------------- */

function buildMenus() {
  try {
    callExt(EXT.contextMenus.removeAll, EXT.contextMenus, [], function () {
      EXT.contextMenus.create({
        id: 'ghdl-link',
        title: '用下载助手下载此文件',
        contexts: ['link'],
        targetUrlPatterns: ['*://github.com/*/releases/download/*']
      });
      EXT.contextMenus.create({
        id: 'ghdl-page',
        title: '扫描本页 Release 资源',
        contexts: ['page'],
        documentUrlPatterns: ['*://github.com/*/releases*']
      });
    });
  } catch (e) {}
}

// 浏览器更新扩展不会给已经打开的标签页补跑 manifest 内容脚本。
async function restorePanel(tab, settings) {
  if (!tab || !tab.url || tab.discarded || !EXT.scripting) return false;
  var files = ['src/common.js', 'src/content.js'];
  if (!tab.url.startsWith('https://github.com/')) {
    var mirror = settings.ghBoost && (settings.ghSiteCache || settings.ghSite);
    if (!mirror || !tab.url.startsWith(siteBase(mirror) + '/')) return false;
    files.push('src/mirror.js');
  }
  try {
    if (await EXT.tabs.sendMessage(tab.id, {type:'panel-ready'})) return true;
  } catch (e) { /* 升级后的旧标签页没有消息接收端 */ }
  try {
    await EXT.scripting.executeScript({target:{tabId:tab.id}, files:files});
    return !!await EXT.tabs.sendMessage(tab.id, {type:'panel-ready'});
  } catch (e) { return false; } // 页面已关闭或用户禁止了网站访问
}

async function restoreOpenTabs() {
  var s = await getSettings();
  var urls = ['https://github.com/*'];
  var mirror = s.ghBoost && (s.ghSiteCache || s.ghSite);
  if (mirror) urls.push(siteBase(mirror) + '/*');
  var tabs = await EXT.tabs.query({url:urls});
  await Promise.all(tabs.map(function (tab) { return restorePanel(tab, s); }));
}

try {
  EXT.runtime.onInstalled.addListener(function () {
    buildMenus();
    restoreOpenTabs().catch(function () {});
  });
  EXT.runtime.onStartup.addListener(buildMenus);
} catch (e) {}

try {
  EXT.contextMenus.onClicked.addListener(function (info, tab) {
    if (info.menuItemId === 'ghdl-link' && info.linkUrl) {
      var p = parseAssetUrl(info.linkUrl);
      getSettings().then(function (s) {
        enqueue([{
          url: info.linkUrl,
          owner: p && p.owner, repo: p && p.repo, tag: p && p.tag,
          asset: p && p.asset,
          path: p ? buildPath(p, s) : undefined
        }]);
      });
    }
    if (info.menuItemId === 'ghdl-page' && tab && tab.id) {
      try {
        var ps2 = EXT.tabs.sendMessage(tab.id, { type: 'open-panel' });
        if (ps2 && ps2.catch) ps2.catch(function () {});
      } catch (e) {}
    }
  });
} catch (e) {}

/* 重启后恢复队列（Service Worker 被回收也尽量不丢） */
async function restoreTasks() {
  try {
    var disk = (await EXT.storage.local.get('diskQueue')).diskQueue || [];
    var got = EXT.storage.session ? await EXT.storage.session.get('tasks') : {};
    var saved = (got && Array.isArray(got.tasks)) ? got.tasks.filter(Boolean) : [];
    disk.forEach(function (row) {
      if (!saved.some(function (t) {return t.id === row.id;})) saved.push(row);
    });
    if (!saved.length) return;
    var running = new Map();
    if (!SEG_INLINE && saved.some(function (t) { return t.segmented; }) && await hasOffscreen()) {
      var states = await new Promise(function (resolve) {
        callExt(EXT.runtime.sendMessage, EXT.runtime, [{ target: 'offscreen', type: 'seg-state' }],
          function (err, data) { resolve(!err && Array.isArray(data) ? data : []); });
      });
      states.forEach(function (state) { running.set(state.id, state); });
    }
    saved.forEach(function (t) {
      if (t.url) t.url = ghCanonical(t.url);
      if (!['downloading', 'probing', 'paused'].includes(t.status)) return;
      var state = running.get(t.id);
      if (t.segmented && state) {
        t.status = state.paused ? 'paused' : 'downloading';
        t.received = t._lastRecv = state.received;
        t._lastByteAt = Date.now();
        t.speed = 0;
        t.held = state.held;
        t.retryAt = state.retryAt;
        t.verifying = state.verifying;
        segTasks.set(t.id, t);
        return;
      }
      if (t.disk && !t.downloadId) {
        t.status = 'paused';
        t.received = t.committed || 0;
        t.segmented = t.held = t.verifying = t.stalled = false;
        t.retryAt = t.speed = 0;
        t.error = '磁盘暂存 · 点继续恢复';
        return;
      }
      // 暂停中的浏览器下载仍有独立的 downloadId，不应再次发起下载。
      if (t.downloadId && (t.status === 'paused' || t.status === 'downloading')) {
        activeIds.set(t.downloadId, t);
        return;
      }
      if (t.segmented && t.status === 'paused' && t.received) {
        t.error = '浏览器已释放分片，点继续将重新下载';
        t.received = 0;
      }
      t.segmented = t.held = t.stalled = t.verifying = false;
      t.retryAt = 0;
      t.downloadId = 0;
      if (t.status !== 'paused') t.status = 'queued';
    });
    tasks = saved.concat(tasks.filter(function (item) {
      return !saved.some(function (t) {return item.id === t.id;});
    }));
    updateBadge();
    pump();
  } catch (e) {}
}
restoreTasks();

/* 启动时把线路池刷一遍（走缓存，12 小时内不重复请求），顺手恢复线路健康度 */
(async function boot() {
  try {
    var got = await EXT.storage.local.get(['apiChan']);
    if (got && got.apiChan) apiChanCache = got.apiChan;
  } catch (e) {}
  try { await loadStats(); } catch (e) {}
  try { await refreshPool(false); } catch (e) {}
})();

/* 隔一会儿查扩展有没有新版（缓存命中时不发请求）。
 * 放在线路池刷新之后，避免和它抢同一批镜像通道。 */
setTimeout(function () {
  checkExtUpdate(false).catch(function () {});
}, 4000);

/* GitHub 访问开关状态对齐：动态规则会跟着浏览器留到下次启动，
 * 但用户可能换过镜像、或上次用的镜像已经挂了，这里重新算一次。 */
(async function bootBoost() {
  try {
    var s = await getSettings();
    if (!s.ghBoost) {
      await applyBoost(false, '');
      await syncMirrorScript('');
      return;
    }
    var raw = s.ghSite || s.ghSiteCache;
    var site = raw ? siteOfBase(raw, s) : null;
    if (!site) {
      // 开关是开的但没记住站点（换过配置之类）：重新挑一个
      var pf = await pickSiteFast(s);
      site = pf.site;
      if (!site) return;
      await saveSettings({ ghSiteCache: site.base });
    }
    var result = await enableMirror(site, s);
    if (result.error) {
      await setBoost(false);
      return;
    }
    siteProbeLazy(true);
  } catch (e) {}
})();

updateBadge();
