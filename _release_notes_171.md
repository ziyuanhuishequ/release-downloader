# v1.7.1 —— 桌面端 + 扩展放进同一个最新版；扩展修好「文件名变成一串 UUID」

## 一、这个版本主要解决两件事

### 1. 最新版里现在桌面端和扩展都有

以前桌面端和扩展各自发 Release，于是仓库首页「Latest」那一条只挂着扩展的两个 zip，
想下桌面版还得往下翻历史版本。从这一版起不再拆开发：

| 一个最新版里包含 | 文件 |
| --- | --- |
| Windows 桌面端 | `GitHub-Release-Downloader-Desktop-v1.7.1.exe` |
| macOS 桌面端（通用二进制） | `GitHub-Release-Downloader-macOS-v1.7.1-universal.zip` |
| Chrome / Edge / Brave / 360 / QQ 扩展 | `GitHub-Release-Downloader-Ext-v1.6.2-chrome.zip` |
| Firefox 扩展 | `GitHub-Release-Downloader-Ext-v1.6.2-firefox.zip` |
| Rust 源码 | `GitHub-Release-Downloader-Source-v1.7.1.zip` |

桌面端功能与 1.7.0 完全一致，只把版本号对齐（免得「最新版里那个 exe 怎么还是 1.7.0」）。

### 2. 扩展下载下来的文件名不再是一串 UUID（1.6.2）

有用户反馈：扩展下完的文件叫 `7250d322-7d4e-4150-b692-c2121e18b8fe`，没有后缀，
自己补上 `.zip` / `.exe` 才能用。

根因不在下载逻辑，在 Chrome 的一条硬规矩：

> `filename is ignored if there are any onDeterminingFilename listeners registered by any extensions.`
> —— 只要浏览器里**任意一个**扩展注册了「接管下载文件名」的事件，`downloads.download()`
> 里传的文件名就一律被忽略。

IDM、迅雷、各种下载管理器、部分网盘助手都会无条件注册这个事件。而分片下载最后交出去的
是内存里的一个 `blob:` 地址，blob 本身不携带文件名，浏览器只能拿地址末段当名字 ——
那一段正好就是 UUID。又因为我们当时把 blob 标成 `application/octet-stream`，
连「按类型补后缀」的机会都没有，于是文件既没名字也没后缀。

**这一版做了三层处理：**

1. **把自己的名字抢回来**：扩展自己也注册 `onDeterminingFilename`，只对自己发起的下载
   （地址登记表命中，或 `byExtensionId` 是自己）重新 `suggest` 一次归档路径，
   别人的下载一律 `suggest({ filename: item.filename })` 原样放行，不去干扰。
   顺手也修好了「Service Worker 被回收后登记表丢了」的情况 —— 按 `downloadId` 还能找回名字。
2. **后缀兜底**：拼 blob 时按资源名给真实 MIME（zip / exe / dmg / apk / deb / rpm / 7z …），
   万一名字又被别的扩展抢走，浏览器也能按类型补出正确后缀，文件直接双击就能开。
3. **路径补后缀**：`KuroCat-5.1.3-x64-setup` 这种「版本号里的点被误当成扩展名」的路径，
   也能正确补上 `.exe`；资源名本身没后缀时不会瞎加。

## 二、升级方式

- **桌面端**：直接换掉旧的 exe 即可，配置文件不动。
- **扩展**：解压覆盖原目录 → `chrome://extensions` → 点扩展卡片上的刷新（↻）。
  也可以用仓库里的脚本：`python tools/update_ext.py`。
  已经装了 1.6.1 的，扩展的设置页会自己提示有 1.6.2。

## 三、验证

- `tools/test_ext_filename.mjs`：26 项断言全绿（文件名抢回、别人放行、MIME、路径补后缀、源码接线）。
- 其余扩展与桌面端测试（`test_ext` / `test_naming` / `test_panel_size` / `test_ext_update` /
  `test_options_render` / `test_dom` / `test_firefox_bg`）全部通过。
- 桌面端 `--selftest` 通过：扫仓库、测线路、多文件下载均正常。
