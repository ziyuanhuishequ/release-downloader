#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
//! GitHub Release 下载整理工具 v1.2
//! 原生窗口界面（egui），单文件可执行，无需任何运行时。
//! 支持自动线路测速：直连 / 多个加速镜像择优。

use std::io::Read;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
mod integrity;
mod accelerate;
use serde_json::Value;

const APP_NAME: &str = "GitHub Release 下载整理工具";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// 检测更新要查的仓库
const REPO_SLUG: &str = "ziyuanhuishequ/release-downloader";
/// 顶栏 GitHub 小图标：64x64 原始 RGBA，和 app 图标一样走 NEAREST 采样
const GH_ICON_RGBA: &[u8] = include_bytes!("../assets/gh.rgba");
const USER_AGENT: &str = concat!("ReleaseOrganizer/", env!("CARGO_PKG_VERSION"));

/// 断点续传的清单文件后缀：和目标文件放在同一个目录，记下原始下载地址与大小
const META_EXT: &str = ".part.meta";

/// 下载开始时弹出的小卡片里用到的两个地址
const PROMO_URL: &str = "https://loomy.cgref.cn/qinxi";
const MORE_URL: &str = "https://sucaizy.com";
/// 作者 B 站主页：顶栏那个小电视图标点开就是它
const AUTHOR_BILI: &str = "https://space.bilibili.com/175870152";

/// 三处悬停说明的文案（标题, 正文）
const TIP_LATEST: (&str, &str) = (
    "只取最新版本",
    "每个仓库只保留「最新那一个 Release」里的文件，忽略历史版本。\n\n✓ 勾选：列表只出现最新版（推荐，下载安装包通常只用最新）\n· 取消：历史版本也一起列出，方便回退到旧版\n\n和「包含 Pre-release」一起生效。",
);

const TIP_PRE: (&str, &str) = (
    "Pre-release 是什么",
    "Pre-release 是作者主动标记的「预发布版」，属于测试性质，常见后缀有 beta / rc / alpha / nightly / dev。\n\n✓ 勾选：测试版也一起列出来。功能最新，但可能崩溃、可能有破坏性改动\n· 取消：只保留正式稳定版。日常使用建议取消勾选\n\n怎么认：版本号里带 -beta.3、-rc1 这类后缀的，基本都是 Pre-release。\n作者在 GitHub 发布页勾了「Set as a pre-release」，它就会出现在这里。",
);

const TIP_TOKEN: (&str, &str) = (
    "Token 怎么获取",
    "Token 是 GitHub 的个人访问令牌。不填也能用，只是每小时只有 60 次请求；仓库填得多、反复扫描时会报 403 被限流。\n\n1 打开 github.com，点右上角头像 → Settings\n2 左侧菜单拉到最底 → Developer settings\n3 Personal access tokens → Tokens (classic)\n4 点 Generate new token (classic)\n5 勾选 public_repo（要读私有仓库再加 repo）\n6 复制 ghp_ 开头的字符串，粘贴到左边框\n\n令牌只完整显示一次，记得先存好；填了 Token 额度从 60 次/小时提到 5000 次/小时。怀疑泄露可在同一页面点 Revoke 作废重发。",
);

const ERR_RED: egui::Color32 = egui::Color32::from_rgb(198, 48, 32);
/// 加速线路候选：前缀为空表示直连。
///
/// 镜像站经常整站挂掉或开始限流（返回 504/502/403），所以这里放了一批备胎：
/// 测速阶段只有真正拉到数据的才会排到前面，挂掉的自动沉底，不影响正常下载。
/// 想再加线路不用改代码——exe 同目录放一个 routes.txt 就行（见 load_custom_routes）。
const ROUTE_LIST: &[(&str, &str)] = &[
    ("直连", ""),
    ("gh-proxy.com", "https://gh-proxy.com/"),
    ("ghproxy.net", "https://ghproxy.net/"),
    ("ghfast.top", "https://ghfast.top/"),
    ("gh-proxy.org", "https://gh-proxy.org/"),
    ("moeyy", "https://github.moeyy.xyz/"),
    ("ghproxy.cc", "https://ghproxy.cc/"),
    ("gh.llkk.cc", "https://gh.llkk.cc/"),
    ("gitmirror", "https://hub.gitmirror.com/"),
    ("cors.isteed", "https://cors.isteed.cc/"),
    ("gh-proxy.net", "https://gh-proxy.net/"),
    ("ghproxy.cfd", "https://ghproxy.cfd/"),
    ("ghproxy.homeboyc", "https://ghproxy.homeboyc.cn/"),
    ("gh.xxooo.cf", "https://gh.xxooo.cf/"),
    ("gitproxy.click", "https://gitproxy.click/"),
    ("ghp.ci", "https://ghp.ci/"),
    ("ghfile.geek", "https://ghfile.geekbang.fun/"),
    ("gh.api.99988866", "https://gh.api.99988866.xyz/"),
    ("gh.ddlc.top", "https://gh.ddlc.top/"),
    ("ghproxy.markxu", "https://ghproxy.markxu.icu/"),
];

/// 生效线路 = 线路池（远程 routes.json，拉不到用内置）+ 用户自定义 routes.txt
fn all_routes() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = {
        let p = pool();
        if p.routes.is_empty() {
            ROUTE_LIST
                .iter()
                .map(|(n, x)| (n.to_string(), x.to_string()))
                .collect()
        } else {
            p.routes.clone()
        }
    };
    for (n, p) in load_custom_routes() {
        if !v.iter().any(|(_, x)| x == &p) {
            v.push((n, p));
        }
    }
    v
}

/// 读 exe 同目录的 routes.txt，一行一条：
///     名称|https://你的加速前缀/
/// 或者只写前缀。镜像换域名/失效时，用户可以自己补，不用等软件更新。
fn load_custom_routes() -> Vec<(String, String)> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join("routes.txt")) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("//") {
            continue;
        }
        let (name, prefix) = match t.split_once('|') {
            Some((n, p)) => (n.trim().to_string(), p.trim().to_string()),
            None => (t.to_string(), t.to_string()),
        };
        if !prefix.starts_with("http://") && !prefix.starts_with("https://") {
            continue;
        }
        let mut prefix = prefix;
        if !prefix.ends_with('/') {
            prefix.push('/');
        }
        if name.is_empty() {
            continue;
        }
        out.push((name, prefix));
    }
    out
}

// ---------------------------------------------------------------- 线路池（动态更新）
//
// 线路池放在仓库的 routes.json 里：加线、下线失效镜像都改那个文件，客户端 12 小时内
// 自动拉一次，界面上也能手动「更新线路池」。拉不到就用内置表，下载不会因此不可用。

const POOL_URL: &str = "https://raw.githubusercontent.com/ziyuanhuishequ/release-downloader/main/routes.json";
/// 线路池/健康度的缓存，都放在 exe 同目录
const POOL_FILE: &str = "routes.pool.json";
const STATS_FILE: &str = "routes.stats.json";
const POOL_TTL_SECS: u64 = 12 * 3600;

/// 拉线路池时可用的通道：直连优先，不通就借已有的镜像去取 raw 文件
const POOL_TRY: &[&str] = &[
    "",
    "https://gh-proxy.com/",
    "https://ghfast.top/",
    "https://ghproxy.net/",
    "https://gh.llkk.cc/",
];

#[derive(Clone, Default)]
struct PoolInfo {
    ver: u32,
    updated: String,
    fetched: u64,
    source: String, // builtin / cache / remote / mirror
    routes: Vec<(String, String)>,
}

static POOL: std::sync::OnceLock<Mutex<PoolInfo>> = std::sync::OnceLock::new();

fn pool() -> std::sync::MutexGuard<'static, PoolInfo> {
    POOL.get_or_init(|| Mutex::new(PoolInfo::default())).lock().unwrap()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(|p| p.to_path_buf())
}

/// 缓存/统计数据的存放目录。
///
/// 刻意**不放在 exe 同目录**：用户把 exe 放桌面或下载文件夹时，旁边冒出
/// `routes.pool.json`、`routes.stats.json` 会让人以为中招了。这里统一收进系统的
/// 用户数据目录（Windows 是 `%LOCALAPPDATA%\GitHubReleaseDownloader`，
/// 其它平台是 `$XDG_CACHE_HOME/github-release-downloader`），
/// 用户平时看不到，卸载时删掉这个目录即可。
fn state_dir() -> Option<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("GitHubReleaseDownloader"))
    } else if cfg!(target_os = "macos") {
        // macOS 惯例：~/Library/Caches/<App>
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|p| p.join("Library").join("Caches").join("GitHubReleaseDownloader"))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .map(|p| p.join("github-release-downloader"))
    };
    // 极端情况下（环境变量缺失）退到临时目录，总之不落回 exe 同目录
    let dir = base.unwrap_or_else(|| std::env::temp_dir().join("GitHubReleaseDownloader"));
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 老版本把缓存写在 exe 同目录。升级后把它们挪进用户数据目录，
/// 并把 exe 旁边那份清掉，用户那边就再也看不到这些文件了。
fn migrate_legacy_cache() {
    let (Some(new_dir), Some(old_dir)) = (state_dir(), exe_dir()) else { return };
    if old_dir == new_dir {
        return;
    }
    for name in [POOL_FILE, STATS_FILE] {
        let old = old_dir.join(name);
        if !old.is_file() {
            continue;
        }
        let new = new_dir.join(name);
        if new.exists() {
            let _ = std::fs::remove_file(&old);
            continue;
        }
        if std::fs::rename(&old, &new).is_ok() {
            continue;
        }
        // 跨盘符 rename 会失败：退化成本地读出来再写过去
        if let Ok(body) = std::fs::read(&old) {
            if std::fs::write(&new, body).is_ok() {
                let _ = std::fs::remove_file(&old);
            }
        }
    }
}

fn src_cn(s: &str) -> &'static str {
    match s {
        "remote" => "直连拉取",
        "mirror" => "镜像拉取",
        "cache" => "本地缓存",
        "builtin" | "" => "内置表",
        _ => "未知来源",
    }
}

/// 解析 routes.json：prefix 必须以 / 结尾，空串表示直连
fn parse_pool(v: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(arr) = v.get("routes").and_then(|r| r.as_array()) else {
        return out;
    };
    for item in arr {
        let prefix = item.get("prefix").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if !prefix.is_empty()
            && !(prefix.starts_with("http://") || prefix.starts_with("https://"))
        {
            continue;
        }
        if !prefix.is_empty() && !prefix.ends_with('/') {
            continue;
        }
        let name = item
            .get("name")
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if prefix.is_empty() {
                    "直连".to_string()
                } else {
                    prefix.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string()
                }
            });
        if out.iter().any(|(_, p): &(String, String)| p == &prefix) {
            continue;
        }
        out.push((name, prefix));
    }
    out
}

fn load_pool_cache() -> Option<PoolInfo> {
    let dir = state_dir()?;
    let text = std::fs::read_to_string(dir.join(POOL_FILE)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let routes = parse_pool(&v);
    if routes.is_empty() {
        return None;
    }
    Some(PoolInfo {
        ver: v.get("version").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        updated: v.get("updated").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        fetched: v.get("fetched").and_then(|x| x.as_u64()).unwrap_or(0),
        source: "cache".into(),
        routes,
    })
}

fn write_pool_cache(info: &PoolInfo) {
    let Some(dir) = state_dir() else { return };
    let routes: Vec<Value> = info
        .routes
        .iter()
        .map(|(n, p)| serde_json::json!({ "name": n, "prefix": p }))
        .collect();
    let body = serde_json::json!({
        "version": info.ver,
        "updated": info.updated,
        "fetched": info.fetched,
        "routes": routes,
    });
    let _ = std::fs::write(
        dir.join(POOL_FILE),
        serde_json::to_string_pretty(&body).unwrap_or_default(),
    );
}

/// 拉一次线路池。force=false 且缓存还新鲜时直接用缓存，不发请求。
fn refresh_pool(force: bool) -> PoolInfo {
    let cached = load_pool_cache();
    if !force {
        if let Some(c) = &cached {
            if now_secs().saturating_sub(c.fetched) < POOL_TTL_SECS {
                let mut p = pool();
                *p = c.clone();
                p.source = "cache".into();
                return p.clone();
            }
        }
    }
    for pre in POOL_TRY {
        let url = format!("{}{}", pre, POOL_URL);
        let ag = agent(9);
        let Ok(resp) = ag.get(&url).call() else { continue };
        let Ok(v) = resp.into_json::<Value>() else { continue };
        let routes = parse_pool(&v);
        if routes.is_empty() {
            continue;
        }
        let info = PoolInfo {
            ver: v.get("version").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
            updated: v.get("updated").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            fetched: now_secs(),
            source: if pre.is_empty() { "remote".into() } else { "mirror".into() },
            routes,
        };
        write_pool_cache(&info);
        *pool() = info.clone();
        return info;
    }
    // 拉不到：退到上次缓存，再不行就用内置表
    if let Some(mut c) = cached {
        c.source = "cache".into();
        *pool() = c.clone();
        return c;
    }
    let p = pool();
    PoolInfo {
        ver: p.ver,
        updated: p.updated.clone(),
        fetched: p.fetched,
        source: "builtin".into(),
        routes: p.routes.clone(),
    }
}

// ---------------------------------------------------------------- 线路健康度
//
// 跨天、跨文件累计：某条线路下过 1.5MB/s 就一直是「好线路」，连挂两次先冷却。
// 没有本次测速数据时（比如刚启动就点下载），按这份历史排序挑线。

#[derive(Clone, Default)]
struct RouteStat {
    first_ms: u64,
    ok: u32,
    fail: u32,
    sum: f64,
    last: u64,
    streak: u32,
}

static STATS: std::sync::OnceLock<Mutex<std::collections::HashMap<String, RouteStat>>> =
    std::sync::OnceLock::new();

fn stats() -> std::sync::MutexGuard<'static, std::collections::HashMap<String, RouteStat>> {
    STATS
        .get_or_init(|| Mutex::new(load_stats()))
        .lock()
        .unwrap()
}

fn load_stats() -> std::collections::HashMap<String, RouteStat> {
    let mut out = std::collections::HashMap::new();
    let Some(dir) = state_dir() else { return out };
    let Ok(text) = std::fs::read_to_string(dir.join(STATS_FILE)) else {
        return out;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return out };
    if let Some(obj) = v.as_object() {
        for (k, s) in obj {
            out.insert(
                k.clone(),
                RouteStat {
                    first_ms: s["first_ms"].as_u64().unwrap_or(0),
                    ok: s.get("ok").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                    fail: s.get("fail").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                    sum: s.get("sum").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    last: s.get("last").and_then(|x| x.as_u64()).unwrap_or(0),
                    streak: s.get("streak").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
                },
            );
        }
    }
    out
}

fn save_stats(map: &std::collections::HashMap<String, RouteStat>) {
    let Some(dir) = state_dir() else { return };
    let mut obj = serde_json::Map::new();
    for (k, s) in map {
        obj.insert(
            k.clone(),
            serde_json::json!({ "first_ms":s.first_ms, "ok": s.ok, "fail": s.fail, "sum": s.sum, "last": s.last, "streak": s.streak }),
        );
    }
    let _ = std::fs::write(
        dir.join(STATS_FILE),
        serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default(),
    );
}

/// 记一次线路表现：成功记速度，失败记次数；连挂两次进入冷却（指数退避，最多 30 分钟）
fn note_route(prefix: &str, ok: bool, bps: f64) {
    let mut m = stats();
    let e = m.entry(prefix.to_string()).or_default();
    if ok {
        e.ok += 1;
        e.sum += bps.max(0.0);
        e.streak = 0;
    } else {
        e.fail += 1;
        e.streak += 1;
    }
    e.last = now_secs();
    save_stats(&m);
}

/// 速度 × 成功率；没有历史数据返回 -1（排在有数据的后面）
fn route_score(prefix: &str) -> f64 {
    let m = stats();
    let Some(s) = m.get(prefix) else { return -1.0 };
    let uses = s.ok + s.fail;
    if uses == 0 {
        return -1.0;
    }
    let speed = if s.ok > 0 { s.sum / s.ok as f64 } else { 0.0 };
    let rate = s.ok as f64 / uses as f64;
    speed * (0.25 + 0.75 * rate)
}

fn route_cooling(prefix: &str) -> bool {
    let m = stats();
    let Some(s) = m.get(prefix) else { return false };
    if s.streak < 2 {
        return false;
    }
    let backoff = 300u64 * 2u64.pow(s.streak.min(6) - 2);
    now_secs().saturating_sub(s.last) < backoff.min(1800)
}

// ---------------------------------------------------------------- 数据

#[derive(Clone)]
#[allow(dead_code)] // tag / arch 暂时只在扫描阶段用到，留着方便以后做版本区分
struct Row {
    digest: String,
    verify: bool,
    intro: String,
    repo: String,
    tag: String,
    asset: String,
    folder: String,
    arch: String,
    size: u64,
    url: String,
    target: String,
    selected: bool,
    /// 磁盘上已经下好的字节数（>0 说明这个文件有断点，可以直接续传）
    resume: u64,
    /// 这是该仓库第几个 Release（0 = 最新），版本下拉按这个排序
    rank: usize,
}

#[derive(Clone, Default)]
struct Route {
    name: String,
    prefix: String,
    speed: f64,
    ok: bool,
}

#[derive(Clone, Default)]
#[allow(dead_code)] // asset / folder / target 供调试打印用，界面只读进度字段
struct FileProg {
    asset: String,
    folder: String,
    target: String,
    status: String,
    received: u64,
    total: u64,
    speed: f64,
    error: String,
    /// 下载过程中的临时提示（比如「连接被限速，正在换线路重连」）
    note: String,
}

enum Msg {
    Scan(Vec<Row>, Vec<String>),
    Routes(Vec<Route>),
    /// 线路池更新完成：(条数, 来源, 版本, 更新时间, 错误)
    Pool(Result<(usize, String, u32, String), String>),
}

// ---------------------------------------------------------------- 分类与命名

const WIN_EXTS: &[&str] = &[".exe", ".msi", ".msix", ".appx", ".msixbundle"];
const MAC_EXTS: &[&str] = &[".dmg", ".pkg", ".mpkg"];
// 安卓安装包：apk 最常见，aab 是上架 Play 用的，apks/xapk 是分包
const ANDROID_EXTS: &[&str] = &[".apk", ".aab", ".apks", ".xapk"];
// Linux 安装包：deb/rpm 是发行版包，AppImage 免安装，snap/flatpak 是沙箱包
const LINUX_EXTS: &[&str] = &[".deb", ".rpm", ".appimage", ".snap", ".flatpak"];
const AMBIG_EXTS: &[&str] = &[
    ".zip", ".7z", ".tar", ".gz", ".tgz", ".xz", ".bz2", ".zst", ".tar.gz", ".tar.xz",
    ".tar.bz2", ".tar.zst", "",
];
const WIN_KEYS: &[&str] = &[
    // win7 / win10 这类带系统版本号的写法很常见，光有 "win-" 认不出来
    "windows", "win32", "win64", "win7", "win8", "win10", "win11", "win-", "_win", "-win",
    "setup.exe", "installer.exe",
];
const MAC_KEYS: &[&str] = &[
    "macos", "mac-os", "mac_os", "darwin", "osx", "apple", "universal", "mac.", "mac-", "-mac",
    "_mac",
];
const LINUX_KEYS: &[&str] = &[
    "linux", "ubuntu", "debian", "fedora", "appimage", "musl", "gnu-", "glibc",
];
const ANDROID_KEYS: &[&str] = &["android"];

fn detect_arch(name: &str) -> String {
    let low = name.to_lowercase();
    if low.contains("arm64") || low.contains("aarch64") || low.contains("apple-silicon") {
        return "arm64".into();
    }
    if low.contains("x86_64")
        || low.contains("x86-64")
        || low.contains("amd64")
        || low.contains("x64")
        || low.contains("64bit")
        || low.contains("win64")
    {
        return "x64".into();
    }
    if low.contains("i386")
        || low.contains("i686")
        || low.contains("win32")
        || low.contains("x86")
        || low.contains("32bit")
        || low.contains("386")
    {
        return "x86".into();
    }
    "unknown".into()
}

fn ext_of(name: &str) -> String {
    let low = name.to_lowercase();
    for multi in [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"] {
        if low.ends_with(multi) {
            return multi.to_string();
        }
    }
    match low.rfind('.') {
        Some(i) => low[i..].to_string(),
        None => String::new(),
    }
}

fn is_ambiguous_ext(ext: &str) -> bool {
    AMBIG_EXTS.contains(&ext) || ext.starts_with(".tar")
}

fn classify(name: &str) -> (String, String, String) {
    let low = name.to_lowercase();
    let ext = ext_of(name);
    let arch = detect_arch(name);

    // 安卓先判：.apk/.aab 不可能是别的平台，晚判会被当成「其他」
    if ANDROID_EXTS.contains(&ext.as_str()) || ANDROID_KEYS.iter().any(|k| low.contains(k)) {
        return ("android".into(), "Android".into(), arch);
    }
    if WIN_EXTS.contains(&ext.as_str()) {
        return ("windows".into(), "Windows".into(), arch);
    }
    if MAC_EXTS.contains(&ext.as_str()) {
        return ("macos".into(), "macOS".into(), arch);
    }
    if LINUX_EXTS.contains(&ext.as_str()) {
        return ("linux".into(), "Linux".into(), arch);
    }
    let has_win = WIN_KEYS.iter().any(|k| low.contains(k));
    let has_mac = MAC_KEYS.iter().any(|k| low.contains(k));
    let has_linux = LINUX_KEYS.iter().any(|k| low.contains(k));

    if is_ambiguous_ext(&ext) {
        if has_linux && !has_win && !has_mac {
            return ("linux".into(), "Linux".into(), arch);
        }
        if has_mac && !has_win && !has_linux {
            return ("macos".into(), "macOS".into(), arch);
        }
        if has_win && !has_mac && !has_linux {
            return ("windows".into(), "Windows".into(), arch);
        }
        if has_win && has_mac {
            return ("windows".into(), "Windows".into(), "universal".into());
        }
        if low.contains("source") || low.contains("src") {
            return ("other".into(), "Others".into(), "unknown".into());
        }
        return ("other".into(), "Others".into(), arch);
    }
    ("other".into(), "Others".into(), arch)
}

fn safe_filename(text: &str, max_len: usize) -> String {
    let bad = ['\\', '/', ':', '*', '?', '"', '<', '>', '|', '\r', '\n', '\t'];
    let s: String = text
        .chars()
        .map(|c| if bad.contains(&c) { '_' } else { c })
        .collect();
    let s = s.trim_matches(|c| c == '.' || c == ' ').to_string();
    if s.chars().count() > max_len {
        s.chars().take(max_len).collect()
    } else if s.is_empty() {
        "unnamed".into()
    } else {
        s
    }
}

fn repo_short(full: &str) -> String {
    full.rsplit('/').next().unwrap_or(full).to_string()
}

fn build_target_name(repo: &str, tag: &str, filename: &str, platform: &str, arch: &str) -> String {
    let short = repo_short(repo);
    let mut tag_clean = tag.to_string();
    let repo_pre = format!("{}-", short.to_lowercase());
    if tag.to_lowercase().starts_with(&repo_pre) {
        tag_clean = tag[short.len() + 1..].to_string();
    }
    let tag = tag_clean.as_str();

    let mut fname = filename.to_string();
    for token in [short.as_str(), tag] {
        if token.is_empty() {
            continue;
        }
        let pre = format!("{}-", token.to_lowercase());
        if fname.to_lowercase().starts_with(&pre) {
            fname = fname[token.len() + 1..].to_string();
        }
    }

    let mut parts: Vec<String> = vec![short];
    if !tag.is_empty() && !fname.to_lowercase().contains(&tag.to_lowercase()) {
        parts.push(tag.to_string());
    }
    parts.push(platform.to_string());
    if arch != "unknown" && !arch.is_empty() {
        parts.push(arch.to_string());
    }
    safe_filename(&format!("{}-{}", parts.join("-"), fname), 180)
}

// ---------------------------------------------------------------- 网络

fn agent(timeout_secs: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout_secs))
        .redirects(10)
        .build()
}

/// GitHub API 的几条通路：直连优先，被墙或超时就换镜像。
///
/// `api.github.com` 在国内和 `github.com` 一样会被污染。只用直连的话，
/// 「粘贴仓库地址 → 扫描」这个核心功能在墙内直接不可用，只能报一句网络错误。
/// 实测 gh-proxy.org / gh-proxy.com 能完整代理 API 并回 JSON，所以这里和下载一样排了备胎。
const API_BASES: [&str; 3] = [
    "https://api.github.com",
    "https://gh-proxy.org/https://api.github.com",
    "https://gh-proxy.com/https://api.github.com",
];

/// 依次尝试各条通路取 JSON。
///
/// - 401 / 404 是请求本身的问题，换通道也一样，直接返回
/// - 403 多半是「这个 IP 的匿名额度用完了」，换镜像的 IP 往往还能用，所以继续试
/// - 5xx、连接失败、返回的不是 JSON（镜像给了错误页）都换下一条
fn api_json(ag: &ureq::Agent, path: &str, token: &str) -> Result<Value, String> {
    let mut last = String::from("网络错误");
    for base in API_BASES {
        let url = format!("{}{}", base, path);
        let mut req = ag.get(&url).set("Accept", "application/vnd.github+json");
        if base == API_BASES[0] && !token.is_empty() {
            req = req.set("Authorization", &format!("Bearer {}", token));
        }
        match req.call() {
            Ok(r) => match r.into_json::<Value>() {
                Ok(v) => return Ok(v),
                Err(e) => last = format!("解析失败 —— {}", e),
            },
            Err(ureq::Error::Status(401, _)) => return Err("Token 无效或已过期".to_string()),
            Err(ureq::Error::Status(404, _)) => {
                return Err("仓库不存在，或为私有仓库（需填 Token）".to_string())
            }
            Err(ureq::Error::Status(403, _)) => {
                last = "访问被拒（403），可能触发频率限制，填 Token 可提高额度".to_string()
            }
            Err(ureq::Error::Status(code, _)) => {
                last = format!("HTTP {} —— {}", code, http_hint(code))
            }
            Err(e) => last = format!("网络错误 —— {}", e),
        }
    }
    Err(format!("{}（直连和镜像都试过了）", last))
}

/// 下载专用的 agent。
///
/// 这里**不能**用 `.timeout(整体时限)`：那是「从发请求到读完 body」的总时长，
/// 一个 100MB 的文件在 300KB/s 下要 5 分多钟，45 秒的整体超时会把它强杀，
/// 表现就是「进度卡住不动 → 超时重连 → 又开始飞」，大文件必踩。
/// 改为只限制「单次读空闲」：只要对端还在吐数据就一直读，真卡死才断开重来。
fn dl_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent(USER_AGENT)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(15))
        .timeout_write(Duration::from_secs(20))
        .redirects(10)
        .build()
}

/// FileProg.note 里只放标记，文案由界面按标记去取
const NOTE_SWITCH: &str = "switch";
const NOTE_BOOST: &str = "boost";

const NOTE_RECONNECT: &str = "正在把慢分片转到其他线路，已收到的数据会保留。\n如果所有线路都繁忙，可停止任务，稍后点「开始下载」续传。";
const NOTE_BOOST_TIP: &str = "速度持续下降，正在尝试重连一个慢分片。其他连接继续下载。";
const NOTE_SHORT_SWITCH: &str = "正在切换慢分片的线路 · 若持续拥堵，可停止后错峰续传";
const NOTE_SHORT_BOOST: &str = "正在重连慢分片，其他连接继续下载";
const NOTE_SHORT: &str = "正在等待数据 · 若持续无速度，可停止后错峰续传";

fn normalize_repo(text: &str) -> String {
    let mut s = text.trim().trim_end_matches('/').to_string();
    if s.is_empty() {
        return String::new();
    }
    if s.ends_with(".git") {
        s.truncate(s.len() - 4);
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        let rest = s.splitn(2, "://").nth(1).unwrap_or("");
        let path = match rest.find('/') {
            Some(i) => &rest[i + 1..],
            None => "",
        };
        let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
        if segs.len() >= 2 {
            return format!("{}/{}", segs[0], segs[1]);
        }
        return String::new();
    }
    if s.starts_with("git@") {
        let after = s.trim_start_matches("git@");
        if let Some(i) = after.find(':').or_else(|| after.find('/')) {
            let segs: Vec<&str> = after[i + 1..]
                .split('/')
                .filter(|x| !x.is_empty())
                .collect();
            if segs.len() >= 2 {
                return format!("{}/{}", segs[0], segs[1]);
            }
        }
        return String::new();
    }
    let segs: Vec<&str> = s.split('/').filter(|x| !x.is_empty()).collect();
    if segs.len() >= 2 {
        return format!("{}/{}", segs[0], segs[1]);
    }
    String::new()
}

fn scan_repos(
    repos: &[String],
    token: &str,
    include_pre: bool,
    latest_only: bool,
) -> (Vec<Row>, Vec<String>) {
    let ag = agent(30);
    let mut rows: Vec<Row> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for repo in repos {
        let path = format!("/repos/{}/releases?per_page=10&page=1", repo);
        let value: Value = match api_json(&ag, &path, token) {
            Ok(v) => v,
            Err(msg) => {
                errors.push(format!("{}：{}", repo, msg));
                continue;
            }
        };
        let arr = match value.as_array() {
            Some(a) => a,
            None => {
                errors.push(format!("{}：返回格式异常", repo));
                continue;
            }
        };

        let intro = agent(3)
            .get(&format!("https://api.github.com/repos/{}", repo))
            .call()
            .ok()
            .and_then(|r| r.into_json::<Value>().ok())
            .and_then(|v| v["description"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let mut count = 0usize;
        for (rel_idx, rel) in arr.iter().enumerate() {
            if rel["draft"].as_bool().unwrap_or(false) {
                continue;
            }
            let pre = rel["prerelease"].as_bool().unwrap_or(false);
            if pre && !include_pre {
                continue;
            }
            let tag = rel["tag_name"]
                .as_str()
                .or_else(|| rel["name"].as_str())
                .unwrap_or("unknown")
                .to_string();

            let mut batch: Vec<Row> = Vec::new();
            if let Some(assets) = rel["assets"].as_array() {
                for a in assets {
                    let name = a["name"].as_str().unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let (platform, folder, arch) = classify(name);
                    batch.push(Row {
                        digest: integrity::digest(a["digest"].as_str().unwrap_or("")),
                        verify: true,
                        intro: if intro.is_empty() {
                            rel["body"].as_str().unwrap_or("").chars().take(600).collect()
                        } else { intro.clone() },
                        repo: repo.clone(),
                        tag: tag.clone(),
                        asset: name.to_string(),
                        folder: folder.clone(),
                        arch: arch.clone(),
                        size: a["size"].as_u64().unwrap_or(0),
                        url: a["browser_download_url"].as_str().unwrap_or("").to_string(),
                        target: build_target_name(repo, &tag, name, &folder, &arch),
                        // 默认一个都不勾：以前全选，用户一进来看见「已选 30 个」，
                        // 只想下一个也得先手动取消一半，纯属添乱
                        selected: false,
                        resume: 0,
                        rank: rel_idx,
                    });
                    let _ = platform;
                }
            }
            if latest_only && batch.is_empty() {
                continue;
            }
            count += batch.len();
            rows.extend(batch);
            if latest_only {
                break;
            }
        }
        if count == 0 {
            errors.push(format!("{}：没有符合条件的 Release 资源", repo));
        }
    }

    rows.sort_by(|a, b| {
        (a.folder.as_str(), a.repo.as_str(), a.asset.as_str()).cmp(&(
            b.folder.as_str(),
            b.repo.as_str(),
            b.asset.as_str(),
        ))
    });
    (rows, errors)
}

// ---------------------------------------------------------------- 线路测速

fn probe_one(name: &str, prefix: &str, url: &str) -> Route {
    let full = format!("{}{}", prefix, url);
    // 测速只读 1MB，8 秒还拉不到数据就是这条线路不通，没必要拖满 13 秒
    let ag = agent(8);
    let started = Instant::now();
    let mut route = Route {
        name: name.to_string(),
        prefix: prefix.to_string(),
        speed: 0.0,
        ok: false,
    };
    let resp = match ag
        .get(&full)
        .set("Range", "bytes=0-1048575")
        .set("Accept", "application/octet-stream")
        .call()
    {
        Ok(r) => r,
        Err(_) => return route,
    };
    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut got: u64 = 0;
    while got < 1024 * 1024 {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got += n as u64,
            Err(_) => break,
        }
        if started.elapsed() > Duration::from_secs(7) {
            break;
        }
    }
    let secs = started.elapsed().as_secs_f64().max(0.05);
    if got > 0 {
        route.ok = true;
        route.speed = got as f64 / secs;
    }
    route
}

fn probe_routes(url: &str) -> Vec<Route> {
    // 线路池 + 用户自定义线路，一条一个线程并行测
    let list = all_routes();
    let (tx, rx) = channel::<(usize, Route)>();
    for (i, (name, prefix)) in list.iter().enumerate() {
        let tx = tx.clone();
        let url = url.to_string();
        let name = name.to_string();
        let prefix = prefix.to_string();
        std::thread::spawn(move || {
            let r = probe_one(&name, &prefix, &url);
            let _ = tx.send((i, r));
        });
    }
    drop(tx);

    let mut result: Vec<Option<Route>> = vec![None; list.len()];
    // 线路多了以后给足 12 秒：拉不到数据的会自己超时，不用等满
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut got = 0;
    while got < list.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok((i, r)) => {
                result[i] = Some(r);
                got += 1;
            }
            Err(_) => break,
        }
    }
    result
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            r.unwrap_or_else(|| Route {
                name: list[i].0.clone(),
                prefix: list[i].1.clone(),
                speed: 0.0,
                ok: false,
            })
        })
        .collect()
}

/// 测完一轮就把结果记进健康度：好线路下次不用测也排在前面
fn remember_probe(list: &[Route]) {
    for r in list {
        note_route(&r.prefix, r.ok, r.speed);
    }
}

// ---------------------------------------------------------------- 下载

fn fmt_size(n: u64) -> String {
    if n == 0 {
        return "-".into();
    }
    let units = ["B", "KB", "MB", "GB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{:.0} {}", v, units[i])
    } else {
        format!("{:.1} {}", v, units[i])
    }
}

fn fmt_speed(bps: f64) -> String {
    if bps <= 0.0 {
        return "-".into();
    }
    format!("{}/s", fmt_size(bps as u64))
}

/// 这些状态码说明「这条线路自己不可用」，不是文件本身的问题。
/// 尤其是 504：那是镜像网关请求 GitHub 上游超时，在它身上重试只会继续白等，
/// 应当立刻换下一条线路（8 条线路一轮很快就试完了）。
fn route_dead(code: u16) -> bool {
    matches!(
        code,
        403 | 404 | 408 | 410 | 425 | 429 | 500 | 502 | 503 | 504 | 520 | 521 | 522 | 523 | 524
    )
}

/// 把 HTTP 状态码翻译成人话，别让用户对着一串数字猜
fn http_hint(code: u16) -> &'static str {
    match code {
        403 => "访问被拒（可能需要 Token 或线路被封）",
        404 | 410 => "文件不存在（可能已被作者删除或改名）",
        408 => "请求超时",
        429 => "请求太频繁（稍等几分钟或填 Token）",
        500 | 502 | 503 => "线路服务端出错",
        504 => "线路超时（镜像请求 GitHub 没拿到数据）",
        520 | 521 | 522 | 523 | 524 => "线路异常",
        _ => "请求失败",
    }
}

/// 所有线路都失败时，给一句能指导下一步的说法，而不是只丢一个状态码
fn summarize_failure(errs: &[(String, String)]) -> String {
    let n = errs.len();
    if n == 0 {
        return "所有线路均失败".into();
    }
    let tmo = errs
        .iter()
        .filter(|(_, e)| {
            ["504", "502", "503", "超时", "timed out", "timeout"]
                .iter()
                .any(|k| e.contains(k))
        })
        .count();
    let nf = errs
        .iter()
        .filter(|(_, e)| e.contains("404") || e.contains("410"))
        .count();
    if tmo == n {
        "线路超时或暂不可用，可暂停其他下载，稍后点「开始下载」续传".into()
    } else if nf == n {
        "所有线路都返回 404 · 该文件可能已被作者删除".into()
    } else if let Some((name, e)) = errs.last() {
        format!("{} 条线路均失败，最后一条（{}）：{}", n, name, e)
    } else {
        "所有线路均失败".into()
    }
}

fn set_prog(prog: &Arc<Mutex<Vec<FileProg>>>, idx: usize, f: impl FnOnce(&mut FileProg)) {
    if let Ok(mut v) = prog.lock() {
        if let Some(p) = v.get_mut(idx) {
            f(p);
        }
    }
}

/// 这个文件是不是「网络/线路类」失败？这种值得自动再试一轮，
/// 文件不存在（404）之类重试也没用，就别浪费用户时间。
fn is_retryable(prog: &Arc<Mutex<Vec<FileProg>>>, idx: usize) -> bool {
    let Ok(v) = prog.lock() else {
        return false;
    };
    let Some(p) = v.get(idx) else {
        return false;
    };
    if p.status != "失败" {
        return false;
    }
    if p.error.contains("404") || p.error.contains("已删除") || p.error.contains("拒绝") {
        return false;
    }
    ["504", "502", "503", "超时", "timed out", "timeout", "网络错误", "连接"]
        .iter()
        .any(|k| p.error.contains(k))
}

// ---------------------------------------------------------------- 断点续传

/// 截图自查用的假进度（RO_FAKE=1）：只影响显示，不碰磁盘
fn fake_prog(kind: &str) -> Arc<Mutex<Vec<FileProg>>> {
    let stalled = kind == "stall" || kind == "boost";
    let boost = kind == "boost";
    let sp = |v: f64| if stalled { 0.0 } else { v };
    let nt = || {
        if boost {
            NOTE_BOOST.to_string()
        } else if stalled {
            NOTE_SWITCH.to_string()
        } else {
            String::new()
        }
    };
    let mk = |asset: &str, folder: &str, recv: u64, total: u64, speed: f64, st: &str| FileProg {
        asset: asset.to_string(),
        folder: folder.to_string(),
        target: asset.to_string(),
        status: st.to_string(),
        received: recv,
        total,
        speed,
        error: String::new(),
        note: nt(),
    };
    let mb = 1024 * 1024;
    // 顺序按演示列表来：第 1 个已完成，后两个正在下
    Arc::new(Mutex::new(vec![
        mk(
            "GroupPolicyObjectFiles-0.103.3062.0.zip",
            "其他",
            9 * mb / 10,
            9 * mb / 10,
            0.0,
            "完成",
        ),
        mk(
            "symbols-arm64.zip",
            "Windows",
            130 * mb,
            380 * mb,
            sp(1_180_000.0),
            "下载中",
        ),
        mk(
            "symbols-x64.zip",
            "Windows",
            96 * mb,
            386 * mb,
            sp(640_000.0),
            "下载中",
        ),
    ]))
}

/// 一份未完成任务的身份信息，存成 <目标文件>.part.meta
#[derive(Clone, Default)]
struct Meta {
    blocks: u64,
    digest: String,
    tag: String,
    intro: String,
    repo: String,
    folder: String,
    asset: String,
    target: String,
    url: String,
    size: u64,
}

fn meta_path(dir: &PathBuf, target: &str) -> PathBuf {
    dir.join(format!("{}{}", target, META_EXT))
}

fn write_meta(dir: &PathBuf, row: &Row) -> std::io::Result<()> {
    let path = meta_path(dir, &row.target);
    let blocks = if part_bytes(dir, &row.target) > 0 {
        read_meta(&path).map(|m|m.blocks).filter(|&n|n>0)
            .unwrap_or_else(|| accelerate::count(row.size,true))
    } else { accelerate::count(row.size,false) };
    let body = format!(
        "v=3\nblocks={blocks}\ndigest={}\ntag={}\nintro={}\nrepo={}\nfolder={}\nasset={}\ntarget={}\nsize={}\nurl={}\n",
        row.digest, row.tag, serde_json::json!(row.intro),
        row.repo, row.folder, row.asset, row.target, row.size, row.url
    );
    std::fs::write(path, body)
}

fn read_meta(path: &PathBuf) -> Option<Meta> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut m = Meta::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "blocks" => m.blocks = v.parse().unwrap_or(0),
            "digest" => m.digest = integrity::digest(v),
            "tag" => m.tag = v.to_string(),
            "intro" => m.intro = serde_json::from_str(v).unwrap_or_default(),
            "repo" => m.repo = v.to_string(),
            "folder" => m.folder = v.to_string(),
            "asset" => m.asset = v.to_string(),
            "target" => m.target = v.to_string(),
            "size" => m.size = v.parse().unwrap_or(0),
            "url" => m.url = v.to_string(),
            _ => {}
        }
    }
    if m.target.is_empty() || m.url.is_empty() {
        None
    } else {
        Some(m)
    }
}

/// 断点已经下好的字节数：单连接是 <目标>.part，多连接是 <目标>.part0/1/2…
///
/// 注意不能简单相加：从分片退回单连接时磁盘上会同时存在 `.part` 和 `.part0…`，
/// 加在一起就会超过文件总大小，下次启动被判成「断点数据坏了」直接清空重下 ——
/// 这正是「下到 99% 又从头开始」的一半原因。有分片就只认分片。
fn part_bytes(dir: &PathBuf, target: &str) -> u64 {
    let prefix = format!("{}.part", target);
    let mut single = 0u64;
    let mut seg = 0u64;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with(&prefix) || name.ends_with(".meta") {
            continue;
        }
        let len = e.metadata().map(|m| m.len()).unwrap_or(0);
        let tail = &name[prefix.len()..];
        if tail.is_empty() {
            single = len;
        } else if tail.chars().all(|c| c.is_ascii_digit()) {
            seg += len;
        }
    }
    if seg > 0 {
        seg
    } else {
        single
    }
}

/// 丢掉一个文件的全部断点（换成新版本、或断点数据已经不可用时）
fn clear_parts(dir: &PathBuf, target: &str) {
    let prefix = format!("{}.part", target);
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.strip_prefix(&prefix).is_some_and(|tail|tail.chars().all(|c|c.is_ascii_digit())) {
            let _ = std::fs::remove_file(e.path());
        }
    }
    // 合并用的临时文件也一起清掉，别在下载目录里留垃圾
    let _ = std::fs::remove_file(dir.join(format!(".{}.merging", target)));
}

/// 启动时扫一遍保存目录，把上次没下完的任务找回来（只走 仓库/平台 两层，够快）
fn scan_pending(outdir: &str) -> Vec<(Meta, u64)> {
    let mut out: Vec<(Meta, u64)> = Vec::new();
    let root = PathBuf::from(outdir);
    let Ok(rd) = std::fs::read_dir(&root) else {
        return out;
    };
    for repo_e in rd.flatten() {
        let p1 = repo_e.path();
        if !p1.is_dir() {
            continue;
        }
        let Ok(rd2) = std::fs::read_dir(&p1) else {
            continue;
        };
        for folder_e in rd2.flatten() {
            let p2 = folder_e.path();
            if !p2.is_dir() {
                continue;
            }
            let Ok(rd3) = std::fs::read_dir(&p2) else {
                continue;
            };
            for f in rd3.flatten() {
                let name = f.file_name().to_string_lossy().to_string();
                if !name.ends_with(META_EXT) {
                    continue;
                }
                let Some(m) = read_meta(&f.path()) else {
                    continue;
                };
                let have = part_bytes(&p2, &m.target);
                // 一个字节都没有的断点没有续传意义，顺手清掉清单
                if have == 0 {
                    let _ = std::fs::remove_file(f.path());
                    continue;
                }
                out.push((m, have));
            }
        }
    }
    out.sort_by(|a, b| a.0.target.cmp(&b.0.target));
    out
}

/// 多连接分片下载。
/// 国内直连 GitHub 资源常被单连接限速，多开几条 Range 连接能成倍提速。
/// 返回 "RANGE_SKIP"（文件太小，不分片）/"RANGE_UNSUPPORTED"（该线路不支持 Range）时，
/// 调用方应回退到单连接下载。
fn download_segmented(
    base_url: &str,
    routes: &[(String, String)],
    route0: usize,
    dir: &PathBuf,
    target: &str,
    size: u64,
    prog: &Arc<Mutex<Vec<FileProg>>>,
    idx: usize,
    cancel: &Arc<AtomicBool>,
    dead_routes: &Arc<Mutex<Vec<String>>>,
) -> Result<u64, String> {
    let segs = accelerate::fetch_blocks(base_url, routes, route0, dir, target, size,
        prog, idx, cancel, dead_routes)?;

    // 合并前先核对分片总长，缺一块就别拼出一个坏文件
    let mut merged_len = 0u64;
    for i in 0..segs {
        merged_len += std::fs::metadata(dir.join(format!("{}.part{}", target, i)))
            .map(|m| m.len())
            .unwrap_or(0);
    }
    if merged_len != size {
        return Err(format!("分片不完整（{}/{}），断点已保留", merged_len, size));
    }

    // 按顺序合并分片。合并是纯磁盘活，几秒内完成，但界面要说明白在干什么，
    // 否则用户看到进度停在 100% 会以为卡死了。
    set_prog(prog, idx, |p| {
        p.status = "合并中".into();
        p.received = size;
        p.total = size;
        p.speed = 0.0;
    });
    let part_path = dir.join(format!("{}.part", target));
    // 先写临时文件、整块写完再改名，分片也等改名成功之后才删。
    //
    // 以前是「边合并边删分片」：合到第 6 片时用户关掉程序（或崩溃），磁盘上就剩
    // 半截 .part + 已经被删掉的前 6 片。下次启动只好把前 6 片重下，进度条从
    // 60% 掉回去 —— 看起来就是「一暂停就从头下」。现在哪怕中途被杀，分片还在，
    // 下次仍能从断点接着下，只是多一个 .merging 临时文件（启动时会清）。
    let merge_path = dir.join(format!(".{}.merging", target));
    let f = std::fs::File::create(&merge_path).map_err(|e| format!("无法写入文件：{}", e))?;
    let mut out = std::io::BufWriter::with_capacity(8 * 1024 * 1024, f);
    for i in 0..segs {
        let seg_path = dir.join(format!("{}.part{}", target, i));
        let mut f = std::fs::File::open(&seg_path).map_err(|e| format!("读取分片失败：{}", e))?;
        std::io::copy(&mut f, &mut out).map_err(|e| format!("合并分片失败：{}", e))?;
        drop(f);
    }
    let _ = out.flush();
    let f = out.into_inner().map_err(|e| format!("合并分片失败：{}", e))?;
    if f.metadata().map_err(|e| e.to_string())?.len() != size {
        return Err("合并后文件长度异常".into());
    }
    drop(f);
    if part_path.exists() {
        let _ = std::fs::remove_file(&part_path);
    }
    std::fs::rename(&merge_path, &part_path).map_err(|e| format!("合并分片失败：{}", e))?;
    for i in 0..segs {
        let _ = std::fs::remove_file(dir.join(format!("{}.part{}", target, i)));
    }

    set_prog(prog, idx, |p| {
        p.received = size;
        p.total = size;
    });
    Ok(size)
}

fn download_one(
    row: &Row,
    outdir: &str,
    routes: &[(String, String)],
    prog: &Arc<Mutex<Vec<FileProg>>>,
    cancel: &Arc<AtomicBool>,
    dead_routes: &Arc<Mutex<Vec<String>>>,
    idx: usize,
) {
    if cancel.load(Ordering::SeqCst) {
        set_prog(prog, idx, |p| p.status = "已取消".into());
        return;
    }

    // 每个项目单独一个文件夹：<保存目录>/<仓库名>/<平台>/
    let dir = PathBuf::from(outdir)
        .join(repo_short(&row.repo))
        .join(&row.folder);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        set_prog(prog, idx, |p| {
            p.status = "失败".into();
            p.error = format!("无法创建目录：{}", e);
        });
        return;
    }
    let part = dir.join(format!("{}.part", row.target));
    let meta = meta_path(&dir, &row.target);

    // ---- 断点续传前的体检
    // 1) 清单里记的大小和这次要下的对不上（换了版本）→ 旧断点全部作废
    if let Some(old) = read_meta(&meta) {
        if old.url != row.url || (old.size > 0 && row.size > 0 && old.size != row.size)
            || (!row.digest.is_empty() && !old.digest.is_empty() && old.digest != row.digest) {
            clear_parts(&dir, &row.target);
        }
    }
    // 2) 断点比目标文件还大 → 数据坏了，重来
    let mut have0 = part_bytes(&dir, &row.target);
    // 老版本从分片退回单连接时，会在磁盘上留下 `.part` 和 `.part0…` 两份。
    // 分片那份才是真进度，把单连接那份清掉，免得两边都写、越算越乱。
    {
        let prefix = format!("{}.part", row.target);
        let mut has_seg = false;
        let mut has_single = false;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !name.starts_with(&prefix) || name.ends_with(".meta") {
                    continue;
                }
                let tail = &name[prefix.len()..];
                if tail.is_empty() {
                    has_single = true;
                } else if tail.chars().all(|c| c.is_ascii_digit()) {
                    has_seg = true;
                }
            }
        }
        if has_seg && has_single {
            let _ = std::fs::remove_file(&part);
            have0 = part_bytes(&dir, &row.target);
        }
    }
    if row.size > 0 && have0 > row.size {
        clear_parts(&dir, &row.target);
        have0 = 0;
    }
    // 完整断点和新下载共用最后一道校验，保留已有成品直到校验通过。
    if row.size > 0 && have0 == row.size && part.exists() {
        integrity::finish(row, &dir, prog, idx, cancel);
        return;
    }
    // 记下这次要下什么，下次启动才能认出来接着下
    if let Err(e) = write_meta(&dir, row) {
        set_prog(prog, idx, |p| {
            p.status = "失败".into();
            p.error = format!("无法记录断点布局：{e}");
        });
        return;
    }

    set_prog(prog, idx, |p| {
        p.status = "下载中".into();
        p.error.clear();
        if have0 > 0 {
            p.received = have0;
            p.total = if row.size > 0 { row.size } else { have0 };
        }
    });

    // 本轮任务里被判定为「线路挂了」的名字（504/502 之类），后面的文件不再浪费时间试它。
    // 多文件下载时这一条能省掉几十次无意义的超时等待。
    let mut live: Vec<(String, String)> = {
        let dead = dead_routes.lock().map(|x| x.clone()).unwrap_or_default();
        let v: Vec<(String, String)> = routes
            .iter()
            .filter(|(n, _)| !dead.iter().any(|d| d == n))
            .cloned()
            .collect();
        // 全被标记过就都放行，免得一条线路都不试
        if v.is_empty() {
            routes.to_vec()
        } else {
            v
        }
    };
    // 最多连续尝试三条故障线路，给直连留一次机会，保留用户的首选线路。
    if let Some(i) = live.iter().position(|(_, prefix)| prefix.is_empty()) {
        if i > 2 {
            let direct = live.remove(i);
            live.insert(2, direct);
        }
    }
    let mut route_errs: Vec<(String, String)> = Vec::new();
    // 连续多少条线路是「线路级失败」（超时/连不上）。连撞 3 条就没必要再一条条等超时了，
    // 线路表扩到 20 条以后这一条很重要，否则全挂时用户要白等好几分钟。
    let mut dead_streak: u32 = 0;

    for (ri, (rname, prefix)) in live.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            set_prog(prog, idx, |p| p.status = "已取消".into());
            return;
        }
        // 分片阶段刚把这条线路判死（504 之类）→ 直接跳过，别再多等一轮超时
        if ri > 0 {
            if let Ok(d) = dead_routes.lock() {
                if d.iter().any(|x| x == rname) {
                    continue;
                }
            }
        }
        // 本条线路自己的错误，循环末尾汇总，避免上一条线路的错误串到这一条
        let mut route_err = String::new();
        // 5xx 允许在这条线路上再试一次：一次抖动不该判死，但也不能像以前那样死等 3 次
        let mut srv_retry: u32 = 0;
        let full = format!("{}{}", prefix, row.url);
        let ag = dl_agent();

        // 大文件先走多连接分片。
        //
        // 这里最关键的一条：**只要磁盘上有断点，就绝不退回单连接**。
        // 单连接是从 `<文件>.part` 的 0 字节开始写的，而分片进度在 `.part0…` 里，
        // 一旦退回去，进度条就会从 99% 掉到 1%，而且两份数据还会被加在一起，
        // 下次启动被判成「断点比文件还大」直接清空 —— 用户看到的就是「永远下不完」。
        // 所以分片失败时先换条线路再来一轮分片（断点原样保留），实在不行就留着断点报错。
        if row.size >= 2 * 1024 * 1024 && !part.exists()
            && (ri == 0 || part_bytes(&dir, &row.target) > 0)
        {
            let mut seg_route = ri;
            let mut seg_try = 0u32;
            loop {
                seg_try += 1;
                match download_segmented(
                    &row.url,
                    &live,
                    seg_route,
                    &dir,
                    &row.target,
                    row.size,
                    prog,
                    idx,
                    cancel,
                    dead_routes,
                ) {
                    Ok(_) => {
                        integrity::finish(row, &dir, prog, idx, cancel);
                        return;
                    }
                    Err(e) if e == "CANCELLED" => {
                        set_prog(prog, idx, |p| p.status = "已取消".into());
                        return;
                    }
                    Err(e) => {
                        let have = part_bytes(&dir, &row.target);
                        if e == "ROUTES_DEAD" {
                            route_err = format!("HTTP 504：{}", http_hint(504));
                        } else if e != "RANGE_SKIP" && e != "RANGE_UNSUPPORTED" {
                            route_err = e.clone();
                        }
                        // 服务器不吃 Range（返回 200 整包）/ 文件太小：都别急着清断点。
                        if e == "RANGE_UNSUPPORTED" {
                            route_err = "这条线路不支持断点续传，换一条继续".into();
                        }
                        // 一个字节都没下到 → 没必要再切一次，单连接试一下更快
                        if have == 0 {
                            break;
                        }
                        // 有断点：换条线路再来一轮分片（最多三轮）
                        if seg_try >= 3 {
                            set_prog(prog, idx, |p| {
                                p.status = "失败".into();
                                p.error = format!(
                                    "{}（断点已保留 {}，再点一次「开始下载」从断点接着下）",
                                    route_err,
                                    fmt_size(have)
                                );
                                p.received = have;
                                p.total = row.size;
                                p.speed = 0.0;
                                p.note.clear();
                            });
                            return;
                        }
                        seg_route = (seg_route + 1) % live.len().max(1);
                        std::thread::sleep(Duration::from_millis(400));
                    }
                }
            }
        }

        for attempt in 1..=3 {
            let existing = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            let mut req = ag.get(&full);
            if existing > 0 {
                req = req.set("Range", &format!("bytes={}-", existing));
            }
            match req.call() {
                Ok(resp) => {
                    let status = resp.status();
                    if resp.header("Content-Type").is_some_and(|t| t.starts_with("text/html"))
                        && !row.asset.to_lowercase().ends_with(".html")
                    {
                        route_err = "线路返回了网页，请换线重试".into();
                        break;
                    }
                    let len = resp
                        .header("Content-Length")
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0);
                    let start = if status == 206 { existing } else { 0 };
                    let total = if row.size > 0 { row.size } else { start.saturating_add(len) };
                    if (status != 200 && status != 206)
                        || (len > 0 && start.checked_add(len) != Some(total))
                        || (status == 206 && (total <= start || !integrity::range_ok(
                            resp.header("Content-Range"), start, total - 1, total)))
                    {
                        route_err = "服务器返回的文件长度或区间不符".into();
                        break;
                    }
                    // 明明有断点、对面却回 200（不吃 Range）：**不要截断**，换下一条线路。
                    // 以前这里无条件 start=0 + File::create，等于把断点冲掉从 0 重下，
                    // 而线路顺序每次启动按测速重排 —— 撞到一条不续传的镜像就「重来一次」。
                    if existing > 0 && status != 206 {
                        route_err = "这条线路不支持断点续传，换一条继续".into();
                        break;
                    }
                    let opened = if start > 0 {
                        std::fs::OpenOptions::new().append(true).open(&part)
                    } else {
                        std::fs::File::create(&part)
                    };
                    let mut file = match opened {
                        Ok(f) => f,
                        Err(e) => {
                            route_err = format!("无法写入文件：{}", e);
                            break;
                        }
                    };
                    let mut reader = resp.into_reader();
                    let mut received = start;
                    let mut buf = vec![0u8; 256 * 1024];
                    let mut last_tick = Instant::now();
                    let mut failed = false;

                    loop {
                        if cancel.load(Ordering::SeqCst) {
                            break;
                        }
                        match reader.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                if total > 0 && received + n as u64 > total {
                                    route_err = "文件超出预期长度".into();
                                    failed = true;
                                    break;
                                }
                                if let Err(e) = file.write_all(&buf[..n]) {
                                    route_err = format!("写入失败：{}", e);
                                    failed = true;
                                    break;
                                }
                                received += n as u64;
                                if last_tick.elapsed() >= Duration::from_millis(250) {
                                    set_prog(prog, idx, |p| {
                                        p.received = received;
                                        p.total = if total > 0 { total } else { received };
                                    });
                                    last_tick = Instant::now();
                                }
                            }
                            Err(e) => {
                                route_err = format!("传输中断：{}", e);
                                failed = true;
                                break;
                            }
                        }
                    }
                    let _ = file.flush();
                    drop(file);

                    if cancel.load(Ordering::SeqCst) {
                        set_prog(prog, idx, |p| p.status = "已取消".into());
                        return;
                    }
                    if failed {
                        continue;
                    }
                    if total > 0 && received != total {
                        route_err = format!("文件不完整：{}/{}", received, total);
                        continue;
                    }
                    integrity::finish(row, &dir, prog, idx, cancel);
                    return;
                }
                Err(ureq::Error::Status(code, _)) => {
                    route_err = format!("HTTP {}：{}", code, http_hint(code));
                    if route_dead(code) {
                        // 5xx 多半是镜像网关临时抽风，同一条线路给一次机会（隔 0.7 秒）；
                        // 4xx 是文件/权限问题，重试没有意义，直接换线。
                        // 以前不分青红皂白重试 3 次，8 条线路就是 24 次 504，用户要白等好几分钟。
                        if code >= 500 && srv_retry < 1 {
                            srv_retry += 1;
                            std::thread::sleep(Duration::from_millis(500));
                            continue;
                        }
                        // 记进黑名单：本轮任务后面的文件不再浪费时间试它
                        if let Ok(mut d) = dead_routes.lock() {
                            if !d.iter().any(|x| x == rname) {
                                d.push(rname.clone());
                            }
                        }
                        break;
                    }
                }
                Err(e) => {
                    route_err = format!("{}", e);
                    // 建连超时优先换线路，避免同一镜像连续占用三次超时时间。
                    if ri + 1 < live.len() {
                        break;
                    }
                }
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(300 + attempt as u64 * 500));
            }
        }
        // 记下这条线路的结果，全部失败时用来判断「是网络/镜像问题还是文件没了」
        let systemic = !route_err.is_empty()
            && !route_err.contains("404")
            && !route_err.contains("403");
        if systemic {
            dead_streak += 1;
            if dead_streak >= 3 {
                route_errs.push((rname.clone(), route_err));
                break;
            }
        } else {
            dead_streak = 0;
        }
        route_errs.push((rname.clone(), route_err));
    }

    // 一个字节都没下到就别留清单，免得下次启动列出一堆 0% 的「未完成」
    if part_bytes(&dir, &row.target) == 0 {
        let _ = std::fs::remove_file(&meta);
    }

    let summary = summarize_failure(&route_errs);
    set_prog(prog, idx, |p| {
        p.status = "失败".into();
        p.error = summary;
        p.speed = 0.0;
        p.note.clear();
    });
}

fn spawn_download(
    rows: Vec<Row>,
    outdir: String,
    routes: Vec<(String, String)>,
    prog: Arc<Mutex<Vec<FileProg>>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
) {
    let total = rows.len();
    let rows = Arc::new(rows);
    let routes = Arc::new(routes);
    let cursor = Arc::new(AtomicUsize::new(0));

    {
        let mut p = prog.lock().unwrap();
        p.clear();
        for r in rows.iter() {
            p.push(FileProg {
                asset: r.asset.clone(),
                folder: r.folder.clone(),
                target: r.target.clone(),
                status: "排队中".into(),
                received: 0,
                total: r.size,
                speed: 0.0,
                error: String::new(),
                note: String::new(),
            });
        }
    }

    // 大文件每个都要开 8 条连接，几个一起下就是二十几条连接抢一条宽带，
    // 每条分到的带宽太小，反而更容易被限速拖死。所以有大文件时降并发。
    let big = rows.iter().any(|r| r.size >= 16 * 1024 * 1024);
    let threads = (if big { 2 } else { 3 }).min(total.max(1));
    let congested = Arc::new(AtomicBool::new(accelerate::peak()));
    // 本轮任务内共享的「线路黑名单」：某条线路 504 后，后面的文件不再试它
    let dead_routes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    for worker in 0..threads {
        let congested = congested.clone();
        let rows = rows.clone();
        let routes = routes.clone();
        let cursor = cursor.clone();
        let prog = prog.clone();
        let cancel = cancel.clone();
        let outdir = outdir.clone();
        let dead_routes = dead_routes.clone();
        std::thread::spawn(move || loop {
            // 慢速时只限制新文件，现有任务继续传输。第一个线程始终可以领取任务。
            while worker > 0 && congested.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                if cursor.load(Ordering::Relaxed) >= rows.len() { return; }
                std::thread::sleep(Duration::from_millis(200));
            }
            let i = cursor.fetch_add(1, Ordering::SeqCst);
            if i >= rows.len() {
                break;
            }
            download_one(
                &rows[i],
                &outdir,
                &routes,
                &prog,
                &cancel,
                &dead_routes,
                i,
            );
            // 偶发的 504/超时：清空黑名单、等 2 秒，自动再试一整轮。
            // 只补一次——网络真断了就老实报错，不无限转圈。
            if !cancel.load(Ordering::SeqCst) && is_retryable(&prog, i) {
                set_prog(&prog, i, |p| {
                    p.status = "重试中".into();
                    p.error.clear();
                });
                std::thread::sleep(Duration::from_secs(2));
                if let Ok(mut d) = dead_routes.lock() {
                    d.clear();
                }
                download_one(
                    &rows[i],
                    &outdir,
                    &routes,
                    &prog,
                    &cancel,
                    &dead_routes,
                    i,
                );
            }
        });
    }

    // 速度统计 + 结束标志
    std::thread::spawn(move || {
        let mut slow_since: Option<Instant> = None;
        let mut last: Vec<u64> = vec![0; total];
        let mut last_t = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(400));
            let dt = last_t.elapsed().as_secs_f64().max(0.05);
            last_t = Instant::now();
            let mut all_finished = true;
            if let Ok(mut v) = prog.lock() {
                let mut running = 0;
                let mut speed = 0.0;
                for (i, p) in v.iter_mut().enumerate() {
                    let prev = last.get(i).copied().unwrap_or(0);
                    if p.status == "下载中" {
                        p.speed = (p.received.saturating_sub(prev)) as f64 / dt;
                        running += 1;
                        speed += p.speed;
                        all_finished = false;
                    } else if p.status == "排队中" {
                        p.speed = 0.0;
                        all_finished = false;
                    } else if matches!(p.status.as_str(), "合并中" | "重试中" | "校验中") {
                        // 合并/等待自动重试也是没干完，别在这儿提前判完成
                        p.speed = 0.0;
                        all_finished = false;
                    } else {
                        p.speed = 0.0;
                    }
                    if i < last.len() {
                        last[i] = p.received;
                    }
                }
                if running > 0 && speed < 200.0 * 1024.0 {
                    slow_since.get_or_insert_with(Instant::now);
                } else if speed >= 320.0 * 1024.0 || running == 0 {
                    slow_since = None;
                }
                congested.store(accelerate::peak() || slow_since.is_some_and(|t| t.elapsed().as_secs() >= 12),
                    Ordering::Relaxed);
            }
            if all_finished {
                break;
            }
        }
        done.store(true, Ordering::SeqCst);
    });
}

// ---------------------------------------------------------------- 界面

// ---------------------------------------------------------------- 设置持久化

const SETTINGS_FILE: &str = "settings.json";

/// 上次关窗口时的样子。用户拖过位置、拉过窗口大小，下次打开就应该是这样，
/// 而不是每次都回到 1150×800 居中——那是「记不住事」的典型表现。
#[derive(Clone)]
struct Settings {
    outdir: String,
    repos: String,
    verify: bool,
    latest_only: bool,
    include_pre: bool,
    win_w: f32,
    win_h: f32,
    win_x: Option<f32>,
    win_y: Option<f32>,
    win_max: bool,
    /// 列宽：文件名是弹性列，这里只记平台 / 大小 / 状态三列
    col_plat: f32,
    col_size: f32,
    col_stat: f32,
    /// 折叠起来的仓库组
    collapsed: Vec<String>,
    /// 每个仓库当前看的是哪个版本
    tags: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            outdir: String::new(),
            repos: String::new(),
            verify: true,
            latest_only: true,
            include_pre: true,
            win_w: 1150.0,
            win_h: 800.0,
            win_x: None,
            win_y: None,
            win_max: false,
            col_plat: 108.0,
            col_size: 96.0,
            col_stat: 272.0,
            collapsed: Vec::new(),
            tags: Vec::new(),
        }
    }
}

impl Settings {
    fn path() -> Option<PathBuf> {
        state_dir().map(|d| d.join(SETTINGS_FILE))
    }

    fn load() -> Self {
        let mut s = Settings::default();
        let Some(p) = Self::path() else { return s };
        let Ok(txt) = std::fs::read_to_string(p) else { return s };
        let Ok(v) = serde_json::from_str::<Value>(&txt) else {
            return s;
        };
        if let Some(x) = v["outdir"].as_str() {
            if !x.trim().is_empty() {
                s.outdir = x.to_string();
            }
        }
        if let Some(x) = v["repos"].as_str() {
            s.repos = x.to_string();
        }
        s.verify = v["verify"].as_bool().unwrap_or(true);
        if let Some(b) = v["latest_only"].as_bool() {
            s.latest_only = b;
        }
        if let Some(b) = v["include_pre"].as_bool() {
            s.include_pre = b;
        }
        let num = |k: &str, d: f32| v[k].as_f64().map(|x| x as f32).unwrap_or(d);
        s.win_w = num("win_w", s.win_w).clamp(720.0, 12000.0);
        s.win_h = num("win_h", s.win_h).clamp(520.0, 12000.0);
        s.win_x = v["win_x"].as_f64().map(|x| x as f32);
        s.win_y = v["win_y"].as_f64().map(|x| x as f32);
        s.win_max = v["win_max"].as_bool().unwrap_or(false);
        s.col_plat = num("col_plat", s.col_plat).clamp(72.0, 320.0);
        s.col_size = num("col_size", s.col_size).clamp(64.0, 260.0);
        s.col_stat = num("col_stat", s.col_stat).clamp(140.0, 640.0);
        if let Some(a) = v["collapsed"].as_array() {
            s.collapsed = a
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect();
        }
        if let Some(a) = v["tags"].as_array() {
            for it in a {
                if let (Some(r), Some(t)) = (it["repo"].as_str(), it["tag"].as_str()) {
                    s.tags.push((r.to_string(), t.to_string()));
                }
            }
        }
        s
    }

    /// 先写临时文件再改名：中途断电/被杀也不会留下半个 JSON 让下次启动读不出来
    fn save(&self) {
        let Some(p) = Self::path() else { return };
        let tags: Vec<Value> = self
            .tags
            .iter()
            .map(|(r, t)| serde_json::json!({ "repo": r, "tag": t }))
            .collect();
        let v = serde_json::json!({
            "v": 1,
            "outdir": self.outdir,
            "repos": self.repos,
            "verify": self.verify,
            "latest_only": self.latest_only,
            "include_pre": self.include_pre,
            "win_w": self.win_w,
            "win_h": self.win_h,
            "win_x": self.win_x,
            "win_y": self.win_y,
            "win_max": self.win_max,
            "col_plat": self.col_plat,
            "col_size": self.col_size,
            "col_stat": self.col_stat,
            "collapsed": self.collapsed,
            "tags": tags,
        });
        let Ok(txt) = serde_json::to_string_pretty(&v) else {
            return;
        };
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, txt).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// 读系统剪贴板里的纯文本。
///
/// egui 0.29 只给了「写剪贴板」，没给「读」——而用户对输入框的期待是
/// 右键就能粘贴路径，不是必须记住 Ctrl+V，所以这里自己接一层系统 API。
fn clipboard_text() -> Option<String> {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        };
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let mut out = None;
        let h = GetClipboardData(CF_UNICODETEXT);
        if !h.is_null() {
            let p = GlobalLock(h as _) as *const u16;
            if !p.is_null() {
                let mut n = 0usize;
                // 上限 64K 字符：路径/仓库地址不可能更长，避免异常数据把界面卡住
                let limit = (GlobalSize(h as _) / 2).min(65535);
                while n < limit && *p.add(n) != 0 {
                    n += 1;
                }
                let slice = std::slice::from_raw_parts(p, n);
                out = Some(String::from_utf16_lossy(slice));
                let _ = GlobalUnlock(h as _);
            }
        }
        let _ = CloseClipboard();
        return out.filter(|s| !s.is_empty());
    }
    #[cfg(target_os = "macos")]
    {
        let o = std::process::Command::new("pbpaste").output().ok()?;
        if !o.status.success() {
            return None;
        }
        return String::from_utf8(o.stdout).ok().filter(|s| !s.is_empty());
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        for (cmd, args) in [
            ("wl-paste", vec!["-n"]),
            ("xclip", vec!["-o", "-selection", "clipboard"]),
            ("xsel", vec!["-b"]),
        ] {
            if let Ok(o) = std::process::Command::new(cmd).args(&args).output() {
                if o.status.success() {
                    if let Ok(s) = String::from_utf8(o.stdout) {
                        if !s.is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
        }
        None
    }
}

/// 给输入框挂一个右键菜单：粘贴 / 复制全部 / 清空。
fn input_context_menu(resp: &egui::Response, text: &mut String, multiline: bool) {
    resp.context_menu(|ui| {
        ui.set_min_width(120.0);
        if ui.button("粘贴").clicked() {
            if let Some(t) = clipboard_text() {
                // TextEdit 已消费本帧事件，直接替换选区并更新字符光标。
                let mut state = egui::TextEdit::load_state(ui.ctx(), resp.id).unwrap_or_default();
                let selection = state.cursor.char_range().map(|r| r.primary.index.min(r.secondary.index)..r.primary.index.max(r.secondary.index));
                let pos = paste_text(text, &t, multiline, selection);
                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(pos),
                )));
                state.store(ui.ctx(), resp.id);
                resp.request_focus();
            }
            ui.close_menu();
        }
        if ui.button("复制全部").clicked() {
            ui.ctx().copy_text(text.clone());
            ui.close_menu();
        }
        ui.separator();
        if ui.button("清空").clicked() {
            text.clear();
            ui.close_menu();
        }
    });
}

fn paste_text(text: &mut String, value: &str, multiline: bool, selection: Option<std::ops::Range<usize>>) -> usize {
    if !multiline {
        *text = value.lines().next().unwrap_or("").trim().trim_matches('"').to_owned();
        return text.chars().count();
    }
    let count = text.chars().count();
    let range = selection.unwrap_or(count..count);
    let offset = |i| text.char_indices().nth(i).map_or(text.len(), |(n, _)| n);
    let bytes = offset(range.start)..offset(range.end);
    let value = value.replace("\r\n", "\n").replace('\r', "\n");
    text.replace_range(bytes, &value);
    range.start.min(count) + value.chars().count()
}

#[derive(Clone, Default)]
struct DoneInfo {
    ok: usize,
    failed: usize,
    outdir: String,
}

struct App {
    repos: String,
    token: String,
    outdir: String,
    verify: bool,
    latest_only: bool,
    include_pre: bool,

    rows: Vec<Row>,
    errors: Vec<String>,
    scanning: bool,

    routes: Vec<Route>,
    probing: bool,

    prog: Option<Arc<Mutex<Vec<FileProg>>>>,
    cancel: Arc<AtomicBool>,
    job_done: Arc<AtomicBool>,
    job_started: Option<Instant>,
    job_reported: bool,

    status: String,
    show_routes: bool,
    /// 线路面板里手动点亮的线路前缀（None = 自动挑最快的）
    prefer: Option<String>,
    /// 正在后台更新线路池 / 上一次更新的结果提示
    pool_busy: bool,
    pool_msg: String,
    /// 首帧把本地缓存顶上，过期才联网
    pool_boot: bool,
    pending_download: bool,
    icon_tex: Option<egui::TextureHandle>,
    /// 顶栏 GitHub 小图标
    gh_tex: Option<egui::TextureHandle>,
    /// 检测更新状态 + 后台结果通道
    upd: Upd,
    /// 启动后自动查一次，免得用户不知道有这个功能
    upd_checked: Option<Instant>,
    upd_rx: Option<Receiver<Result<(String, String), String>>>,
    /// 引流小卡片的自动关闭时刻（None = 不显示）
    toast_until: Option<Instant>,
    /// 说明浮层：鼠标从何时起停在某条说明上 / 卡片最终摆在哪（固定后不跟着鼠标抖）
    tip_wait: Option<(&'static str, Instant)>,
    tip_pos: Option<egui::Pos2>,
    /// 截图自查用：RO_TIP=pre|token|latest
    tip_force: Option<String>,
    /// 上次没下完的任务（断点续传）
    pending: Vec<(Meta, u64)>,
    show_pending: bool,
    /// 上一次看到的保存目录，用来发现用户换了目录
    outdir_seen: String,
    /// 一轮下载结束后弹出的「是否打开文件夹」询问
    done_info: Option<DoneInfo>,
    /// 「全部下载」的二次确认：点下去先弹框，确认了才真的全勾 + 开跑。
    /// 存的是（文件数, 总字节），弹框里要把这两个数说清楚。
    confirm_all: Option<(usize, u64)>,
    demo_start: bool,
    scroll_top: bool,
    demo: bool,

    /// 列宽（平台 / 大小 / 状态；文件名吃掉剩下的宽度）
    col_plat: f32,
    col_size: f32,
    col_stat: f32,
    /// 折叠起来的仓库组
    collapsed: std::collections::HashSet<String>,
    /// 仓库 -> 正在查看的版本（点版本下拉切换）
    active_tag: std::collections::HashMap<String, String>,
    /// 设置落盘用：签名没变就不写盘
    settings_sig: String,
    settings_dirty_at: Option<Instant>,
    /// 窗口几何（每帧从系统读，关窗时落盘）
    geo_w: f32,
    geo_h: f32,
    geo_x: Option<f32>,
    geo_y: Option<f32>,
    geo_max: bool,

    tx: Sender<Msg>,
    rx: Receiver<Msg>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_fonts(&cc.egui_ctx);
        apply_style(&cc.egui_ctx);
        let (tx, rx) = channel();
        let demo = std::env::var("RO_DEMO").is_ok();
        // 演示/截图时去掉 tooltip 的静止等待，方便把说明框截下来
        if demo {
            cc.egui_ctx.style_mut(|s| {
                s.interaction.tooltip_delay = 0.0;
                s.interaction.show_tooltips_only_when_still = false;
            });
        }
        let gh_tex = Some(cc.egui_ctx.load_texture(
            "gh-mark",
            egui::ColorImage::from_rgba_unmultiplied([64, 64], GH_ICON_RGBA),
            egui::TextureOptions::LINEAR,
        ));
        let icon_tex = Some(cc.egui_ctx.load_texture(
            "app-icon",
            egui::ColorImage::from_rgba_unmultiplied(
                [256, 256],
                include_bytes!("../assets/icon.rgba").as_slice(),
            ),
            egui::TextureOptions::NEAREST,
        ));
        // 上次关窗口时保存的设置：保存目录、窗口几何、列宽、折叠状态
        let saved = Settings::load();
        let outdir = if let Ok(p) = std::env::var("RO_OUTDIR") {
            // 自测/截图时用指定目录
            p
        } else if demo {
            // 演示/自测时落到临时目录，避免污染真实桌面
            std::env::temp_dir()
                .join("release-organizer-demo")
                .to_string_lossy()
                .to_string()
        } else if !saved.outdir.trim().is_empty() {
            // 用户上次选的目录优先，重启后不要退回默认
            saved.outdir.clone()
        } else {
            default_outdir()
        };
        // 启动先看一眼保存目录里有没有上次没下完的，有就在列表上方给「继续下载」
        let pending = scan_pending(&outdir);
        let outdir_dbg = outdir.clone();
        let has_pending = !pending.is_empty();
        let status = if has_pending {
            format!(
                "上次有 {} 个文件没下完，点上方「继续下载」接着下。",
                pending.len()
            )
        } else {
            "填入仓库地址后点「扫描 Release」。".into()
        };
        // 截图自查用：RO_FAKE=1 摆一个「正在下载」的进度快照，
        // 免得每次都要真跑一遍下载才能看到底部总速度、状态列这些。
        let fake = std::env::var("RO_FAKE").ok();
        Self {
            repos: if demo {
                "sharkdp/bat\nmicrosoft/PowerToys".to_string()
            } else {
                saved.repos.clone()
            },
            token: String::new(),
            outdir,
            verify: saved.verify,
            latest_only: if std::env::var("RO_ALLVER").is_ok() {
                false
            } else {
                saved.latest_only
            },
            include_pre: saved.include_pre,
            rows: Vec::new(),
            errors: Vec::new(),
            scanning: false,
            routes: Vec::new(),
            probing: false,
            prog: fake.as_ref().map(|k| fake_prog(k)),
            cancel: Arc::new(AtomicBool::new(false)),
            job_done: Arc::new(AtomicBool::new(fake.is_none())),
            job_started: fake
                .as_ref()
                .map(|_| Instant::now() - Duration::from_secs(32)),
            job_reported: true,
            status,
            show_routes: false,
            prefer: None,
            pool_busy: false,
            pool_msg: String::new(),
            pool_boot: false,
            pending_download: false,
            icon_tex,
            gh_tex,
            upd: Upd::Idle,
            upd_checked: None,
            upd_rx: None,
            toast_until: None,
            tip_wait: None,
            tip_pos: None,
            tip_force: std::env::var("RO_TIP").ok(),
            pending,
            show_pending: has_pending,
            outdir_seen: outdir_dbg.clone(),
            done_info: if std::env::var("RO_DIALOG").map(|v| v != "all").unwrap_or(false) {
                // 截图自查用：直接摆出「下载完成」询问框
                Some(DoneInfo {
                    ok: 3,
                    failed: 0,
                    outdir: outdir_dbg.clone(),
                })
            } else {
                None
            },
            // 截图自查用：RO_DIALOG=all 直接把「全部下载」确认框摆出来
            // （0 表示「按当前列表实时取」，扫描完才拿得到真实数字）
            confirm_all: if std::env::var("RO_DIALOG").map(|v| v == "all").unwrap_or(false) {
                Some((0, 0))
            } else {
                None
            },
            demo_start: demo,
            scroll_top: false,
            demo,
            col_plat: saved.col_plat,
            col_size: saved.col_size,
            col_stat: saved.col_stat,
            collapsed: saved.collapsed.iter().cloned().collect(),
            active_tag: saved.tags.iter().cloned().collect(),
            settings_sig: String::new(),
            settings_dirty_at: None,
            geo_w: saved.win_w,
            geo_h: saved.win_h,
            geo_x: saved.win_x,
            geo_y: saved.win_y,
            geo_max: saved.win_max,
            tx,
            rx,
        }
    }

    /// 当前该落盘的全部偏好 —— 拼成一个字符串比较，变了才写盘
    fn settings_now(&self) -> Settings {
        let mut tags: Vec<(String, String)> = self
            .active_tag
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        tags.sort();
        let mut collapsed: Vec<String> = self.collapsed.iter().cloned().collect();
        collapsed.sort();
        Settings {
            outdir: self.outdir.clone(),
            repos: self.repos.clone(),
            verify: self.verify,
            latest_only: self.latest_only,
            include_pre: self.include_pre,
            win_w: self.geo_w,
            win_h: self.geo_h,
            win_x: self.geo_x,
            win_y: self.geo_y,
            win_max: self.geo_max,
            col_plat: self.col_plat,
            col_size: self.col_size,
            col_stat: self.col_stat,
            collapsed,
            tags,
            ..Settings::default()
        }
    }

    /// 有改动就攒一下再写：拖动列宽时每帧都写盘既浪费又伤磁盘
    fn flush_settings(&mut self, force: bool) {
        // 演示/截图模式不落盘：它用的是临时目录，写进去会把真实配置带跑偏
        if self.demo {
            return;
        }
        let st = self.settings_now();
        let sig = format!(
            "{}|{}|{}{}|{:.0}/{:.0}/{:.0}|{}|{:?}",
            st.outdir,
            st.repos,
            (st.latest_only as u8) + 2 * (st.verify as u8),
            st.include_pre as u8,
            st.col_plat,
            st.col_size,
            st.col_stat,
            st.collapsed.join(","),
            st.tags
        );        if sig == self.settings_sig && !force {
            return;
        }
        let wait = self.settings_dirty_at.map(|t| t.elapsed());
        if !force {
            match wait {
                Some(d) if d >= Duration::from_millis(900) => {}
                _ => {
                    self.settings_dirty_at.get_or_insert_with(Instant::now);
                    return;
                }
            }
        }
        st.save();
        self.settings_sig = sig;
        self.settings_dirty_at = None;
    }

    fn start_scan(&mut self, ctx: &egui::Context) {
        let mut repos: Vec<String> = Vec::new();
        for line in self.repos.lines() {
            let n = normalize_repo(line);
            if !n.is_empty() && !repos.contains(&n) {
                repos.push(n);
            }
        }
        if repos.is_empty() {
            self.errors = vec!["请至少填写一个仓库，格式 owner/repo".into()];
            return;
        }
        self.scanning = true;
        self.errors.clear();
        self.rows.clear();
        self.status = format!("正在读取 {} 个仓库的 Release…", repos.len());

        let tx = self.tx.clone();
        let token = self.token.trim().to_string();
        let include_pre = self.include_pre;
        let latest_only = self.latest_only;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (rows, errors) = scan_repos(&repos, &token, include_pre, latest_only);
            let _ = tx.send(Msg::Scan(rows, errors));
            ctx.request_repaint();
        });
    }

    fn start_probe(&mut self, ctx: &egui::Context) {
        // 用体积最大的那个文件来测速，更能反映真实吞吐
        let url = match self.rows.iter().max_by_key(|r| r.size) {
            Some(r) => r.url.clone(),
            None => return,
        };
        self.probing = true;
        self.status = "正在测试各条线路的速度…".into();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let routes = probe_routes(&url);
            let _ = tx.send(Msg::Routes(routes));
            ctx.request_repaint();
        });
    }

    /// 后台拉一次线路池（force=true 无视 12 小时缓存），结果通过 Msg::Pool 回来
    fn update_pool(&mut self, ctx: &egui::Context) {
        if self.pool_busy {
            return;
        }
        self.pool_busy = true;
        self.pool_msg = "正在更新线路池…".into();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let info = refresh_pool(true);
            let res = if info.routes.is_empty() {
                Err("拉取失败，可能网络不通".to_string())
            } else {
                Ok((info.routes.len(), info.source.clone(), info.ver, info.updated.clone()))
            };
            let _ = tx.send(Msg::Pool(res));
            ctx.request_repaint();
        });
    }

    fn route_pairs(&self) -> Vec<(String, String)> {
        let mut list: Vec<Route> = self.routes.iter().filter(|r| r.ok).cloned().collect();
        let night = accelerate::peak();
        list.sort_by_cached_key(|r| std::cmp::Reverse(accelerate::score(&r.prefix, r.speed, night) as u64));
        let mut pairs: Vec<(String, String)> =
            list.into_iter().map(|r| (r.name, r.prefix)).collect();
        // 本次没测到的线路照样留在队里：没测速数据时按历史健康度排，
        // 测过速的排前面、其余按历史分数垫后（某个镜像只是这一下超时，不该整轮丢掉）
        let mut rest: Vec<(String, String)> = all_routes()
            .into_iter()
            .filter(|(_, p)| !pairs.iter().any(|(_, x)| x == p))
            .collect();
        rest.sort_by(|a, b| {
            accelerate::score(&b.1, route_score(&b.1), night)
                .partial_cmp(&accelerate::score(&a.1, route_score(&a.1), night))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        pairs.extend(rest);
        // 用户在线路面板里点亮的线路排最前；它挂了也会自动落到下一条
        if let Some(pref) = &self.prefer {
            if let Some(i) = pairs.iter().position(|(_, p)| p == pref) {
                let one = pairs.remove(i);
                pairs.insert(0, one);
            }
        }
        // 冷却中的线路沉底：全在冷却时才轮到它们兜底
        let (cooling, hot): (Vec<_>, Vec<_>) =
            pairs.into_iter().partition(|(_, p)| route_cooling(p));
        let mut pairs = hot;
        pairs.extend(cooling);
        // 兜底：镜像全挂时直连是最后一根稻草。测速只读 1MB，那一下超时
        // 不代表整包下不动，所以直连永远留在队尾再试一次。
        if !pairs.iter().any(|(_, p)| p.is_empty()) {
            pairs.push(("直连（兜底）".to_string(), String::new()));
        }
        pairs
    }

    fn start_download(&mut self) {
        // 列表按「仓库 → 版本」分组，下载时不再重排：
        // 以前把选中的行挪到最前面，是为了让进度快照的索引对得上，
        // 现在进度按文件名（target）匹配，分组结构可以原样保留。
        self.refresh_resume();
        self.scroll_top = true;
        let mut selected: Vec<Row> = self.rows.iter().filter(|r| r.selected).cloned().collect();
        for r in &mut selected { r.verify = self.verify; }
        if selected.is_empty() {
            self.errors = vec!["请至少勾选一个文件".into()];
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&self.outdir) {
            self.errors = vec![format!("输出目录不可写：{}", e)];
            return;
        }
        self.errors.clear();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.job_done = Arc::new(AtomicBool::new(false));
        let prog = Arc::new(Mutex::new(Vec::new()));
        self.prog = Some(prog.clone());
        self.job_started = Some(Instant::now());
        self.job_reported = false;
        let resumed: Vec<&Row> = selected.iter().filter(|r| r.resume > 0).collect();
        let resume_bytes: u64 = resumed.iter().map(|r| r.resume).sum();
        self.status = if resume_bytes > 0 {
            format!(
                "开始下载 {} 个文件，其中 {} 个从断点续传（已下 {}）…",
                selected.len(),
                resumed.len(),
                fmt_size(resume_bytes)
            )
        } else {
            format!("开始下载 {} 个文件…", selected.len())
        };
        // 下载一开始就浮出小卡片，8 秒后自己收起来
        self.toast_until = Some(Instant::now() + Duration::from_secs(8));

        let routes = self.route_pairs();
        spawn_download(
            selected,
            self.outdir.clone(),
            routes,
            prog,
            self.cancel.clone(),
            self.job_done.clone(),
        );
    }

    /// 重新统计每个文件在磁盘上的断点字节数（换目录、下载结束后都要刷一次）
    fn refresh_resume(&mut self) {
        let root = PathBuf::from(&self.outdir);
        for r in self.rows.iter_mut() {
            if r.repo.is_empty() || r.folder.is_empty() {
                r.resume = 0;
                continue;
            }
            let dir = root.join(repo_short(&r.repo)).join(&r.folder);
            let have = part_bytes(&dir, &r.target);
            r.resume = if r.size > 0 {
                have.min(r.size)
            } else {
                have
            };
        }
    }

    /// 接着上次的断点下：把未完成任务直接变成这次的文件列表
    fn start_resume(&mut self) {
        let items = std::mem::take(&mut self.pending);
        let mut rows: Vec<Row> = Vec::new();
        for (m, have) in items {
            rows.push(Row {
                repo: m.repo,
                tag: m.tag,
                intro: m.intro,
                digest: m.digest,
                verify: true,
                asset: m.asset,
                folder: m.folder,
                arch: String::new(),
                size: m.size,
                url: m.url,
                target: m.target,
                selected: true,
                resume: have,
                rank: 0,
            });
        }
        if rows.is_empty() {
            self.show_pending = false;
            return;
        }
        self.show_pending = false;
        self.rows = rows;
        self.status = format!("继续下载 {} 个未完成的文件…", self.rows.len());
        self.start_download();
    }

    /// 丢弃所有断点（用户主动清场）
    fn drop_pending(&mut self) {
        let root = PathBuf::from(&self.outdir);
        for (m, _) in std::mem::take(&mut self.pending) {
            let dir = root.join(repo_short(&m.repo)).join(&m.folder);
            clear_parts(&dir, &m.target);
            let _ = std::fs::remove_file(meta_path(&dir, &m.target));
        }
        self.show_pending = false;
        self.refresh_resume();
        self.status = "已清理断点，下次重新开始下载。".into();
    }

    fn progress_snapshot(&self) -> Option<Vec<FileProg>> {
        self.prog
            .as_ref()
            .and_then(|p| p.lock().ok().map(|v| v.clone()))
    }

    fn selected_count(&self) -> usize {
        self.rows.iter().filter(|r| r.selected).count()
    }

    fn overall(&self) -> (usize, usize, f32) {
        match self.progress_snapshot() {
            Some(s) => {
                let total = s.len();
                let done = s
                    .iter()
                    .filter(|p| p.status == "完成" || p.status == "失败" || p.status == "已取消")
                    .count();
                // 进度按「字节」算，不按「完成了几个文件」算。
                //
                // 按文件算的话：3 个文件在前两个下完之前一直是 0%，下完第一个
                // 才「啪」跳到 33% —— 用户看到的是一根不动的条，还以为卡死了。
                // 按字节算从第一个字节开始就往前走，这才是「全程都有进度」。
                let bytes_total: u64 = s.iter().map(|p| p.total).sum();
                let bytes_recv: u64 = s
                    .iter()
                    .map(|p| if p.total > 0 { p.received.min(p.total) } else { p.received })
                    .sum();
                let frac = if bytes_total > 0 {
                    bytes_recv as f32 / bytes_total as f32
                } else if total > 0 {
                    // 连体积都还没拿到（极少数：服务端没给 Content-Length）
                    done as f32 / total as f32
                } else {
                    0.0
                };
                (done, total, frac.clamp(0.0, 1.0))
            }
            None => (0, 0, 0.0),
        }
    }

    /// 整体已下字节 / 总字节，用来在进度条下面写「1.2 GB / 3.4 GB」
    fn bytes_overall(&self) -> (u64, u64) {
        match self.progress_snapshot() {
            Some(s) => {
                let need: u64 = s.iter().map(|p| p.total).sum();
                let recv: u64 = s
                    .iter()
                    .map(|p| if p.total > 0 { p.received.min(p.total) } else { p.received })
                    .sum();
                (recv, need)
            }
            None => (0, 0),
        }
    }

    /// 所有任务已下载字节之和
    fn received_all(&self) -> u64 {
        self.progress_snapshot()
            .map(|s| s.iter().map(|p| p.received).sum())
            .unwrap_or(0)
    }
}

fn default_outdir() -> String {
    // 默认放桌面；取不到桌面就退回程序所在目录
    let home = std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok());
    if let Some(home) = home {
        let desktop = PathBuf::from(&home).join("Desktop");
        if desktop.is_dir() {
            return desktop.to_string_lossy().to_string();
        }
        let one_drive = PathBuf::from(&home).join("OneDrive").join("Desktop");
        if one_drive.is_dir() {
            return one_drive.to_string_lossy().to_string();
        }
        let downloads = PathBuf::from(&home).join("Downloads");
        if downloads.is_dir() {
            return downloads.to_string_lossy().to_string();
        }
        if PathBuf::from(&home).is_dir() {
            return home;
        }
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    exe_dir.to_string_lossy().to_string()
}

/// 弹出系统文件夹选择框
#[cfg(target_os = "windows")]
fn pick_folder() -> Option<String> {
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
        BROWSEINFOW,
    };

    let title: Vec<u16> = "选择下载保存位置\0".encode_utf16().collect();
    let mut display = [0u16; 260];
    let mut out = None;
    unsafe {
        let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.hwndOwner = std::ptr::null_mut();
        bi.pidlRoot = std::ptr::null_mut();
        bi.pszDisplayName = display.as_mut_ptr();
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let pidl = SHBrowseForFolderW(&bi);
        if !pidl.is_null() {
            let mut buf = [0u16; 260];
            if SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0 {
                let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
                out = Some(String::from_utf16_lossy(&buf[..len]));
            }
            CoTaskMemFree(pidl as *const core::ffi::c_void);
        }
        if hr >= 0 {
            CoUninitialize();
        }
    }
    out
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn pick_folder() -> Option<String> {
    None
}

/// macOS 没有 SHBrowseForFolder，借用系统自带的 osascript 弹「选择文件夹」
#[cfg(target_os = "macos")]
fn pick_folder() -> Option<String> {
    let script = "POSIX path of (choose folder with prompt \"选择下载保存位置\")";
    let out = std::process::Command::new("osascript")
        .args(["-e", script])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // choose folder 返回的 POSIX 路径带结尾斜杠，去掉它（根目录除外）
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// 自定义「粗体家族」名字：给标题与按钮用更厚实的字重
const FONT_BOLD: &str = "px-bold";

fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name(FONT_BOLD.into())
}

/// 粗体字（用于标题、按钮、数字）
fn px(size: f32) -> egui::FontId {
    egui::FontId::new(size, bold_family())
}

/// 常规字（用于正文、说明）
fn pr(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Proportional)
}

/// 各平台的中文字体候选（按优先级）。找不到就退回 egui 自带字体，
/// 界面能开但中文会显示成方块，所以这里把系统常见的中文字体都列上。
fn font_lists() -> (Vec<&'static str>, Vec<&'static str>) {
    #[cfg(target_os = "windows")]
    {
        (
            vec![
                "C:/Windows/Fonts/MiSans-Regular.ttf",
                "C:/Windows/Fonts/Deng.ttf",
                "C:/Windows/Fonts/simhei.ttf",
                "C:/Windows/Fonts/msyh.ttc",
                "C:/Windows/Fonts/simsun.ttc",
            ],
            vec![
                "C:/Windows/Fonts/MiSans-Demibold.ttf",
                "C:/Windows/Fonts/MiSans-Semibold.ttf",
                "C:/Windows/Fonts/Dengb.ttf",
                "C:/Windows/Fonts/msyhbd.ttc",
                "C:/Windows/Fonts/simhei.ttf",
            ],
        )
    }
    #[cfg(target_os = "macos")]
    {
        (
            vec![
                // 苹方：10.11 起系统自带，简繁都覆盖
                "/System/Library/Fonts/PingFang.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/System/Library/Fonts/STHeiti Light.ttc",
                "/System/Library/Fonts/Supplemental/Songti.ttc",
                "/Library/Fonts/Arial Unicode.ttf",
            ],
            vec![
                // 没有独立的「粗体」中文字体文件，用黑体中黑代替
                "/System/Library/Fonts/STHeiti Medium.ttc",
                "/System/Library/Fonts/PingFang.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
            ],
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        (
            vec![
                "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            ],
            vec![
                "/usr/share/fonts/truetype/noto/NotoSansCJK-Bold.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            ],
        )
    }
}

fn install_fonts(ctx: &egui::Context) {
    // 正文优先「几何现代」的无衬线，粗体再单独挂一套
    let (regular, heavy) = font_lists();

    let mut fonts = egui::FontDefinitions::default();
    let mut has_body = false;
    for path in &regular {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("body".to_owned(), egui::FontData::from_owned(bytes));
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .insert(0, "body".to_owned());
            }
            has_body = true;
            break;
        }
    }

    // 粗体家族：找不到粗体时退化成正文家族，保证 FontId 一定存在
    let mut fam: Vec<String> = Vec::new();
    for path in &heavy {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("heavy".to_owned(), egui::FontData::from_owned(bytes));
            fam.push("heavy".to_owned());
            break;
        }
    }
    if let Some(list) = fonts.families.get(&egui::FontFamily::Proportional).cloned() {
        fam.extend(list);
    }
    if fam.is_empty() {
        fam.push("body".to_owned());
    }
    fonts.families.insert(bold_family(), fam);
    let _ = has_body;
    ctx.set_fonts(fonts);
}

/// 无界面自检：扫描 → 线路测速 → 下载，用于发布前验证
fn selftest() {
    let out = PathBuf::from("_selftest_out");
    let _ = std::fs::create_dir_all(&out);

    println!("[1/3] 扫描 sharkdp/bat …");
    let repos = vec!["sharkdp/bat".to_string()];
    let (rows, errors) = scan_repos(&repos, "", false, true);
    println!("  文件数={} 错误={:?}", rows.len(), errors);
    for r in rows.iter().take(3) {
        println!("  - {}  ->  {}", r.asset, r.target);
    }
    if rows.is_empty() {
        println!("扫描为空，终止");
        return;
    }

    println!("[2/3] 线路测速 …");
    let routes = probe_routes(&rows[0].url);
    let mut sorted = routes.clone();
    sorted.sort_by(|a, b| {
        b.speed
            .partial_cmp(&a.speed)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for r in &sorted {
        println!("  {:<14} ok={:<5} {}", r.name, r.ok, fmt_speed(r.speed));
    }

    println!("[3/3] 下载 2 个文件 …");
    let mut pairs: Vec<(String, String)> = sorted
        .iter()
        .filter(|r| r.ok)
        .map(|r| (r.name.clone(), r.prefix.clone()))
        .collect();
    if pairs.is_empty() {
        pairs.push(("直连".to_string(), String::new()));
    }

    let sel: Vec<Row> = rows.iter().take(2).cloned().collect();
    let prog = Arc::new(Mutex::new(Vec::new()));
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    spawn_download(
        sel,
        out.to_string_lossy().to_string(),
        pairs,
        prog.clone(),
        cancel,
        done.clone(),
    );
    let t0 = Instant::now();
    while !done.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(150) {
        std::thread::sleep(Duration::from_millis(300));
    }
    if let Ok(v) = prog.lock() {
        for p in v.iter() {
            println!(
                "  {} | {} | {}/{} | {}",
                p.status, p.folder, p.received, p.total, p.error
            );
        }
    }
    println!("自检结束，用时 {} 秒", t0.elapsed().as_secs());
}

fn open_path(path: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

/// 用系统默认浏览器打开网址
fn open_url(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// 无窗口校验中文字形是否可用（排查「界面显示方块」用）
fn font_check() {
    let ctx = egui::Context::default();
    install_fonts(&ctx);
    ctx.begin_pass(egui::RawInput::default());
    let sample = "下载整理工具仓库扫描选择线路测速开始完成失败放弃已选文件大小保存目录";
    for (name, id) in [
        ("常规", pr(15.0)),
        ("粗体", px(15.0)),
    ] {
        let ok = ctx.fonts(|f| f.has_glyphs(&id, sample));
        let missing: String = sample
            .chars()
            .filter(|c| !ctx.fonts(|f| f.has_glyph(&id, *c)))
            .collect();
        println!("[{}] 中文字形可用: {} 缺失: [{}]", name, ok, missing);
    }
}

fn apply_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    v.override_text_color = Some(TEXT);
    v.panel_fill = BG;
    v.window_fill = PAPER;
    // 输入区域底色（暖白，配米色底）
    v.extreme_bg_color = egui::Color32::from_rgb(255, 249, 236);
    v.faint_bg_color = egui::Color32::from_rgb(255, 247, 231);
    v.selection.bg_fill = egui::Color32::from_rgb(255, 214, 130);
    v.selection.stroke = egui::Stroke::new(2.0, INK);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(2.0, INK);
    v.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.5, TEXT);
    // 未交互：白纸底 + 墨线描边
    v.widgets.inactive.bg_fill = PAPER;
    v.widgets.inactive.weak_bg_fill = SOFT;
    v.widgets.inactive.bg_stroke = egui::Stroke::new(2.0, INK);
    v.widgets.inactive.fg_stroke = egui::Stroke::new(1.5, TEXT);
    // 悬停：蜜瓜色
    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(255, 244, 222);
    v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(255, 244, 222);
    v.widgets.hovered.bg_stroke = egui::Stroke::new(2.5, INK);
    v.widgets.hovered.fg_stroke = egui::Stroke::new(1.5, TEXT);
    // 按下
    v.widgets.active.bg_fill = egui::Color32::from_rgb(255, 226, 190);
    v.widgets.active.weak_bg_fill = egui::Color32::from_rgb(255, 226, 190);
    v.widgets.active.bg_stroke = egui::Stroke::new(2.5, INK);
    v.widgets.active.fg_stroke = egui::Stroke::new(1.5, INK);
    v.window_stroke = egui::Stroke::new(2.5, INK);
    v.window_rounding = egui::Rounding::same(0.0);
    v.menu_rounding = egui::Rounding::same(0.0);
    // 说明浮层也用像素风：硬直角 + 不要柔和投影
    v.popup_shadow = egui::epaint::Shadow::NONE;
    v.window_shadow = egui::epaint::Shadow::NONE;
    ctx.set_visuals(v);

    let mut s = (*ctx.style()).clone();
    // 字号整体上调，标题与按钮用粗体家族
    s.text_styles = [
        (
            egui::TextStyle::Heading,
            egui::FontId::new(22.0, bold_family()),
        ),
        (egui::TextStyle::Body, pr(15.0)),
        (egui::TextStyle::Monospace, egui::FontId::new(14.0, egui::FontFamily::Monospace)),
        (egui::TextStyle::Button, px(16.0)),
        (egui::TextStyle::Small, pr(13.0)),
    ]
    .into();

    s.spacing.item_spacing = egui::vec2(10.0, 10.0);
    s.spacing.button_padding = egui::vec2(14.0, 9.0);
    s.spacing.interact_size.y = 30.0;
    s.spacing.scroll = egui::style::ScrollStyle::solid();
    s.spacing.scroll.bar_width = 12.0;
    s.spacing.scroll.bar_inner_margin = 3.0;
    s.spacing.scroll.bar_outer_margin = 3.0;
    s.spacing.scroll.handle_min_length = 30.0;
    s.spacing.scroll.floating = false;
    s.visuals.widgets.inactive.fg_stroke.color = TEXT;
    // 表格斑马纹：极浅的米色
    s.visuals.striped = true;
    ctx.set_style(s);
}

// ---------------------------------------------------------------- 界面绘制

// ---------------------------------------------------------------- 像素风设计系统

const INK: egui::Color32 = egui::Color32::from_rgb(26, 30, 48);
const CREAM: egui::Color32 = egui::Color32::from_rgb(255, 243, 220);
const PAPER: egui::Color32 = egui::Color32::from_rgb(255, 253, 247);
const CORAL: egui::Color32 = egui::Color32::from_rgb(255, 106, 61);
const CORAL_HI: egui::Color32 = egui::Color32::from_rgb(255, 139, 100);
const MINT: egui::Color32 = egui::Color32::from_rgb(46, 211, 165);
const SUN: egui::Color32 = egui::Color32::from_rgb(255, 201, 60);

const BG: egui::Color32 = CREAM;
const TEXT: egui::Color32 = INK;
const TEXT2: egui::Color32 = egui::Color32::from_rgb(138, 122, 100);
const SOFT: egui::Color32 = egui::Color32::from_rgb(255, 240, 214);
/// 像素风的「错位实心影子」距离
const SH: f32 = 5.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BtnKind {
    Primary,
    Ghost,
    Danger,
}

/// 像素卡片：白纸底 + 3px 墨线硬边 + 右下错位实心影子
fn pixel_card<R>(ui: &mut egui::Ui, pad: egui::Vec2, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let idx = ui.painter().add(egui::Shape::Noop);
    let inner = egui::Frame::none()
        .fill(PAPER)
        .stroke(egui::Stroke::new(3.0, INK))
        .rounding(egui::Rounding::same(0.0))
        .inner_margin(egui::Margin::symmetric(pad.x, pad.y))
        .show(ui, add);
    let r = inner.response.rect;
    let shadow = egui::Rect::from_min_max(r.min + egui::vec2(SH, SH), r.max + egui::vec2(SH, SH));
    ui.painter().set(
        idx,
        egui::Shape::rect_filled(shadow, egui::Rounding::same(0.0), INK),
    );
    inner.inner
}

/// 自绘像素按钮：硬直角 + 墨线描边 + 按下位移
fn pixel_button(
    ui: &mut egui::Ui,
    text: &str,
    w: f32,
    h: f32,
    kind: BtnKind,
    enabled: bool,
) -> egui::Response {
    let fs = (h * 0.40).clamp(14.0, 19.0);
    let body_w = if w <= 0.0 {
        let tw = ui.fonts(|f| {
            f.layout_no_wrap(text.to_owned(), px(fs), TEXT)
                .size()
                .x
        });
        tw + 30.0
    } else {
        w
    };
    let (outer, resp) = ui.allocate_exact_size(
        egui::vec2(body_w + SH, h + SH),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let hovered = enabled && resp.hovered();
    let down = enabled && resp.is_pointer_button_down_on();
    let press = if down { 3.0 } else { 0.0 };

    let (fill, fg, stroke) = if !enabled {
        (
            egui::Color32::from_rgb(242, 222, 206),
            egui::Color32::from_rgb(158, 138, 122),
            egui::Stroke::new(2.5, egui::Color32::from_rgb(196, 176, 158)),
        )
    } else {
        match kind {
            BtnKind::Primary => (
                if hovered { CORAL_HI } else { CORAL },
                egui::Color32::WHITE,
                egui::Stroke::new(3.0, INK),
            ),
            BtnKind::Ghost => (
                if hovered { SUN } else { PAPER },
                INK,
                egui::Stroke::new(2.5, INK),
            ),
            BtnKind::Danger => (PAPER, CORAL, egui::Stroke::new(2.5, INK)),
        }
    };

    let body = egui::Rect::from_min_size(
        outer.min + egui::vec2(press, press),
        egui::vec2(body_w, h),
    );
    let p = ui.painter();
    if enabled {
        let sh = egui::Rect::from_min_size(body.min + egui::vec2(SH - press, SH - press), body.size());
        p.rect_filled(sh, egui::Rounding::same(0.0), INK);
    }
    p.rect(body, egui::Rounding::same(0.0), fill, stroke);
    p.text(
        body.center(),
        egui::Align2::CENTER_CENTER,
        text,
        px(fs),
        fg,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(egui::RichText::new(text).font(px(14.0)).color(TEXT2));
}

/// 像素风关闭按钮：20×20 小方块 + 墨线 X，
fn close_x(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    let hov = resp.hovered();
    let p = ui.painter();
    p.rect(
        rect,
        egui::Rounding::same(0.0),
        if hov { CORAL } else { PAPER },
        egui::Stroke::new(2.5, INK),
    );
    let c = rect.center();
    let col = if hov {
        egui::Color32::WHITE
    } else {
        INK
    };
    let d = 4.0;
    p.line_segment(
        [
            egui::pos2(c.x - d, c.y - d),
            egui::pos2(c.x + d, c.y + d),
        ],
        egui::Stroke::new(2.5, col),
    );
    p.line_segment(
        [
            egui::pos2(c.x + d, c.y - d),
            egui::pos2(c.x - d, c.y + d),
        ],
        egui::Stroke::new(2.5, col),
    );
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// 带说明的字段标签：底部一排 3px 小方块作为「可悬停」暗示
fn field_label_tip(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let font = px(14.0);
    let tw = ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), font.clone(), TEXT2)
            .size()
            .x
    });
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(tw + 2.0, 32.0), egui::Sense::hover());
    let p = ui.painter();
    p.text(
        egui::pos2(rect.left(), rect.center().y - 2.0),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        TEXT2,
    );
    let y = rect.center().y + 10.0;
    let mut x = rect.left();
    while x + 3.0 <= rect.left() + tw {
        p.rect_filled(
            egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(3.0, 2.5)),
            egui::Rounding::same(0.0),
            TEXT2,
        );
        x += 6.0;
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Help);
    }
    resp
}

/// 小节标题：珊瑚色像素方块 + 粗体标题
/// 自绘像素复选框（带可点击文字）
fn check_row(ui: &mut egui::Ui, checked: &mut bool, label: &str) -> egui::Response {
    let font = px(15.0);
    let box_s = 20.0;
    let text_w = if label.is_empty() {
        0.0
    } else {
        ui.fonts(|f| {
            f.layout_no_wrap(label.to_owned(), font.clone(), TEXT)
                .size()
                .x
        })
    };
    let w = box_s + if label.is_empty() { 0.0 } else { 9.0 + text_w };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click());
    let b = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - box_s / 2.0),
        egui::vec2(box_s, box_s),
    );
    let p = ui.painter();
    p.rect_filled(
        egui::Rect::from_min_size(b.min + egui::vec2(3.0, 3.0), b.size()),
        egui::Rounding::same(0.0),
        egui::Color32::from_rgb(228, 208, 180),
    );
    if *checked {
        p.rect(b, egui::Rounding::same(0.0), CORAL, egui::Stroke::new(2.5, INK));
        let c = b.center();
        p.add(egui::Shape::line(
            vec![
                egui::pos2(c.x - 5.0, c.y + 0.2),
                egui::pos2(c.x - 1.4, c.y + 4.0),
                egui::pos2(c.x + 5.4, c.y - 4.2),
            ],
            egui::Stroke::new(3.2, egui::Color32::WHITE),
        ));
    } else {
        p.rect(
            b,
            egui::Rounding::same(0.0),
            PAPER,
            egui::Stroke::new(2.5, INK),
        );
    }
    if !label.is_empty() {
        p.text(
            egui::pos2(b.right() + 9.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            font,
            TEXT,
        );
    }
    if resp.clicked() {
        *checked = !*checked;
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// 悬停说明：标题 + 正文
#[derive(Clone, Copy)]
struct Tip {
    title: &'static str,
    body: &'static str,
    anchor: egui::Rect,
}

/// 估算说明浮层高度，用于判断下方空间够不够
fn tip_est_height(body: &str) -> f32 {
    let lines = body.lines().count().max(1) as f32;
    lines * 21.0 + 62.0 + body.matches("\n\n").count() as f32 * 4.0
}

/// 自绘说明浮层（不依赖 egui 的 tooltip 状态机，位置和外观都可控）
fn show_tip(ctx: &egui::Context, tip: Tip, pos: egui::Pos2) {
    let w = 400.0;
    egui::Area::new(egui::Id::new("hover-tip"))
        .order(egui::Order::Tooltip)
        .fixed_pos(pos)
        .interactable(false)
        .show(ctx, |ui| {
            ui.set_max_width(w);
            pixel_card(ui, egui::vec2(14.0, 11.0), |ui| {
                ui.set_max_width(w - 32.0);
                ui.horizontal(|ui| {
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                    ui.painter()
                        .rect_filled(r, egui::Rounding::same(0.0), CORAL);
                    ui.add_space(1.0);
                    ui.label(egui::RichText::new(tip.title).font(px(15.5)).color(INK));
                });
                ui.add_space(7.0);
                for line in tip.body.lines() {
                    if line.trim().is_empty() {
                        ui.add_space(4.0);
                        continue;
                    }
                    // 数字/符号开头的是步骤行，用粗体突出
                    let is_step = line
                        .trim_start()
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_digit() || c == '·' || c == '✓' || c == '-')
                        .unwrap_or(false);
                    ui.label(
                        egui::RichText::new(line)
                            .font(if is_step { px(13.5) } else { pr(13.5) })
                            .color(if is_step { TEXT } else { TEXT2 }),
                    );
                }
            });
        });
}

/// 带悬停说明的复选框
fn check_row_tip(
    ui: &mut egui::Ui,
    checked: &mut bool,
    label: &str,
    title: &'static str,
    body: &'static str,
    out: &mut Option<Tip>,
) {
    let resp = check_row(ui, checked, label);
    if resp.hovered() {
        *out = Some(Tip {
            title,
            body,
            anchor: resp.rect,
        });
    }
}

/// 分段像素进度条
fn bar(ui: &mut egui::Ui, frac: f32, width: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let p = ui.painter();
    p.rect(
        rect,
        egui::Rounding::same(0.0),
        egui::Color32::from_rgb(255, 236, 208),
        egui::Stroke::new(2.0, INK),
    );
    let inner = rect.shrink(3.0);
    if inner.width() <= 4.0 || inner.height() <= 2.0 {
        return;
    }
    let gap = 2.0;
    let seg = 9.0;
    let n = (((inner.width() + gap) / (seg + gap)).floor() as usize).max(1);
    let total_w = n as f32 * seg + (n as f32 - 1.0) * gap;
    let x0 = inner.center().x - total_w / 2.0;
    let f = frac.clamp(0.0, 1.0);
    let lit = (f * n as f32).round() as usize;
    for i in 0..n {
        let x = x0 + i as f32 * (seg + gap);
        let r = egui::Rect::from_min_size(
            egui::pos2(x, inner.top()),
            egui::vec2(seg, inner.height()),
        );
        let col = if i < lit {
            if f >= 0.999 {
                MINT
            } else {
                CORAL
            }
        } else {
            // 未完成段与轨道同色，避免出现「梯子」状花纹
            egui::Color32::from_rgb(255, 236, 208)
        };
        p.rect_filled(r, egui::Rounding::same(0.0), col);
    }
}

/// 带墨线边框的输入框容器
fn input_box<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::none()
        .fill(egui::Color32::from_rgb(255, 249, 236))
        .stroke(egui::Stroke::new(2.5, INK))
        .rounding(egui::Rounding::same(0.0))
        .inner_margin(egui::Margin::symmetric(11.0, 8.0))
        .show(ui, add)
        .inner
}

fn pill(ui: &mut egui::Ui, text: &str, fg: egui::Color32, bg: egui::Color32) {
    let font = px(13.0);
    let tw = ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), font.clone(), fg)
            .size()
            .x
    });
    let (rect, _) = ui.allocate_exact_size(egui::vec2(tw + 18.0, 26.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect(
        rect,
        egui::Rounding::same(0.0),
        bg,
        egui::Stroke::new(2.0, INK),
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        fg,
    );
}

fn platform_badge(ui: &mut egui::Ui, folder: &str) {
    match folder {
        "Windows" => pill(
            ui,
            "Windows",
            egui::Color32::from_rgb(26, 84, 190),
            egui::Color32::from_rgb(214, 232, 255),
        ),
        "macOS" => pill(
            ui,
            "macOS",
            egui::Color32::from_rgb(10, 128, 100),
            egui::Color32::from_rgb(206, 245, 232),
        ),
        "Linux" => pill(
            ui,
            "Linux",
            egui::Color32::from_rgb(150, 92, 6),
            egui::Color32::from_rgb(255, 236, 190),
        ),
        "Android" => pill(
            ui,
            "Android",
            egui::Color32::from_rgb(58, 140, 60),
            egui::Color32::from_rgb(214, 245, 208),
        ),
        _ => pill(ui, "其他", TEXT2, SOFT),
    }
}

/// 可点击的像素小标签（顶部线路状态用）
/// 检测更新的状态机
#[derive(Clone)]
enum Upd {
    Idle,
    Busy,
    Latest,
    /// (最新版本号, Release 页面地址)
    Newer(String, String),
    Fail(String),
}

/// 把 v1.6.3 / 1.6.3 解析成可比较的三段版本号
fn parse_ver(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let mut it = s.split('.');
    let a: u32 = it.next()?.parse().ok()?;
    let b: u32 = it.next().unwrap_or("0").parse().ok()?;
    let third = it.next().unwrap_or("0");
    let digits: String = third.chars().take_while(|c| c.is_ascii_digit()).collect();
    let c: u32 = digits.parse().unwrap_or(0);
    Some((a, b, c))
}

/// 查这个仓库里最新的**桌面版** Release（扩展版是 ext-v 开头，跳过）。
/// 不能用 /releases/latest：那个会返回最近发布的那个，可能是扩展版。
fn fetch_latest_desktop() -> Result<(String, String), String> {
    let ag = agent(20);
    let v: Value = api_json(&ag, &format!("/repos/{}/releases?per_page=30", REPO_SLUG), "")?;
    newest_stable_desktop(&v)
}

fn newest_stable_desktop(v: &Value) -> Result<(String, String), String> {
    let arr = v.as_array().ok_or_else(|| "返回格式不对".to_string())?;
    let mut best: Option<((u32, u32, u32), String, String)> = None;
    for r in arr {
        if r["draft"].as_bool() == Some(true) || r["prerelease"].as_bool() == Some(true) {
            continue;
        }
        let tag = r["tag_name"].as_str().unwrap_or("");
        if !tag.starts_with('v') {
            continue;
        }
        let Some(ver) = parse_ver(tag) else { continue };
        if tag != format!("v{}.{}.{}", ver.0, ver.1, ver.2) { continue; }
        // 镜像只提供候选版本号，更新链接始终由本地构造。
        let page = format!("https://github.com/{REPO_SLUG}/releases/tag/{tag}");
        if best.as_ref().map_or(true, |b| ver > b.0) {
            best = Some((ver, tag.to_string(), page));
        }
    }
    best.map(|b| (b.1, b.2))
        .ok_or_else(|| "没找到桌面版 Release".to_string())
}

/// 可点击的线路标签：线路面板里点一下固定使用，再点取消
fn pill_click(
    ui: &mut egui::Ui,
    text: &str,
    fg: egui::Color32,
    bg: egui::Color32,
    on: bool,
) -> egui::Response {
    let font = px(13.0);
    let tw = ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), font.clone(), fg)
            .size()
            .x
    });
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(tw + 18.0, 26.0), egui::Sense::click());
    let hovered = resp.hovered();
    let fill = if on {
        egui::Color32::from_rgb(255, 236, 190)
    } else if hovered {
        egui::Color32::from_rgb(255, 247, 230)
    } else {
        bg
    };
    let p = ui.painter();
    p.rect(
        rect,
        egui::Rounding::same(0.0),
        fill,
        egui::Stroke::new(if on { 3.0 } else { 2.0 }, INK),
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        if on { INK } else { fg },
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn chip(
    ui: &mut egui::Ui,
    text: &str,
    fg: egui::Color32,
    bg: egui::Color32,
) -> egui::Response {
    let font = px(13.5);
    let tw = ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), font.clone(), fg)
            .size()
            .x
    });
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(tw + 24.0, 32.0), egui::Sense::click());
    let body = egui::Rect::from_min_size(rect.min, rect.size() - egui::vec2(3.0, 3.0));
    let p = ui.painter();
    p.rect_filled(
        egui::Rect::from_min_size(body.min + egui::vec2(3.0, 3.0), body.size()),
        egui::Rounding::same(0.0),
        INK,
    );
    p.rect(
        body,
        egui::Rounding::same(0.0),
        if resp.hovered() { SUN } else { bg },
        egui::Stroke::new(2.5, INK),
    );
    p.text(body.center(), egui::Align2::CENTER_CENTER, text, font, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// 顶栏的 B 站入口：像素风方按钮 + 手绘「小电视」图标。
///
/// 不用图片资源：图标就是几条线段加一个圆角矩形，
/// 缩放到 125% / 150% DPI 都不会糊，也不用为多套尺寸各准备一份 png。
fn bili_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::click());
    let body = egui::Rect::from_min_size(rect.min, rect.size() - egui::vec2(3.0, 3.0));
    let hot = resp.hovered();
    let bg = if hot {
        egui::Color32::from_rgb(251, 114, 153)
    } else {
        CREAM
    };
    let p = ui.painter();
    // 硬投影 + 2.5px 墨边，跟顶栏其他按钮一套
    p.rect_filled(
        egui::Rect::from_min_size(body.min + egui::vec2(3.0, 3.0), body.size()),
        egui::Rounding::same(0.0),
        INK,
    );
    p.rect(
        body,
        egui::Rounding::same(0.0),
        bg,
        egui::Stroke::new(2.5, INK),
    );
    // 图标线条：悬停时反白，在粉色底上更清楚
    let line = if hot { egui::Color32::WHITE } else { INK };
    let st = egui::Stroke::new(2.0, line);
    let c = body.center() + egui::vec2(0.0, 0.5);
    // 两根天线
    p.line_segment([c + egui::vec2(-6.5, -9.0), c + egui::vec2(-3.5, -5.6)], st);
    p.line_segment([c + egui::vec2(6.5, -9.0), c + egui::vec2(3.5, -5.6)], st);
    // 电视外框
    let tv = egui::Rect::from_center_size(c + egui::vec2(0.0, 1.6), egui::vec2(17.0, 11.5));
    p.rect(tv, egui::Rounding::same(3.0), bg, egui::Stroke::new(2.0, line));
    // 两只「眼睛」
    p.line_segment([c + egui::vec2(-4.0, 0.2), c + egui::vec2(-4.0, 2.6)], st);
    p.line_segment([c + egui::vec2(4.0, 0.2), c + egui::vec2(4.0, 2.6)], st);

    if hot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.on_hover_text("作者 B 站主页（点开新窗口）")
}

impl App {
    /// 顶栏右侧的「GitHub 图标 + 检测更新」。有新版本时点一下直接去 Release 页。
    fn gh_update_chip(&mut self, ui: &mut egui::Ui) {
        let (label, fg, bg) = match &self.upd {
            Upd::Busy => ("检测中…".to_string(), TEXT2, SOFT),
            Upd::Latest => (
                "已是最新".to_string(),
                egui::Color32::from_rgb(8, 116, 88),
                egui::Color32::from_rgb(206, 245, 232),
            ),
            Upd::Newer(v, _) => (
                format!("有新版本 {}", v),
                egui::Color32::from_rgb(176, 36, 28),
                egui::Color32::from_rgb(255, 226, 220),
            ),
            Upd::Fail(_) => (
                "检测失败，点此重试".to_string(),
                egui::Color32::from_rgb(150, 92, 6),
                egui::Color32::from_rgb(255, 236, 190),
            ),
            Upd::Idle => ("检测更新".to_string(), INK, CREAM),
        };
        let font = px(13.5);
        let tw = ui.fonts(|f| {
            f.layout_no_wrap(label.clone(), font.clone(), fg)
                .size()
                .x
        });
        let icon = 20.0;
        let w = 8.0 + icon + 7.0 + tw + 12.0;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 32.0), egui::Sense::click());
        let body = egui::Rect::from_min_size(rect.min, rect.size() - egui::vec2(3.0, 3.0));
        let p = ui.painter();
        p.rect_filled(
            egui::Rect::from_min_size(body.min + egui::vec2(3.0, 3.0), body.size()),
            egui::Rounding::same(0.0),
            INK,
        );
        p.rect(
            body,
            egui::Rounding::same(0.0),
            if resp.hovered() { SUN } else { bg },
            egui::Stroke::new(2.5, INK),
        );
        if let Some(tex) = &self.gh_tex {
            let ir = egui::Rect::from_center_size(
                egui::pos2(body.left() + 8.0 + icon / 2.0, body.center().y),
                egui::vec2(icon, icon),
            );
            p.image(
                tex.id(),
                ir,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        p.text(
            egui::pos2(body.left() + 8.0 + icon + 7.0, body.center().y),
            egui::Align2::LEFT_CENTER,
            &label,
            font.clone(),
            fg,
        );
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let tip = match &self.upd {
            Upd::Newer(_, url) => format!("点击打开下载页：{}", url),
            Upd::Fail(e) => format!("上次检测失败：{}\n点击重试", e),
            Upd::Latest => format!("当前已是最新版本 v{}", APP_VERSION),
            Upd::Busy => "正在向 GitHub 查询最新版本…".to_string(),
            Upd::Idle => "到 GitHub 上看看有没有新版本（软件和扩展都在同一个 Release 页）".to_string(),
        };
        let resp = resp.on_hover_text(tip);
        if resp.clicked() {
            if let Upd::Newer(_, url) = self.upd.clone() {
                open_url(&url);
            } else if !matches!(self.upd, Upd::Busy) {
                self.start_update_check(ui.ctx());
            }
        }
    }

    /// 后台线程查 GitHub，界面每帧 try_recv，不阻塞 UI
    fn start_update_check(&mut self, ctx: &egui::Context) {
        if self.upd_rx.is_some() { return; }
        self.upd_checked = Some(Instant::now());
        if !matches!(self.upd, Upd::Newer(..)) { self.upd = Upd::Busy; }
        let (tx, rx) = channel();
        self.upd_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = fetch_latest_desktop();
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    fn best_route(&self) -> Option<Route> {
        self.routes
            .iter()
            .filter(|r| r.ok)
            .max_by(|a, b| {
                a.speed
                    .partial_cmp(&b.speed)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .cloned()
    }

    /// 说明浮层摆在哪：鼠标右下方，靠边时自动翻到左侧/上方
    fn tip_position(&self, ctx: &egui::Context, tip: Tip) -> egui::Pos2 {
        let screen = ctx.screen_rect();
        let w = 400.0;
        let pointer = ctx
            .input(|i| i.pointer.hover_pos())
            .unwrap_or_else(|| tip.anchor.center());
        let mut pos = pointer + egui::vec2(16.0, 22.0);
        if pos.x + w > screen.right() - 12.0 {
            pos.x = (pointer.x - w - 16.0).max(screen.left() + 12.0);
        }
        let h = tip_est_height(tip.body);
        if pos.y + h > screen.bottom() - 12.0 {
            pos.y = (pointer.y - h - 16.0).max(screen.top() + 12.0);
        }
        pos
    }

    /// 下载开始时浮现的小卡片：软件 logo + 领取积分 + 更多黑科技内容，停留几秒自动收起
    fn draw_promo(&mut self, ctx: &egui::Context) {
        let Some(until) = self.toast_until else {
            return;
        };
        let now = Instant::now();
        if now >= until {
            self.toast_until = None;
            return;
        }
        // 剩余不足 1 秒时，顶部那条红色倒计时进度会自然走完，给一个「要关了」的预期
        let remain = (until - now).as_secs_f32();
        let total = 8.0f32;
        let icon_id = self.icon_tex.as_ref().map(|t| t.id());

        let mut goto: Option<&'static str> = None;
        let mut close = false;

        egui::Area::new(egui::Id::new("promo-card"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-26.0, -104.0))
            .show(ctx, |ui| {
                pixel_card(ui, egui::vec2(15.0, 12.0), |ui| {
                    // 固定宽度，否则末尾的右对齐布局会把卡片撑到整块可用宽度
                    ui.set_width(342.0);
                    // 顶部倒计时条：剩下的时间直接可视化，收起了也不会显得突然
                    let bar_w = ui.available_width();
                    let (tr, _) = ui.allocate_exact_size(egui::vec2(bar_w, 4.0), egui::Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(tr, egui::Rounding::same(0.0), SOFT);
                    let mut on = tr;
                    on.set_width(tr.width() * (remain / total).clamp(0.0, 1.0));
                    p.rect_filled(on, egui::Rounding::same(0.0), CORAL);
                    ui.add_space(9.0);

                    ui.horizontal(|ui| {
                        if let Some(id) = icon_id {
                            ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                id,
                                egui::vec2(32.0, 32.0),
                            )));
                            ui.add_space(3.0);
                        }
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("本软件由 AI 工具免费制作")
                                    .font(px(14.5))
                                    .color(INK),
                            );
                            ui.label(
                                egui::RichText::new("每日可领 5000 积分，同款工具自己也能做")
                                    .font(pr(12.5))
                                    .color(TEXT2),
                            );
                        });
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if close_x(ui).clicked() {
                                    close = true;
                                }
                            },
                        );
                    });

                    ui.add_space(11.0);
                    ui.horizontal(|ui| {
                        if pixel_button(ui, "领取积分", 108.0, 32.0, BtnKind::Primary, true)
                            .clicked()
                        {
                            goto = Some(PROMO_URL);
                        }
                        ui.add_space(2.0);
                        if pixel_button(ui, "更多黑科技内容 →", 0.0, 32.0, BtnKind::Ghost, true)
                            .clicked()
                        {
                            goto = Some(MORE_URL);
                        }
                    });
                });
            });

        if let Some(url) = goto {
            open_url(url);
            self.toast_until = None;
        }
        if close {
            self.toast_until = None;
        }
        // 倒计时条要持续刷新，否则窗口静止时会停住
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    /// 全部选中的文件下完后弹的询问框：要不要打开文件夹看看
    fn draw_done(&mut self, ctx: &egui::Context) {
        let Some(info) = self.done_info.clone() else {
            return;
        };
        // Esc / 回车都能操作，键盘用户不用摸鼠标
        let (esc, enter) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if esc {
            self.done_info = None;
            return;
        }
        if enter {
            open_path(&info.outdir);
            self.done_info = None;
            return;
        }

        // 先把整块窗口压暗，底下的按钮在这期间点不到；点空白处等于「稍后」
        let screen = ctx.screen_rect();
        let mut veil_clicked = false;
        egui::Area::new(egui::Id::new("done-veil"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    rect,
                    egui::Rounding::same(0.0),
                    egui::Color32::from_rgba_unmultiplied(26, 30, 48, 110),
                );
                veil_clicked = resp.clicked();
            });

        let mut open = false;
        let mut close = false;
        egui::Area::new(egui::Id::new("done-card"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, -10.0))
            .show(ctx, |ui| {
                pixel_card(ui, egui::vec2(24.0, 20.0), |ui| {
                    ui.set_width(440.0);

                    ui.horizontal(|ui| {
                        // 像素风的对勾方块，不用系统图标
                        let (r, _) = ui.allocate_exact_size(
                            egui::vec2(42.0, 42.0),
                            egui::Sense::hover(),
                        );
                        let p = ui.painter();
                        p.rect_filled(r, egui::Rounding::same(0.0), MINT);
                        p.rect_stroke(r, egui::Rounding::same(0.0), egui::Stroke::new(3.0, INK));
                        let c = r.center();
                        p.line_segment(
                            [c + egui::vec2(-10.0, 1.0), c + egui::vec2(-3.0, 8.0)],
                            egui::Stroke::new(4.0, INK),
                        );
                        p.line_segment(
                            [c + egui::vec2(-3.0, 8.0), c + egui::vec2(11.0, -8.0)],
                            egui::Stroke::new(4.0, INK),
                        );
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.add_space(1.0);
                            let title = if info.failed == 0 {
                                "全部下载完成"
                            } else {
                                "下载完成（有文件失败）"
                            };
                            ui.label(egui::RichText::new(title).font(px(20.0)).color(INK));
                            ui.add_space(2.0);
                            let sub = if info.failed == 0 {
                                format!("{} 个文件都已下好，断点记录已自动清理。", info.ok)
                            } else {
                                format!(
                                    "成功 {} 个 · 失败 {} 个，失败文件的断点已保留，可再试一次。",
                                    info.ok, info.failed
                                )
                            };
                            ui.label(egui::RichText::new(sub).font(pr(13.0)).color(TEXT2));
                        });
                    });

                    ui.add_space(14.0);
                    // 保存位置，用等宽字体截断显示
                    egui::Frame::none()
                        .fill(SOFT)
                        .stroke(egui::Stroke::new(2.0, INK))
                        .rounding(egui::Rounding::same(0.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("保存位置").font(px(12.5)).color(TEXT2),
                                );
                                ui.add_space(6.0);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&info.outdir)
                                            .font(egui::FontId::new(
                                                13.0,
                                                egui::FontFamily::Monospace,
                                            ))
                                            .color(INK),
                                    )
                                    .truncate(),
                                );
                            });
                        });

                    ui.add_space(12.0);
                    ui.label(
                        egui::RichText::new("现在打开这个文件夹看看吗？")
                            .font(pr(14.0))
                            .color(INK),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if pixel_button(ui, "打开文件夹", 152.0, 44.0, BtnKind::Primary, true)
                            .clicked()
                        {
                            open = true;
                        }
                        ui.add_space(4.0);
                        if pixel_button(ui, "稍后，我自己去", 0.0, 44.0, BtnKind::Ghost, true)
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
            });

        if open {
            open_path(&info.outdir);
            self.done_info = None;
        }
        if close || veil_clicked {
            self.done_info = None;
        }
    }

    /// 「全部下载」前的二次确认。
    ///
    /// 一次排两百多个文件，线路带宽是要被摊薄的：每个文件都慢，连接数也顶不住，
    /// 中途失败还得一个个重试 —— 所以不能点一下就闷头开跑。这里把「多少个、多大、
    /// 代价是什么」摆清楚，让用户自己决定。
    fn draw_confirm_all(&mut self, ctx: &egui::Context) {
        let Some((n0, b0)) = self.confirm_all else {
            return;
        };
        // 0 = 按当前列表实时取（截图自查走这条路，构造 App 时列表还没扫回来）
        let (n, bytes) = if n0 == 0 {
            (
                self.rows.len(),
                self.rows.iter().map(|r| r.size).sum::<u64>(),
            )
        } else {
            (n0, b0)
        };
        if n == 0 {
            // 列表还没扫回来就啥也不画（调试入口会等着，扫完自然出来）；
            // 真点了「全部下载」但列表是空的，也直接收掉
            if n0 > 0 {
                self.confirm_all = None;
            }
            return;
        }
        ctx.request_repaint();

        let screen = ctx.screen_rect();
        let mut veil_clicked = false;
        egui::Area::new(egui::Id::new("all-veil"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    rect,
                    egui::Rounding::same(0.0),
                    egui::Color32::from_rgba_unmultiplied(26, 30, 48, 110),
                );
                veil_clicked = resp.clicked();
            });

        let mut yes = false;
        let mut no = false;
        egui::Area::new(egui::Id::new("all-card"))
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, -10.0))
            .show(ctx, |ui| {
                pixel_card(ui, egui::vec2(24.0, 20.0), |ui| {
                    ui.set_width(470.0);

                    ui.horizontal(|ui| {
                        // 像素风的感叹号方块，跟「下载完成」那张卡一个路子
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(42.0, 42.0), egui::Sense::hover());
                        let p = ui.painter();
                        p.rect_filled(r, egui::Rounding::same(0.0), SUN);
                        p.rect_stroke(
                            r,
                            egui::Rounding::same(0.0),
                            egui::Stroke::new(3.0, INK),
                        );
                        let c = r.center();
                        p.line_segment(
                            [c + egui::vec2(0.0, -9.0), c + egui::vec2(0.0, 3.0)],
                            egui::Stroke::new(4.0, INK),
                        );
                        p.circle_filled(c + egui::vec2(0.0, 9.5), 2.5, INK);
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.add_space(1.0);
                            ui.label(
                                egui::RichText::new(format!("真的要把这 {} 个文件全下吗？", n))
                                    .font(px(20.0))
                                    .color(INK),
                            );
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(format!(
                                    "合计约 {}，包含列表里其他版本的产物",
                                    fmt_size(bytes)
                                ))
                                .font(pr(13.0))
                                .color(TEXT2),
                            );
                        });
                    });

                    ui.add_space(14.0);
                    // 把代价说清楚，而不是只问一句「确定吗」
                    for line in [
                        "带宽要摊到每个文件上：文件越多，单个越慢，总时间并不会更短；",
                        "几十上百个任务一起排队，连接数顶到上限，掉队的还要重试；",
                        "想全收又不想拖慢：先按系统筛一遍，再挑一个版本，分批下。",
                    ] {
                        ui.horizontal(|ui| {
                            let (d, _) = ui.allocate_exact_size(
                                egui::vec2(6.0, 6.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(d, egui::Rounding::same(0.0), CORAL);
                            ui.add_space(7.0);
                            ui.label(egui::RichText::new(line).font(pr(13.5)).color(TEXT2));
                        });
                        ui.add_space(3.0);
                    }

                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        // 主按钮给「取消」：这本来就是个不推荐的入口
                        if pixel_button(
                            ui,
                            "算了，我去挑",
                            152.0,
                            44.0,
                            BtnKind::Primary,
                            true,
                        )
                        .clicked()
                        {
                            no = true;
                        }
                        ui.add_space(10.0);
                        if pixel_button(
                            ui,
                            "仍然全部下载",
                            160.0,
                            44.0,
                            BtnKind::Ghost,
                            true,
                        )
                        .clicked()
                        {
                            yes = true;
                        }
                    });
                });
            });

        if yes {
            self.confirm_all = None;
            for r in self.rows.iter_mut() {
                r.selected = true;
            }
            if self.probing {
                self.pending_download = true;
            } else {
                self.start_download();
            }
        } else if no || veil_clicked {
            self.confirm_all = None;
        }
    }
}

/// 可拖拽的列分隔条：返回这一帧水平拖动的像素（0 = 没在拖）
fn col_splitter(ui: &mut egui::Ui, h: f32) -> f32 {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(7.0, h), egui::Sense::drag());
    let hov = resp.hovered() || resp.dragged();
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    let x = rect.center().x;
    ui.painter().line_segment(
        [
            egui::pos2(x, rect.top() + 5.0),
            egui::pos2(x, rect.bottom() - 5.0),
        ],
        egui::Stroke::new(
            if hov { 2.0 } else { 1.0 },
            if hov {
                CORAL
            } else {
                egui::Color32::from_rgb(220, 205, 182)
            },
        ),
    );
    if resp.dragged() {
        resp.drag_delta().x
    } else {
        0.0
    }
}

/// 固定宽度的单元格。
///
/// 必须 `set_min_size`：`allocate_ui_with_layout` 默认会「收缩到内容大小」，
/// 表头文字短，列宽就被压成文字的宽度，几列挤成一堆 —— 这是第一版截图里
/// 「文件名 平台 大小 状态」全糊在左边的原因。行内单元格同理，短文件名会错位。
fn cell(ui: &mut egui::Ui, w: f32, h: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(w, h),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(w, h));
            add(ui);
        },
    );
}

/// 表头单元格
fn head_cell(ui: &mut egui::Ui, w: f32, h: f32, text: &str) {
    cell(ui, w, h, |ui| {
        ui.label(egui::RichText::new(text).font(px(12.5)).color(TEXT2));
    });
}

/// 状态列：下载进度 / 合并 / 完成 / 失败 / 可续传
fn status_cell(ui: &mut egui::Ui, row: &Row, p: Option<&FileProg>) {
    match p {
        Some(p) => match p.status.as_str() {
            "下载中" => {
                let frac = if p.total > 0 {
                    p.received as f32 / p.total as f32
                } else {
                    0.0
                };
                bar(ui, frac, 90.0, 14.0);
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("{:.0}%", frac * 100.0))
                        .font(px(13.0))
                        .color(INK),
                );
                let boosting = p.note == NOTE_BOOST;
                let switching = p.note == NOTE_SWITCH;
                let slow = boosting || switching || p.speed < 1024.0;
                let txt = if boosting {
                    "重启提速中…".to_string()
                } else if switching {
                    "换线路中…".to_string()
                } else if slow {
                    "连接中…".to_string()
                } else {
                    fmt_speed(p.speed)
                };
                ui.add_space(4.0);
                let lb = ui.label(
                    egui::RichText::new(txt)
                        .font(pr(12.0))
                        .color(if slow { CORAL } else { TEXT2 }),
                );
                if slow {
                    lb.on_hover_text(if boosting {
                        NOTE_BOOST_TIP
                    } else {
                        NOTE_RECONNECT
                    });
                }
            }
            "校验中" => pill(ui, "校验中…", TEXT2, SUN),
            "合并中" => pill(
                ui,
                "合并中…",
                egui::Color32::from_rgb(122, 76, 12),
                SUN,
            ),
            "重试中" => pill(
                ui,
                "自动重试中…",
                egui::Color32::from_rgb(120, 40, 20),
                egui::Color32::from_rgb(255, 214, 194),
            ),
            "完成" => pill(
                ui,
                if p.note.is_empty() { "已完成" } else { &p.note },
                egui::Color32::from_rgb(8, 116, 88),
                egui::Color32::from_rgb(206, 245, 232),
            ),
            "失败" => {
                ui.add(
                    egui::Label::new(egui::RichText::new("失败").font(px(13.0)).color(ERR_RED))
                        .truncate(),
                )
                .on_hover_text(if p.error.is_empty() {
                    "下载失败".to_string()
                } else {
                    p.error.clone()
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&p.error).font(pr(12.0)).color(ERR_RED),
                    )
                    .truncate(),
                );
            }
            other => {
                ui.label(egui::RichText::new(other).font(pr(13.0)).color(TEXT2));
            }
        },
        None => {
            if row.resume > 0 {
                let pct = if row.size > 0 {
                    row.resume as f32 / row.size as f32
                } else {
                    0.0
                };
                pill(
                    ui,
                    &format!("可续传 {:.0}%", pct * 100.0),
                    egui::Color32::from_rgb(120, 78, 8),
                    egui::Color32::from_rgb(255, 236, 190),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("已下 {}", fmt_size(row.resume)))
                        .font(pr(12.0))
                        .color(TEXT2),
                );
            } else {
                ui.label(egui::RichText::new("待下载").font(pr(13.0)).color(TEXT2));
            }
        }
    }
}

impl App {
    /// 文件列表：按仓库分组、可折叠、可按版本切换、列宽可拖。
    ///
    /// 以前是一张扁平表：30 个资源平铺，找某个仓库的文件得靠滚，
    /// 列宽还是写死的（文件名字段被挤成一小截）。现在按仓库分组，组头能收起，
    /// 组里能在多个版本之间切换，三根分隔条可以随便拖，拖完记进设置。
    fn draw_file_list(
        &mut self,
        ui: &mut egui::Ui,
        list_h: f32,
        snapshot: &Option<Vec<FileProg>>,
        content_w: f32,
        do_probe: &mut bool,
    ) {
        const STRIPE: egui::Color32 = egui::Color32::from_rgb(253, 247, 234);
        const GROUP: egui::Color32 = egui::Color32::from_rgb(255, 237, 203);
        const ROW_H: f32 = 38.0;
        const HEAD_H: f32 = 28.0;
        const GRP_H: f32 = 34.0;
        const CHK_W: f32 = 32.0;
        const SPLIT: f32 = 7.0;

        pixel_card(ui, egui::vec2(16.0, 12.0), |ui| {
            ui.set_max_width(content_w - 42.0);
            ui.set_min_height(list_h - 28.0);

            // ---- 标题行：名称 + 统计（右边只挂「重新测速」）
            ui.horizontal(|ui| {
                let (mark, _) =
                    ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
                ui.painter().rect_filled(mark, egui::Rounding::same(0.0), CORAL);
                ui.add_space(2.0);
                ui.label(egui::RichText::new("文件列表").font(px(16.5)).color(INK))
                    .on_hover_text("按仓库分组，组头可收起；拖动表头分隔条能调列宽");
                ui.add_space(8.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!(
                            "共 {} 个 · 已选 {}",
                            self.rows.len(),
                            self.selected_count()
                        ))
                        .font(pr(13.0))
                        .color(TEXT2),
                    )
                    .truncate(),
                );
                let probing = self.probing;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if pixel_button(
                        ui,
                        if probing { "测速中…" } else { "重新测速" },
                        96.0,
                        26.0,
                        BtnKind::Ghost,
                        !self.rows.is_empty() && !probing,
                    )
                    .clicked()
                    {
                        *do_probe = true;
                    }
                });
            });

            // ---- 操作行：勾选 + 按系统筛
            //
            // 单独占一行是有原因的：这一排按钮加起来六百多像素，原先挤在标题行里，
            // 窗口一窄（最小限制 960）就从右边往左顶，直接压在「共 N 个 · 已选 M」上。
            // 换成 horizontal_wrapped 之后，窄了自动折行，宁可多一行也不叠字。
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let ready = !self.rows.is_empty();
                if pixel_button(ui, "全选", 0.0, 26.0, BtnKind::Ghost, ready).clicked() {
                    for r in self.rows.iter_mut() {
                        r.selected = true;
                    }
                }
                ui.add_space(4.0);
                if pixel_button(ui, "全不选", 0.0, 26.0, BtnKind::Ghost, ready).clicked() {
                    for r in self.rows.iter_mut() {
                        r.selected = false;
                    }
                }
                ui.add_space(10.0);
                for (label, folder) in [
                    ("仅 Windows", "Windows"),
                    ("仅 macOS", "macOS"),
                    ("仅 Linux", "Linux"),
                    ("仅安卓", "Android"),
                ] {
                    if pixel_button(ui, label, 0.0, 26.0, BtnKind::Ghost, ready)
                        .on_hover_text(format!(
                            "把勾选换成只勾{}的文件",
                            label.trim_start_matches('仅')
                        ))
                        .clicked()
                    {
                        for r in self.rows.iter_mut() {
                            r.selected = r.folder == folder;
                        }
                    }
                    ui.add_space(4.0);
                }
                // 排在整排的最末位（离标题、离主按钮都最远），标签也不带数字 ——
                // 「全部下载 256 个」这种写法本身就在怂恿用户一次全下。
                // 真点了也不直接开跑，先弹框把代价说清楚（draw_confirm_all）。
                ui.add_space(16.0);
                if pixel_button(ui, "全部下载", 0.0, 26.0, BtnKind::Ghost, ready)
                    .on_hover_text("把列表里所有文件（含其他版本）一起排队，会先弹窗确认")
                    .clicked()
                {
                    let bytes: u64 = self.rows.iter().map(|r| r.size).sum();
                    self.confirm_all = Some((self.rows.len(), bytes));
                }
            });

            ui.add_space(6.0);

            if self.rows.is_empty() {
                let h = (list_h - 110.0).max(120.0);
                ui.allocate_ui(egui::vec2(ui.available_width(), h), |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(h * 0.30);
                        ui.label(
                            egui::RichText::new("还没有扫描结果")
                                .font(px(19.0))
                                .color(TEXT2),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(
                                "在上面填入仓库地址（如 microsoft/PowerToys），点「扫描 Release」",
                            )
                            .font(pr(13.5))
                            .color(TEXT2),
                        );
                    });
                });
                return;
            }

            // ---- 按仓库分组 → 组内按版本再分
            struct TagView {
                tag: String,
                rank: usize,
                idxs: Vec<usize>,
            }
            struct RepoView {
                repo: String,
                tags: Vec<TagView>,
                n: usize,
            }
            let mut groups: Vec<RepoView> = Vec::new();
            for (i, r) in self.rows.iter().enumerate() {
                let pos = groups.iter().position(|g| g.repo == r.repo);
                let gi = match pos {
                    Some(x) => x,
                    None => {
                        groups.push(RepoView {
                            repo: r.repo.clone(),
                            tags: Vec::new(),
                            n: 0,
                        });
                        groups.len() - 1
                    }
                };
                let g = &mut groups[gi];
                g.n += 1;
                match g.tags.iter_mut().find(|t| t.tag == r.tag) {
                    Some(t) => t.idxs.push(i),
                    None => g.tags.push(TagView {
                        tag: r.tag.clone(),
                        rank: r.rank,
                        idxs: vec![i],
                    }),
                }
            }
            for g in groups.iter_mut() {
                g.tags.sort_by_key(|t| t.rank);
            }

            // ---- 列宽（文件名吃剩余宽度）
            let avail = ui.available_width() - 4.0;
            let plat0 = self.col_plat;
            let size0 = self.col_size;
            let mut plat = plat0;
            let mut size_w = size0;
            let mut stat = self.col_stat;
            // 窗口被拖窄时先收状态列，别把文件名挤得看不见
            let need = CHK_W + SPLIT * 3.0 + plat + size_w + stat;
            if avail - need < 190.0 {
                stat = (stat - (190.0 - (avail - need))).max(150.0);
            }
            let name_w = (avail - (CHK_W + SPLIT * 3.0 + plat + size_w + stat)).max(150.0);

            // ---- 表头（三根分隔条都能拖）
            let mut resized = false;
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(CHK_W, HEAD_H),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |_ui| {},
                );
                head_cell(ui, name_w, HEAD_H, "文件名");
                let d = col_splitter(ui, HEAD_H);
                if d != 0.0 {
                    resized = true;
                    plat = (plat - d).clamp(80.0, 300.0);
                }
                head_cell(ui, plat, HEAD_H, "平台");
                let d = col_splitter(ui, HEAD_H);
                if d != 0.0 {
                    resized = true;
                    let np = (plat + d).clamp(80.0, 300.0);
                    size_w = (size_w - (np - plat)).clamp(66.0, 240.0);
                    plat = np;
                }
                head_cell(ui, size_w, HEAD_H, "大小");
                let d = col_splitter(ui, HEAD_H);
                if d != 0.0 {
                    resized = true;
                    let ns = (size_w + d).clamp(66.0, 240.0);
                    stat = (stat - (ns - size_w)).clamp(150.0, 640.0);
                    size_w = ns;
                }
                head_cell(ui, stat, HEAD_H, "状态 / 进度");
            });

            // ---- 行：按 target 找进度，不再依赖「选中的排在最前面」
            let prog_map: std::collections::HashMap<&str, &FileProg> = snapshot
                .as_ref()
                .map(|v| v.iter().map(|p| (p.target.as_str(), p)).collect())
                .unwrap_or_default();

            let body_h = (ui.available_height() - 2.0).max(120.0);
            let mut area = egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .max_height(body_h);
            if self.scroll_top {
                self.scroll_top = false;
                area = area.vertical_scroll_offset(0.0);
            }
            area.show(ui, |ui| {
                for g in groups.iter() {
                    let collapsed = self.collapsed.contains(&g.repo);
                    let mut cur_tag = self
                        .active_tag
                        .get(&g.repo)
                        .cloned()
                        .unwrap_or_else(|| g.tags[0].tag.clone());
                    if !g.tags.iter().any(|t| t.tag == cur_tag) {
                        cur_tag = g.tags[0].tag.clone();
                    }
                    let active = match g.tags.iter().find(|t| t.tag == cur_tag) {
                        Some(t) => t,
                        None => &g.tags[0],
                    };
                    let gsel = active
                        .idxs
                        .iter()
                        .filter(|&&i| self.rows[i].selected)
                        .count();
                    let mut toggle = false;

                    egui::Frame::none()
                        .fill(GROUP)
                        .inner_margin(egui::Margin::symmetric(6.0, 0.0))
                        .show(ui, |ui| {
                            ui.set_min_height(GRP_H);
                            ui.horizontal(|ui| {
                                let arrow = if collapsed { "▸" } else { "▾" };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(arrow).font(px(14.0)).color(INK),
                                        )
                                        .frame(false),
                                    )
                                    .clicked()
                                {
                                    toggle = true;
                                }
                                let nm = ui
                                    .add(
                                        egui::Label::new(
                                            egui::RichText::new(&g.repo)
                                                .font(egui::FontId::new(
                                                    14.0,
                                                    egui::FontFamily::Monospace,
                                                ))
                                                .color(INK),
                                        )
                                        .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text("点一下收起 / 展开这个仓库");
                                if nm.clicked() {
                                    toggle = true;
                                }
                                ui.add_space(4.0);
                                // 只数「当前版本」的文件：组里可能躺着 9 个版本共 186 个，
                                // 写总数会让人以为下面该有 186 行
                                ui.label(
                                    egui::RichText::new(format!("{} 个文件", active.idxs.len()))
                                        .font(pr(12.0))
                                        .color(TEXT2),
                                );
                                ui.add_space(4.0);
                                // 当前版本：组头上只标一下「现在看的是哪个」
                                pill(
                                    ui,
                                    &cur_tag,
                                    egui::Color32::from_rgb(120, 78, 8),
                                    egui::Color32::from_rgb(255, 246, 214),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if pixel_button(
                                            ui, "清空", 48.0, 24.0, BtnKind::Ghost, true,
                                        )
                                        .clicked()
                                        {
                                            for &i in &active.idxs {
                                                self.rows[i].selected = false;
                                            }
                                        }
                                        if pixel_button(
                                            ui, "全选", 48.0, 24.0, BtnKind::Ghost, true,
                                        )
                                        .clicked()
                                        {
                                            for &i in &active.idxs {
                                                self.rows[i].selected = true;
                                            }
                                        }
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "已选 {}/{}",
                                                gsel,
                                                active.idxs.len()
                                            ))
                                            .font(pr(12.0))
                                            .color(TEXT2),
                                        );
                                    },
                                );
                            });
                        });
                    if toggle {
                        if collapsed {
                            self.collapsed.remove(&g.repo);
                        } else {
                            self.collapsed.insert(g.repo.clone());
                        }
                    }
                    if collapsed {
                        continue;
                    }

                    // ---- 版本切换栏：和浏览器扩展一样，一栏小标签，点哪个看哪个。
                    // 多个版本时平铺会让列表长到没法用，这里只显示选中的那个版本。
                    if g.tags.len() > 1 {
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(255, 249, 238))
                            .inner_margin(egui::Margin::symmetric(6.0, 3.0))
                            .show(ui, |ui| {
                                // 用自动换行，不套横向滚动区：嵌套滚动会让外层列表
                                // 的滚动位置错乱（一层滚一层，用户根本控制不住）
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        egui::RichText::new("版本").font(pr(12.0)).color(TEXT2),
                                    );
                                    ui.add_space(2.0);
                                    for t in g.tags.iter() {
                                        let on = t.tag == cur_tag;
                                        if pill_click(ui, &t.tag, TEXT2, PAPER, on).clicked() {
                                            self.active_tag
                                                .insert(g.repo.clone(), t.tag.clone());
                                            cur_tag = t.tag.clone();
                                        }
                                        ui.add_space(2.0);
                                    }
                                });
                            });
                    }
                    // 点了版本标签就按新版本取行（这一帧立即生效，不用等下一帧）
                    let active = match g.tags.iter().find(|t| t.tag == cur_tag) {
                        Some(t) => t,
                        None => &g.tags[0],
                    };

                    for (k, &ri) in active.idxs.iter().enumerate() {
                        let stripe = k % 2 == 1;
                        egui::Frame::none()
                            .fill(if stripe {
                                STRIPE
                            } else {
                                egui::Color32::TRANSPARENT
                            })
                            .inner_margin(egui::Margin::symmetric(6.0, 0.0))
                            .show(ui, |ui| {
                                ui.set_min_height(ROW_H);
                                ui.horizontal(|ui| {
                                    let row = &mut self.rows[ri];
                                    cell(ui, CHK_W, ROW_H, |ui| {
                                            check_row(ui, &mut row.selected, "");
                                        },
                                    );
                                    cell(ui, name_w, ROW_H, |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(&row.asset)
                                                        .font(egui::FontId::new(
                                                            14.0,
                                                            egui::FontFamily::Monospace,
                                                        ))
                                                        .color(INK),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(format!(
                                                "保存为：{}\n来源：{}",
                                                row.target, row.url
                                            ));
                                        },
                                    );
                                    cell(ui, plat, ROW_H, |ui| {
                                            platform_badge(ui, &row.folder);
                                        },
                                    );
                                    cell(ui, size_w, ROW_H, |ui| {
                                            ui.label(
                                                egui::RichText::new(fmt_size(row.size))
                                                    .font(egui::FontId::new(
                                                        13.0,
                                                        egui::FontFamily::Monospace,
                                                    ))
                                                    .color(TEXT2),
                                            );
                                        },
                                    );
                                    cell(ui, stat, ROW_H, |ui| {
                                            status_cell(
                                                ui,
                                                row,
                                                prog_map.get(row.target.as_str()).copied(),
                                            );
                                        },
                                    );
                                });
                            });
                    }
                }
            });

            // 拖过才记；窗口变窄导致的临时收缩不写回设置
            if resized {
                self.col_plat = plat;
                self.col_size = size_w;
                self.col_stat = stat;
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut start_after_probe = false;

        // 窗口几何：拖动/拉伸后记下来，下次按这个位置和大小打开
        {
            let (geo, maximized, closing) = ctx.input(|i| {
                let vp = i.viewport();
                let size = vp.inner_rect.map(|r| (r.width(), r.height()));
                let pos = vp.outer_rect.map(|r| (r.min.x, r.min.y));
                (
                    size.zip(pos),
                    vp.maximized.unwrap_or(false),
                    vp.close_requested(),
                )
            });
            if let Some(((w, h), (x, y))) = geo {
                self.geo_max = maximized;
                // 最大化时记的是「最大化后的尺寸」没有意义，仍保留还原后的尺寸
                if !maximized && w > 200.0 && h > 150.0 {
                    self.geo_w = w;
                    self.geo_h = h;
                    self.geo_x = Some(x);
                    self.geo_y = Some(y);
                }
            }
            if closing {
                self.flush_settings(true);
            }
        }

        let interval = Duration::from_secs(if matches!(self.upd, Upd::Fail(_)) { 900 } else { 6 * 3600 });
        if self.upd_checked.is_none_or(|t| t.elapsed() >= interval) {
            self.start_update_check(ctx);
        }
        ctx.request_repaint_after(interval.saturating_sub(self.upd_checked.map_or(Duration::ZERO, |t| t.elapsed())));

        // 线路池：先把本地缓存顶上（秒开，不联网），缓存过期再后台拉一次
        if !self.pool_boot {
            self.pool_boot = true;
            if let Some(c) = load_pool_cache() {
                *pool() = c;
            }
            let stale = {
                let p = pool();
                p.routes.is_empty() || now_secs().saturating_sub(p.fetched) > POOL_TTL_SECS
            };
            if stale {
                self.update_pool(ctx);
            }
        }

        // 检测更新的后台结果
        if let Some(rx) = &self.upd_rx {
            if let Ok(res) = rx.try_recv() {
                self.upd_rx = None;
                self.upd = match res {
                    Ok((tag, url)) => {
                        let cur = parse_ver(APP_VERSION).unwrap_or((0, 0, 0));
                        let new = parse_ver(&tag).unwrap_or((0, 0, 0));
                        if new > cur {
                            Upd::Newer(tag, url)
                        } else {
                            Upd::Latest
                        }
                    }
                    Err(_) if matches!(self.upd, Upd::Newer(..)) => self.upd.clone(),
                    Err(e) => Upd::Fail(e),
                };
            }
        }

        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Scan(rows, errors) => {
                    self.scanning = false;
                    self.rows = rows;
                    self.errors = errors;
                    let w = self.rows.iter().filter(|r| r.folder == "Windows").count();
                    let m = self.rows.iter().filter(|r| r.folder == "macOS").count();
                    let l = self.rows.iter().filter(|r| r.folder == "Linux").count();
                    let a = self.rows.iter().filter(|r| r.folder == "Android").count();
                    self.status = if self.rows.is_empty() {
                        "没有扫描到可下载的资源".into()
                    } else {
                        format!(
                            "共 {} 个文件：Windows {} · macOS {} · Linux {} · 安卓 {} · 其他 {}",
                            self.rows.len(),
                            w,
                            m,
                            l,
                            a,
                            self.rows.len() - w - m - l - a
                        )
                    };
                    // 演示模式只在显式要求时勾几个小文件（截图用），
                    // 默认跟真实打开一样——一个都不勾，免得截图骗人
                    if self.demo && std::env::var("RO_DEMOSEL").is_ok() {
                        for r in self.rows.iter_mut() {
                            r.selected = r.size <= 5_000_000;
                        }
                    }
                    // 扫完对一下磁盘，把「可续传」标出来
                    self.refresh_resume();
                    if !self.rows.is_empty() && self.routes.is_empty() {
                        self.start_probe(ctx);
                    }
                }
                Msg::Routes(routes) => {
                    self.probing = false;
                    remember_probe(&routes);
                    let best = routes
                        .iter()
                        .filter(|r| r.ok)
                        .max_by(|a, b| {
                            a.speed
                                .partial_cmp(&b.speed)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .cloned();
                    self.routes = routes;
                    self.status = match best {
                        Some(b) => format!("测速完成，最快线路：{}（{}）", b.name, fmt_speed(b.speed)),
                        None => "线路测速失败，将按默认顺序逐个尝试".into(),
                    };
                    if self.pending_download {
                        self.pending_download = false;
                        start_after_probe = true;
                    }
                }
                Msg::Pool(res) => {
                    self.pool_busy = false;
                    self.pool_msg = match res {
                        Ok((n, src, ver, upd)) => {
                            // 线路池变了，上一轮的测速结果就不再对应当前线路
                            self.routes.clear();
                            format!("线路池已更新：{} 条（{} · v{} · {}）", n, src_cn(&src), ver, upd)
                        }
                        Err(e) => format!("线路池更新失败：{}（继续用现有线路）", e),
                    };
                    self.status = self.pool_msg.clone();
                }
            }
        }

        if start_after_probe {
            self.start_download();
        }

        let downloading = self.prog.is_some() && !self.job_done.load(Ordering::SeqCst);
        if !self.job_reported && self.prog.is_some() && self.job_done.load(Ordering::SeqCst) {
            self.job_reported = true;
            let (done, total, _) = self.overall();
            let failed = self
                .progress_snapshot()
                .map(|v| v.iter().filter(|p| p.status == "失败").count())
                .unwrap_or(0);
            let secs = self.job_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
            let stopped = self.cancel.load(Ordering::SeqCst);
            let ok = done.saturating_sub(failed);
            self.status = if stopped {
                format!(
                    "已停止：完成 {}/{}，断点已保留，再点「开始下载」可接着下，用时 {}s",
                    ok, total, secs
                )
            } else if failed > 0 {
                format!(
                    "完成 {}/{}，{} 个失败（断点已保留，可再试一次），用时 {}s",
                    ok, total, failed, secs
                )
            } else {
                format!("全部完成 {}/{}，用时 {}s", done, total, secs)
            };
            // 列表里的「可续传 X%」跟着刷新；顺带重扫一遍未完成任务
            self.refresh_resume();
            self.pending = scan_pending(&self.outdir);
            self.show_pending = !self.pending.is_empty() && !stopped && failed > 0;
            // 下完（且不是被用户停掉的）才问「要不要打开文件夹」
            if !stopped && total > 0 && ok > 0 {
                self.done_info = Some(DoneInfo {
                    ok,
                    failed,
                    outdir: self.outdir.clone(),
                });
            }
        }

        // 用户换了保存目录 → 重新找一遍断点（输入过程中目录还不存在就先不扫）
        if self.outdir != self.outdir_seen && PathBuf::from(&self.outdir).is_dir() {
            self.outdir_seen = self.outdir.clone();
            self.pending = scan_pending(&self.outdir);
            if !downloading {
                self.show_pending = !self.pending.is_empty();
            }
            self.refresh_resume();
        }

        if downloading || self.scanning || self.probing {
            ctx.request_repaint_after(Duration::from_millis(200));
        }

        if self.demo_start {
            self.demo_start = false;
            self.start_scan(ctx);
        }

        let mut do_scan = false;
        let mut do_probe = false;
        let mut do_download = false;
        let mut do_cancel = false;
        let mut do_open = false;
        let mut do_resume = false;
        let mut do_drop_pending = false;
        // 本帧鼠标停在哪条说明上（每帧重新判定，移开就自然消失）
        let mut hover_tip: Option<Tip> = None;

        // ---------------- 顶部标题栏
        egui::TopBottomPanel::top("head")
            .exact_height(78.0)
            .frame(
                egui::Frame::none()
                    .fill(PAPER)
                    .inner_margin(egui::Margin::symmetric(20.0, 0.0)),
            )
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(full.left(), full.bottom() - 3.0),
                        egui::vec2(full.width(), 3.0),
                    ),
                    egui::Rounding::same(0.0),
                    INK,
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 74.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        if let Some(tex) = &self.icon_tex {
                            egui::Frame::none()
                                .fill(CREAM)
                                .stroke(egui::Stroke::new(2.5, INK))
                                .rounding(egui::Rounding::same(0.0))
                                .inner_margin(egui::Margin::same(3.0))
                                .show(ui, |ui| {
                                    // 48 = 16(像素画边长) × 3，最近邻放大后每块像素一样大，不会变形
                                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                        tex.id(),
                                        egui::vec2(48.0, 48.0),
                                    )));
                                });
                            ui.add_space(14.0);
                        }
                        ui.vertical(|ui| {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new("GitHub Release 下载整理工具")
                                    .font(px(21.0))
                                    .color(INK),
                            );
                            ui.add_space(1.0);
                            ui.label(
                                egui::RichText::new("扫描 · 分类 · 测速择优 · 多线程下载")
                                    .font(pr(13.5))
                                    .color(TEXT2),
                            );
                        });

                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    egui::RichText::new(format!("v{}", APP_VERSION))
                                        .font(pr(13.0))
                                        .color(TEXT2),
                                );
                                ui.add_space(10.0);
                                self.gh_update_chip(ui);
                                ui.add_space(8.0);
                                if bili_button(ui).clicked() {
                                    open_url(AUTHOR_BILI);
                                }
                                ui.add_space(8.0);
                                let best = self.best_route();
                                let (txt, fg, bg) = match &best {
                                    Some(b) => (
                                        format!("线路 {} · {}", b.name, fmt_speed(b.speed)),
                                        egui::Color32::from_rgb(8, 116, 88),
                                        egui::Color32::from_rgb(206, 245, 232),
                                    ),
                                    None if self.probing => (
                                        "正在测速…".to_string(),
                                        egui::Color32::from_rgb(150, 92, 6),
                                        egui::Color32::from_rgb(255, 236, 190),
                                    ),
                                    None => ("尚未测速".to_string(), TEXT2, SOFT),
                                };
                                if chip(ui, &txt, fg, bg).clicked() {
                                    self.show_routes = !self.show_routes;
                                }
                            },
                        );
                    },
                );
            });

        if let Upd::Newer(tag, url) = &self.upd {
            egui::TopBottomPanel::top("release_update")
                .exact_height(56.0)
                .frame(egui::Frame::none().fill(SUN).inner_margin(egui::Margin::symmetric(20.0, 0.0)))
                .show(ctx, |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.label(egui::RichText::new(format!("发现新版本 {tag}")).font(px(17.0)).color(INK));
                        ui.add_space(12.0);
                        ui.label(egui::RichText::new(format!("当前 v{APP_VERSION}  ·  下载新版后替换旧程序")).font(pr(13.0)).color(INK));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if pixel_button(ui, "立即更新", 120.0, 34.0, BtnKind::Primary, true).clicked() {
                                open_url("https://ziyuanhuishequ.github.io/release-downloader/#download");
                            }
                            if ui.link(egui::RichText::new("查看更新说明").color(INK).underline()).clicked() {
                                open_url(url);
                            }
                        });
                    });
                });
        }

        // ---------------- 底部操作栏
        egui::TopBottomPanel::bottom("foot")
            .exact_height(82.0)
            .frame(
                egui::Frame::none()
                    .fill(PAPER)
                    .inner_margin(egui::Margin::symmetric(20.0, 0.0)),
            )
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(
                        egui::pos2(full.left(), full.top()),
                        egui::vec2(full.width(), 3.0),
                    ),
                    egui::Rounding::same(0.0),
                    INK,
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 78.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let (done, total, frac) = self.overall();
                        let snap = self.progress_snapshot();
                        let spd: f64 = snap
                            .as_ref()
                            .map(|s| s.iter().map(|p| p.speed).sum())
                            .unwrap_or(0.0);
                        let live = downloading && spd >= 1024.0;
                        let recv_all = self.received_all();
                        // 当前处于哪种「自救」状态：自动重启提速 / 换线路
                        let note_kind = snap
                            .as_ref()
                            .and_then(|s| {
                                s.iter()
                                    .find(|p| p.status == "下载中" && !p.note.is_empty())
                                    .map(|p| p.note.clone())
                            })
                            .unwrap_or_default();
                        let boosting = note_kind == NOTE_BOOST;

                        // 进度条 + 紧跟其下的总速度，一眼能看到整体在不在跑
                        ui.allocate_ui_with_layout(
                            egui::vec2(232.0, 78.0),
                            egui::Layout::top_down(egui::Align::Center),
                            |ui| {
                                let txt = if live {
                                    format!("总速度 {}", fmt_speed(spd))
                                } else if downloading {
                                    if snap.as_ref().is_some_and(|v| v.iter().any(|p| p.status == "校验中")) {
                                        "正在校验下载文件…".to_string()
                                    } else if boosting {
                                        "总速度 0 B/s · 正在重启连接".to_string()
                                    } else {
                                        "总速度 0 B/s · 正在换线路".to_string()
                                    }
                                } else if total > 0 {
                                    format!("已下 {}", fmt_size(recv_all))
                                } else {
                                    String::new()
                                };
                                // 没有小字时把进度条往下压一点，视觉上居中，不留一条空带
                                ui.add_space(if txt.is_empty() { 25.0 } else { 16.0 });
                                bar(ui, frac, 232.0, 18.0);
                                if !txt.is_empty() {
                                    ui.add_space(3.0);
                                    ui.label(
                                        egui::RichText::new(txt)
                                            .font(pr(12.5))
                                            .color(if live { TEXT2 } else { CORAL }),
                                    );
                                }
                            },
                        );
                        ui.add_space(14.0);

                        let info_w = (ui.available_width() - 246.0).max(120.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(info_w, 78.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.add_space(14.0);
                                let head = if total > 0 {
                                    // 百分比是「按字节」的，所以从第一秒就在动；
                                    // 后面再挂上「已下 / 总共」，大文件下到一半
                                    // 也能一眼看出来到底走了多少
                                    let (recv_n, need_n) = self.bytes_overall();
                                    if need_n > 0 {
                                        format!(
                                            "{}/{} 个 · {:.0}% · {} / {}",
                                            done,
                                            total,
                                            frac * 100.0,
                                            fmt_size(recv_n),
                                            fmt_size(need_n)
                                        )
                                    } else {
                                        format!("{}/{} 个 · {:.0}%", done, total, frac * 100.0)
                                    }
                                } else {
                                    "等待任务".to_string()
                                };
                                ui.label(egui::RichText::new(head).font(px(16.0)).color(INK));
                                ui.add_space(2.0);
                                // 卡顿时把「在干什么、大概多久、不用管」直接写在状态行，
                                // 用户瞟一眼就知道不是卡死
                                let stalled = downloading && !live;
                                let line: String = if stalled {
                                    match note_kind.as_str() {
                                        NOTE_BOOST => NOTE_SHORT_BOOST.to_string(),
                                        NOTE_SWITCH => NOTE_SHORT_SWITCH.to_string(),
                                        _ => NOTE_SHORT.to_string(),
                                    }
                                } else {
                                    if downloading && note_kind.contains("条线路") {note_kind.clone()} else {self.status.clone()}
                                };
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(line)
                                            .font(pr(13.0))
                                            .color(if stalled { CORAL } else { TEXT2 }),
                                    )
                                    .truncate(),
                                );
                            },
                        );

                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if downloading {
                                    if pixel_button(ui, "停止", 0.0, 48.0, BtnKind::Danger, true)
                                        .clicked()
                                    {
                                        do_cancel = true;
                                    }
                                    ui.add_space(14.0);
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "已用 {}s",
                                            self.job_started
                                                .map(|t| t.elapsed().as_secs())
                                                .unwrap_or(0)
                                        ))
                                        .font(pr(13.5))
                                        .color(TEXT2),
                                    );
                                } else {
                                    let ready = !self.rows.is_empty();
                                    let label = if self.probing {
                                        "测速完成后开始"
                                    } else {
                                        "开始下载"
                                    };
                                    if pixel_button(
                                        ui,
                                        label,
                                        176.0,
                                        48.0,
                                        BtnKind::Primary,
                                        ready,
                                    )
                                    .clicked()
                                    {
                                        if self.probing {
                                            self.pending_download = true;
                                        } else {
                                            do_download = true;
                                        }
                                    }
                                    // 这里故意不再放「全部下载」：
                                    // 底部是主操作区，200+ 个文件一键排队会把带宽摊成
                                    // 一条线，速度惨不忍睹。它只是「偶尔真需要」的入口，
                                    // 挪到文件列表标题旁边去了（还会二次确认）。
                                }
                            },
                        );
                    },
                );
            });

        // ---------------- 线路详情（可折叠）
        if self.show_routes {
            let display: Vec<Route> = if self.routes.is_empty() {
                all_routes()
                    .into_iter()
                    .map(|(n, p)| Route {
                        name: n,
                        prefix: p,
                        speed: 0.0,
                        ok: false,
                    })
                    .collect()
            } else {
                self.routes.clone()
            };
            let pool_line = {
                let p = pool();
                if p.routes.is_empty() {
                    "内置线路表".to_string()
                } else {
                    format!(
                        "线路池 v{} · {} 条 · {}",
                        p.ver,
                        p.routes.len(),
                        if p.updated.is_empty() { "未知日期" } else { &p.updated }
                    )
                }
            };
            let mut clicked: Option<String> = None;
            let mut do_update = false;

            egui::TopBottomPanel::bottom("routes")
                .frame(
                    egui::Frame::none()
                        .fill(SOFT)
                        .inner_margin(egui::Margin::symmetric(20.0, 12.0)),
                )
                .show(ctx, |ui| {
                    let full = ui.max_rect();
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            egui::pos2(full.left(), full.top()),
                            egui::vec2(full.width(), 3.0),
                        ),
                        egui::Rounding::same(0.0),
                        INK,
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("加速线路")
                                .font(px(15.0))
                                .color(INK),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(if accelerate::peak() {"晚高峰模式 · 优先单任务，多线路联合下载"} else {"按实测和分时记录选线 · 点线路设为首选"})
                                .font(pr(12.5))
                                .color(TEXT2),
                        );
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if self.pool_busy {
                                    ui.label(
                                        egui::RichText::new("更新中…")
                                            .font(pr(12.5))
                                            .color(TEXT2),
                                    );
                                } else if pixel_button(
                                    ui,
                                    "更新线路池",
                                    112.0,
                                    30.0,
                                    BtnKind::Ghost,
                                    true,
                                )
                                .clicked()
                                {
                                    do_update = true;
                                }
                                ui.add_space(10.0);
                                ui.label(
                                    egui::RichText::new(if self.pool_msg.is_empty() {
                                        pool_line.clone()
                                    } else {
                                        self.pool_msg.clone()
                                    })
                                    .font(pr(12.0))
                                    .color(TEXT2),
                                );
                            },
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        for r in &display {
                            let cooling = route_cooling(&r.prefix);
                            let (fg, bg) = if r.ok {
                                (
                                    egui::Color32::from_rgb(8, 116, 88),
                                    egui::Color32::from_rgb(206, 245, 232),
                                )
                            } else if cooling {
                                (TEXT2, egui::Color32::from_rgb(240, 226, 226))
                            } else {
                                (TEXT2, egui::Color32::from_rgb(246, 232, 210))
                            };
                            let val = if r.ok {
                                fmt_speed(r.speed)
                            } else if cooling {
                                "冷却中".to_string()
                            } else if route_score(&r.prefix) > 0.0 {
                                format!("≈{}", fmt_speed(route_score(&r.prefix)))
                            } else {
                                "未测".to_string()
                            };
                            let on = self.prefer.as_deref() == Some(r.prefix.as_str());
                            let label = if on {
                                format!("★ {}  {}", r.name, val)
                            } else {
                                format!("{}  {}", r.name, val)
                            };
                            if pill_click(ui, &label, fg, bg, on).clicked() {
                                clicked = Some(r.prefix.clone());
                            }
                            ui.add_space(8.0);
                        }
                        if display.is_empty() {
                            ui.label(
                                egui::RichText::new("扫描完成后会自动测速")
                                    .font(pr(13.0))
                                    .color(TEXT2),
                            );
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(
                            "线路池放在仓库的 routes.json，改了这里不用发新版本；点线路名字固定使用，再点一次恢复自动挑选",
                        )
                        .font(pr(11.5))
                        .color(TEXT2),
                    );
                });

            if let Some(prefix) = clicked {
                self.prefer = if self.prefer.as_deref() == Some(prefix.as_str()) {
                    None
                } else {
                    Some(prefix)
                };
                // 固定线路同时把队列重排：下一个文件直接走它
                self.status = match &self.prefer {
                    Some(p) => format!("已固定线路：{}", p),
                    None => "已恢复自动挑选线路".to_string(),
                };
            }
            if do_update {
                self.update_pool(ctx);
            }
        }

        // ---------------- 主区域
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(20.0, 16.0)),
            )
            .show(ctx, |ui| {
                // 米色底 + 极淡像素点阵，像素风底纹
                let bg_rect = ui.max_rect();
                let dot = egui::Color32::from_rgb(246, 230, 203);
                let mut y = bg_rect.top();
                while y < bg_rect.bottom() {
                    let mut x = bg_rect.left();
                    while x < bg_rect.right() {
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(2.0, 2.0)),
                            egui::Rounding::same(0.0),
                            dot,
                        );
                        x += 22.0;
                    }
                    y += 22.0;
                }

                let content_w = ui.available_width();

                // ===== 仓库输入：地址 + 扫描一行，筛选/Token/保存位置一行
                // 以前是「标题一行 + 三行输入 + 筛选一行 + 保存一行」，光输入区就吃掉半屏，
                // 文件列表被挤得只剩几行。这里压成两行，把高度让给列表。
                pixel_card(ui, egui::vec2(16.0, 12.0), |ui| {
                    ui.set_max_width(content_w - 46.0);
                    let scan_label = if self.scanning {
                        "扫描中…"
                    } else {
                        "扫描 Release"
                    };
                    let btn_w = 146.0;
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(72.0, 42.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    egui::RichText::new("仓库地址").font(px(14.0)).color(TEXT2),
                                )
                                .on_hover_text(
                                    "每行一个，支持 owner/repo、GitHub 链接、git@ 形式",
                                );
                            },
                        );
                        let inp_w = (ui.available_width() - btn_w - 130.0).max(200.0);
                        let resp = input_box(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.repos)
                                    .frame(false)
                                    .desired_rows(2)
                                    .desired_width(inp_w - 30.0)
                                    .font(egui::FontId::new(14.0, egui::FontFamily::Monospace))
                                    .hint_text("microsoft/PowerToys    sharkdp/bat"),
                            )
                        });
                        input_context_menu(&resp, &mut self.repos, true);
                        check_row(ui, &mut self.verify, "SHA-256")
                            .on_hover_text("下载后自动核对 GitHub 提供的 SHA-256。未提供摘要时只检查大小。");
                        ui.add_space(6.0);
                        if pixel_button(
                            ui,
                            scan_label,
                            btn_w,
                            42.0,
                            BtnKind::Primary,
                            !self.scanning,
                        )
                        .clicked()
                        {
                            do_scan = true;
                        }
                    });

                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        let filters_before = (self.latest_only, self.include_pre);
                        check_row_tip(
                            ui,
                            &mut self.latest_only,
                            "只取最新版本",
                            TIP_LATEST.0,
                            TIP_LATEST.1,
                            &mut hover_tip,
                        );
                        ui.add_space(2.0);
                        check_row_tip(
                            ui,
                            &mut self.include_pre,
                            "包含 Pre-release",
                            TIP_PRE.0,
                            TIP_PRE.1,
                            &mut hover_tip,
                        );
                        // 切换筛选条件后自动重扫，省得再点一次按钮
                        if (self.latest_only, self.include_pre) != filters_before
                            && !self.rows.is_empty()
                            && !self.scanning
                        {
                            do_scan = true;
                        }
                        ui.add_space(8.0);
                        let token_label = field_label_tip(ui, "Token");
                        input_box(ui, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.token)
                                    .frame(false)
                                    .desired_width(126.0)
                                    .hint_text("可选"),
                            )
                        });
                        if token_label.hovered() {
                            hover_tip = Some(Tip {
                                title: TIP_TOKEN.0,
                                body: TIP_TOKEN.1,
                                anchor: token_label.rect,
                            });
                        }

                        // 右半边：保存位置（记住上次选的目录，右键可粘贴）
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if pixel_button(ui, "打开目录", 96.0, 34.0, BtnKind::Ghost, true)
                                    .clicked()
                                {
                                    do_open = true;
                                }
                                if pixel_button(ui, "浏览…", 74.0, 34.0, BtnKind::Ghost, true)
                                    .clicked()
                                {
                                    if let Some(dir) = pick_folder() {
                                        self.outdir = dir;
                                    }
                                }
                                let box_w = (ui.available_width() - 60.0).max(140.0);
                                let resp = input_box(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.outdir)
                                            .frame(false)
                                            .desired_width(box_w - 24.0),
                                    )
                                });
                                input_context_menu(&resp, &mut self.outdir, false);
                                field_label(ui, "保存到");
                            },
                        );
                    });
                });

                if !self.errors.is_empty() {
                    ui.add_space(12.0);
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(255, 238, 194))
                        .stroke(egui::Stroke::new(2.5, INK))
                        .rounding(egui::Rounding::same(0.0))
                        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            for e in &self.errors {
                                ui.label(
                                    egui::RichText::new(e)
                                        .font(pr(13.5))
                                        .color(egui::Color32::from_rgb(138, 82, 6)),
                                );
                            }
                        });
                }

                ui.add_space(14.0);

                // ===== 断点续传提示条
                if self.show_pending && !self.pending.is_empty() && !downloading {
                    let have: u64 = self.pending.iter().map(|(_, h)| *h).sum();
                    let size: u64 = self.pending.iter().map(|(m, _)| m.size).sum();
                    let pct = if size > 0 {
                        (have as f64 / size as f64 * 100.0).min(100.0)
                    } else {
                        0.0
                    };
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(255, 236, 190))
                        .stroke(egui::Stroke::new(3.0, INK))
                        .rounding(egui::Rounding::same(0.0))
                        .inner_margin(egui::Margin::symmetric(16.0, 12.0))
                        .outer_margin(egui::Margin {
                            right: SH + 3.0,
                            bottom: SH + 3.0,
                            left: 0.0,
                            top: 0.0,
                        })
                        .show(ui, |ui| {
                            ui.set_min_width(content_w - 52.0);
                            ui.horizontal(|ui| {
                                // 左侧：小方块 + 文案
                                let (mark, _) = ui.allocate_exact_size(
                                    egui::vec2(12.0, 12.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    mark,
                                    egui::Rounding::same(0.0),
                                    egui::Color32::from_rgb(198, 48, 32),
                                );
                                ui.add_space(3.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "有 {} 个文件上次没下完 · 已下 {} / {}（{:.0}%）",
                                            self.pending.len(),
                                            fmt_size(have),
                                            fmt_size(size),
                                            pct
                                        ))
                                        .font(px(15.0))
                                        .color(INK),
                                    );
                                    ui.add_space(1.0);
                                    ui.label(
                                        egui::RichText::new(
                                            "点「继续下载」从断点接着下，已经下好的部分不会重下。",
                                        )
                                        .font(pr(12.5))
                                        .color(egui::Color32::from_rgb(120, 78, 8)),
                                    );
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if pixel_button(
                                            ui,
                                            "删除断点",
                                            0.0,
                                            38.0,
                                            BtnKind::Ghost,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            do_drop_pending = true;
                                        }
                                        ui.add_space(2.0);
                                        if pixel_button(
                                            ui,
                                            "继续下载",
                                            118.0,
                                            38.0,
                                            BtnKind::Primary,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            do_resume = true;
                                        }
                                    },
                                );
                            });
                        });
                }

                ui.add_space(14.0);

                // ===== 文件列表
                let list_h = (ui.available_height() - 6.0).max(220.0);
                let snapshot = self.progress_snapshot();
                self.draw_file_list(ui, list_h, &snapshot, content_w, &mut do_probe);
            });

        if do_scan {
            self.start_scan(ctx);
        }
        if do_probe {
            self.start_probe(ctx);
        }
        if do_download {
            self.start_download();
        }
        if do_cancel {
            self.cancel.store(true, Ordering::SeqCst);
            self.status = "正在停止…".into();
        }
        if do_open {
            open_path(&self.outdir);
        }
        if do_resume {
            self.start_resume();
        }
        if do_drop_pending {
            self.drop_pending();
        }

        // 浮在最上层，最后画，避免被卡片/表格盖住
        self.draw_promo(ctx);
        // 下载完成后的询问框盖在一切之上
        self.draw_done(ctx);
        // 「全部下载」的二次确认压在最上面
        self.draw_confirm_all(ctx);

        // 截图自查用：RO_TIP=pre|token|latest 直接把对应说明钉在固定位置
        if let Some(which) = self.tip_force.clone() {
            let (title, body) = match which.as_str() {
                "latest" => TIP_LATEST,
                "token" => TIP_TOKEN,
                _ => TIP_PRE,
            };
            let tip = Tip {
                title,
                body,
                anchor: egui::Rect::from_min_size(egui::pos2(60.0, 240.0), egui::vec2(240.0, 30.0)),
            };
            let pos = self.tip_position(ctx, tip);
            show_tip(ctx, tip, pos);
        } else if let Some(tip) = hover_tip {
            // 在同一处停够 0.32 秒才弹，鼠标只是划过不会闪出卡片
            let now = Instant::now();
            let started = match self.tip_wait {
                Some((k, t)) if k == tip.title => t,
                _ => {
                    self.tip_wait = Some((tip.title, now));
                    self.tip_pos = None;
                    now
                }
            };
            let delay = Duration::from_millis(320);
            let waited = now.saturating_duration_since(started);
            if waited >= delay {
                // 位置在弹出那一刻定下来，之后鼠标微动卡片不会跟着抖
                let pos = match self.tip_pos {
                    Some(p) => p,
                    None => {
                        let p = self.tip_position(ctx, tip);
                        self.tip_pos = Some(p);
                        p
                    }
                };
                show_tip(ctx, tip, pos);
            } else {
                ctx.request_repaint_after(delay - waited);
            }
        } else {
            self.tip_wait = None;
            self.tip_pos = None;
        }

        // 偏好（保存目录、列宽、折叠状态…）攒一下再落盘
        self.flush_settings(false);
        if self.settings_dirty_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
    }
}


/// 隐藏的下载自测入口：--dl <url> <size> <outdir> [name]
fn bench_download(args: &[String]) {
    let url = args.get(2).cloned().unwrap_or_default();
    let size: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let outdir = args
        .get(4)
        .cloned()
        .unwrap_or_else(|| "_dl_out".to_string());
    let name = args
        .get(5)
        .cloned()
        .unwrap_or_else(|| "file.bin".to_string());
    let _ = std::fs::create_dir_all(&outdir);
    let row = Row {
        repo: "test/x".into(),
        digest: String::new(),
        verify: true,
        intro: String::new(),
        tag: "v1".into(),
        asset: name.clone(),
        folder: "Windows".into(),
        arch: "x64".into(),
        size,
        url,
        target: name,
        selected: true,
        resume: 0,
        rank: 0,
    };
    let prog = Arc::new(Mutex::new(Vec::new()));
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    // RO_DL_ROUTES="http://a/,http://b/" 可以模拟多条线路，用来测换线路/黑名单
    let routes: Vec<(String, String)> = match std::env::var("RO_DL_ROUTES") {
        Ok(v) if !v.trim().is_empty() => v
            .split(',')
            .enumerate()
            .map(|(i, p)| (format!("线路{}", i + 1), p.trim().to_string()))
            .collect(),
        _ => vec![("直连".to_string(), String::new())],
    };
    let t0 = Instant::now();
    spawn_download(
        vec![row],
        outdir,
        routes,
        prog.clone(),
        cancel,
        done.clone(),
    );
    while !done.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(300) {
        std::thread::sleep(Duration::from_millis(200));
    }
    let el = t0.elapsed().as_secs_f64();
    let snapshot = prog.lock().map(|v| v.clone()).unwrap_or_default();
    for p in snapshot.iter() {
        println!(
            "status={} recv={}/{} err={} elapsed={:.2}s avg={}",
            p.status,
            p.received,
            p.total,
            p.error,
            el,
            fmt_speed(p.received as f64 / el.max(0.05))
        );
    }
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    // 老版本把 routes.pool.json / routes.stats.json 写在 exe 旁边，先挪走再干净启动
    migrate_legacy_cache();
    if args.iter().any(|a| a == "--selftest") {
        selftest();
        return Ok(());
    }
    if args.iter().any(|a| a == "--dl") {
        bench_download(&args);
        return Ok(());
    }
    if args.iter().any(|a| a == "--pick") {
        match pick_folder() {
            Some(p) => println!("选中目录: {}", p),
            None => println!("未选择（取消或调用失败）"),
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--fontcheck") {
        font_check();
        return Ok(());
    }
    // 自测入口：打印最终生效的线路表（线路池 + exe 同目录 routes.txt）
    if args.iter().any(|a| a == "--routes") {
        if let Some(c) = load_pool_cache() {
            *pool() = c;
        }
        let list = all_routes();
        let p = pool();
        println!(
            "线路池来源 {} · v{} · {} 条 · 更新于 {}",
            src_cn(&p.source),
            p.ver,
            if p.routes.is_empty() { 0 } else { p.routes.len() },
            if p.updated.is_empty() { "未知" } else { &p.updated }
        );
        println!("共 {} 条线路：", list.len());
        for (i, (n, p)) in list.iter().enumerate() {
            println!("{:>2}. {:<20} {}", i + 1, n, p);
        }
        return Ok(());
    }
    // 自测入口：强制更新一次线路池
    if args.iter().any(|a| a == "--pool") {
        let info = refresh_pool(true);
        let msg = if info.routes.is_empty() {
            "失败：没拉到任何线路（继续用内置表）".to_string()
        } else {
            format!(
                "成功 {} · v{} · {} 条 · 更新于 {}",
                src_cn(&info.source),
                info.ver,
                info.routes.len(),
                if info.updated.is_empty() { "未知" } else { &info.updated }
            )
        };
        println!("{}", msg);
        let path = std::env::temp_dir().join("ro-pool-check.txt");
        let _ = std::fs::write(&path, &msg);
        println!("已写入 {}", path.display());
        return Ok(());
    }
    // 自测入口：读一次剪贴板（验证 Win32 那段 FFI 真的能拿到文本）
    if args.iter().any(|a| a == "--clip") {
        let text = clipboard_text().unwrap_or_default();
        let path = std::env::temp_dir().join("ro-clip.txt");
        let _ = std::fs::write(&path, &text);
        println!("clipboard {} 字 → {}", text.chars().count(), path.display());
        return Ok(());
    }
    // 自测入口：跑一次「检测更新」，把结果写进临时文件（GUI 子系统没有 stdout）
    if args.iter().any(|a| a == "--check-update") {
        let msg = match fetch_latest_desktop() {
            Ok((tag, url)) => {
                let cur = parse_ver(APP_VERSION).unwrap_or((0, 0, 0));
                let new = parse_ver(&tag).unwrap_or((0, 0, 0));
                let st = if new > cur { "有新版本" } else { "已是最新" };
                format!("{} current={} latest={} url={}", st, APP_VERSION, tag, url)
            }
            Err(e) => format!("失败：{}", e),
        };
        println!("{}", msg);
        let p = std::env::temp_dir().join("ro-update-check.txt");
        let _ = std::fs::write(&p, &msg);
        println!("已写入 {}", p.display());
        return Ok(());
    }
    // 隐藏自测入口：列出某个目录里可续传的任务
    if args.iter().any(|a| a == "--pending") {
        let dir = args.get(2).cloned().unwrap_or_default();
        let list = scan_pending(&dir);
        println!("pending={}", list.len());
        for (m, h) in list {
            let pct = if m.size > 0 {
                h as f64 / m.size as f64 * 100.0
            } else {
                0.0
            };
            println!(
                "  {}  {}/{} ({:.0}%)  {}",
                m.target,
                fmt_size(h),
                fmt_size(m.size),
                pct,
                m.url
            );
        }
        return Ok(());
    }
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon.rgba").to_vec(),
        width: 256,
        height: 256,
    };
    // 窗口大小/位置：上次怎么摆的，这次就怎么开
    let st = Settings::load();
    let mut vp = egui::ViewportBuilder::default()
        .with_inner_size([st.win_w, st.win_h])
        .with_min_inner_size([960.0, 600.0])
        .with_icon(icon)
        .with_title(APP_NAME);
    if let (Some(x), Some(y)) = (st.win_x, st.win_y) {
        // 掉到屏幕外（比如外接显示器拔了）就别用这个位置了，免得开出来看不见
        if x.abs() < 20000.0 && y.abs() < 20000.0 {
            vp = vp.with_position([x, y]);
        }
    }
    if st.win_max {
        vp = vp.with_maximized(true);
    }
    let options = eframe::NativeOptions {
        viewport: vp,
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_banner_uses_only_stable_releases_and_official_links() {
        let releases = serde_json::json!([
            {"tag_name":"v2.0.0","draft":true}, {"tag_name":"v2.1.0","prerelease":true},
            {"tag_name":"v3.0.0-beta"}, {"tag_name":"ext-v2.1.1"}, {"tag_name":"v1.9.0"},
            {"tag_name":"v1.10.0","html_url":"https://example.org/"}
        ]);
        let (tag,link) = newest_stable_desktop(&releases).unwrap();
        assert_eq!(tag, "v1.10.0");
        assert_eq!(link, format!("https://github.com/{REPO_SLUG}/releases/tag/v1.10.0"));
        assert!(parse_ver(&tag) > parse_ver("1.9.0"));
    }

    /// 用户反馈「99% 又从头下」的根因之一：`.part` 和 `.partN` 同时存在时，
    /// 旧代码把两份字节数加在一起，超过文件总大小 → 下次启动判定断点损坏 → 清空重下。
    #[test]
    fn part_bytes_prefers_segmented() {
        let dir = std::env::temp_dir().join(format!("ro-partbytes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = "demo.zip";

        // 只有单连接断点
        std::fs::write(dir.join(format!("{}.part", target)), vec![0u8; 300]).unwrap();
        assert_eq!(part_bytes(&dir, target), 300, "只有 .part 时取它的大小");

        // 同时存在分片断点（老版本退回单连接留下的现场）
        std::fs::write(dir.join(format!("{}.part0", target)), vec![0u8; 400]).unwrap();
        std::fs::write(dir.join(format!("{}.part1", target)), vec![0u8; 200]).unwrap();
        assert_eq!(
            part_bytes(&dir, target),
            600,
            "有分片就只认分片，不能把 .part 也加进去"
        );

        // 清单文件不算进度
        std::fs::write(dir.join(format!("{}.part.meta", target)), "v=1\n").unwrap();
        assert_eq!(part_bytes(&dir, target), 600, "meta 不是数据");

        let _ = std::fs::remove_dir_all(&dir);
    }


    /// 用户报的现场：qianyiai/KuroCat v5.1.3 的 10 个资源
    #[test]
    fn classify_kurocat_assets() {
        let cases = [
            ("KuroCat-5.1.3-x64-setup.exe", "Windows"),
            ("KuroCat-v5.1.3-android.apk", "Android"),
            ("KuroCat-v5.1.3-linux-amd64.AppImage", "Linux"),
            ("KuroCat-v5.1.3-linux-amd64.deb", "Linux"),
            ("KuroCat-v5.1.3-linux-arm64.AppImage", "Linux"),
            ("KuroCat-v5.1.3-linux-arm64.deb", "Linux"),
            ("KuroCat-v5.1.3-macos-universal.app.tar.gz", "macOS"),
            ("KuroCat-v5.1.3-macos-universal.dmg", "macOS"),
            ("KuroCat-v5.1.3-win7-x64-portable.zip", "Windows"),
            ("KuroCat-v5.1.3-win7-x86-portable.zip", "Windows"),
        ];
        for (name, want) in cases {
            let (_, folder, _) = classify(name);
            assert_eq!(folder, want, "{} 被分到了 {}", name, folder);
        }
    }

    #[test]
    fn classify_common_assets() {
        let cases = [
            ("tool-x86_64-unknown-linux-gnu.tar.gz", "Linux"),
            ("tool-x86_64-pc-windows-msvc.zip", "Windows"),
            ("tool-aarch64-apple-darwin.tar.gz", "macOS"),
            ("app-1.0.0-universal2.dmg", "macOS"),
            ("app-release.apk", "Android"),
            ("app-release.aab", "Android"),
            ("app_1.0.0_amd64.deb", "Linux"),
            ("app-1.0.0-x86_64.rpm", "Linux"),
            ("app-1.0.0.AppImage", "Linux"),
            ("source.tar.gz", "Others"),
        ];
        for (name, want) in cases {
            let (_, folder, _) = classify(name);
            assert_eq!(folder, want, "{} 被分到了 {}", name, folder);
        }
    }

    /// 归档目录是「仓库名/系统/」，文件名里也带系统，方便脱离目录也能认出来
    #[test]
    fn target_name_keeps_platform() {
        let t = build_target_name("qianyiai/KuroCat", "v5.1.3", "KuroCat-v5.1.3-android.apk", "Android", "unknown");
        assert!(t.contains("Android"), "{}", t);
        assert!(t.starts_with("KuroCat-"), "{}", t);
        let w = build_target_name("qianyiai/KuroCat", "v5.1.3", "KuroCat-v5.1.3-win7-x64-portable.zip", "Windows", "x64");
        assert!(w.contains("Windows"), "{}", w);
    }
}

/// 断点续传回归测试（用户反馈：多次暂停/重启，「有些能接着下，有些从头开始」）
///
/// 两条真实原因都在这儿复现：
///   1. 分片下到一半被停：断点必须留在磁盘上，下一次接着下；
///   2. 换到一条「不吃 Range」的镜像（返回 200 整包）：以前会 drop_segs / 截断，
///      把断点冲掉从 0 重下。线路顺序每次按测速重排，所以表现成「时好时坏」。
#[cfg(test)]
mod resume_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;

    struct Srv {
        base: String,             // 支持 Range 的地址
        norange: String,          // 同样的文件，但不吃 Range（模拟劣质镜像）
        served: Arc<AtomicU64>,   // 这一阶段服务器吐出多少字节
        stop: Arc<AtomicBool>,
    }

    fn start_server(data: Vec<u8>, throttle_us: u64) -> Srv {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let served = Arc::new(AtomicU64::new(0));
        let d = Arc::new(data);
        let stop2 = stop.clone();
        let sv = served.clone();
        std::thread::spawn(move || {
            for c in listener.incoming() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut conn) = c else { continue };
                let d = d.clone();
                let sv = sv.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    let mut req = Vec::new();
                    loop {
                        match conn.read(&mut buf) {
                            Ok(0) => return,
                            Ok(n) => {
                                req.extend_from_slice(&buf[..n]);
                                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => return,
                        }
                    }
                    let text = String::from_utf8_lossy(&req).to_string();
                    if text.starts_with("GET /busy/") {
                        let _ = conn.write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                    let norange = text.starts_with("GET /norange/");
                    let len = d.len();
                    let mut from = 0usize;
                    let mut to = len; // 开区间
                    if !norange {
                        if let Some(line) = text
                            .lines()
                            .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        {
                            if let Some(spec) = line.split('=').nth(1) {
                                let spec = spec.trim();
                                let mut it = spec.split('-');
                                from = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
                                if let Some(e) = it.next() {
                                    let e = e.trim();
                                    if !e.is_empty() {
                                        to = e.parse::<usize>().unwrap_or(len - 1) + 1;
                                    }
                                }
                            }
                        }
                    }
                    if from >= len {
                        let _ = conn.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                    let body = &d[from..to.min(len)];
                    let head = if norange {
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: none\r\nConnection: close\r\n\r\n", body.len())
                    } else {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            body.len(),
                            from,
                            to.min(len) - 1,
                            len
                        )
                    };
                    if conn.write_all(head.as_bytes()).is_err() {
                        return;
                    }
                    for chunk in body.chunks(64 * 1024) {
                        if conn.write_all(chunk).is_err() {
                            return;
                        }
                        sv.fetch_add(chunk.len() as u64, Ordering::SeqCst);
                        if throttle_us > 0 {
                            std::thread::sleep(Duration::from_micros(throttle_us));
                        }
                    }
                });
            }
        });
        Srv {
            base: format!("http://127.0.0.1:{}/file.bin", port),
            norange: format!("http://127.0.0.1:{}/norange/file.bin", port),
            served,
            stop,
        }
    }

    fn payload(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn row_of(url: &str, size: u64, target: &str) -> Row {
        Row {
            repo: "gityuanbao/liuxiaoyan-action".into(),
            digest: String::new(),
            verify: true,
            intro: String::new(),
            tag: "v58.1".into(),
            asset: target.into(),
            folder: "Windows".into(),
            arch: String::new(),
            size,
            url: url.into(),
            target: target.into(),
            selected: true,
            resume: 0,
            rank: 0,
        }
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ghdl-resume-{}-{}-{}",
            tag,
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn run_one(row: &Row, outdir: &str, routes: Vec<(String, String)>, cancel: Arc<AtomicBool>, prog: Arc<Mutex<Vec<FileProg>>>) {
        // 真实流程里这条是 spawn_download 填的，这里手动补上
        if let Ok(mut v) = prog.lock() {
            if v.is_empty() {
                v.push(FileProg {
                    asset: row.asset.clone(),
                    folder: row.folder.clone(),
                    target: row.target.clone(),
                    status: "排队中".into(),
                    received: 0,
                    total: row.size,
                    speed: 0.0,
                    error: String::new(),
                    note: String::new(),
                });
            }
        }
        let dead = Arc::new(Mutex::new(Vec::new()));
        download_one(row, outdir, &routes, &prog, &cancel, &dead, 0);
    }

    #[test]
    fn verify_resume_and_preserve_existing_file() {
        let root = tmpdir("digest");
        let dir = root.join("liuxiaoyan-action/Windows");
        std::fs::create_dir_all(&dir).unwrap();
        let mut row = row_of("https://github.com/gityuanbao/liuxiaoyan-action/releases/download/v58.1/app.zip", 3, "app.zip");
        row.intro = "项目简介\n第二行".into();
        row.digest = integrity::digest("sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(!row.digest.is_empty());
        write_meta(&dir, &row).unwrap();
        let meta = read_meta(&meta_path(&dir, &row.target)).unwrap();
        assert_eq!((&row.digest, &row.tag, &row.intro), (&meta.digest, &meta.tag, &meta.intro));
        let dest = dir.join("app.zip");
        let part = dir.join("app.zip.part");
        let project = dir.parent().unwrap();
        let info = project.join("gityuanbao-liuxiaoyan-action-项目说明.txt");
        let run = |row: &Row| {
            let prog = Arc::new(Mutex::new(Vec::new()));
            run_one(row, root.to_str().unwrap(), vec![], Arc::new(AtomicBool::new(false)), prog.clone());
            let p = prog.lock().unwrap();
            (p[0].status.clone(), p[0].note.clone(), p[0].error.clone())
        };
        std::fs::write(&dest, b"old").unwrap();
        std::fs::write(&part, b"abd").unwrap();
        let (status, _, error) = run(&row);
        assert_eq!(status, "失败");
        assert!(error.contains("SHA-256"));
        assert!(!part.exists() && !info.exists());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        std::fs::write(&part, b"abc").unwrap();
        let (status, note, _) = run(&row);
        assert_eq!(status, "完成");
        assert!(note.contains("通过"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"abc");
        let text = std::fs::read_to_string(&info).unwrap();
        assert!(text.contains("项目简介") && !text.contains("app.zip"));
        let link = project.join("gityuanbao-liuxiaoyan-action-仓库.html");
        let shortcut = std::fs::read_to_string(&link).unwrap();
        let home = "https://github.com/gityuanbao/liuxiaoyan-action";
        assert!(shortcut.contains(&format!("0;url={home}")));
        assert!(text.contains(&format!("{home}/releases")));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // 同一目录再下另一版本，保留用户改过的说明，只补回缺失的 HTML。
        std::fs::write(&info, "自定义说明").unwrap();
        std::fs::remove_file(&link).unwrap();
        row.tag = "v59".into();
        row.folder = "Linux".into();
        let linux = project.join("Linux");
        std::fs::create_dir_all(&linux).unwrap();
        std::fs::write(linux.join("app.zip.part"), b"abc").unwrap();
        assert_eq!(run(&row).0, "完成");
        assert_eq!(std::fs::read_to_string(info).unwrap(), "自定义说明");
        assert_eq!(std::fs::read_to_string(link).unwrap(), shortcut);
        assert_eq!(std::fs::read_dir(project).unwrap().count(), 4);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_project_documents() {
        let root = tmpdir("project-docs");
        let project = root.join("liuxiaoyan-action");
        std::thread::scope(|scope| {
            for i in 0..8 {
                let mut row = row_of("https://github.com/gityuanbao/liuxiaoyan-action/releases/download/v1/a.zip", 3, &format!("{i}.zip"));
                if i % 2 == 1 { row.folder = "macOS".into(); }
                let dir = project.join(&row.folder);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(format!("{i}.zip.part")), b"abc").unwrap();
                let root = &root;
                scope.spawn(move || {
                    let prog = Arc::new(Mutex::new(Vec::new()));
                    run_one(&row, root.to_str().unwrap(), vec![], Arc::new(AtomicBool::new(false)), prog.clone());
                    assert_eq!(prog.lock().unwrap()[0].status, "完成");
                });
            }
        });
        assert_eq!(std::fs::read_dir(&project).unwrap().count(), 4);
        for dir in ["Windows", "macOS"] {
            assert_eq!(std::fs::read_dir(project.join(dir)).unwrap().count(), 4);
        }
        assert!(project.join("gityuanbao-liuxiaoyan-action-项目说明.txt").is_file());
        assert!(project.join("gityuanbao-liuxiaoyan-action-仓库.html").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn check_range_and_paste() {
        assert!(integrity::range_ok(Some("bytes 2-5/8"), 2, 5, 8));
        for bad in [None, Some("bytes 0-3/8"), Some("bytes 2-5/9"), Some("bytes 2-6/8")] {
            assert!(!integrity::range_ok(bad, 2, 5, 8));
        }
        let mut text = String::from("仓库\nold");
        let pos = paste_text(&mut text, "a/b\r\nc/d", true, Some(3..6));
        assert_eq!((text.as_str(), pos), ("仓库\na/b\nc/d", 10));
        paste_text(&mut text, "\"D:\\下载\"\r\n", false, None);
        assert_eq!(text, "D:\\下载");
    }

    #[test]
    fn reject_truncated_response_and_failed_rename() {
        let root = tmpdir("short");
        let srv = start_server(b"ab".to_vec(), 0);
        let row = row_of(&srv.base, 3, "app.zip");
        let dir = root.join("liuxiaoyan-action/Windows");
        let prog = Arc::new(Mutex::new(Vec::new()));
        let cancel = Arc::new(AtomicBool::new(false));
        run_one(&row, root.to_str().unwrap(), vec![("local".into(), String::new())], cancel.clone(), prog.clone());
        assert_eq!(prog.lock().unwrap()[0].status, "失败");
        assert!(!dir.join("app.zip").exists());
        std::fs::create_dir(dir.join("app.zip")).unwrap();
        std::fs::write(dir.join("app.zip.part"), b"abc").unwrap();
        run_one(&row, root.to_str().unwrap(), vec![], cancel, prog.clone());
        assert_eq!(prog.lock().unwrap()[0].status, "失败");
        assert!(dir.join("app.zip.part").exists());
        srv.stop.store(true, Ordering::SeqCst);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 停止 → 接着下：断点必须还在，第二轮只补剩下的字节
    #[test]
    fn stop_then_resume_keeps_progress() {
        let size = 4 * 1024 * 1024;
        let data = payload(size);
        let srv = start_server(data.clone(), 120_000);
        let dir = tmpdir("stop");
        let outdir = dir.to_string_lossy().to_string();
        let target = "lx-v58.1-Windows.exe";
        let row = row_of(&srv.base, size as u64, target);
        let sub = PathBuf::from(&outdir).join("liuxiaoyan-action").join("Windows");

        // 第一轮：下到一半点停止
        let cancel = Arc::new(AtomicBool::new(false));
        let prog = Arc::new(Mutex::new(Vec::new()));
        {
            let c = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                c.store(true, Ordering::SeqCst);
            });
        }
        run_one(&row, &outdir, vec![("直连".into(), String::new())], cancel.clone(), prog.clone());
        let have = part_bytes(&sub, target);
        assert!(have > 0, "停下之后磁盘上应该有断点");
        assert!(have < size as u64, "不该在第一轮就下完，have={}", have);

        // 第二轮：重新点开始下载，只该补剩下的
        srv.served.store(0, Ordering::SeqCst);
        let prog2 = Arc::new(Mutex::new(Vec::new()));
        run_one(&row, &outdir, vec![("直连".into(), String::new())], Arc::new(AtomicBool::new(false)), prog2.clone());

        let dest = sub.join(target);
        let got = std::fs::read(&dest).expect("下载完成应该有成品文件");
        assert_eq!(got.len(), size, "成品大小不对");
        assert!(got == data, "成品内容和原文件不一致");
        let served = srv.served.load(Ordering::SeqCst);
        assert!(
            served < size as u64,
            "第二轮应该续传，实际又拉了 {} 字节（整文件 {}），说明断点被冲掉了",
            served,
            size
        );
        srv.stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn dynamic_blocks_and_legacy_resume() {
        let size=24*1024*1024;
        let data=payload(size);
        let srv=start_server(data.clone(),0);
        let alt=start_server(data.clone(),0);
        let root=tmpdir("multi");
        let sub=root.join("liuxiaoyan-action/Windows");
        std::fs::create_dir_all(&sub).unwrap();
        let row=row_of(&srv.base,size as u64,"multi.zip");
        let routes=vec![("备用".into(),alt.base.clone()+"/"),("直连".into(),String::new())];
        let run=||run_one(&row,root.to_str().unwrap(),routes.clone(),Arc::new(AtomicBool::new(false)),Arc::new(Mutex::new(Vec::new())));
        assert_eq!(accelerate::count(size as u64,false),12);
        run();
        assert_eq!(std::fs::read(sub.join("multi.zip")).unwrap(),data);
        assert!(srv.served.load(Ordering::SeqCst)>0 && alt.served.load(Ordering::SeqCst)>0);
        assert_eq!(srv.served.load(Ordering::SeqCst)+alt.served.load(Ordering::SeqCst),size as u64);
        std::fs::remove_file(sub.join("multi.zip")).unwrap();
        // 旧版第 7 片的位置在新分块下不同，必须沿用旧布局。
        std::fs::write(sub.join("multi.zip.part6"),&data[size*6/8..size*6/8+1000]).unwrap();
        run();
        assert_eq!(std::fs::read(sub.join("multi.zip")).unwrap(),data);
        assert_eq!(srv.served.load(Ordering::SeqCst)+alt.served.load(Ordering::SeqCst),2*size as u64-1000);
        srv.stop.store(true,Ordering::SeqCst);
        alt.stop.store(true,Ordering::SeqCst);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn busy_mirrors_reach_direct_and_keep_resume() {
        let size = 2 * 1024 * 1024;
        let data = payload(size);
        let srv = start_server(data.clone(), 0);
        let root = tmpdir("busy");
        let sub = root.join("liuxiaoyan-action/Windows");
        std::fs::create_dir_all(&sub).unwrap();
        let row = row_of(&srv.base, size as u64, "file.bin");
        let run = |routes| {
            let p = Arc::new(Mutex::new(Vec::new()));
            run_one(&row, root.to_str().unwrap(), routes, Arc::new(AtomicBool::new(false)), p.clone());
            let state = p.lock().unwrap()[0].status.clone();
            state
        };
        let seg = sub.join("file.bin.part0");
        std::fs::write(&seg, &data[..1024]).unwrap();
        assert_eq!(run(vec![("不支持续传".into(), srv.norange.clone())]), "失败");
        assert_eq!(std::fs::read(&seg).unwrap(), &data[..1024]);
        let busy = srv.base.replace("/file.bin", "/busy/");
        let mut routes: Vec<_> = (0..5).map(|i| (i.to_string(), format!("{busy}{i}/"))).collect();
        routes.push(("直连".into(), String::new()));
        srv.served.store(0, Ordering::SeqCst);
        assert_eq!(run(routes.clone()), "完成");
        assert_eq!(std::fs::read(sub.join("file.bin")).unwrap(), data);
        assert_eq!(srv.served.load(Ordering::SeqCst), size as u64 - 1024);
        // 单连接也要保留断点，不能误当成新分片下载。
        let part = sub.join("file.bin.part");
        std::fs::write(&part, &data[..2048]).unwrap();
        assert_eq!(run(vec![("不支持续传".into(), srv.norange.clone())]), "失败");
        assert_eq!(std::fs::read(&part).unwrap(), &data[..2048]);
        srv.served.store(0, Ordering::SeqCst);
        assert_eq!(run(routes), "完成");
        assert_eq!(srv.served.load(Ordering::SeqCst), size as u64 - 2048);
        srv.stop.store(true, Ordering::SeqCst);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 换线路：第一条镜像不吃 Range，也绝不能把断点清掉
    #[test]
    fn norange_route_does_not_wipe_progress() {
        let size = 4 * 1024 * 1024;
        let data = payload(size);
        let srv = start_server(data.clone(), 120_000);
        let dir = tmpdir("norange");
        let outdir = dir.to_string_lossy().to_string();
        let target = "lx-v58.1-Windows.exe";
        let row = row_of(&srv.base, size as u64, target);
        let sub = PathBuf::from(&outdir).join("liuxiaoyan-action").join("Windows");

        // 先造一个「下到一半」的现场
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let c = cancel.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                c.store(true, Ordering::SeqCst);
            });
        }
        run_one(&row, &outdir, vec![("直连".into(), String::new())], cancel.clone(), Arc::new(Mutex::new(Vec::new())));
        let have = part_bytes(&sub, target);
        assert!(have > 0 && have < size as u64, "断点没造出来：{}", have);

        // 第二轮：先给一条不吃 Range 的镜像，再给一条正常的
        srv.served.store(0, Ordering::SeqCst);
        let routes = vec![
            ("不吃Range的镜像".to_string(), srv.norange.clone()),
            ("直连".to_string(), String::new()),
        ];
        run_one(&row, &outdir, routes, Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));

        let dest = sub.join(target);
        let got = std::fs::read(&dest).expect("换线路后应该能下完");
        assert!(got == data, "换线路后成品内容不对");
        let served = srv.served.load(Ordering::SeqCst);
        assert!(
            served < size as u64,
            "换到不吃 Range 的镜像把断点冲掉了：又拉了 {} 字节（整文件 {}）",
            served,
            size
        );
        srv.stop.store(true, Ordering::SeqCst);
    }
}
