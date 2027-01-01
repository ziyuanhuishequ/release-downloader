"""本地对照两版 --dl。每条虚拟线路各自共享一个 2 MiB/s 出口。"""
import argparse
import collections
import hashlib
import http.server
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time

DATA = bytes(range(256)) * (24 * 4096)
RATE = 2 * 1024 * 1024
lock = threading.Lock()
available = collections.defaultdict(float)
served = collections.Counter()


class Throttled(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        lane = self.path.split('/')[1]
        match = re.fullmatch(r'bytes=(\d+)-(\d+)', self.headers.get('Range', ''))
        if not match:
            self.send_error(400)
            return
        a, b = map(int, match.groups())
        self.send_response(206)
        self.send_header('Content-Length', str(b-a+1))
        self.send_header('Content-Range', f'bytes {a}-{b}/{len(DATA)}')
        self.end_headers()
        for i in range(a, b+1, 65536):
            data = DATA[i:min(i+65536, b+1)]
            with lock:
                then = max(available[lane], time.monotonic()) + len(data)/RATE
                available[lane] = then
            time.sleep(max(0, then-time.monotonic()))
            try:
                self.wfile.write(data)
            except OSError:
                return
            with lock:
                served[lane] += len(data)


def run(exe):
    available.clear()
    served.clear()
    with tempfile.TemporaryDirectory() as out:
        env = dict(os.environ, RO_DL_ROUTES=','.join(base+f'/{i}/' for i in range(3)))
        start = time.monotonic()
        subprocess.run([str(Path(exe).resolve()), '--dl', base+'/file', str(len(DATA)), out, 'bench.bin'],
                       env=env, check=True, timeout=75, creationflags=getattr(subprocess,'CREATE_NO_WINDOW',0))
        elapsed = time.monotonic()-start
        result = (Path(out)/'x'/'Windows'/'bench.bin').read_bytes()
        assert hashlib.sha256(result).digest() == hashlib.sha256(DATA).digest()
        print(Path(exe).name, f'{elapsed:.2f}s, {24/elapsed:.2f} MiB/s, verified', dict(served), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('executables', nargs='+')
    args = parser.parse_args()
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Throttled)
    base = 'http://127.0.0.1:' + str(server.server_port)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for path in args.executables:
            run(path)
    finally:
        server.shutdown()
