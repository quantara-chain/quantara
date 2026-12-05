#!/bin/sh
# Serve the browser wallet and proxy /rpc to the public node.
set -eu
PORT="${PORT:-10000}"
NODE="${QNTA_NODE_RPC:-http://127.0.0.1:18445}"
exec python3 - << PY
import http.server, os, urllib.request
from pathlib import Path
root = Path("/opt/quantara/web/wallet")
if not (root / "index.html").is_file():
    alt = Path("web/wallet")
    if (alt / "index.html").is_file():
        root = alt.resolve()
brand_dirs = [
    Path(os.environ.get("QNTA_BRAND_DIR", "")),
    Path("/opt/quantara/assets/brand"),
    Path("assets/brand"),
]
node = os.environ.get("QNTA_NODE_RPC", "http://127.0.0.1:18445").rstrip("/")
port = int(os.environ.get("PORT", "10000"))

class Handler(http.server.BaseHTTPRequestHandler):
    def do_OPTIONS(self):
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Headers", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.end_headers()
    def do_GET(self):
        self.route()
    def do_POST(self):
        self.route()
    def route(self):
        if self.path.split("?", 1)[0] == "/health":
            body = b"ok"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path.startswith("/rpc"):
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length) if length else None
            url = node + self.path[len("/rpc"):]
            req = urllib.request.Request(url, data=body, method=self.command)
            try:
                with urllib.request.urlopen(req, timeout=30) as resp:
                    payload = resp.read()
                    self.send_response(resp.status)
            except urllib.error.HTTPError as exc:
                payload = exc.read()
                self.send_response(exc.code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        rel = self.path.split("?", 1)[0]
        if rel.startswith("/brand/"):
            name = rel[len("/brand/"):]
            allowed = {"quantara-logo-navy.png"}
            if name not in allowed or "/" in name or ".." in name:
                self.send_error(404)
                return
            for directory in brand_dirs:
                path = directory / name
                if path.is_file():
                    data = path.read_bytes()
                    self.send_response(200)
                    self.send_header("Content-Type", "image/png")
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)
                    return
            self.send_error(404)
            return
        if rel in ("/", ""):
            rel = "/index.html"
        path = (root / rel.lstrip("/")).resolve()
        if not str(path).startswith(str(root.resolve())) or not path.is_file():
            self.send_error(404)
            return
        data = path.read_bytes()
        kind = "application/javascript" if path.suffix == ".js" else "application/wasm" if path.suffix == ".wasm" else "text/html"
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

http.server.ThreadingHTTPServer(("0.0.0.0", port), Handler).serve_forever()
PY
