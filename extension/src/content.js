/* 内容脚本：在 GitHub 发布页右下角挂一个像素风面板
 * 勾选资源 → 交给后台测速选线 → 浏览器原生下载并按 仓库/版本 归档
 */
(function () {
  'use strict';
  if (window.__ghdlInjected) return;
  window.__ghdlInjected = true;

  var state = {
    open: false,
    loading: false,
    repo: '',
    owner: '',
    tag: '',
    assets: [],
    picked: {},
    filter: 'all',
    hist: {},          // url -> 下载完成时间戳
    histVer: -1,
    showRoutes: false,
    settings: null,
    tasks: [],
    probe: null,
    error: '',
    flash: '',         // 一次性提示（比如「已开始加速下载：xxx」）
    flashBad: false,
    panel: null,
    host: null,
    promoTimer: 0,
    promoUntil: 0,      // 重绘时靠它把浮层的 .on 状态恢复回来
    upd: null,          // 后台查到的「扩展有没有新版」
    updBusy: false,
    updSkip: '',         // 用户点过「×」的版本号，同一版不再打扰
    // 「全部 N 个」的两步确认：第一次点只是把它改成「确认全下？」，再点一次才真下。
    // 一次排几十个文件会把带宽摊平，每个都慢，还容易失败重试。
    confirmAll: null,    // { n, until }
    confirmT: 0
  };

  var CSS = [
    ':host{all:initial}',
    '*{box-sizing:border-box;margin:0;padding:0}',
    '.wrap{position:fixed;right:20px;bottom:20px;z-index:2147483000;font-family:-apple-system,"Segoe UI","Microsoft YaHei",sans-serif;font-size:13px;color:#1A1E30;line-height:1.45}',
    '.fab{width:56px;height:56px;background:#FF6A3D;border:3px solid #1A1E30;box-shadow:4px 4px 0 #1A1E30;cursor:pointer;display:flex;align-items:center;justify-content:center;position:relative;transition:transform .08s}',
    '.fab:hover{transform:translate(-1px,-1px);box-shadow:5px 5px 0 #1A1E30}',
    '.fab:active{transform:translate(2px,2px);box-shadow:2px 2px 0 #1A1E30}',
    '.fab svg{width:28px;height:28px;display:block}',
    '.fab .dot{position:absolute;right:-6px;top:-8px;background:#2ED3A5;border:2px solid #1A1E30;min-width:22px;height:22px;font-size:12px;font-weight:700;display:flex;align-items:center;justify-content:center;padding:0 4px}',
    '.fab .newv{position:absolute;left:-8px;top:-8px;background:#FFECBE;border:2px solid #1A1E30;color:#965C06;font-size:10px;font-weight:800;line-height:1.5;padding:0 3px}',
    '.card{width:min(392px,calc(100vw - 40px));max-height:min(560px,calc(100vh - 60px));background:#FFFDF6;border:3px solid #1A1E30;box-shadow:6px 6px 0 rgba(26,30,48,.85);display:flex;flex-direction:column;overflow:hidden}',
    '.hd{display:flex;align-items:center;gap:8px;padding:10px 12px;background:#1A1E30;color:#FFF3DC}',
    '.hd .t{font-weight:700;font-size:13.5px;letter-spacing:.3px}',
    '.hd .repo{margin-left:auto;font-size:11.5px;color:#C9CBD8;max-width:170px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.hd .mb{font-size:9.5px;font-weight:800;line-height:1.5;background:#2ED3A5;color:#0B3B2E;border:1px solid #1A1E30;padding:0 4px;margin-left:6px;white-space:nowrap}',
    '.mir{font-size:11px;color:#5B5F70;display:flex;gap:6px;align-items:center;flex-wrap:wrap}',
    '.mir .lk{color:#782814;cursor:pointer;text-decoration:underline}',
    '.hd .x{width:22px;height:22px;border:2px solid #FFF3DC;background:transparent;color:#FFF3DC;cursor:pointer;font-size:13px;line-height:1;display:flex;align-items:center;justify-content:center}',
    '.hd .x:hover{background:#FF6A3D;border-color:#FF6A3D;color:#fff}',
    '.hd .bz{width:20px;height:20px;border:none;background:transparent;color:#FFF3DC;opacity:.8;cursor:pointer;display:flex;align-items:center;justify-content:center;padding:0}',
    '.hd .bz:hover{opacity:1;color:#FB7299}',
    '.hd .bz svg{width:17px;height:17px;display:block}',
    '.bar{display:flex;gap:6px;padding:8px 10px;border-bottom:2px solid #1A1E30;background:#FFF3DC;flex-wrap:wrap;align-items:center}',
    '.tg{border:2px solid #1A1E30;background:#FFFDF6;padding:2px 8px;font-size:11.5px;cursor:pointer;font-weight:600;color:#5B5F70}',
    '.tg:hover{background:#fff}',
    '.tg.on{background:#1A1E30;color:#FFF3DC}',
    '.cnt{margin-left:auto;font-size:11.5px;color:#5B5F70}',
    '.list{overflow:auto;flex:1;padding:4px 0}',
    '.source-link{background:transparent;color:#792e19;border:0;cursor:pointer;font-size:11px;padding:1px;text-decoration:underline;white-space:nowrap}',
    '.row{display:flex;align-items:flex-start;gap:8px;padding:6px 10px;border-bottom:1px dashed #E6DCC6;cursor:pointer}',
    '.row:hover{background:#FFF7E6}',
    '.row.sel{background:#FFF1DE}',
    '.cb{width:15px;height:15px;min-width:15px;border:2px solid #1A1E30;background:#fff;margin-top:2px;position:relative}',
    '.row.sel .cb{background:#FF6A3D}',
    '.row.sel .cb:after{content:"";position:absolute;left:3px;top:0;width:5px;height:9px;border:solid #fff;border-width:0 2px 2px 0;transform:rotate(42deg)}',
    '.nm{flex:1;font-size:12px;word-break:normal;overflow-wrap:anywhere;line-height:1.4;font-family:ui-monospace,Menlo,Consolas,monospace}',
    '.sz{font-size:11.5px;color:#5B5F70;white-space:nowrap;margin-top:1px}',
    '.bd{font-size:9.5px;font-weight:800;line-height:1.5;padding:0 4px;margin-top:1px;white-space:nowrap;border:1px solid transparent;color:#5B5F70}',
    '.bd:empty{display:none}',
    '.bd.ing{background:#FFECBE;border-color:#965C06;color:#965C06}',
    '.bd.done{background:#CEF5E8;border-color:#087458;color:#087458}',
    '.bd.paused{background:#E7E4DC;border-color:#5B5F70;color:#5B5F70}',
    '.row.st-done{background:#F3FAF5}',
    '.row.st-done:hover{background:#E9F7EE}',
    '.row.st-done .nm{color:#6B7A72}',
    '.row.st-done .cb{border-color:#9BB3A6;background:#F7FBF8}',
    '.row.st-done.sel{background:#E4F5EA}',
    '.row.st-done.sel .cb{background:#2ED3A5;border-color:#087458}',
    '.row.st-ing{background:#FFFBF0}',
    '.row.st-paused{background:#F6F4EE}',
    '.ft{border-top:2px solid #1A1E30;padding:9px 10px;display:flex;flex-direction:column;gap:7px;background:#FFF3DC}',
    '.rt{display:flex;align-items:center;gap:6px;font-size:11.5px;color:#5B5F70}',
    '.pill{border:2px solid #1A1E30;padding:1px 7px;font-weight:700;font-size:11px;background:#CEF5E8;color:#087458}',
    '.pill.bad{background:#FFD6C2;color:#782814}',
    '.pill.wait{background:#FFECBE;color:#965C06}',
    '.lk{margin-left:auto;color:#782814;cursor:pointer;text-decoration:underline;font-size:11px}',
    '.go{width:100%;border:3px solid #1A1E30;background:#FF6A3D;color:#fff;font-weight:800;font-size:13.5px;padding:9px 10px;cursor:pointer;box-shadow:3px 3px 0 #1A1E30;letter-spacing:.5px}',
    '.go:hover{background:#FF7E55}',
    '.go:active{transform:translate(2px,2px);box-shadow:1px 1px 0 #1A1E30}',
    '.go[disabled]{background:#D9D2C2;color:#8A8577;cursor:not-allowed;box-shadow:none}',
    '.msg{padding:14px 12px;font-size:12.5px;color:#5B5F70;text-align:center;line-height:1.7}',
    '.msg b{color:#C63020}',
    '.tip{font-size:11px;color:#5B5F70;padding:0 2px}',
    '.sk{padding:10px 12px;font-size:12.5px;color:#5B5F70}',
    '.qs{border-bottom:2px solid #1A1E30;background:#F7F2E4;max-height:190px;overflow:auto}',
    '.qhd{display:flex;align-items:center;gap:6px;padding:6px 10px;font-size:11.5px;font-weight:700;color:#5B5F70;border-bottom:1px dashed #E0D5BE}',
    '.qhd .spd{margin-left:auto;color:#087458}',
    '.q{padding:7px 10px;border-bottom:1px dashed #E6DCC6}',
    '.q .qn{display:flex;align-items:center;gap:6px;font-size:11.5px;font-family:ui-monospace,Menlo,Consolas,monospace;overflow-wrap:anywhere}',
    '.q .qn .nmx{flex:1;min-width:0}',
    '.q .rt2{font-size:10px;color:#5B5F70;background:#EFE7D2;border:1px solid #E0D5BE;padding:0 4px;white-space:nowrap}',
    '.qflag{font-size:9.5px;font-weight:800;padding:0 4px;border:1px solid #1A1E30;background:#EFE7D2;white-space:nowrap}',
    '.qflag.ok{background:#B8E6C8}',
    '.qflag.bad{background:#FFC9B4}',
    '.q .qb{display:flex;align-items:center;gap:8px;margin-top:4px}',
    '.q .qbar{flex:1;height:9px;border:2px solid #1A1E30;background:#fff;overflow:hidden}',
    '.q .qbar i{display:block;height:100%;background:#2ED3A5}',
    '.q .qmeta{font-size:10.5px;color:#5B5F70;white-space:nowrap}',
    '.q .qtact{display:flex;gap:12px;margin-top:3px}',
    '.q .qtact .lk2{font-size:10.5px;color:#782814;cursor:pointer;text-decoration:underline;background:none;border:none;padding:0;font-family:inherit}',
    '.q .qtact .lk2.go2{color:#087458;font-weight:700}',
    '.q.pz{background:#F6F4EE}',
    '.q .qbar.pause i{background:#C9C2B0}',
    '.qflag.pause{background:#E7E4DC}',
    '.ptoast{position:fixed;left:20px;bottom:20px;z-index:2147483001;display:flex;align-items:center;gap:6px;padding:7px 9px;background:#FFF3DC;border:3px solid #1A1E30;box-shadow:5px 5px 0 rgba(26,30,48,.8);font-family:-apple-system,"Segoe UI","Microsoft YaHei",sans-serif;font-size:11px;color:#5B5F70;opacity:0;transform:translateY(8px);pointer-events:none;transition:opacity .3s,transform .3s;max-width:300px}',
    '.ptoast.on{opacity:1;transform:none;pointer-events:auto}',
    '.ptoast .pz{color:#FF6A3D;font-size:12px;line-height:1}',
    '.ptoast .pt2{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.ptoast .pz2{border:2px solid #1A1E30;background:#FF6A3D;color:#fff;font-size:10px;font-weight:800;padding:1px 6px;cursor:pointer;white-space:nowrap;font-family:inherit}',
    '.rlist{border:2px solid #1A1E30;background:#FFFDF6;max-height:184px;overflow:auto}',
    '.rline{display:flex;align-items:center;gap:8px;padding:3px 8px;font-size:11px;border-bottom:1px dashed #E6DCC6;cursor:pointer}',
    '.rline:hover{background:#FFF7E6}',
    '.rline .rn{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.rline .rs{color:#5B5F70;white-space:nowrap}',
    '.rline.ok .rs{color:#087458;font-weight:700}',
    '.rline.bad{opacity:.6}',
    '.rline.bad .rs{color:#782814}',
    '.rline.pref{background:#FFF1DE}',
    '.rline.rhead{background:#F7F2E4;font-weight:700;color:#5B5F70;cursor:default}',
    '.rfoot{display:flex;align-items:center;gap:8px;padding:4px 8px;font-size:10.5px;color:#5B5F70}',
    '.rfoot .lk{margin-left:auto}',
    '.fl{padding:6px 10px;background:#EAFBF4;border-bottom:2px solid #1A1E30;font-size:11.5px;font-weight:700;color:#087458;line-height:1.4}',
    '.fl.bad{background:#FDEBE5;color:#782814}',
    // 顶部「发现新版本」横幅：一眼能看到，不挡操作
    '.upd{display:flex;align-items:center;gap:7px;padding:9px 10px;background:#FFC94D;border-bottom:3px solid #1A1E30;font-size:12px;color:#1A1E30;font-weight:800}',
    '.upd .u1{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}',
    '.upd .ub{border:2px solid #1A1E30;background:#1A1E30;color:#fff;font-size:12px;font-weight:800;padding:4px 8px;cursor:pointer;font-family:inherit;white-space:nowrap}',
    '.upd .ub:hover{background:#FF7E55}',
    '.upd .ux{border:none;background:none;color:#965C06;font-size:15px;line-height:1;cursor:pointer;padding:0 1px;font-family:inherit}',
    // 筛选栏右侧的「全选 / 清空」
    '.mini2{font-size:11px;color:#782814;cursor:pointer;text-decoration:underline;white-space:nowrap}',
    '.mini2:hover{color:#C63020}',
    // 底部两个按钮并排：主按钮下载选中的，副按钮一键下全部
    '.goRow{display:flex;gap:6px;align-items:stretch}',
    '.goRow .go{flex:1;min-width:0}',
    '.go2{border:3px solid #1A1E30;background:#FFFDF6;color:#1A1E30;font-weight:800;font-size:11.5px;padding:0 8px;cursor:pointer;box-shadow:3px 3px 0 #1A1E30;white-space:nowrap;font-family:inherit;line-height:1.25}',
    '.go2:hover{background:#FFF1DE}',
    '.go2:active{transform:translate(2px,2px);box-shadow:1px 1px 0 #1A1E30}',
    '.go2.ask{background:#FFE2B8}',
    '.go2.ask b{color:#8A3B06}',
    '.go2.ask span{color:#A85A18}',
    '.go2 b{display:block;font-size:12.5px}',
    '.go2 span{display:block;font-weight:700;font-size:10px;color:#5B5F70}'
  ].join('');

  /* 作者 B 站图标：内联 SVG，不额外请求图片 */
  var BILI_ICON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
    '<path d="M6.6 3.2 9.7 6.3"/><path d="M17.4 3.2 14.3 6.3"/>' +
    '<rect x="2.8" y="6.4" width="18.4" height="14.2" rx="4"/>' +
    '<path d="M8.4 11v2.8"/><path d="M15.6 11v2.8"/></svg>';

  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }

  // 设置异步读一次就够了（线路偏好、归档开关）
  getSettings().then(function (s) { state.settings = s; }).catch(function () {});
  // 用户点过「×」的版本号：同一版不再弹横幅
  try {
    EXT.storage.local.get('extUpdSkip').then(function (r) {
      if (r && r.extUpdSkip) { state.updSkip = r.extUpdSkip; if (state.host) render(); }
    });
  } catch (e) {}

  try {
    EXT.storage.onChanged.addListener(function (changes,area) {
      if (area !== 'local' || (!changes.extUpd && !changes.extUpdSkip)) return;
      if (changes.extUpd) state.upd = changes.extUpd.newValue || null;
      if (changes.extUpdSkip) state.updSkip = changes.extUpdSkip.newValue || '';
      if (state.host) render();
    });
  } catch (e) {}

  /* 当前页面在 github.com 上的路径。
   * 前缀型镜像（cors.isteed.cc/https://github.com/...）的 location.pathname 里带着
   * 完整地址，先归一化再解析，否则面板在前缀型镜像上永远不出现。 */
  function ghPath() {
    try { return new URL(ghCanonical(location.href)).pathname; } catch (e) { return location.pathname; }
  }

  function detect() {
    var m = ghPath().match(/^\/([^/]+)\/([^/]+)\/releases(?:\/(tag|latest|download)\/?(.*))?\/?$/);
    if (!m) {
      var home = ghPath().match(/^\/([\w.-]+)\/([\w.-]+)\/?$/);
      var meta = home && document.querySelector('meta[name="octolytics-dimension-repository_nwo"]');
      if (!meta || meta.content.toLowerCase() !== (home[1] + '/' + home[2]).toLowerCase()) return null;
      return { owner: home[1], repo: home[2], tag: '' };
    }
    if (m[3] === 'download') return null;      // 具体文件页不挂面板
    return { owner: m[1], repo: m[2], tag: m[3] === 'tag' ? decodeURIComponent(m[4] || '') : '' };
  }

  /* 资源行里还塞着 sha256 摘要（"sha256:aea87e3e7ee0…"），
   * 以前随便抓第一个 .color-fg-muted 就当成体积，结果 77.8MB 显示成 9B。
   * 这里只认「整段文本就是体积」的元素，宁可留空也不瞎猜。 */
  var SIZE_ONLY_RE = /^[\d.]+\s*(?:TB|GB|MB|KB|B)$/i;
  function sizeTextOf(box) {
    if (!box) return '';
    var els = box.querySelectorAll('span,div,td');
    for (var i = 0; i < els.length; i++) {
      var el = els[i];
      if (el.children && el.children.length) continue;
      var t = (el.textContent || '').trim();
      if (t && t.length <= 16 && SIZE_ONLY_RE.test(t)) return t;
    }
    // 老版页面把体积和摘要写在同一个节点里：取最后一个「数字+单位」
    var m = (box.textContent || '').match(/([\d.]+\s*(?:TB|GB|MB|KB|B))(?![\w])/gi);
    return m && m.length ? m[m.length - 1].trim() : '';
  }

  // 只接收当前仓库的附件，按版本分组。网页显示的大小经过舍入，不能作为校验长度。
  function pageAssets(root, repo, tag) {
    var groups = new Map();
    var seen = new Set();
    root.querySelectorAll('a[href*="/releases/download/"]').forEach(function (a) {
      if (a.closest('.markdown-body')) return;
      var abs;
      try {
        var src = new URL(a.getAttribute('href'), location.href);
        if (src.origin !== location.origin && src.origin !== 'https://github.com') return;
        abs = ghCanonical(src.href);
      } catch (e) { return; }
      var p = parseAssetUrl(abs);
      if (!p || !/^https:\/\/github\.com\//i.test(abs) ||
          (p.owner + '/' + p.repo).toLowerCase() !== repo.toLowerCase() ||
          (tag && p.tag !== tag) || seen.has(p.tag + '/' + p.asset)) return;
      seen.add(p.tag + '/' + p.asset);
      var box = a.closest('div.Box-row,li,tr') || a.parentElement;
      var hash = ((box && box.textContent) || '').match(/sha256:[a-f0-9]{64}\b/i);
      if (!groups.has(p.tag)) groups.set(p.tag, {tag:p.tag, assets:[]});
      groups.get(p.tag).assets.push({name:p.asset, approximate:true, digest:hash && hash[0],
        size:parseSizeText(sizeTextOf(box)), url:abs, type:'', downloads:0});
    });
    return Array.from(groups.values());
  }

  function pageIntro() {
    var meta = document.querySelector('meta[property="og:description"]');
    return meta ? meta.content.trim().slice(0, 600) : '';
  }

  // GitHub 延迟加载 Assets 时，读取页面本身使用的 HTML 片段，不扫描 REST API。
  var fragmentCache = null;
  async function readPage(repo) {
    var path = ghPath();
    var m = path.match(/^\/([\w.-]+\/[\w.-]+)(?:\/releases(?:\/(?:latest|tag\/.+))?)?\/?$/);
    if (!m || m[1].toLowerCase() !== repo.toLowerCase()) return null;
    var d = detect();
    var tag = d && d.tag;
    var releases = pageAssets(document, repo, tag);
    if (!releases.length && location.origin === 'https://github.com') {
      var prefix = '/' + repo + '/releases/';
      var el = document.querySelector('include-fragment[src*="/releases/expanded_assets/"]');
      var href = el && el.getAttribute('src');
      if (!tag && !href) {
        var latest = Array.from(document.querySelectorAll('a[href*="/releases/tag/"]')).find(function (a) {
          return !a.closest('.markdown-body') && a.origin === location.origin &&
            a.pathname.toLowerCase().startsWith(prefix.toLowerCase() + 'tag/');
        });
        if (latest) tag = decodeURIComponent(latest.pathname.slice(prefix.length + 4));
      }
      if (!tag && href) {
        var fragment = new URL(href, location.href);
        if (fragment.origin === location.origin &&
            fragment.pathname.toLowerCase().startsWith(prefix.toLowerCase() + 'expanded_assets/')) {
          tag = decodeURIComponent(fragment.pathname.slice(prefix.length + 'expanded_assets/'.length));
        }
      }
      if (tag && tag !== '.' && tag !== '..') {
        var url = prefix + 'expanded_assets/' + encodeURIComponent(tag);
        if (!fragmentCache || fragmentCache.url !== url || Date.now() - fragmentCache.ts > 60000) {
          var ctrl = new AbortController();
          var timer = setTimeout(function () { ctrl.abort(); }, 4500);
          var pending = fetch(url, {signal:ctrl.signal, credentials:'same-origin', redirect:'error'})
            .then(async function (res) {
              if (!res.ok) return [];
              var tpl = document.createElement('template');
              tpl.innerHTML = await res.text();
              return pageAssets(tpl.content, repo, tag);
            }).catch(function () { return []; }).finally(function () { clearTimeout(timer); });
          fragmentCache = {url:url, ts:Date.now(), pending:pending};
        }
        releases = await fragmentCache.pending;
      }
    }
    if (!releases.length || ghPath() !== path) return null;
    return {repo:repo, releases:releases, release:releases[0], intro:pageIntro(),
      notice:'已从网页读取附件 · 未使用 GitHub API'};
  }

  function matchesFilter(a) {
    if (state.filter === 'all') return true;
    return platformOf(a.name) === state.filter;
  }

  /* 每个文件当前处于哪一步：new / ing / paused / done */
  function liveTask(url) {
    return (state.tasks || []).filter(function (t) {
      return t.url === url && (t.status === 'downloading' || t.status === 'probing' ||
        t.status === 'queued' || t.status === 'paused');
    })[0];
  }

  function stateOf(url) {
    var t = liveTask(url);
    if (t) {
      if (t.status === 'paused') return { kind: 'paused', text: '已暂停' };
      var total = t.total || t.size || 0;
      if (t.status === 'downloading' && total > 0) {
        return { kind: 'ing', text: Math.min(99, Math.round(t.received / total * 100)) + '%' };
      }
      return { kind: 'ing', text: t.status === 'queued' ? '排队' : '…' };
    }
    if (state.hist[url]) return { kind: 'done', text: '已下载' };
    return { kind: 'new', text: '' };
  }

  async function refreshHist() {
    if (!state.assets.length) { state.hist = {}; return; }
    var res = await bgSend('history', { urls: state.assets.map(function (a) { return a.url; }) });
    state.hist = (res && res.hist) || {};
    if (res && typeof res.ver === 'number') state.histVer = res.ver;
  }

  function pickedAssets() {
    return state.assets.filter(function (a) { return state.picked[a.name] && matchesFilter(a); });
  }

  /* 当前筛选下是不是已经全勾上了：栏里那个「全选 / 清空」按钮靠它切换文案 */
  function allPickedShown() {
    var shown = state.assets.filter(matchesFilter);
    return shown.length > 0 && shown.every(function (a) { return state.picked[a.name]; });
  }

  async function loadAssets() {
    var d = detect();
    if (!d) return;
    if (state.repo === d.owner + '/' + d.repo && state.assets.length && state.tag === d.tag) return;
    state.owner = d.owner;
    state.repo = d.owner + '/' + d.repo;
    state.tag = d.tag;
    state.loading = true;
    state.error = '';
    state.notice = '';
    state.assets = [];
    state.picked = {};
    render();
    var before = ghPath();
    var res = await readPage(state.repo).catch(function () { return null; });
    if (before !== ghPath()) return;
    if (!res) res = await bgSend('list-assets', { repo: state.repo, tag: d.tag || 'latest' });
    if (before !== ghPath()) return;
    if (res && !res.error && res.release) {
      state.notice = res.notice || '';
      state.tag = res.release.tag;
      state.assets = res.release.assets || [];
    } else {
      state.error = (res && res.error) || '没找到这个版本的资源';
      if (res && res.releaseUrl) state.notice = '请先展开目标版本的 Assets，再重新打开下载面板。';
    }
    state.loading = false;
    await refreshHist();
    /* 一个都不预勾。
     * 以前按「小仓库全选、大仓库只勾 Windows」自动勾，用户一打开面板就是一堆选中项，
     * 想下的没勾、不该下的却勾上了。选哪些文件是用户的事，这里只负责把清单列清楚。 */
    state.picked = {};
    render();
    if (state.assets.length && (!state.settings || state.settings.autoProbe)) probeBest();
    ensureUpdate();       // 顺手看一眼扩展有没有新版（后台有 6 小时缓存，几乎不打网络）
  }

  async function probeBest() {
    // 用最小的那个文件测速，代价最低
    var sorted = state.assets.slice().sort(function (a, b) { return (a.size || 0) - (b.size || 0); });
    var target = (sorted.filter(function (a) { return a.size > 0; })[0] || sorted[0]);
    if (!target) return;
    state.probe = { loading: true };
    render();
    var res = await bgSend('probe', { url: target.url, key: state.repo + '@' + state.tag });
    state.probe = res && res.list ? res : { error: (res && res.error) || '测速失败' };
    render();
  }

  /* ---------- 扩展自身升级提醒 ----------
   * 后台从官网读取静态版本信息，这里只负责展示。
   * 面板顶部一条「发现新版本」+ 收起状态下图标左上角一个小「新」角标。 */

  function updVisible() {
    return !!(state.upd && state.upd.hasUpdate && state.upd.tag && state.updSkip !== state.upd.tag);
  }

  async function ensureUpdate(force) {
    if (state.updBusy) return;
    if (state.upd && !force) return;
    state.updBusy = true;
    try {
      var res = await bgSend('check-ext-update', { force: !!force });
      if (res && !res.error) state.upd = res;
    } catch (e) {}
    state.updBusy = false;
    if (state.host) render();
  }

  function dismissUpdate() {
    state.updSkip = (state.upd && state.upd.tag) || '';
    try { EXT.storage.local.set({ extUpdSkip: state.updSkip }); } catch (e) {}
    render();
  }

  function goUpgrade() {
    var u = (state.upd && (state.upd.site || state.upd.url)) || APP_INFO.repo + '/releases';
    bgSend('open-url', { url: u });
  }

  /* ---------- 下载队列 ---------- */

  function queueHtml() {
    var list = state.tasks || [];
    var live = list.filter(function (t) {
      return t.status === 'downloading' || t.status === 'probing' ||
        t.status === 'queued' || t.status === 'paused';
    });
    if (!live.length) {
      var recent = list.filter(function (t) {
        return (t.status === 'failed' || t.status === 'done') && t.url.indexOf('github.com/' + state.repo + '/') >= 0;
      }).pop();
      return recent ? '<div class="fl' + (recent.error ? ' bad' : '') + '">' +
        esc(recent.name) + ' · ' + esc(recent.error || recent.check || '已完成') + '</div>' : '';
    }
    var running = live.filter(function (t) { return t.status !== 'paused'; });
    var pausedN = live.length - running.length;
    var spd = running.reduce(function (s, t) { return s + (t.speed || 0); }, 0);
    var html = '<div class="qs"><div class="qhd">' +
      (running.length ? '正在下载 ' + running.length + ' 个' : '任务已暂停') +
      (pausedN ? ' · ' + pausedN + ' 个已暂停' : '') +
      (spd ? '<span class="spd">共 ' + fmtSpeed(spd) + '</span>' : '') + '</div>';
    var advice = congestionAdvice(live);
    if (advice) html += '<div class="fl bad">' + esc(advice) + '</div>';
    live.slice(0, 6).forEach(function (t) {
      var total = t.total || t.size || 0;
      var pct = total > 0 ? Math.min(100, Math.round(t.received / total * 100)) : 0;
      var meta;
      if (t.status === 'paused') meta = t.held ? pct + '% · 已保留分片' : (t.error || pct + '%');   // 「已暂停」由角标显示
      else if (t.status === 'probing') meta = '选线中…';
      else if (t.status === 'queued') meta = '排队中';
      else if (t.retryAt) meta = '等待重试 · ' + Math.max(0, Math.ceil((t.retryAt - Date.now()) / 1000)) + ' 秒';
      else if (t.stalled) meta = '暂时无数据';
      else if (t.verifying) meta = '校验 SHA-256…';
      else if (t.boosting) meta = '自动提速中…';
      else {
        meta = pct + '%';
        if (t.speed) meta += ' · ' + fmtSpeed(t.speed);
        var eta = (t.speed && total) ? fmtEta((total - t.received) / t.speed) : '';
        if (eta) meta += ' · 剩 ' + eta;
      }
      var flag = '';
      if (t.status === 'paused') flag = '<span class="qflag pause">已暂停</span>';
      else if (t.slow && t.status === 'downloading') flag = '<span class="qflag bad">速度慢</span>';
      else if (t.boosting) flag = '<span class="qflag ok">提速</span>';
      else if (!t.whole && t.segmented && t.status === 'downloading') flag = '<span class="qflag">多线程</span>';

      if (t.disk) flag += '<span class="qflag">磁盘分片</span>';
      var acts = '<span data-url="' + esc(t.url) + '">' + linkButtons() + '</span>';
      if (t.status === 'paused') {
        acts += '<button class="lk2 go2" data-rs="' + esc(t.id) + '">继续</button>';
      } else {
        acts += '<button class="lk2" data-pz="' + esc(t.id) + '">暂停</button>';
      }
      if (t.status === 'downloading' || t.status === 'queued' || t.status === 'paused') {
        acts += '<button class="lk2" data-sw="' + esc(t.id) + '">换线路</button>';
      }
      acts += '<button class="lk2" data-cx="' + esc(t.id) + '">取消</button>';

      html += '<div class="q' + (t.status === 'paused' ? ' pz' : '') + '">' +
        '<div class="qn"><span class="nmx">' + esc(t.name) + '</span>' +
        (t.route
          ? '<span class="rt2"' + (t.routeRotations ? ' title="已自动换线 ' + t.routeRotations + ' 次"' : '') + '>' +
            esc(t.route) + (t.routeRotations ? ' ↻' + t.routeRotations : '') + '</span>'
          : '') + flag + '</div>' +
        '<div class="qb"><div class="qbar' + (t.status === 'paused' ? ' pause' : '') +
        '"><i style="width:' + pct + '%"></i></div>' +
        '<span class="qmeta">' + esc(meta) + '</span></div>' +
        '<div class="qtact">' + acts + '</div>' +
        '</div>';
    });
    html += '</div>';
    return html;
  }

  function wireQueue(root) {
    wireSourceLinks(root);
    root.querySelectorAll('[data-pz]').forEach(function (b) {
      b.addEventListener('click', async function () {
        b.textContent = '暂停中…';
        var r = await bgSend('pause-task', { id: b.getAttribute('data-pz') });
        if (r && r.error) {
          b.textContent = '这条线路不支持暂停';
          setTimeout(function () { refreshQueue(); }, 1500);
        } else {
          refreshQueue();
        }
      });
    });
    root.querySelectorAll('[data-rs]').forEach(function (b) {
      b.addEventListener('click', async function () {
        b.textContent = '继续中…';
        await bgSend('resume-task', { id: b.getAttribute('data-rs') });
        refreshQueue();
      });
    });
    root.querySelectorAll('[data-sw]').forEach(function (b) {
      b.addEventListener('click', function () {
        b.textContent = '换线中…';
        bgSend('switch-route', { id: b.getAttribute('data-sw') });
      });
    });
    root.querySelectorAll('[data-cx]').forEach(function (b) {
      b.addEventListener('click', function () {
        bgSend('cancel-task', { id: b.getAttribute('data-cx') });
      });
    });
  }

  /* 队列区和列表角标都只改 DOM，不整块重画（面板滚动位置不会跳） */
  function refreshQueue() {
    var root = state.host && state.host.shadowRoot;
    if (!root) return;
    var q = root.getElementById('qwrap');
    if (q) {
      var next = queueHtml();
      if (q.innerHTML !== next) {
        q.innerHTML = next;
        wireQueue(root);
      }
    }
    root.querySelectorAll('.row').forEach(function (el) {
      var ss = stateOf(el.getAttribute('data-url'));
      el.classList.remove('st-new', 'st-ing', 'st-done', 'st-paused');
      el.classList.add('st-' + ss.kind);
      var bd = el.querySelector('.bd');
      if (bd) { bd.className = 'bd ' + ss.kind; bd.textContent = ss.text; }
    });
  }

  /* 引流浮层：下载开始时在页面左下角出现，8 秒后自己收回 */
  function showPromo(ms) {
    var root = state.host && state.host.shadowRoot;
    if (!root) return;
    var el = root.getElementById('ptoast');
    if (!el) return;
    state.promoUntil = Date.now() + (ms || 8000);
    el.classList.add('on');
    clearTimeout(state.promoTimer);
    state.promoTimer = setTimeout(function () {
      state.promoUntil = 0;
      var cur = state.host && state.host.shadowRoot;
      var node = cur && cur.getElementById('ptoast');
      if (node) node.classList.remove('on');
    }, ms || 8000);
  }

  function startPoll() {
    if (state.timer) return;
    state.timer = setInterval(async function () {
      var st = await bgSend('state', {});
      if (!st || !st.tasks) return;
      state.tasks = st.tasks;
      if (typeof st.histVer === 'number' && st.histVer !== state.histVer && state.assets.length) {
        state.histVer = st.histVer;
        await refreshHist();
      }
      refreshQueue();
    }, 1000);
  }

  function stopPoll() {
    if (state.timer) { clearInterval(state.timer); state.timer = null; }
  }

  /* 当前是不是跑在镜像域名上（github.com 原站为 false） */
  function onMirrorHost() {
    return !/(^|\.)github\.com$/i.test(location.host);
  }

  function render() {
    var onMirror = onMirrorHost();
    if (!state.host) return;
    var root = state.host.shadowRoot;
    var app = root.getElementById('app');
    if (!app) return;
    var d = detect();
    if (!d) { state.host.style.display = 'none'; return; }
    state.host.style.display = '';

    var picked = pickedAssets();
    var pickedSize = picked.reduce(function (s, a) { return s + (a.size || 0); }, 0);

    var body;
    if (state.loading) {
      body = '<div class="sk">正在读取这个版本的资源…</div>';
    } else if (state.error) {
      body = '<div class="msg"><b>' + esc(state.error) + '</b><br>可在扩展设置中查询 GitHub 直连额度。</div>';
    } else if (!state.assets.length) {
      body = '<div class="msg">这个版本没有可下载的资源</div>';
    } else {
      var rows = state.assets.filter(matchesFilter).map(function (a) {
        var on = !!state.picked[a.name];
        var ss = stateOf(a.url);
        return '<div class="row ' + (on ? 'sel ' : '') + 'st-' + ss.kind +
          '" data-name="' + esc(a.name) + '" data-url="' + esc(a.url) + '">' +
          '<div class="cb"></div>' +
          '<div class="nm">' + esc(a.name) + '</div>' +
          '<span class="bd">' + esc(ss.text) + '</span>' +
          linkButtons() + '<div class="sz">' + (a.size ? fmtSize(a.size) : '—') + '</div>' +
          '</div>';
      }).join('');
      body = '<div class="list">' + rows + '</div>';
    }

    var routeHtml = '';
    if (state.probe && state.probe.loading) {
      routeHtml = '<span class="pill wait">测速中…</span><span>正在挑最快的线路</span>';
    } else if (state.probe && state.probe.list) {
      var okList = state.probe.list.filter(function (r) { return r.ok; });
      var top = okList[0];
      if (top) {
        routeHtml = '<span class="pill" id="rtPill">' + esc(top.name) + ' ' + fmtSpeed(top.bps) + '</span>' +
          '<span>' + okList.length + ' 条可测速</span>';
      } else if (state.probe.blocked) {
        routeHtml = '<span class="pill wait" id="rtPill">测速受限</span><span>测不了镜像速度，下载会优先试镜像并自动换线</span>';
      } else {
        routeHtml = '<span class="pill bad" id="rtPill">线路都不通</span><span>稍后重新测速</span>';
      }
      routeHtml += '<span class="lk" id="reprobe">重新测速</span>' +
        '<span class="lk" id="rtToggle">' + (state.showRoutes ? '收起' : '全部线路') + '</span>';
    } else if (state.probe && state.probe.error) {
      routeHtml = '<span class="pill bad">测速失败</span><span>' + esc(state.probe.error) + '</span>';
    }

    var filters = [
      ['all', '全部'], ['win', 'Windows'], ['mac', 'macOS'], ['linux', 'Linux'], ['android', '安卓']
    ].map(function (f) {
      return '<div class="tg ' + (state.filter === f[0] ? 'on' : '') + '" data-filter="' + f[0] + '">' + f[1] + '</div>';
    }).join('');

    var allSize = state.assets.reduce(function (s, a) { return s + (a.size || 0); }, 0);
    // 「全部 N 个」按下后先变成「确认全下？」，6 秒内不点就恢复
    var askAll = !!(state.confirmAll && state.confirmAll.n === state.assets.length &&
      Date.now() < state.confirmAll.until);

    var html =
      '<div class="wrap">' +
      (state.open ? (
        '<div class="card">' +
          '<div class="hd">' +
            '<div class="t">Release 下载助手</div>' +
            (onMirror ? '<span class="mb">镜像</span>' : '') +
            '<div class="repo">' + esc(state.repo) + (state.tag ? ' · ' + esc(state.tag) : '') + '</div>' +
            '<button class="bz" id="bili" title="作者 B 站主页">' + BILI_ICON + '</button>' +
            '<button class="x" id="close">×</button>' +
          '</div>' +
          (updVisible() ? (
            '<div class="upd">' +
              '<span class="u1">发现新版本 v' + esc(state.upd.ver) + ' · 当前 v' + esc(state.upd.cur) + '</span>' +
              '<button class="ub" id="updGo">立即更新</button>' +
              '<button class="ux" id="updX" title="这次不提醒">×</button>' +
            '</div>'
          ) : '') +
          '<div class="bar">' + filters +
            '<span class="cnt">' + picked.length + '/' + state.assets.length + ' 已选</span>' +
            (state.assets.filter(matchesFilter).length
              ? '<span class="mini2" id="selToggle">' + (allPickedShown() ? '清空' : '全选') + '</span>'
              : '') +
          '</div>' +
          (state.flash ? '<div class="fl' + (state.flashBad ? ' bad' : '') + '">' + esc(state.flash) + '</div>' : '') +
          (state.notice ? '<div class="fl">' + esc(state.notice) + '</div>' : '') +
          '<div id="qwrap">' + queueHtml() + '</div>' +
          body +
          '<div class="ft">' +
            '<div class="rt">' + routeHtml + '</div>' +
            (state.showRoutes ? routeListHtml() : '') +
            '<div class="goRow">' +
              '<button class="go" id="go"' + (picked.length ? '' : ' disabled') + '>' +
                (picked.length
                  ? '下载 ' + picked.length + ' 个文件' + (pickedSize ? '（' + fmtSize(pickedSize) + '）' : '')
                  : '勾选要下载的文件') +
              '</button>' +
              (state.assets.length ? (
                '<button class="go2' + (askAll ? ' ask' : '') + '" id="goAll" title="' +
                  (askAll ? '再点一次就把全部文件加入队列' : '把当前版本的全部文件加入下载队列') + '">' +
                  (askAll
                    ? '<b>确认全下 ' + state.assets.length + ' 个？</b><span>会平摊带宽，慢</span>'
                    : '<b>全部 ' + state.assets.length + ' 个</b><span>' + (allSize ? fmtSize(allSize) : '一键下载') + '</span>') +
                '</button>'
              ) : '') +
            '</div>' +
            (onMirror ? '<div class="mir">经镜像 ' + esc(location.host) + ' 访问 · 下载走加速线路、不经过镜像 · <span class="lk" id="backGh">切回 GitHub 原站</span></div>' : '') +
            '<div class="tip">点文件名勾选 · 保存到「下载/仓库名/系统」，设置里可改平铺</div>' +
          '</div>' +
        '</div>'
      ) : (
        '<div class="fab" id="fab"' + (updVisible() ? ' title="发现新版本 ' + esc(state.upd.tag) + '，点开面板查看"' : '') + '>' +
          '<svg viewBox="0 0 24 24" fill="none" stroke="#FFF3DC" stroke-width="2.6" stroke-linecap="square">' +
            '<path d="M12 3v11"/><path d="M7.5 10.5 12 15l4.5-4.5"/><path d="M4 19h16"/>' +
          '</svg>' +
          (updVisible() ? '<span class="newv">更新</span>' : '') +
          '<span class="dot">' + (state.assets.length || '') + '</span>' +
        '</div>'
      )) +
      '<div class="ptoast' + (state.promoUntil > Date.now() ? ' on' : '') + '" id="ptoast">' +
        '<span class="pz">✦</span>' +
        '<span class="pt2">' + esc(PROMO.short) + '</span>' +
        '<button class="pz2" data-url="' + esc(PROMO.url) + '">领取积分</button>' +
      '</div>' +
      '</div>';

    // 只替换内容容器，<style> 留在原处不重建：
    // 原来每次都把 500 行 CSS 塞回 innerHTML，Chrome 要重新解析一遍。
    var listEl = root.querySelector('.list');
    var keepTop = listEl ? listEl.scrollTop : 0;
    app.innerHTML = html;
    wire(root);
    var nl = root.querySelector('.list');
    if (nl && keepTop) nl.scrollTop = keepTop;
  }

  /* 线路面板：点「全部线路」展开，把测速结果和线路池状态一次看全 */
  function routeListHtml() {
    var list = (state.probe && state.probe.list) || [];
    if (!list.length) {
      return '<div class="rlist"><div class="rline"><span>还没测速，点「重新测速」看看每条线路的实测速度</span></div></div>';
    }
    var head = '<div class="rline rhead"><span>线路</span><span>实测</span></div>';
    var rows = list.slice(0, 20).map(function (r) {
      var sp = r.ok ? fmtSpeed(r.bps) : (r.err === 'cors' ? '测速受限' : (r.err === 'dead' ? '连不上' : (r.err === 'timeout' ? '超时' : '不通')));
      var key = prefKey(r.prefix);
      var pref = (state.settings && state.settings.preferRoute) === key;
      return '<div class="rline ' + (r.ok ? 'ok' : 'bad') + (pref ? ' pref' : '') +
        '" data-prefix="' + esc(key) + '" title="点一下固定使用这条线路">' +
        '<span class="rn">' + (pref ? '★ ' : '') + esc(r.name) + '</span>' +
        '<span class="rs">' + esc(sp) + '</span></div>';
    }).join('');
    return '<div class="rlist">' + head + rows +
      '<div class="rfoot"><span>点某条线路可固定使用；再次点击取消</span>' +
      '<span class="lk" id="rtRefresh">更新线路池</span></div></div>';
  }

  /* 勾选后只改这一行的类名和底部按钮，不整块重绘：列表滚动位置不会跳，也没有闪烁 */
  function paintPicked(root) {
    var picked = pickedAssets();
    var size = picked.reduce(function (s, a) { return s + (a.size || 0); }, 0);
    var cnt = root.querySelector('.cnt');
    if (cnt) cnt.textContent = picked.length + '/' + state.assets.length + ' 已选';
    var go = root.getElementById('go');
    if (go) {
      go.disabled = !picked.length;
      go.textContent = picked.length
        ? '下载 ' + picked.length + ' 个文件' + (size ? '（' + fmtSize(size) + '）' : '')
        : '勾选要下载的文件';
    }
    var tg = root.getElementById('selToggle');
    if (tg) tg.textContent = allPickedShown() ? '清空' : '全选';
  }

  function wire(root) {
    wireQueue(root);
    var fab = root.getElementById('fab');
    if (fab) fab.addEventListener('click', function () {
      state.open = true;
      render();
      startPoll();
      if (!state.assets.length && !state.loading) loadAssets(); else if (!state.probe) probeBest();
    });

    var bili = root.getElementById('bili');
    if (bili) bili.addEventListener('click', function () {
      bgSend('open-url', { url: AUTHOR.bili });
    });

    var close = root.getElementById('close');
    if (close) close.addEventListener('click', function () { state.open = false; stopPoll(); render(); });

    // 镜像页上「切回原站」：先关掉加速规则，否则会被重新导回镜像
    var backGh = root.getElementById('backGh');
    if (backGh) backGh.addEventListener('click', function () {
      var target = originalUrlOf(location.href);
      bgSend('boost-set', { on: false }).then(function () { location.href = target; });
    });

    root.querySelectorAll('[data-filter]').forEach(function (el) {
      el.addEventListener('click', function () {
        state.filter = el.getAttribute('data-filter');
        render();
      });
    });

    root.querySelectorAll('.row').forEach(function (el) {
      el.addEventListener('click', function () {
        var name = el.getAttribute('data-name');
        state.picked[name] = !state.picked[name];
        el.classList.toggle('sel', !!state.picked[name]);
        paintPicked(root);
      });
    });

    var reprobe = root.getElementById('reprobe');
    if (reprobe) reprobe.addEventListener('click', function () { probeBest(); });

    var rtToggle = root.getElementById('rtToggle');
    if (rtToggle) rtToggle.addEventListener('click', function () {
      state.showRoutes = !state.showRoutes;
      render();
    });

    // 点某条线路 = 固定使用它；再点一下取消
    root.querySelectorAll('.rline[data-prefix]').forEach(function (el) {
      el.addEventListener('click', async function () {
        var prefix = el.getAttribute('data-prefix') || '';
        var cur = (state.settings && state.settings.preferRoute) || '';
        var next = cur === prefix ? '' : prefix;
        state.settings = await saveSettings({ preferRoute: next });
        render();
      });
    });

    var rtRefresh = root.getElementById('rtRefresh');
    if (rtRefresh) rtRefresh.addEventListener('click', async function () {
      rtRefresh.textContent = '更新中…';
      await bgSend('refresh-pool');
      await probeBest();
    });

    // 引流按钮：内容脚本够不着 tabs API，交后台开新标签
    root.querySelectorAll('.pz2[data-url]').forEach(function (el) {
      el.addEventListener('click', function () {
        bgSend('open-url', { url: el.getAttribute('data-url') });
      });
    });

    // 升级横幅
    var updGo = root.getElementById('updGo');
    if (updGo) updGo.addEventListener('click', goUpgrade);
    var updX = root.getElementById('updX');
    if (updX) updX.addEventListener('click', dismissUpdate);

    // 全选 / 清空：同一个按钮来回切，只作用于当前筛选下能看到的文件，跟眼睛看到的一致
    var selToggle = root.getElementById('selToggle');
    if (selToggle) selToggle.addEventListener('click', function () {
      var shown = state.assets.filter(matchesFilter);
      if (allPickedShown()) {
        shown.forEach(function (a) { delete state.picked[a.name]; });
      } else {
        shown.forEach(function (a) { state.picked[a.name] = true; });
      }
      render();
    });

    var go = root.getElementById('go');
    if (go) go.addEventListener('click', function () {
      var list = pickedAssets();
      if (!list.length) return;
      enqueueList(list, go);
    });

    // 一键全部：先问一句再下。
    // 一次排几十个文件会把线路带宽摊薄，每个都慢，还容易失败重试；
    // 很多用户只是「以为全下更快」，所以不给它一键直通。
    var goAll = root.getElementById('goAll');
    if (goAll) goAll.addEventListener('click', function () {
      var list = state.assets.slice();
      if (!list.length) return;
      var now = Date.now();
      var armed = !!(state.confirmAll && state.confirmAll.n === list.length &&
        now < state.confirmAll.until);
      if (!armed) {
        state.confirmAll = { n: list.length, until: now + 6000 };
        render();
        if (state.confirmT) clearTimeout(state.confirmT);
        state.confirmT = setTimeout(function () {
          state.confirmAll = null;
          render();
        }, 6000);
        return;
      }
      state.confirmAll = null;
      if (state.confirmT) clearTimeout(state.confirmT);
      list.forEach(function (a) { state.picked[a.name] = true; });
      enqueueList(list, goAll);
    });
  }

  /* 交给后台入队：勾选的、一键全部的、点单个文件的都走这里 */
  async function enqueueList(list, btn) {
    if (!list.length) return;
    if (btn) { btn.disabled = true; btn.textContent = '加入中…'; }
    var settings = await getSettings();
    var items = list.map(function (a) {
      return {
        url: a.url,
        asset: a.name,
        size: a.approximate ? 0 : a.size, digest: a.digest,
        fromPage: !!a.approximate, intro: a.approximate ? pageIntro() : '',
        owner: state.owner,
        repo: state.repo.split('/')[1],
        tag: state.tag,
        path: buildPath({ owner: state.owner, repo: state.repo.split('/')[1], tag: state.tag, asset: a.name }, settings)
      };
    });
    var res = await bgSend('enqueue', { items: items });
    if (res && res.error) {
      if (btn) { btn.disabled = false; btn.textContent = '加入失败，再试一次'; }
      flash('加入下载失败：' + res.error, true);
      return;
    }
    showPromo();
    // 面板不关：下载进度就显示在上面的队列里
    startPoll();
    var st0 = await bgSend('state', {});
    if (st0 && st0.tasks) state.tasks = st0.tasks;
    var extra = res && res.blocked ? '，' + res.blocked + ' 个已在队列' : '';
    flash('已交给加速线路下载 ' + ((res && res.added) || 0) + ' 个文件' + extra);
    setTimeout(function () { render(); startPoll(); }, 400);
  }

  var mountedPath = '';
  function mount() {
    if (mountedPath !== ghPath()) {
      mountedPath = ghPath();
      state.assets = [];
      state.repo = state.tag = state.error = state.notice = '';
      state.loading = state.open = false;
      state.probe = null;
      state.picked = {};
      state.confirmAll = null;
    }
    if (!detect()) {
      if (state.host) state.host.style.display = 'none';
      return;
    }
    if (state.host && document.documentElement.contains(state.host)) {
      render();
      return;
    }
    // 升级扩展时旧脚本已失效，页面中可能还留着无法点击的旧面板。
    var old = document.getElementById('ghdl-host');
    if (old && old.shadowRoot && old.shadowRoot.getElementById('app')) old.remove();
    state.host = document.createElement('div');
    state.host.id = 'ghdl-host';
    var sh = state.host.attachShadow({ mode: 'open' });
    // CSS 只解析一次，后续 render 只换 #app 里的内容
    sh.innerHTML = '<style>' + CSS + '</style><div id="app"></div>';
    document.documentElement.appendChild(state.host);
    state.assets = [];
    state.notice = '';
    state.probe = null;
    render();
    ensureUpdate();
  }

  /* 面板里的一行提示，几秒后自己消失 */
  function flash(text, bad) {
    state.flash = text || '';
    state.flashBad = !!bad;
    if (state.host) render();
    setTimeout(function () {
      state.flash = '';
      state.flashBad = false;
      if (state.host) render();
    }, 7000);
  }

  /* 「点了某个文件就下这一个」：镜像页上点资源链接、右键菜单、后台兜底都走这里。
   * 关键一步是把地址归一化回 github.com —— 线路池是拿 github.com 地址拼前缀的，
   * 拿镜像地址进去会拼成「镜像套镜像」，那正是慢的来源。
   * 不在页面上的文件也能下，所以不依赖 assets 列表先加载完。 */
  async function autoDownload(href) {
    var url = ghCanonical(href);
    var p = parseAssetUrl(url);
    if (!p) {
      if (!state.assets.length && !state.loading) loadAssets();
      return false;
    }
    state.open = true;
    render();
    startPoll();
    var settings = await getSettings();
    var group = pageAssets(document, p.owner + '/' + p.repo, p.tag)[0];
    var asset = group && group.assets.find(function (a) { return a.name === p.asset; });
    var res = await bgSend('enqueue', {
      items: [{
        fromPage: !!asset, digest: asset && asset.digest, intro: asset ? pageIntro() : '',
        url: url,
        asset: p.asset,
        owner: p.owner,
        repo: p.repo,
        tag: p.tag,
        path: buildPath({ owner: p.owner, repo: p.repo, tag: p.tag, asset: p.asset }, settings)
      }]
    });
    var st = await bgSend('state', {});
    if (st && st.tasks) state.tasks = st.tasks;
    if (res && res.error) {
      flash('加入下载失败：' + res.error, true);
      return false;
    }
    if (res && res.blocked) flash('「' + p.asset + '」已经在下载队列里了');
    else if (res && res.added) flash('已交给加速线路下载：' + p.asset + '（不经过镜像，可断点续传）');
    else flash('「' + p.asset + '」没能加入队列，换个镜像或稍后再试', true);
    render();
    return !!(res && res.added);
  }

  try {
    EXT.runtime.onMessage.addListener(function (msg, sender, respond) {
      if (msg && msg.type === 'panel-ready') {
        if (!state.host || !state.host.isConnected || mountedPath !== ghPath()) mount();
        respond(true);
        return false;
      }
      if (msg && msg.type === 'page-releases') {
        if (!state.host || !state.host.isConnected || mountedPath !== ghPath()) mount();
        readPage(msg.repo).then(respond, function () { respond(null); });
        return true;
      }
      if (msg && msg.type === 'open-panel') {
        state.open = true;
        render();
        startPoll();
        ensureUpdate();
        if (msg.auto) { autoDownload(msg.auto); return; }   // 后台兜底拦下来的下载
        if (!state.assets.length) loadAssets();
      }
    });
  } catch (e) {}

  /* github.com 原生页面上点 Release 文件名，也交给加速通道（多线程 + 故障换线）。
   * 以前只有镜像页会被接管，原生页面是浏览器单连接直下，大文件就会明显更慢。
   * 镜像页里 mirror.js 也挂了同样的监听，靠 defaultPrevented 保证不会重复处理。 */
  function takeNativeDownload(e) {
    if (takeoverPaused()) return;
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    if (e.defaultPrevented) return;
    var a = e.target && e.target.closest && e.target.closest('a[href*="/releases/download/"]');
    if (!a || !a.href) return;
    var gh = ghCanonical(a.href);
    if (!parseAssetUrl(gh)) return;
    e.preventDefault();
    e.stopPropagation();
    state.open = true;
    if (!state.host || !state.host.parentNode) { try { mount(); } catch (err) {} }
    render();
    startPoll();
    autoDownload(a.href);
  }
  document.addEventListener('click', function (e) { takeNativeDownload(e); }, true);
  document.addEventListener('auxclick', function (e) { takeNativeDownload(e); }, true);

  /* 镜像页上点了 Release 资源链接：mirror.js 拦下来后走这里。
   * 不再只是「打开面板」——直接把点到的那个文件交给加速通道下载，一步到位。 */
  window.addEventListener('ghdl-open-panel', function (ev) {
    if (takeoverPaused()) return;
    var d = (ev && ev.detail) || {};
    window.__ghdlAck = 1;              // 告诉 mirror.js 我们接住了，可以拦掉默认跳转
    state.open = true;
    if (!state.host || !state.host.parentNode) { try { mount(); } catch (e) {} }
    render();
    startPoll();
    if (d.href) { autoDownload(d.href); return; }
    if (!state.assets.length && !state.loading) loadAssets();
    else if (!state.probe) probeBest();
  });

  ['turbo:load', 'pjax:end'].forEach(function (ev) {
    document.addEventListener(ev, function () { setTimeout(mount, 300); });
  });

  var lastPath = location.pathname;
  setInterval(function () {
    if (location.pathname !== lastPath || (state.host && !state.host.isConnected)) {
      lastPath = location.pathname;
      mount();
    }
  }, 1000);

  mount();
})();
