"""Regression tests for generated guidance, skills, and local state exclusions."""

from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest

checker = Path(__file__).with_name("check-generated-skills.py")
checks = runpy.run_path(str(checker))
check_guide = checks["check_guide"]


class GuideValidationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.guide = Path(directory.name) / "sample" / "SKILL.md"
        self.guide.parent.mkdir()

    def validate(self, fields, body=""):
        self.guide.write_text(f"---\n{fields}\n---\n{body}", encoding="utf-8")
        check_guide(self.guide)

    def test_valid_yaml(self):
        self.validate('name: "sample"\ndescription: >-\n  Use when checking examples.')

    def test_invalid_metadata(self):
        for fields in (
            "name: sample\ndescription: []",
            "name: sample\ndescription: ''",
            "name: sample\ndescription: '   '",
            "name: sample\nname: sample\ndescription: test",
            "name: other\ndescription: test",
            "name: sample\ndescription: Use when checking: examples.",
        ):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.validate(fields)

    def test_local_heading_links(self):
        (self.guide.parent / "usage.md").write_text(
            "## Using `--help`\n## Using `--help`\n", encoding="utf-8"
        )
        self.validate("name: sample\ndescription: test", """# Quick start
[here](#quick-start) and [there](usage.md#using---help-1).
```
[literal](missing.md)
```
""")

    def test_broken_links(self):
        (self.guide.parent / "usage.md").write_text("```sh\n# Example\n```\n", encoding="utf-8")
        for target in ("#missing", "usage.md#example", "missing.md"):
            with self.subTest(target=target), self.assertRaises(ValueError):
                self.validate("name: sample\ndescription: test", f"[link]({target})")


class ProjectValidationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.project = Path(directory.name)
        self.write("AGENTS.md", "# Example Agent Guide\n[Verification](docs/agents/verification.md#checks)\n")
        self.write("CLAUDE.md", "@AGENTS.md\n")
        self.write("docs/index.md", "[Verification](agents/verification.md)\n")
        self.write("docs/agents/verification.md", "# Verification\n## Checks\n")
        self.write("specs/index.md", "# Specifications\n")
        self.write("apps/server/Cargo.toml", "[package]\n")
        self.write(".env.example", "APP_ENV=local\n")

    def write(self, path, text):
        target = self.project / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def validate(self, kind="server"):
        checks["check_project_files"](kind, self.project)

    def test_rendered_project(self):
        self.validate()

    def test_missing_local_link_and_heading(self):
        for link, error in (
            ("../apps/cli/Cargo.toml", "missing link target"),
            ("agents", "missing link target"),
            ("agents/verification.md#other", "missing heading"),
            ("../../outside.md", "link leaves the generated project"),
        ):
            with self.subTest(link=link), self.assertRaisesRegex(ValueError, error):
                self.write("docs/index.md", f"[Extra]({link})\n")
                self.validate()

    def test_unresolved_template_instruction(self):
        self.write("AGENTS.md", "# {{ project-name }} Agent Guide\n")
        with self.assertRaisesRegex(ValueError, "unrendered"):
            self.validate()

    def test_claude_import_must_be_one_line(self):
        self.write("CLAUDE.md", "@AGENTS.md\n\n")
        with self.assertRaisesRegex(ValueError, "CLAUDE.md"):
            self.validate()

    def test_missing_index_entry(self):
        self.write("docs/index.md", "# Index\n")
        with self.assertRaisesRegex(ValueError, "missing index entry"):
            self.validate()

    def test_starter_excludes_maintainer_files(self):
        self.write("scripts/check-generated-skills.py", "# maintainer test\n")
        with self.assertRaisesRegex(ValueError, "maintainer|unexpected"):
            self.validate()

    def test_starter_rejects_copied_local_agent_state(self):
        for name in ("AGENTS.override.md", ".cache/workflows/state.json", ".cache/diff-review/report.md"):
            with self.subTest(name=name):
                self.write(name, "fixture")
                with self.assertRaisesRegex(ValueError, "unexpected local agent state"):
                    self.validate()
                (self.project / name).unlink()
                if name.startswith(".cache/"):
                    (self.project / name).parent.rmdir()

    def test_server_rejects_cli_app(self):
        self.write("apps/cli/Cargo.toml", "[package]\n")
        with self.assertRaisesRegex(ValueError, "apps/cli"):
            self.validate()

    def test_cli_pages_hidden_from_server_index(self):
        self.write("docs/cli-patterns.md", "# CLI Patterns\n")
        self.validate()
        self.write("docs/index.md", "[Verification](agents/verification.md)\n[CLI](cli-patterns.md)\n")
        with self.assertRaisesRegex(ValueError, "server.*CLI"):
            self.validate()


class LocalTemplateTests(unittest.TestCase):
    def test_generation_with_local_runtime_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()
            shutil.copyfile(checker.parents[1] / ".genignore", source / ".genignore")
            (source / "README.md").write_text("{{ project-name }}", encoding="utf-8")
            artifacts = (
                "AGENTS.override.md",
                ".cache/workflows/nested/state.json",
                ".cache/diff-review/nested/report.md",
                ".local/release-verification/archive.zip", ".swarm/memory.db",
                ".claude-flow/session.db", ".claude/settings.local.json", ".mcp.json",
                "ruvector.db", "ruvector.db-wal",
            )
            for relative in artifacts:
                file = source / relative
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_bytes(b"\xff")
            subprocess.run(
                ["cargo", "generate", "--path", str(source), "--destination", str(root),
                 "--name", "local-probe", "--no-workspace", "--vcs", "none", "--silent"],
                check=True,
            )
            output = root / "local-probe"
            self.assertEqual((output / "README.md").read_text(encoding="utf-8").strip(), "local-probe")
            for relative in artifacts:
                with self.subTest(path=relative):
                    self.assertFalse((output / relative).exists())


class HomebrewGenerationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        root = Path(directory.name)
        template = checker.resolve().parents[1]
        source = template
        if (template / ".git").exists():
            # CI already has a generated workspace next to the template files.
            source = root / "source"
            source.mkdir()
            tracked = subprocess.check_output(["git", "ls-files", "-z"], cwd=template, text=True)
            for name in filter(None, tracked.split("\0")):
                file = template / name
                if not file.is_file() and not file.is_symlink():
                    continue
                target = source / name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(file, target, follow_symlinks=False)

        cls.projects = {}
        for kind in ("cli", "server", "both"):
            destination = root / kind
            destination.mkdir()
            for name in ("homebrew-probe", "_4alpha"):
                args = [
                    "cargo", "generate", "--path", str(source), "--destination", str(destination),
                    "--name", name, "--no-workspace", "--vcs", "none", "--silent",
                    "--define", f"project_kind={kind}",
                ]
                if name == "_4alpha":
                    args.append("--force")
                subprocess.run(args, cwd=source, check=True)
                cls.projects[kind, name] = destination / name

    def test_homebrew_example_in_each_generated_profile(self):
        for (kind, name), project in self.projects.items():
            with self.subTest(kind=kind, name=name):
                checks["check"](kind, project)

    def test_homebrew_example_allows_cargo_version_change(self):
        project = self.projects["cli", "homebrew-probe"]
        manifest = project / "apps/cli/Cargo.toml"
        original = manifest.read_text(encoding="utf-8")
        self.assertIn("version.workspace = true", original)
        self.addCleanup(manifest.write_text, original, encoding="utf-8")
        updated = original.replace("version.workspace = true", 'version = "2.4.0"', 1)
        manifest.write_text(updated, encoding="utf-8")
        checks["check"]("cli", project)

    def test_rejects_homebrew_naming_errors(self):
        kind = "server"
        project = self.projects[kind, "_4alpha"]
        release = project / "docs/release.md"
        original = release.read_text(encoding="utf-8")
        self.addCleanup(release.write_text, original, encoding="utf-8")
        for valid, invalid, field in (
            ("app-4alpha-server.rb", "4alpha-server.rb", "formula filename"),
            ("App4alphaServer", "WrongClass", "Ruby class"),
            ('bin.install "_4alpha-server"', 'bin.install "app-4alpha-server"', "install binary"),
            ('system bin/"_4alpha-server"', 'system bin/"app-4alpha-server"', "test binary"),
            ("/_4alpha-server-", "/app-4alpha-server-", "archive"),
            ("/releases/download/v", "/releases/download/v9", "archive"),
        ):
            with self.subTest(field=field, replacement=invalid):
                self.assertIn(valid, original)
                release.write_text(original.replace(valid, invalid, 1), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, field):
                    checks["check"](kind, project)


if __name__ == "__main__":
    unittest.main()
