"""Serves the benchmark page and stores results it POSTs to /result?browser=NAME.

Usage: python3 tests/bench/server.py [port] [results directory]
"""
import http.server
import json
import pathlib
import sys
import urllib.parse

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8766
ROOT = pathlib.Path(__file__).parent
RESULTS = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else ROOT / "results"


class Handler(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(ROOT), **kwargs)

    def do_POST(self):
        query = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
        name = "".join(c for c in query.get("browser", ["unknown"])[0] if c.isalnum() or c in "-_")
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        RESULTS.mkdir(parents=True, exist_ok=True)
        (RESULTS / f"{name}.json").write_text(json.dumps(json.loads(body), indent=2))
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()

    def log_message(self, *args):
        pass


http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
