"""打包源码 zip：GitHub-Release-Downloader-Source-v<版本>.zip

包含源码、资源、文档、截图和测试脚本，排除 target/ 和打包产物。
"""
import json
import os
import re
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
toml = open(os.path.join(ROOT, "rust", "Cargo.toml"), encoding="utf-8").read()
VER = re.search(r'^version = "([^"]+)"', toml, re.M).group(1)
# 桌面版和扩展可独立升级，避免扩展发版时覆盖上一个桌面版的源码包。
with open(os.path.join(ROOT, "extension", "manifest.json"), encoding="utf-8") as manifest:
    ext_ver = json.load(manifest)["version"]
VER = max(VER, ext_ver, key=lambda v: tuple(map(int, v.split("."))))
PREFIX = f"GitHub-Release-Downloader-Source-v{VER}"

INCLUDE_DIRS = [
    "rust/src",
    "rust/assets",
    "extension/src",
    "extension/icons",
    "extension/screenshots",
    "screenshots",
    "tools",
    "packaging",
    ".github",
    "worker",
]
INCLUDE_FILES = [
    "README.md",
    "_release_notes_190.md",
    "_release_notes_191.md",
    "_release_notes_192.md",
    "使用说明.txt",
    "LICENSE",
    ".gitignore",
    "routes.example.txt",
    "routes.json",
    "rust/Cargo.toml",
    "rust/Cargo.lock",
    "rust/build.rs",
    "extension/manifest.json",
    "extension/README.md",
    "extension/build.py",
    "extension/make_icons.py",
]
SKIP_EXT = {".zip", ".exe", ".pyc"}
SKIP_NAME = {".update_ext.json"}  # 保留编译时必需的图标，不打包本机路径配置

out = os.path.join(ROOT, f"{PREFIX}.zip")
count = 0
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for f in INCLUDE_FILES:
        src = os.path.join(ROOT, f)
        if os.path.isfile(src):
            z.write(src, f"{PREFIX}/{f}")
            count += 1
    for d in INCLUDE_DIRS:
        base = os.path.join(ROOT, d)
        for cur, dirs, files in os.walk(base):
            dirs[:] = [x for x in dirs if x not in {"__pycache__", "node_modules", "target"}]
            for name in files:
                if name in SKIP_NAME:
                    continue
                if os.path.splitext(name)[1].lower() in SKIP_EXT:
                    continue
                src = os.path.join(cur, name)
                rel = os.path.relpath(src, ROOT).replace(os.sep, "/")
                z.write(src, f"{PREFIX}/{rel}")
                count += 1

size = os.path.getsize(out)
print(f"{os.path.basename(out)}  {count} 个文件  {size/1024/1024:.2f} MB")
