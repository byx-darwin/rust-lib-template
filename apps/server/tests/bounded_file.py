"""Exercise the generated server's JSONL writer through the serve command."""

import base64
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


BINARY = Path(sys.argv.pop(1)).resolve()


class BoundedFiles(unittest.TestCase):
    def setUp(self):
        sandbox = tempfile.TemporaryDirectory()
        self.addCleanup(sandbox.cleanup)
        self.root = Path(sandbox.name)
        self.logs = self.root / "storage/logs/bounded/default"
        self.env = {
            **{k: v for k, v in os.environ.items() if not k.startswith(("LOG_", "APP_LOG_", "OTEL_"))},
            "APP_KEY": "base64:" + base64.b64encode(os.urandom(32)).decode(),
            "SERVER_ADDR": "127.0.0.1:0",
            "APP_ENV": "production",
            "RUST_LOG": "warn",
            "OTEL_SDK_DISABLED": "true",
        }
        self.env.pop("APP_URL", None)
        (self.root / ".env").write_text(
            "APP_LOG_BOUNDED_FILE=true\nAPP_LOG_FILE_LEVEL=debug\n"
            "APP_LOG_FILE_MAX_BYTES=4096\nAPP_LOG_FILE_TOTAL_BYTES=8192\n"
        )
        self.procs = []

    def launch(self, *args, **settings):
        path = self.root / f"process-{len(self.procs)}.txt"
        with path.open("wb") as output:
            proc = subprocess.Popen([BINARY, *args], cwd=self.root, env={**self.env, **settings},
                                    stdout=output, stderr=subprocess.STDOUT)
        self.procs.append(proc)
        self.addCleanup(self.stop, proc)
        return proc, path

    def stop(self, proc):
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=2)
                self.fail("server exceeded shutdown budget")

    def listen(self, *args, **settings):
        proc, output = self.launch(*args, **settings)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            for line in output.read_text().splitlines():
                if line.startswith("Listening on "):
                    return proc, int(line.rsplit(":", 1)[1])
            self.assertIsNone(proc.poll(), output.read_text())
            time.sleep(.02)
        self.fail(output.read_text())

    def requests(self, port, count):
        for _ in range(count):
            connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                connection.request("GET", "/api/version")
                response = connection.getresponse()
                self.assertEqual(response.status, 200)
                response.read()
            finally:
                connection.close()

    def records(self):
        result = []
        files = sorted(self.logs.glob("events-*.jsonl"))
        self.assertTrue(files)
        self.assertLessEqual(sum(p.stat().st_size for p in files), 8192)
        for path in files:
            data = path.read_bytes()
            self.assertLessEqual(len(data), 4096)
            if data:
                self.assertTrue(data.endswith(b"\n"))
            result.extend(json.loads(line) for line in data.splitlines())
        return result

    def test_writer_coexists_with_management_and_excludes_second_writer(self):
        first, port = self.listen()
        self.requests(port, 1)
        cmd, output = self.launch("route:list")
        self.assertEqual(cmd.wait(timeout=8), 0, output.read_text())
        second, output = self.launch("serve")
        try:
            status = second.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.fail("second serve acquired the same instance")
        self.assertNotEqual(status, 0)
        self.assertIn("APP_LOG_FILE_INSTANCE", output.read_text())
        self.stop(first)
        records = self.records()
        requests = [r for r in records if r["target"] == "laravel::request"]
        self.assertEqual(len(requests), 1, records)
        self.assertEqual(requests[0]["level"].lower(), "debug")
        self.assertTrue(requests[0]["timestamp"].endswith("Z"))
        self.assertIn("message", requests[0])

    def test_rotate_prune_repair_restart(self):
        self.logs.mkdir(parents=True)
        other = self.logs / "user.jsonl"
        other.write_bytes(b"leave alone")
        proc, port = self.listen("serve")
        self.requests(port, 200)
        self.stop(proc)
        self.records()
        files = sorted(self.logs.glob("events-*.jsonl"))
        self.assertGreater(len(files), 1)
        with files[-1].open("ab") as active:
            active.write(b'{"partial":')
        proc, port = self.listen()
        self.requests(port, 1)
        self.stop(proc)
        self.records()
        self.assertEqual(other.read_bytes(), b"leave alone")

    def test_instance_and_quota_errors_prevent_listening(self):
        for setting in ({"APP_LOG_FILE_INSTANCE": "../outside"}, {"APP_LOG_FILE_INSTANCE": ""},
                        {"APP_LOG_FILE_MAX_BYTES": "4095"}, {"APP_LOG_FILE_TOTAL_BYTES": "2000"}):
            with self.subTest(settings=setting):
                proc, output = self.launch("serve", **setting)
                self.assertNotEqual(proc.wait(timeout=4), 0)
                self.assertIn("APP_LOG_FILE_", output.read_text())
                self.assertNotIn("Listening on", output.read_text())

    def test_parallel_instances_use_independent_filters_and_budgets(self):
        first, first_port = self.listen(APP_LOG_FILE_LEVEL="warn")
        other, other_port = self.listen("serve", APP_LOG_FILE_INSTANCE="other",
                                        APP_LOG_FILE_LEVEL="error,laravel::request=debug")
        self.requests(first_port, 3)
        self.requests(other_port, 2)
        self.stop(first)
        self.stop(other)
        self.assertFalse(any(r["target"] == "laravel::request" for r in self.records()))
        self.logs = self.logs.parent / "other"
        self.assertEqual(sum(r["target"] == "laravel::request" for r in self.records()), 2)

    def test_inherits_server_filter_from_dotenv_without_file_override(self):
        dotenv = self.root / ".env"
        dotenv.write_text(dotenv.read_text().replace("APP_LOG_FILE_LEVEL=debug", "LOG_LEVEL=error,laravel::request=debug"))
        self.env.pop("RUST_LOG")
        proc, port = self.listen()
        self.requests(port, 2)
        self.stop(proc)
        self.assertEqual(sum(r["target"] == "laravel::request" for r in self.records()), 2)

    def test_management_ignores_invalid_file_only_settings_and_serve_diagnoses_them(self):
        dotenv = self.root / ".env"
        valid = dotenv.read_text()
        for key, bad in [("APP_LOG_BOUNDED_FILE", "invalid"), ("APP_LOG_FILE_LEVEL", "invalid")]:
            for source in ["dotenv", "process"]:
                with self.subTest(key=key, source=source):
                    settings = {key: bad} if source == "process" else {}
                    lines = [
                        f"{key}={bad}" if source == "dotenv" and line.startswith(key + "=") else line
                        for line in valid.splitlines()
                    ]
                    dotenv.write_text("\n".join(lines) + "\n")
                    cmd, output = self.launch("route:list", **settings)
                    self.assertEqual(cmd.wait(timeout=8), 0, output.read_text())
                    cmd, output = self.launch("serve", **settings)
                    self.assertNotEqual(cmd.wait(timeout=8), 0)
                    self.assertIn(key, output.read_text())
                    self.assertFalse(self.logs.exists())

    def test_disabled_creates_no_files(self):
        proc, port = self.listen(APP_LOG_BOUNDED_FILE="false")
        self.requests(port, 1)
        self.stop(proc)
        self.assertFalse(self.logs.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
