#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""把 extension/ 打包成可安装的压缩包

用法：python build.py
产物（输出到仓库根目录）：
  GitHub-Release-Downloader-Ext-v1.0.0-chrome.zip    Chrome / Edge / Brave / 360 / QQ
  GitHub-Release-Downloader-Ext-v1.0.0-firefox.zip   Firefox

注意：文件名保持 ASCII，GitHub Release 上传时中文名会被转义成乱码。
"""
import json
import os
import shutil
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
VER = json.load(open(os.path.join(HERE, "manifest.json"), encoding="utf-8"))["version"]
NAME = f"GitHub-Release-Downloader-Ext-v{VER}"

SKIP_DIRS = {"screenshots", "__pycache__", "node_modules", ".git"}
SKIP_FILES = {"build.py", "make_icons.py", "README.md", ".DS_Store"}

# 自建加速节点的 Worker 代码：主文件放仓库 worker/ 下（方便单独维护和直接在
# Cloudflare 后台粘贴），打包时同步一份到 src/，设置页用 getURL 读出来显示。
WORKER_SRC = os.path.join(ROOT, "worker", "gh-relay.js")
WORKER_DST = os.path.join(HERE, "src", "relay-worker.txt")


def sync_worker():
    if not os.path.isfile(WORKER_SRC):
        return
    data = open(WORKER_SRC, encoding="utf-8").read()
    if os.path.isfile(WORKER_DST) and open(WORKER_DST, encoding="utf-8").read() == data:
        return
    open(WORKER_DST, "w", encoding="utf-8", newline="\n").write(data)
    print("同步 worker/gh-relay.js -> src/relay-worker.txt")


def collect():
    out = []
    for dp, dns, fns in os.walk(HERE):
        dns[:] = [d for d in dns if d not in SKIP_DIRS]
        for fn in fns:
            if fn in SKIP_FILES or fn.endswith((".pyc", ".zip", ".bmp")):
                continue
            full = os.path.join(dp, fn)
            rel = os.path.relpath(full, HERE).replace("\\", "/")
            out.append(rel)
    return sorted(out)


def firefox_manifest():
    m = json.load(open(os.path.join(HERE, "manifest.json"), encoding="utf-8"))
    m.pop("minimum_chrome_version", None)
    m.pop("optional_host_permissions", None)
    # Firefox 没有 offscreen 权限，声明了会报警告
    if "permissions" in m:
        m["permissions"] = [p for p in m["permissions"] if p != "offscreen"]
    # 但它本来就有后台页面（带 DOM 和 Blob）：把 off.js 直接放进 background.scripts，
    # 分片下载照常可用，不会再退化成单连接
    m["background"] = {"scripts": ["src/common.js", "src/sha256.js", "src/off.js", "src/bg.js"]}
    m["browser_specific_settings"] = {
        "gecko": {
            "id": "gh-release-helper@ziyuanhuishequ",
            "strict_min_version": "115.0"
        }
    }
    # Firefox 的 action 不接受 default_icon 里的 128 以外尺寸？实际都支持，保持原样
    return m


def write_zip(target, manifest_override=None, extra_note=None):
    names = collect()
    with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for rel in names:
            data_path = os.path.join(HERE, rel)
            if rel == "manifest.json" and manifest_override:
                z.writestr(rel, json.dumps(manifest_override, ensure_ascii=False, indent=2))
            else:
                z.write(data_path, rel)
        if extra_note:
            z.writestr("安装说明.txt", extra_note)
    size = os.path.getsize(target) / 1024
    print(f"{os.path.basename(target)}  {len(names)} 文件  {size:.0f} KB")
    return target


NOTE_COMMON = """GitHub Release 下载助手（浏览器扩展）v{ver}
==========================================

纯浏览器运行，不需要安装任何桌面软件。

Chrome / Edge / Brave / 360 / QQ 浏览器（Chromium 内核）
------------------------------------------------------
1. 解压本压缩包到一个固定位置（不要解压到临时目录，删掉扩展就失效）
2. 打开 chrome://extensions （Edge 是 edge://extensions）
3. 右上角打开「开发者模式」
4. 点「加载已解压的扩展程序」，选择本压缩包解压出来的文件夹
5. 装好后右上角会出现珊瑚色图标，点它即可使用

Firefox
-------
1. 地址栏输入 about:debugging#/runtime/this-firefox
2. 点「临时载入附加组件」，选中解压目录里的 manifest.json
   （Firefox 的临时加载在重启后失效，需要长期使用请用开发者版签名，或用 Chrome/Edge）

怎么用
------
方式一：打开任意 GitHub 的 Release 页面，右下角会出现下载面板。
        默认一个都不勾：点文件名勾上要下的，再点「下载 N 个文件」；
        懒得挑就点右边的「全部 N 个」，一次把当前版本所有文件丢进队列。
方式二：在 GitHub 发布页点扩展图标，直接勾选网页附件。不在仓库页面时，可粘贴 owner/repo 手动扫描。

下载的文件会存到「下载/仓库名/系统/」下（Windows、macOS、Linux、安卓各一个文件夹），可在设置里关掉归档。
扩展会自动测试 20 条加速线路，挑最快的一条（并且一直盯着，哪条快换哪条）；
下载中断会自动换线路重试。

有新版本会提醒
--------------
扩展是「加载已解压」安装，浏览器不会帮你自动升级。所以扩展自己会去查：
面板顶部出现「发现新版本 vX」时，点「立即更新」打开官网下载页，
下新包解压覆盖原文件夹，再到扩展管理页点一次「重新加载」即可。
设置页「版本与更新」里也能手动点「检测更新」。

作者
----
B 站：https://space.bilibili.com/175870152
（扩展面板标题栏、弹窗右上角、设置页都有一个小电视图标，点开就是这里）

下载中
------
· 每个任务都能「暂停 / 继续」，分片任务已下好的部分留着，继续时接着下，不重来；
· 文件列表用角标区分「未下载 / 下载中 / 已暂停 / 已下载」，
  点「只看未下载」可以过滤掉已经下过的；
· 每天 19:00 到午夜自动启用晚高峰模式。可以在设置中关闭。
· 大于内存上限的任务优先使用磁盘分片，浏览器重启后点「继续」复用完整分片。
· 已有分片但所有线路都忙时，会等 10 秒重试，失败后再等 30 秒。若任务暂停，请保持浏览器开启，稍后点「继续」。
· 要用 IDM 或 NDM 时，点扩展图标，选择「暂停接管 15 分钟」，再复制原链。已有任务需要手动暂停。
· 每个项目只保存一份 TXT 项目说明和一份 HTML 仓库链接，所有版本和平台共用。
· 底部「线路」点开能看到每条线路的实测速度和成功率，点一条固定使用；
  线路池会从 GitHub 自动更新，镜像增减不用等扩展升级。

常见问题
--------
· 提示限流时，在「设置 → GitHub Token」查询直连额度，按提示的本地时间重试。
  匿名额度按公网 IP 共享。普通 403 也可能是权限不足或镜像拒绝访问。
· 切换版本不消耗请求。5 分钟内重复扫描优先读缓存，点版本旁的 ↻ 可刷新。
· 某个线路下载下来是网页而不是文件：扩展在下载前会先探一字节校验，
  发现不对自动换线，不会把错误页存成文件。
· 想要更多线路：设置页「线路」里一行一条追加，格式 名称|https://前缀/
"""


def main():
    sync_worker()
    chrome_note = NOTE_COMMON.format(ver=VER)
    c = write_zip(os.path.join(ROOT, f"{NAME}-chrome.zip"), None, chrome_note)
    f = write_zip(os.path.join(ROOT, f"{NAME}-firefox.zip"), firefox_manifest(),
                  chrome_note.replace("Chrome / Edge / Brave / 360 / QQ 浏览器（Chromium 内核）\n------------------------------------------------------\n",
                                      "【本包为 Firefox 版】\n\nChrome / Edge / Brave / 360 / QQ 浏览器（Chromium 内核）\n------------------------------------------------------\n"))
    # 免解压直接用：生成一个解压好的目录，方便「加载已解压的扩展程序」直接选
    out_dir = os.path.join(ROOT, "浏览器扩展")
    if os.path.isdir(out_dir):
        shutil.rmtree(out_dir, ignore_errors=True)
    # 目录被资源管理器/杀毒软件占用时 rmtree 会静默失败，这里允许覆盖写入，
    # 否则整个打包流程会在「复制目录」这一步报 FileExistsError（zip 其实已经好了）。
    shutil.copytree(HERE, out_dir, dirs_exist_ok=True, ignore=shutil.ignore_patterns(
        "screenshots", "__pycache__", "build.py", "make_icons.py", "README.md", "*.zip"))
    open(os.path.join(out_dir, "安装说明.txt"), "w", encoding="utf-8", newline="\r\n").write(chrome_note)
    print("目录：浏览器扩展/")
    return c, f


if __name__ == "__main__":
    main()
