"""Serve a folder of packages under the addresses that GitHub uses for releases.

For tests of the updater. FOLDER has the packages and the update.toml that
`packaging/release.py manifest` wrote. Point a program at the server with
MARSLIGHT_UPDATE_URL=http://127.0.0.1:PORT, which stands for
https://github.com/OWNER/REPOSITORY/releases:

  /latest/download/FILE       redirects to the address below
  /download/vVERSION/FILE     redirects to the storage, as GitHub does
  /storage/vVERSION/FILE      has the content

The version is the one in update.toml. The folder is read again for every
request, so replacing its files publishes another version, and a folder without
update.toml is a project without releases.

The port is the only line on standard output, or goes to --port-file. Each
request becomes a line on standard error with its status and user agent.

A file can misbehave until it is told to stop:

  curl -X PUT -d cut http://127.0.0.1:PORT/faults/Marslight.AppImage
  curl -X DELETE http://127.0.0.1:PORT/faults/Marslight.AppImage

  missing   answers 404
  cut       ends the connection after half of the file
  stall     sends half of the file, then nothing more, and stays connected
  damage    sends the right size with one wrong byte
"""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import re
import shutil
import sys
import threading

FAULTS = ("missing", "cut", "stall", "damage")
MANIFEST = "update.toml"
NAME = r"[A-Za-z0-9_-][A-Za-z0-9._-]*"
LATEST = re.compile(f"/latest/download/({NAME})")
RELEASE = re.compile(f"/(download|storage)/v([0-9.]+)/({NAME})")
FAULT = re.compile(f"/faults/({NAME})")


def parse_args():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("folder", type=Path, help="has update.toml and the packages")
    parser.add_argument("--port", type=int, default=0, help="default: any free one")
    parser.add_argument("--port-file", type=Path, help="where to write the port")
    return parser.parse_args()


class UpdateServer(ThreadingHTTPServer):
    def __init__(self, folder, port=0):
        super().__init__(("127.0.0.1", port), Handler)
        self.folder = Path(folder)
        self.faults = {}
        # Lets go of the stalled downloads.
        self.closing = threading.Event()

    @property
    def url(self):
        return f"http://127.0.0.1:{self.server_port}"

    def server_close(self):
        self.closing.set()
        super().server_close()

    def handle_error(self, request, client_address):
        # A client that cancels its download is part of the tests.
        if not isinstance(sys.exception(), ConnectionError):
            super().handle_error(request, client_address)

    def version(self):
        """Reads only one line, because tests serve broken manifests too."""
        try:
            text = (self.folder / MANIFEST).read_text(encoding="utf-8", errors="replace")
        except FileNotFoundError:
            return None
        line = re.search(r'^version = "([0-9.]+)"', text, re.MULTILINE)
        return line and line[1]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        version = self.server.version()
        if (match := LATEST.fullmatch(self.path)) and version:
            return self.redirect(f"/download/v{version}/{match[1]}")
        match = RELEASE.fullmatch(self.path)
        if not match or match[2] != version:
            return self.answer(404)
        place, _, name = match.groups()
        file = self.server.folder / name
        fault = self.server.faults.get(name)
        if not file.is_file() or fault == "missing":
            return self.answer(404)
        if place == "download":
            return self.redirect(f"/storage/v{version}/{name}")
        self.send(file, fault)

    def do_PUT(self):
        kind = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
        match = FAULT.fullmatch(self.path)
        if not match or kind not in FAULTS:
            return self.answer(400)
        self.server.faults[match[1]] = kind
        self.answer(204)

    def do_DELETE(self):
        match = FAULT.fullmatch(self.path)
        if not match:
            return self.answer(400)
        self.server.faults.pop(match[1], None)
        self.answer(204)

    def send(self, file, fault):
        size = file.stat().st_size
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(size))
        self.end_headers()
        with file.open("rb") as content:
            if fault is None:
                shutil.copyfileobj(content, self.wfile, 1 << 20)
                return
            self.wfile.write(content.read(size // 2))
            if fault == "damage":
                self.wfile.write(bytes([content.read(1)[0] ^ 1]))
                shutil.copyfileobj(content, self.wfile, 1 << 20)
                return
        self.wfile.flush()
        if fault == "stall":
            self.server.closing.wait()
        self.close_connection = True

    def redirect(self, path):
        self.answer(302, Location=self.server.url + path)

    def answer(self, status, **headers):
        self.send_response(status)
        for name, value in headers.items():
            self.send_header(name, value)
        if status != 204:
            self.send_header("Content-Length", "0")
        self.end_headers()

    def log_request(self, code="-", size="-"):
        # A request that makes no sense has no headers.
        agent = getattr(self, "headers", {}).get("User-Agent", "-")
        sys.stderr.write(f"{self.requestline} {int(code)} {agent}\n")


def main():
    args = parse_args()
    with UpdateServer(args.folder, args.port) as server:
        if args.port_file:
            # Appears in one piece, so that a script can wait for the file.
            part = args.port_file.with_name(args.port_file.name + ".part")
            part.write_text(f"{server.server_port}\n", encoding="utf-8")
            part.replace(args.port_file)
        else:
            print(server.server_port, flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()
