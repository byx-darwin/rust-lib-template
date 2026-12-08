"""Black-box logging contract for a generated CLI on Linux or macOS.

Run with: python3 apps/cli/tests/logging_contract.py target/debug/<project-name>
"""

import json
import os
from pathlib import Path
import pty
import subprocess
import sys
import tempfile
import unittest


class LoggingTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        home = Path(temporary.name)
        config_dir = home / "xdg"
        self.env = {
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(config_dir),
            "PATH": os.defpath,
        }
        if sys.platform == "darwin":
            config_dir = home / "Library" / "Application Support"
        self.config = config_dir / BINARY.name / "config.toml"
        self.config.parent.mkdir(parents=True)
        self.target_filter = f"warn,{BINARY.name.replace('-', '_')}=debug"

    def invoke(self, *args, env=None, stdout=subprocess.PIPE, stderr=subprocess.PIPE):
        return subprocess.run(
            [str(BINARY), *args],
            env=self.env | (env or {}),
            stdout=stdout,
            stderr=stderr,
            text=True,
            timeout=10,
            check=False,
        )

    def check_run(self, config, env, expected, *args):
        self.config.write_text(config)
        result = self.invoke("run", "--name", "probe", *args, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(result.stdout.splitlines()), 1, result.stdout)
        self.assertTrue(result.stdout.startswith("Config:"), result.stdout)
        self.assertIn("probe", result.stdout)
        records = [json.loads(line) for line in result.stderr.splitlines()]
        self.assertEqual([record["level"] for record in records], expected)

    def test_precedence_and_streams(self):
        info = ["INFO", "INFO"]
        debug = ["INFO", "DEBUG", "INFO"]
        for config, env, args, expected in [
            ("", {}, [], info),
            ("verbose = true", {}, [], debug),
            ('verbose = true\nlog_level = "info"', {}, [], info),
            (f'log_level = "{self.target_filter}"', {}, [], debug),
            ("verbose = true", {"CLI_VERBOSE": " 0 "}, [], info),
            ("verbose = true", {"CLI_VERBOSE": "false"}, [], info),
            ('log_level = "error"', {"CLI_VERBOSE": "false"}, [], []),
            ('log_level = "error"', {"CLI_VERBOSE": " true "}, [], debug),
            ('log_level = "broken=nope"', {"CLI_VERBOSE": "1"}, [], debug),
            ("", {"CLI_LOG_LEVEL": self.target_filter, "CLI_VERBOSE": "bad"}, [], debug),
            ('log_level = "broken=nope"', {"CLI_LOG_LEVEL": "warn"}, [], []),
            ("", {"CLI_LOG_LEVEL": "warn", "CLI_VERBOSE": ""}, ["--verbose"], debug),
            ("", {"RUST_LOG": "error", "CLI_LOG_LEVEL": "debug"}, ["--verbose"], []),
            ("", {"RUST_LOG": self.target_filter, "CLI_LOG_LEVEL": "broken=nope"}, [], debug),
        ]:
            with self.subTest(config=config, env=env, args=args):
                self.check_run(config, env, expected, *args)

    def test_invalid_selected_source(self):
        for key, values in {
            "RUST_LOG": ["", "   ", "info,foo=nope"],
            "CLI_LOG_LEVEL": ["", "   ", "foo=nope"],
            "CLI_VERBOSE": ["", "yes", "2"],
            "log_level": ["", "   ", "foo=nope"],
        }.items():
            for value in values:
                with self.subTest(key=key, value=value):
                    env = {}
                    if key == "log_level":
                        self.config.write_text(f'log_level = "{value}"')
                    else:
                        env[key] = value
                    result = self.invoke("run", env=env)
                    self.assertEqual(result.returncode, 1, result)
                    self.assertEqual(result.stdout, "")
                    self.assertIn(key, result.stderr)

    def test_malformed_files_clap_and_completions(self):
        for config in ["[", "log_level = 1", 'verbose = "yes"']:
            self.config.write_text(config)
            result = self.invoke("run", env={"RUST_LOG": "error"})
            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stdout, "")
            self.assertIn("parse config file", result.stderr)
        for args, text in [
            (["--help"], "Usage:"),
            (["run", "--help"], "--name"),
            (["--version"], BINARY.name),
            (["completions", "bash"], "--verbose"),
            (["completions", "zsh"], "--verbose"),
            (["completions", "fish"], "verbose"),
        ]:
            with self.subTest(args=args):
                result = self.invoke(*args, env={"RUST_LOG": "foo=nope"})
                self.assertEqual(result.returncode, 0)
                self.assertIn(text, result.stdout)
                self.assertEqual(result.stderr, "")
        result = self.invoke("run", "--unknown")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertIn("--unknown", result.stderr)

    def test_forced_text_and_color(self):
        for env, ansi in [
            ({"CLICOLOR_FORCE": "1"}, True),
            ({"CLICOLOR_FORCE": "1", "NO_COLOR": ""}, False),
        ]:
            with self.subTest(env=env):
                result = self.invoke("run", env=env)
                self.assertEqual(result.returncode, 0)
                self.assertTrue(result.stdout.startswith("Config:"), result.stdout)
                self.assertIn("Configuration loaded", result.stderr)
                self.assertFalse(result.stderr.startswith("{"))
                self.assertEqual("\x1b[" in result.stderr, ansi)

    def test_stderr_controls_terminal_format(self):
        for tty in ["stderr", "stdout"]:
            with self.subTest(tty=tty):
                master, slave = pty.openpty()
                with os.fdopen(master, "rb") as reader:
                    with os.fdopen(slave, "wb") as terminal:
                        result = self.invoke("run", env={"NO_COLOR": "1"}, **{tty: terminal})
                        self.assertEqual(result.returncode, 0)
                        # Read before closing the slave: macOS drops pending PTY data at close.
                        os.set_blocking(reader.fileno(), False)
                        data = reader.read() or b""
                if tty == "stderr":
                    self.assertTrue(result.stdout.startswith("Config:"), result.stdout)
                    self.assertIn(b"Configuration loaded", data)
                    self.assertNotIn(b"\x1b[", data)
                    self.assertFalse(data.startswith(b"{"))
                else:
                    self.assertTrue(data.startswith(b"Config:"), data)
                    records = [json.loads(line) for line in result.stderr.splitlines()]
                    self.assertEqual([r["level"] for r in records], ["INFO", "INFO"])


if __name__ == "__main__":
    BINARY = Path(sys.argv.pop(1)).resolve(strict=True)
    unittest.main()
