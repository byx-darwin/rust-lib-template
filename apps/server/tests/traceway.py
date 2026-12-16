"""Exercise the generated server against a loopback OTLP/HTTP protobuf receiver."""

from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import select
import subprocess
import tempfile
from queue import Empty, Queue
from threading import Thread
import time
import unittest
from unittest.mock import patch

from opentelemetry.proto.collector.logs.v1.logs_service_pb2 import ExportLogsServiceRequest, ExportLogsServiceResponse
from opentelemetry.proto.collector.metrics.v1.metrics_service_pb2 import ExportMetricsServiceRequest
from opentelemetry.proto.collector.trace.v1.trace_service_pb2 import ExportTraceServiceRequest

import smoke


# The SQLite session store without its migration gives a real, repeatable HTTP 500.
SQLITE_SESSION = smoke.HAS_SESSION and "{{ laravel_database }}" == "sqlite"


class Collector:
    def __init__(self, test, status=200, delay=0, response=None):
        self.received = Queue()
        packets = self.received

        class Receiver(BaseHTTPRequestHandler):
            def do_POST(self):
                packet = self.rfile.read(int(self.headers["Content-Length"]))
                packets.put((self.path, self.headers["Authorization"], packet))
                time.sleep(delay)
                self.send_response(status)
                body = response if response is not None else (b"" if status == 200 else b"private-collector-response")
                self.send_header("Content-Type", "application/x-protobuf")
                self.send_header("Content-Length", str(len(body)))
                try:
                    self.end_headers()
                    self.wfile.write(body)
                except (ConnectionResetError, BrokenPipeError):
                    pass

            def log_message(self, *_):
                pass

        self.receiver = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
        test.addCleanup(self.receiver.server_close)
        Thread(target=self.receiver.serve_forever, daemon=True).start()
        test.addCleanup(self.receiver.shutdown)
        self.base = f"http://127.0.0.1:{self.receiver.server_port}/api/otel"


class TracewayTest(smoke.ServerSmokeTest):
    def test_export(self):
        self.check_export("staging", "v1.0.0")

    def test_resource_overrides(self):
        self.check_export("testing", "abc1234", explicit=True)

    def check_export(self, environment, version, explicit=False):
        collector = Collector(self)
        received = collector.received
        env = {
            **{k: v for k, v in os.environ.items() if not k.startswith("OTEL_")},
            "OTEL_SERVICE_NAME": "traceway-smoke",
            "OTEL_EXPORTER_OTLP_ENDPOINT": collector.base,
            "OTEL_EXPORTER_OTLP_HEADERS": "Authorization=Bearer local-test",
            "OTEL_METRIC_EXPORT_INTERVAL": "300",
            "OTEL_BSP_SCHEDULE_DELAY": "300",
            "OTEL_BLRP_SCHEDULE_DELAY": "300",
            "OTEL_LOGS_EXPORTER": "otlp" if not explicit else "none",
            "RUST_LOG": "warn",
            "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE": "delta",
        }
        if SQLITE_SESSION:
            env.update(SESSION_DRIVER="database", DATABASE_URL="sqlite::memory:")
        with patch.dict(os.environ, env, clear=True):
            attributes = "team.name=web,unreviewed.name=private-resource-marker"
            if explicit:
                attributes += f",deployment.environment.name={environment},service.version={version}"
            self.start_server("serve", app_env="local" if explicit else environment,
                              APP_VERSION="other" if explicit else version,
                              OTEL_RESOURCE_ATTRIBUTES=attributes)
        trace_id = "0123456789abcdef0123456789abcdef"
        parent_id = "0011223344556677"
        body = self.request("/api/version?token=private-query-marker", {"traceparent": f"00-{trace_id}-{parent_id}-01"}).read()
        self.assertEqual(body.decode(), version)
        # Unsampled upstream requests must still contribute to HTTP metrics.
        self.request("/missing-private-id", {"traceparent": f"00-{'1' * 32}-{parent_id}-00"},
                     expected_status=404).read()
        if SQLITE_SESSION:
            self.request("/session", expected_status=500).read()
        stream = self.request("/stream")
        self.assertEqual(stream.readline(), b"first\n")
        self.assertEqual(stream.read(), b"last\n")
        graceful = os.name == "posix"
        if graceful:
            self.stop_server()
            self.assertEqual(self.server.returncode, 0)

        # On Windows terminate() kills the process. Wait for periodic export there.
        spans, metrics, logs = [], {}, []
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            try:
                timeout = 0 if graceful else max(0, deadline - time.monotonic())
                path, auth, packet = received.get(timeout=timeout)
            except Empty:
                break
            self.assertEqual(auth, "Bearer local-test")
            for marker in (b"private-query-marker", b"private-resource-marker", b"missing-private-id", b"Bearer local-test"):
                self.assertNotIn(marker, packet)
            if path == "/api/otel/v1/logs":
                for resource in ExportLogsServiceRequest.FromString(packet).resource_logs:
                    self.check_service(resource, environment, version)
                    for scope in resource.scope_logs:
                        logs.extend(scope.log_records)
            elif path == "/api/otel/v1/traces":
                for resource in ExportTraceServiceRequest.FromString(packet).resource_spans:
                    self.check_service(resource, environment, version)
                    for scope in resource.scope_spans:
                        spans.extend(scope.spans)
            elif path == "/api/otel/v1/metrics":
                for resource in ExportMetricsServiceRequest.FromString(packet).resource_metrics:
                    self.check_service(resource, environment, version)
                    for scope in resource.scope_metrics:
                        for metric in scope.metrics:
                            points = getattr(metric, metric.WhichOneof("data")).data_points
                            metrics.setdefault(metric.name, []).extend(points)
            else:
                self.fail(f"Unexpected OTLP path {path}")
            if not graceful:
                active = metrics.get("http.server.active_requests", [])
                counts = metrics.get("http.server.request.count", [])
                if (explicit or logs) and spans and active and active[-1].as_int == 0 and sum(
                    p.as_int for p in counts
                ) == (4 if SQLITE_SESSION else 3):
                    break

        for name, points in metrics.items():
            for point in points:
                with self.subTest(metric=name):
                    self.check_deployment(point, environment, version)

        matched = [s for s in spans if s.trace_id.hex() == trace_id and s.kind == 2]
        self.assertEqual(len(matched), 1, "expected one inbound SERVER span with the supplied trace ID")
        self.assertEqual(matched[0].parent_span_id.hex(), parent_id)
        self.assertEqual(self.attrs(matched[0])["http.route"].string_value, "/api/version")
        if explicit:
            self.assertFalse(logs)
        else:
            linked = [record for record in logs if record.trace_id.hex() == trace_id
                      and self.attrs(record).get("target")
                      and self.attrs(record)["target"].string_value == "laravel::request"]
            self.assertEqual(len(linked), 1, "expected exactly one request completion LogRecord")
            self.assertEqual(linked[0].severity_number, 5)
            self.assertEqual(linked[0].span_id, matched[0].span_id)
            self.assertTrue(linked[0].time_unix_nano)
            self.assertIn("redaction.policy_version", self.attrs(linked[0]))
            self.assertTrue(any(record.trace_id.hex() == "1" * 32 for record in logs))
            if SQLITE_SESSION:
                self.assertTrue(any(record.severity_number == 17 and "no such table: sessions"
                                    in str(record) for record in logs))
        counts = metrics["http.server.request.count"]
        self.assertEqual(sum(p.as_int for p in counts), 4 if SQLITE_SESSION else 3)
        errors = sum(p.as_int for p in counts
                     if 500 <= self.attrs(p)["http.response.status_code"].int_value <= 599)
        self.assertEqual(errors, int(SQLITE_SESSION))
        self.assertEqual(sum(p.as_int for p in counts
                             if self.attrs(p)["http.response.status_code"].int_value == 404), 1)
        self.assertNotIn("missing-private-id", str(counts))
        durations = metrics["http.server.request.duration"]
        self.assertTrue(any(p.count and len(p.bucket_counts) > 1 and p.sum >= 3.5
                            for p in durations if self.attrs(p).get("http.route")
                            and self.attrs(p)["http.route"].string_value == "/stream"))
        active = [p.as_int for p in metrics["http.server.active_requests"]]
        self.assertGreaterEqual(max(active), 1)
        self.assertEqual(active[-1], 0)
        self.assertTrue(any(p.as_int > 0 for p in metrics["process.memory.usage"]))
        self.assertTrue(metrics["process.cpu.utilization"])
        self.assertTrue(all(0 <= p.as_double <= 1 for p in metrics["process.cpu.utilization"]))

    def test_dotenv_specific_endpoint_and_headers(self):
        collector = Collector(self)
        dotenv = "\n".join((
            "OTEL_LOGS_EXPORTER=otlp", "OTEL_TRACES_EXPORTER=none", "OTEL_METRICS_EXPORTER=none",
            f"OTEL_EXPORTER_OTLP_ENDPOINT={collector.base}",
            f"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT={collector.base}/specific",
            "OTEL_EXPORTER_OTLP_HEADERS=Authorization=unused-auth",
            "OTEL_EXPORTER_OTLP_LOGS_HEADERS=Authorization=log-auth",
            "OTEL_BLRP_SCHEDULE_DELAY=50",
        ))
        env = {k: v for k, v in os.environ.items() if not k.startswith("OTEL_")}
        with patch.dict(os.environ, env, clear=True):
            self.start_server(dotenv=dotenv, RUST_LOG="warn")
        trace = "7" * 32
        self.request("/api/version", {"traceparent": f"00-{trace}-1111222233334444-01"}).read()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            path, auth, packet = collector.received.get(timeout=max(0, deadline - time.monotonic()))
            self.assertEqual((path, auth), ("/api/otel/specific", "log-auth"))
            self.assertNotIn(b"log-auth", packet)
            resources = ExportLogsServiceRequest.FromString(packet).resource_logs
            if any(record.trace_id.hex() == trace for r in resources for s in r.scope_logs
                   for record in s.log_records):
                return
        self.fail("Logs-only exporter lost the upstream trace ID")

    def test_invalid_settings_name_field_without_echo(self):
        for key, value in (
            ("OTEL_LOGS_EXPORTER", "private-invalid-exporter"),
            ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "http://user:private-endpoint@example.invalid/path"),
            ("OTEL_EXPORTER_OTLP_LOGS_HEADERS", "authorization=private%0Aheader"),
            ("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL", "private-invalid-protocol"),
        ):
            with self.subTest(setting=key), tempfile.TemporaryDirectory() as tmp:
                env = {k: v for k, v in os.environ.items() if not k.startswith("OTEL_")}
                env.update(OTEL_LOGS_EXPORTER="otlp")
                env[key] = value
                failed = subprocess.run([smoke.BINARY, "serve"], cwd=tmp, env=env,
                                        capture_output=True, text=True, timeout=5)
                self.assertNotEqual(failed.returncode, 0)
                self.assertIn(key, failed.stderr)
                self.assertNotIn("private", failed.stderr)

    def test_sdk_disabled(self):
        collector = Collector(self)
        self.start_server(OTEL_SDK_DISABLED="true", OTEL_LOGS_EXPORTER="otlp",
                          OTEL_EXPORTER_OTLP_ENDPOINT=collector.base)
        self.request("/api/version").read()
        self.stop_server()
        self.assertTrue(collector.received.empty())

    def test_five_levels_and_startup(self):
        collector = Collector(self)
        source = Path(__file__).resolve().parents[3]
        name = smoke.BINARY.stem
        cmd = ["cargo", "test", "--locked", "-p", name, "--bin", name, "--no-run", "--message-format=json"]
        build = subprocess.run(cmd, cwd=source, text=True, capture_output=True)
        self.assertEqual(build.returncode, 0, build.stderr)
        messages = (json.loads(line) for line in build.stdout.splitlines())
        binaries = [row["executable"] for row in messages if row.get("reason") == "compiler-artifact"
                    and row["target"]["name"] == name and row.get("executable") and row["profile"]["test"]]
        self.assertEqual(len(binaries), 1)
        fixture = [binaries[0], "--ignored", "--exact", "traceway::logs::tests::loopback_events"]
        for mode in ["otlp", "none"]:
            with self.subTest(logs=mode):
                env = {k: v for k, v in os.environ.items() if not k.startswith(("OTEL_", "APP_"))}
                env.update(RUST_LOG="warn", OTEL_LOGS_EXPORTER=mode, OTEL_METRICS_EXPORTER="none",
                           OTEL_EXPORTER_OTLP_ENDPOINT=collector.base, TRACEWAY_LOOPBACK_FIXTURE="1")
{%- if server_http_client %}
                env.update(
                    RUST_LOG="debug,volo_http::client::transport::tls=trace,"
                             "volo::net::tls::rustls=trace,rustls::client=trace",
                    LOG_FORMAT="json", APP_LOG_BOUNDED_FILE="true", APP_LOG_FILE_LEVEL="debug",
                )
                outbound_canaries = (
                    b"private-fixture-query", b"private-fixture-auth", b"private-fixture-native", b"origin.test",
                )
{%- endif %}
                with tempfile.TemporaryDirectory() as tmp:
                    probe = subprocess.run(fixture, cwd=tmp, env=env, capture_output=True, timeout=20)
{%- if server_http_client %}
                    files = (Path(tmp) / "storage/logs/bounded/default").glob("events-*.jsonl")
                    file_log = b"\n".join(file.read_bytes() for file in files)
{%- endif %}
                self.assertEqual(probe.returncode, 0, (probe.stdout, probe.stderr))
                self.assertIn(b"1 passed", probe.stdout)
{%- if server_http_client %}
                for output in (probe.stdout + probe.stderr, file_log):
                    self.assertIn(b"outbound_fixture", output)
                    for marker in outbound_canaries:
                        self.assertNotIn(marker, output)
{%- endif %}
                logs, spans = [], []
                while not collector.received.empty():
                    path, _, packet = collector.received.get_nowait()
                    self.assertNotIn(b"private-fixture", packet)
{%- if server_http_client %}
                    for marker in outbound_canaries:
                        self.assertNotIn(marker, packet)
{%- endif %}
                    if path.endswith("/v1/logs"):
                        for resource in ExportLogsServiceRequest.FromString(packet).resource_logs:
                            for scope in resource.scope_logs:
                                logs.extend(scope.log_records)
                    elif path.endswith("/v1/traces"):
                        self.assertNotIn(b"13900001234", packet)
                        for resource in ExportTraceServiceRequest.FromString(packet).resource_spans:
                            for scope in resource.scope_spans:
                                spans.extend(scope.spans)
                    else:
                        self.fail(f"unexpected signal {path}")
                self.assertTrue(any(span.events for span in spans))
                linked = [span for span in spans if span.links]
                self.assertEqual(len(linked), 1)
                self.assertNotIn("duration_ms", self.attrs(linked[0]))
                self.assertEqual(linked[0].links[0].trace_id, bytes([1]) * 16)
                self.assertFalse(linked[0].links[0].trace_state)
                self.assertFalse(linked[0].links[0].attributes)
                self.assertEqual(self.attrs(linked[0].events[0])["db.statement"].string_value,
                                 "[SQL_REDACTED]")
                if mode == "none":
                    self.assertFalse(logs)
                    continue
{%- if server_http_client %}
                outbound = [r for r in logs if self.attrs(r).get("operation") and
                            self.attrs(r)["operation"].string_value == "outbound_fixture"]
                self.assertEqual(len(outbound), 1)
                self.assertEqual(self.attrs(outbound[0])["status"].int_value, 200)
{%- endif %}
                phone = [r for r in logs if self.attrs(r).get("context") and
                         "[PHONE]" in self.attrs(r)["context"].string_value]
                self.assertEqual(sorted(r.severity_number for r in phone), [1, 5, 9, 13, 17])
                self.assertTrue(all(not r.trace_id for r in phone))
                allowed = [r for r in logs if self.attrs(r).get("order_id") and
                           self.attrs(r)["order_id"].string_value == "13900001234"]
                self.assertEqual(len(allowed), 1)
                self.assertEqual(self.attrs(allowed[0])["target"].string_value, "application::orders")
                for record in logs:
                    if record is not allowed[0]:
                        self.assertNotIn("13900001234", str(record))

    @unittest.skipUnless(os.name == "posix", "requires a POSIX pipe and SIGTERM")
    def test_blocked_diagnostics_stream(self):
        collector = Collector(self, status=401)
        read_fd, write_fd = os.pipe()
        self.addCleanup(os.close, read_fd)
        self.addCleanup(os.close, write_fd)
        os.set_blocking(write_fd, False)
        while True:
            try:
                os.write(write_fd, b"x" * 4096)
            except BlockingIOError:
                break
        os.set_blocking(write_fd, True)
        env = {k: v for k, v in os.environ.items() if not k.startswith(("OTEL_", "APP_"))}
        env.update(SERVER_ADDR="127.0.0.1:0", RUST_LOG="off", OTEL_LOGS_EXPORTER="otlp",
                   APP_KEY="base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
                   OTEL_EXPORTER_OTLP_LOGS_ENDPOINT=collector.base, OTEL_BLRP_MAX_QUEUE_SIZE="1",
                   OTEL_BLRP_SCHEDULE_DELAY="50")
        with tempfile.TemporaryDirectory() as tmp, subprocess.Popen(
                [smoke.BINARY, "serve"], env=env, cwd=tmp, stdout=subprocess.PIPE, stderr=write_fd
        ) as server:
            try:
                self.assertTrue(select.select([server.stdout], [], [], 5)[0])
                address = server.stdout.readline().decode().strip()
                self.assertTrue(address.startswith("Listening on "), address)
                port = int(address.rsplit(":", 1)[1])
                for _ in range(6):
                    connection = HTTPConnection("127.0.0.1", port, timeout=3)
                    try:
                        connection.request("GET", "/api/version")
                        self.assertEqual(connection.getresponse().status, 200)
                    finally:
                        connection.close()
                collector.received.get(timeout=3)
                server.terminate()
                self.assertEqual(server.wait(timeout=8), 0)
            finally:
                if server.poll() is None:
                    server.kill()

    @unittest.skipUnless(os.name == "posix", "requires graceful SIGTERM")
    def test_partial_rejection(self):
        response = ExportLogsServiceResponse()
        response.partial_success.error_message = "private-collector-response"
        response.partial_success.rejected_log_records = 1
        collector = Collector(self, response=response.SerializeToString())
        self.start_server(OTEL_LOGS_EXPORTER="otlp", OTEL_TRACES_EXPORTER="none",
                          OTEL_METRICS_EXPORTER="none", RUST_LOG="trace",
                          OTEL_EXPORTER_OTLP_LOGS_ENDPOINT=collector.base,
                          OTEL_BLRP_SCHEDULE_DELAY="50")
        self.request("/api/version").read()
        collector.received.get(timeout=3)
        self.stop_server()
        diagnostics = self.stderr_path.read_text()
        self.assertIn("telemetry logs_export_dropped count=", diagnostics)
        self.assertNotIn("private-collector-response", diagnostics)

    def check_export_failure(self, status, delay, unreachable=False):
        collector = Collector(self, status=status, delay=delay)
        if unreachable:
            collector.receiver.shutdown()
            collector.receiver.server_close()
        self.start_server(OTEL_LOGS_EXPORTER="otlp", OTEL_METRICS_EXPORTER="none",
                          OTEL_TRACES_EXPORTER="none", RUST_LOG="trace", OTEL_BLRP_MAX_QUEUE_SIZE="1",
                          OTEL_EXPORTER_OTLP_LOGS_ENDPOINT=collector.base+"/private-collector-endpoint",
                          OTEL_EXPORTER_OTLP_LOGS_HEADERS="Authorization=private-collector-auth",
                          OTEL_BLRP_SCHEDULE_DELAY="50", OTEL_EXPORTER_OTLP_LOGS_TIMEOUT="8000" if delay else "350")
        for _ in range(6):
            self.request("/api/version").read()
        if not unreachable:
            collector.received.get(timeout=5)
        started = time.monotonic()
        self.server.terminate()
        self.assertEqual(self.server.wait(timeout=10), 0)
        self.assertLess(time.monotonic() - started, 9.5)
        diagnostics = self.stderr_path.read_text()
        self.assertIn("telemetry logs_queue_full", diagnostics)
        self.assertTrue("telemetry transport_failure" in diagnostics or "telemetry shutdown_incomplete" in diagnostics)
        for value in ("private-collector-response", "private-collector-auth", "private-collector-endpoint"):
            self.assertNotIn(value, diagnostics)

    @unittest.skipUnless(os.name == "posix", "requires graceful SIGTERM")
    def test_unauthorized(self):
        self.check_export_failure(401, 0)

    @unittest.skipUnless(os.name == "posix", "requires graceful SIGTERM")
    def test_unavailable(self):
        self.check_export_failure(503, 0)

    @unittest.skipUnless(os.name == "posix", "requires graceful SIGTERM")
    def test_connection_refused(self):
        self.check_export_failure(0, 0, unreachable=True)

    @unittest.skipUnless(os.name == "posix", "requires graceful SIGTERM")
    def test_slow_collector(self):
        self.check_export_failure(503, 10)

    @staticmethod
    def attrs(item):
        return {a.key: a.value for a in item.attributes}

    def check_deployment(self, item, environment, version):
        attributes = self.attrs(item)
        self.assertEqual(attributes["deployment.environment.name"].string_value, environment)
        self.assertEqual(attributes["service.version"].string_value, version)

    def check_service(self, resource, environment, version):
        self.check_deployment(resource.resource, environment, version)
        self.assertEqual(self.attrs(resource.resource)["team.name"].string_value, "web")
        self.assertEqual(self.attrs(resource.resource)["service.name"].string_value, "traceway-smoke")


if __name__ == "__main__":
    unittest.main(defaultTest=[f"TracewayTest.{name}" for name in TracewayTest.__dict__
                              if name.startswith("test_")], verbosity=2)
