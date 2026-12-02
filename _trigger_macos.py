"""触发 / 查看 macOS 构建（本机没有 Mac，只有 CI 能编出 .app）。

用法：
  python _trigger_macos.py            看最近几次运行
  python _trigger_macos.py v1.7.1     对指定 tag 手动触发一次
"""
import json
import subprocess
import sys
import urllib.error
import urllib.request

REPO = "ziyuanhuishequ/release-downloader"
API = f"https://api.github.com/repos/{REPO}"
TOKEN = subprocess.run(
    ["bash", "-lc", "printf 'protocol=https\\nhost=github.com\\n\\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p'"],
    capture_output=True, text=True, check=True,
).stdout.strip()
assert TOKEN, "拿不到 token"


def call(method, url, payload=None):
    body = json.dumps(payload).encode() if payload is not None else None
    req = urllib.request.Request(url, data=body, method=method)
    req.add_header("Authorization", f"Bearer {TOKEN}")
    req.add_header("Accept", "application/vnd.github+json")
    if body:
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=90) as r:
            raw = r.read()
            return json.loads(raw) if raw else {}
    except urllib.error.HTTPError as e:
        print("HTTP", e.code, e.read().decode()[:600])
        raise


if len(sys.argv) > 1:
    tag = sys.argv[1]
    call("POST", f"{API}/actions/workflows/macos.yml/dispatches",
         {"ref": "main", "inputs": {"tag": tag}})
    print("已触发 macos.yml，tag =", tag)

runs = call("GET", f"{API}/actions/workflows/macos.yml/runs?per_page=5")
for r in runs.get("workflow_runs", []):
    print(f'{r["id"]}  {r["status"]:<12} {r.get("conclusion") or "-":<10} '
          f'{r["head_branch"] or ""} / {r["event"]}  {r["created_at"]}')
