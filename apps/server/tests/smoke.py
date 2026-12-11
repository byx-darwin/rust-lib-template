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


def pb_read_varint(data, offset):
    value = 0
    for shift in range(0, 70, 7):
        if offset >= len(data):
            raise AssertionError("Truncated protobuf varint")
        byte = data[offset]
        offset += 1
        value |= (byte & 127) << shift
        if byte < 128:
            return value, offset
    raise AssertionError("Invalid protobuf varint")


def pb_fields(data):
    fields = {}
    offset = 0
    while offset < len(data):
        tag, offset = pb_read_varint(data, offset)
        number, wire_type = tag >> 3, tag & 7
        if wire_type == 0:
            value, offset = pb_read_varint(data, offset)
        elif wire_type == 2:
            size, offset = pb_read_varint(data, offset)
            end = offset + size
            if end > len(data):
                raise AssertionError("Truncated protobuf field")
            value, offset = data[offset:end], end
        else:
            raise AssertionError(f"Unexpected protobuf wire type {wire_type}")
        fields.setdefault(number, []).append(value)
    return fields


def pb_error(body):
    status = pb_fields(body)
    details = {}
    for value in status.get(3, []):
        message = pb_fields(value)
        details[message[1][0]] = pb_fields(message[2][0])
    return status[1][0], details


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

    def test_should_send_consistent_request_ids_and_json_errors(self):
        self.start_server()
        supplied = {"X-Request-Id": "client-selected-id"}
        response = self.request("/api/version", supplied)
        success_id = response.getheader("X-Request-Id")
        self.assertTrue(success_id)
        self.assertNotEqual(success_id, supplied["X-Request-Id"])
        response.read()

        for accept, expected_type in (
            ("application/problem+json", "application/problem+json"),
            ("application/json", "application/json"),
            ('application/json;profile="custom", application/problem+json;q=0.5', "application/problem+json"),
            ('application/json;profile="custom,application/json,x", application/problem+json;q=0.5', "application/problem+json"),
            ("application/problem+json;q=0, application/json;q=0.5, */*;q=1", "application/json"),
        ):
            with self.subTest(accept=accept):
                response = self.request("/api/missing", {"Accept": accept, **supplied}, 404)
                problem = json.loads(response.read())
                self.assertEqual(response.getheader("Content-Type"), expected_type)
                self.assertEqual(response.getheader("Cache-Control"), "no-store")
                self.assertIn("Accept", response.getheader("Vary"))
                self.assertEqual(problem["status"], 404)
                self.assertEqual(problem["code"], "ROUTE_NOT_FOUND")
                self.assertTrue(problem["requestId"])
                self.assertEqual(problem["requestId"], response.getheader("X-Request-Id"))
                self.assertNotIn(problem["requestId"], (success_id, supplied["X-Request-Id"]))

        response = self.request("/api/missing", expected_status=404, method="HEAD")
        self.assertTrue(response.getheader("X-Request-Id"))
        self.assertEqual(response.read(), b"")

{%- if server_protobuf %}

    def assert_pb_error(self, response, expected_code, expected_reason):
        code, details = pb_error(response.read())
        self.assertEqual(code, expected_code)
        self.assertEqual(
            details[b"type.googleapis.com/google.rpc.ErrorInfo"],
            {1: [expected_reason], 2: [b"rust-lib-template"]},
        )
        request_id = response.getheader("X-Request-Id")
        self.assertTrue(request_id)
        self.assertEqual(
            details[b"type.googleapis.com/google.rpc.RequestInfo"],
            {1: [request_id.encode()]},
        )

    def test_should_encode_protobuf_routing_errors_and_keep_allow_and_request_id(self):
        self.start_server()
        for path, status, rpc_code, reason in (
            ("/pb/missing", 404, 5, b"ROUTE_NOT_FOUND"),
            ("/pb/payload-length", 405, 12, b"METHOD_NOT_ALLOWED"),
        ):
            with self.subTest(path=path):
                response = self.request(path, expected_status=status)
                self.assertEqual(response.getheader("Content-Type"), "application/x-protobuf")
                self.assertEqual(response.getheader("Cache-Control"), "no-store")
                if status == 405:
                    self.assertIn("POST", response.getheader("Allow"))
                request_id = response.getheader("X-Request-Id")
                self.assertTrue(request_id)
                self.assert_pb_error(response, rpc_code, reason)

    def test_should_choose_unsupported_media_type_regardless_of_body_framing(self):
        self.start_server(PB_MAX_REQUEST_BYTES="16")
        for body, chunked in ((b"x" * 17, False), ([b"x" * 17], True)):
            response = self.request(
                "/pb/payload-length", {"Content-Type": "application/json"}, 415,
                method="POST", body=body, encode_chunked=chunked,
            )
            self.assertEqual(response.getheader("Content-Type"), "application/x-protobuf")
            self.assert_pb_error(response, 3, b"UNSUPPORTED_MEDIA_TYPE")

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
        for content_type, payload, status, reason in (
            ("application/json", b"{", 415, b"UNSUPPORTED_MEDIA_TYPE"),
            ("application/x-protobuf", b"\x0a\x02x", 400, b"INVALID_REQUEST_BODY"),
        ):
            with self.subTest(content_type=content_type):
                response = self.request(
                    "/pb/payload-length", {"Content-Type": content_type}, status,
                    method="POST", body=payload,
                )
                self.assertEqual(response.getheader("Content-Type"), "application/x-protobuf")
                self.assert_pb_error(response, 3, reason)

    def test_should_publish_only_public_validation_fields(self):
        self.start_server()
        response = self.request(
            "/api/payload-length", {"Content-Type": "application/json"}, 422,
            method="POST", body=b'{"data":"private-input-fixture"}',
        )
        raw = response.read()
        self.assertNotIn(b"private-input-fixture", raw)
        problem = json.loads(raw)
        self.assertEqual(problem["code"], "VALIDATION_FAILED")
        self.assertEqual(problem["violations"], [{"field": "data", "code": "INVALID_FIELD"}])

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
                self.assert_pb_error(response, 8, b"REQUEST_BODY_TOO_LARGE")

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

    def test_should_log_the_sent_error_status_and_request_id(self):
        self.start_server(app_env="local", LOG_FORMAT="json", LOG_CHANNEL="stderr", RUST_LOG="info")
        response = self.request("/api/missing", expected_status=404)
        request_id = response.getheader("X-Request-Id")
        self.assertEqual(json.loads(response.read())["requestId"], request_id)
        self.stop_server()
        events = [json.loads(line) for line in self.stderr_path.read_text().splitlines()
                  if line.startswith("{")]
        statuses = [event["fields"]["status"] for event in events
                    if event.get("target") == "laravel::request"
                    and event.get("request", {}).get("id") == request_id]
        self.assertEqual(statuses, [404])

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
