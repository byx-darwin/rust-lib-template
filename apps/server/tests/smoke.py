"""Run real loopback HTTP checks against a generated server binary."""

import base64
import http.client
import json
from http.cookies import SimpleCookie
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time
import unittest


BINARY = Path(sys.argv.pop(1)).resolve()
HAS_SESSION = "{{ laravel_session }}" != "off"
HAS_VIEWS = "{{ laravel_views }}" == "true"
{%- if server_protobuf %}


def pb_varint(value):
    encoded = bytearray()
    while value >= 128:
        encoded.append((value & 127) | 128)
        value >>= 7
    encoded.append(value)
    return bytes(encoded)


def pb_tag(message, field_type, field_name, wire_type):
    schema = (Path(__file__).resolve().parents[1] / "proto" / "payload_length.proto").read_text()
    declaration = re.search(
        rf"message\s+{message}\s*" r"\{\s*" rf"{field_type}\s+{field_name}\s*=\s*(\d+)\s*;\s*" r"\}",
        schema,
    )
    if declaration is None:
        raise ValueError(f"Missing {message}.{field_name} in the sample schema")
    return pb_varint((int(declaration.group(1)) << 3) | wire_type)


def pb_payload(size):
    return pb_tag("Payload", "bytes", "data", 2) + pb_varint(size) + b"x" * size


def pb_length(size):
    return pb_tag("PayloadLength", "uint64", "length", 0) + pb_varint(size)
{%- endif %}


class ServerSmokeTest(unittest.TestCase):
    def start_server(self, *arguments, address="127.0.0.1:0", app_env="production", dotenv=None, **settings):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        if dotenv is not None:
            (Path(self.directory.name) / ".env").write_text(dotenv, encoding="utf-8")
        log = Path(self.directory.name) / "server.log"
        environment = {
            **os.environ, "APP_ENV": app_env, "SERVER_ADDR": address, **settings
        }
        environment.pop("APP_URL", None)
        if HAS_SESSION:
            key = base64.b64encode(os.urandom(32)).decode("ascii")
            environment["APP_KEY"] = f"base64:{key}"
            environment["SESSION_SECURE_COOKIE"] = "false"
            environment["SESSION_COOKIE"] = "smoke_session"

        self.stderr_path = Path(self.directory.name) / "stderr.log"
        with log.open("wb") as output, self.stderr_path.open("wb") as errors:
            self.server = subprocess.Popen(
                [BINARY, *arguments],
                cwd=self.directory.name,
                env=environment,
                stdout=output,
                stderr=errors,
            )
        self.addCleanup(self.stop_server)

        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.server.poll() is not None:
                self.fail(f"server exited before listening ({self.server.returncode})\n{log.read_text()}\n{self.stderr_path.read_text()}")
            for line in log.read_text().splitlines():
                if line.startswith("Listening on "):
                    host, port = line.removeprefix("Listening on ").rsplit(":", 1)
                    self.address = ("127.0.0.1" if host == "0.0.0.0" else host, int(port))
                    return
            time.sleep(0.05)
        self.fail(f"server did not announce a listener\n{log.read_text()}\n{self.stderr_path.read_text()}")

    def stop_server(self):
        if self.server.poll() is None:
            self.server.terminate()
            try:
                self.server.wait(timeout=8)
            except subprocess.TimeoutExpired:
                self.server.kill()
                self.server.wait()

    def request(self, route, headers=None, expected_status=200, *, method="GET", body=None, encode_chunked=False):
        connection = http.client.HTTPConnection(*self.address, timeout=8)
        self.addCleanup(connection.close)
        connection.request(method, route, body=body, headers=headers or {}, encode_chunked=encode_chunked)
        response = connection.getresponse()
        if response.status != expected_status:
            self.fail(f"HTTP {response.status} for {route}: {response.read(512)!r}")
        return response
{%- if server_protobuf %}

    def test_should_use_one_operation_for_json_and_protobuf(self):
        self.start_server()
        response = self.request(
            "/api/payload-length", {"Content-Type": "application/json"},
            method="POST", body=b'{"data":[120,120,120]}',
        )
        self.assertEqual(json.loads(response.read()), {"length": 3})

        response = self.request(
            "/pb/payload-length", {"Content-Type": "application/x-protobuf"},
            method="POST", body=pb_payload(3),
        )
        self.assertEqual(response.getheader("Content-Type"), "application/x-protobuf")
        self.assertEqual(response.read(), pb_length(3))

    def test_should_return_protobuf_errors_for_wrong_media_and_bad_messages(self):
        self.start_server()
        for content_type, payload, status, message in (
            ("application/json", b"{", 415, b"expected application/x-protobuf"),
            ("application/x-protobuf", b"\x0a\x02x", 400, b"invalid protobuf body"),
        ):
            with self.subTest(content_type=content_type):
                response = self.request(
                    "/pb/payload-length", {"Content-Type": content_type}, status,
                    method="POST", body=payload,
                )
                self.assertEqual(response.getheader("Content-Type"), "application/x-protobuf")
                self.assertEqual(response.read(), b"\x08\x03\x12" + bytes([len(message)]) + message)

    def test_should_apply_the_inclusive_protobuf_body_limit(self):
        self.start_server()
        headers = {"Content-Type": "application/x-protobuf"}
        maximum = 2 * 1024 * 1024
        data_size = maximum - 4  # One tag byte and three length bytes.
        exact = pb_payload(data_size)
        self.assertEqual(len(exact), maximum)
        response = self.request("/pb/payload-length", headers, method="POST", body=exact)
        self.assertEqual(response.read(), pb_length(data_size))

        too_large = pb_payload(data_size + 1)
        for chunked in (False, True):
            with self.subTest(chunked=chunked):
                # For a known oversized length the server can reject the headers and close
                # before the client finishes writing the body.
                request_headers = headers if chunked else {**headers, "Content-Length": str(len(too_large))}
                body = iter((too_large[:65536], too_large[65536:])) if chunked else None
                response = self.request(
                    "/pb/payload-length", request_headers, 413, method="POST", body=body, encode_chunked=chunked,
                )
                self.assertEqual(response.getheader("Content-Type"), "application/x-protobuf")
                self.assertTrue(response.read().startswith(b"\x08\x08"))

    def test_should_use_the_configured_limit_for_the_protobuf_route(self):
        self.start_server(PB_MAX_REQUEST_BYTES="16")
        headers = {"Content-Type": "application/x-protobuf; version=1"}
        response = self.request("/pb/payload-length", headers, method="POST", body=pb_payload(14))
        self.assertEqual(response.read(), pb_length(14))
        self.assertEqual(
            self.request("/pb/payload-length", headers, method="POST", body=b"").read(), b"",
        )
        self.request("/pb/payload-length", headers, 413, method="POST", body=pb_payload(15)).read()
        self.request(
            "/api/payload-length", {"Content-Type": "application/json"}, method="POST",
            body=b'{"data":[1,2,3,4,5,6,7,8]}',
        ).read()
{%- else %}

    def test_should_exclude_protobuf_routes_when_disabled(self):
        self.start_server()
        self.request("/pb/payload-length", expected_status=404, method="POST").read()
        self.request("/api/payload-length", expected_status=404, method="POST").read()
{%- endif %}

    def test_json_access_log_goes_to_stderr(self):
        self.start_server(app_env="local", LOG_FORMAT="json", LOG_CHANNEL="stderr", RUST_LOG="info")
        self.request("/api/version").read()
        self.stop_server()
        events = [json.loads(line) for line in self.stderr_path.read_text().splitlines()
                  if line.startswith("{")]
        self.assertTrue(any(row.get("target") == "laravel::request"
                            and row.get("fields", {}).get("status") == 200 for row in events), events)
        stdout = (Path(self.directory.name) / "server.log").read_text()
        self.assertNotIn("GET /api/version", stdout)

    def test_local_warn_suppresses_access_log(self):
        self.start_server(app_env="local", LOG_FORMAT="json", LOG_CHANNEL="stderr", RUST_LOG="warn")
        self.request("/api/version").read()
        self.stop_server()
        self.assertNotIn("GET /api/version", self.stderr_path.read_text())

    def test_daily_settings_report_how_to_migrate(self):
        for setting in ("LOG_CHANNEL=stderr,daily", "LOG_DAILY_CUSTOM=old-policy"):
            with self.subTest(setting=setting), tempfile.TemporaryDirectory() as root:
                (Path(root) / ".env").write_text(setting + "\n", encoding="utf-8")
                env = {key: value for key, value in os.environ.items()
                       if key != "LOG_CHANNEL" and not key.startswith("LOG_DAILY_")}
                result = subprocess.run([BINARY, "route:list"], cwd=root, env=env,
                                        capture_output=True, text=True, timeout=8)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("APP_LOG_BOUNDED_FILE", result.stdout + result.stderr)
                self.assertFalse((Path(root) / "storage/logs/bounded").exists())

    def test_health_and_selected_view(self):
        self.start_server()
        self.assertEqual(self.request("/health").read(), b"ok")
        self.assertTrue(self.request("/api/version").read())
        self.request("/health", {"Host": "unconfigured.invalid"}, expected_status=400).read()
        if HAS_VIEWS:
            self.assertIn(b"Laravel view served through Volo-HTTP", self.request("/preview").read())
        else:
            self.request("/preview", expected_status=404).read()

    def test_deployed_version(self):
        self.start_server(app_env="staging", APP_VERSION="v1.0.0+gabc1234", OTEL_RESOURCE_ATTRIBUTES="")
        self.assertEqual(self.request("/api/version").read(), b"v1.0.0+gabc1234")

    def test_laravel_session_on_a_new_connection(self):
        self.start_server("serve")
        if not HAS_SESSION:
            self.request("/session", expected_status=404).read()
            return

        first = self.request("/session")
        self.assertEqual(first.read(), b"visits=1")
        cookies = SimpleCookie()
        for name, value in first.getheaders():
            if name.lower() == "set-cookie":
                cookies.load(value)
        self.assertIn("smoke_session", cookies)
        session = cookies["smoke_session"].value

        second = self.request("/session", {"Cookie": f"smoke_session={session}"})
        self.assertEqual(second.read(), b"visits=2")
        self.assertEqual(self.request("/session").read(), b"visits=1")

    def test_implicit_serve_with_wildcard_listener(self):
        self.start_server("--port", "0", address="0.0.0.0:8080")
        self.assertEqual(self.request("/health").read(), b"ok")

    def test_serve_help_describes_volo(self):
        result = subprocess.run(
            [BINARY, "serve", "--help"],
            capture_output=True,
            timeout=8,
            check=True,
        )
        self.assertIn(b"Volo-HTTP", result.stdout)
        self.assertIn(b"--port", result.stdout)

    @unittest.skipUnless(os.name == "posix", "requires Unix SIGTERM")
    def test_stream_arrives_incrementally_and_drains_on_sigterm(self):
        self.start_server("-v", "serve", "--port", "0")
        start = time.monotonic()
        response = self.request("/stream", {"Connection": "close"})
        self.assertEqual(response.readline(), b"first\n")
        self.assertLess(time.monotonic() - start, 2.5, "first chunk was buffered")

        self.server.send_signal(signal.SIGTERM)
        self.assertEqual(response.read(), b"last\n")
        self.assertEqual(self.server.wait(timeout=8), 0)
        with self.assertRaises(ConnectionRefusedError):
            self.request("/stream")


if __name__ == "__main__":
    unittest.main(verbosity=2)
