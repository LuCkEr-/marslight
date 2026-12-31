"""The fake release server has to behave like GitHub, or misbehave as asked."""
import http.client
import io
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from update_server import UpdateServer

PACKAGE = bytes(range(256)) * 512
MANIFEST = b'# signature: AAAA\nversion = "0.2.0"\ndate = "2027-01-15"\n'


class TestUpdateServer(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        (self.folder / "update.toml").write_bytes(MANIFEST)
        (self.folder / "Marslight.AppImage").write_bytes(PACKAGE)
        self.log = io.StringIO()
        errors = mock.patch("sys.stderr", self.log)
        errors.start()
        self.addCleanup(errors.stop)
        self.server = UpdateServer(self.folder)
        self.addCleanup(self.server.server_close)
        threading.Thread(target=self.server.serve_forever, args=(0.01,), daemon=True).start()
        self.addCleanup(self.server.shutdown)

    def get(self, path):
        with urlopen(self.server.url + path, timeout=10) as answer:
            return answer.read()

    def request(self, path):
        """One answer without following redirects."""
        self.connection = http.client.HTTPConnection(*self.server.server_address, timeout=10)
        self.addCleanup(self.connection.close)
        self.connection.request("GET", path)
        return self.connection.getresponse()

    def assert_missing(self, path):
        with self.assertRaises(HTTPError) as caught:
            self.get(path)
        caught.exception.close()
        self.assertEqual(caught.exception.code, 404)

    def misbehave(self, file, fault):
        method, data = ("PUT", fault.encode()) if fault else ("DELETE", None)
        urlopen(Request(f"{self.server.url}/faults/{file}", data, method=method), timeout=10).close()

    def test_a_download_goes_through_the_release_and_the_storage(self):
        places = ["/latest/download/update.toml"]
        while (answer := self.request(places[-1])).status == 302:
            target = answer.getheader("Location")
            self.assertTrue(target.startswith(self.server.url + "/"), target)
            places.append(urlsplit(target).path)
        self.assertEqual(places[1:], ["/download/v0.2.0/update.toml", "/storage/v0.2.0/update.toml"])
        self.assertEqual((answer.status, answer.read()), (200, MANIFEST))
        self.assertEqual(self.get("/download/v0.2.0/Marslight.AppImage"), PACKAGE)

    def test_replacing_the_files_publishes_another_version(self):
        newer = MANIFEST.replace(b"0.2.0", b"0.3.0")
        (self.folder / "update.toml").write_bytes(newer)
        self.assertEqual(self.get("/latest/download/update.toml"), newer)
        self.assertEqual(self.get("/download/v0.3.0/Marslight.AppImage"), PACKAGE)
        self.assert_missing("/download/v0.2.0/Marslight.AppImage")

    def test_a_project_without_releases_has_no_downloads(self):
        (self.folder / "update.toml").unlink()
        self.assert_missing("/latest/download/update.toml")
        self.assert_missing("/download/v0.2.0/Marslight.AppImage")

    def test_only_files_of_the_folder_are_served(self):
        (self.folder / "more").mkdir()
        for path in ("/", "/update.toml", "/download/v0.2.0/none.deb", "/download/v0.2.0/more",
                     "/download/v0.2.0/../update.toml", "/download/v0.2.0/..", "/latest/download/"):
            with self.subTest(path=path):
                self.assertEqual(self.request(path).status, 404)

    def test_a_missing_file_is_not_found_and_can_come_back(self):
        path = "/download/v0.2.0/Marslight.AppImage"
        self.misbehave("Marslight.AppImage", "missing")
        self.assert_missing(path)
        self.assertEqual(self.get("/latest/download/update.toml"), MANIFEST)
        self.misbehave("Marslight.AppImage", None)
        self.assertEqual(self.get(path), PACKAGE)

    def test_a_cut_download_ends_after_half_of_the_promised_size(self):
        self.misbehave("Marslight.AppImage", "cut")
        with self.assertRaises(http.client.IncompleteRead) as caught:
            self.get("/download/v0.2.0/Marslight.AppImage")
        half = len(PACKAGE) // 2
        self.assertEqual((caught.exception.partial, caught.exception.expected), (PACKAGE[:half], half))

    def test_a_stalled_download_stays_connected(self):
        self.misbehave("Marslight.AppImage", "stall")
        answer = self.request("/storage/v0.2.0/Marslight.AppImage")
        half = len(PACKAGE) // 2
        self.assertEqual(int(answer.getheader("Content-Length")), len(PACKAGE))
        self.assertEqual(answer.read(half), PACKAGE[:half])
        self.connection.sock.settimeout(0.2)
        with self.assertRaises(TimeoutError):
            answer.read(1)
        # Nobody else has to wait for it.
        self.assertEqual(self.get("/latest/download/update.toml"), MANIFEST)

    def test_a_damaged_download_has_the_right_size_and_one_wrong_byte(self):
        self.misbehave("Marslight.AppImage", "damage")
        damaged = self.get("/download/v0.2.0/Marslight.AppImage")
        self.assertEqual(len(damaged), len(PACKAGE))
        self.assertEqual(sum(a != b for a, b in zip(damaged, PACKAGE)), 1)

    def test_an_unknown_fault_is_refused(self):
        with self.assertRaises(HTTPError) as caught:
            self.misbehave("update.toml", "slow")
        caught.exception.close()
        self.assertEqual(caught.exception.code, 400)
        self.assertEqual(self.get("/latest/download/update.toml"), MANIFEST)

    def test_the_log_names_the_program_that_asked(self):
        request = Request(self.server.url + "/latest/download/update.toml",
                          headers={"User-Agent": "marslight/0.1.0"})
        urlopen(request, timeout=10).close()
        self.assertEqual(self.log.getvalue().splitlines(), [
            "GET /latest/download/update.toml HTTP/1.1 302 marslight/0.1.0",
            "GET /download/v0.2.0/update.toml HTTP/1.1 302 marslight/0.1.0",
            "GET /storage/v0.2.0/update.toml HTTP/1.1 200 marslight/0.1.0",
        ])


class TestCommandLine(unittest.TestCase):
    def serve(self, *options):
        program = Path(__file__).with_name("update_server.py")
        server = subprocess.Popen(
            [sys.executable, "-B", program, *options],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.addCleanup(server.stdout.close)
        self.addCleanup(server.wait)
        self.addCleanup(server.kill)
        return server

    def test_the_port_comes_on_standard_output_or_in_a_file(self):
        with tempfile.TemporaryDirectory() as folder:
            (Path(folder) / "update.toml").write_bytes(MANIFEST)
            port = self.serve(folder).stdout.readline()
            self.assertRegex(port, re.compile(r"^\d+\n$"))
            with urlopen(f"http://127.0.0.1:{int(port)}/latest/download/update.toml", timeout=10) as answer:
                self.assertEqual(answer.read(), MANIFEST)

            file = Path(folder) / "port"
            self.serve(folder, "--port-file", str(file))
            deadline = time.monotonic() + 30
            while not file.exists():
                self.assertLess(time.monotonic(), deadline)
                time.sleep(0.02)
            port = int(file.read_text())
            with urlopen(f"http://127.0.0.1:{port}/latest/download/update.toml", timeout=10) as answer:
                self.assertEqual(answer.read(), MANIFEST)


if __name__ == "__main__":
    unittest.main()
