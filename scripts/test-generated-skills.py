"""Regression tests for metadata and local links in generated Skills."""

from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest

checker = Path(__file__).with_name("check-generated-skills.py")
check_guide = runpy.run_path(str(checker))["check_guide"]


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


class LocalTemplateTests(unittest.TestCase):
    def test_generation_with_local_runtime_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()
            shutil.copyfile(checker.parents[1] / ".genignore", source / ".genignore")
            (source / "README.md").write_text("{{ project-name }}", encoding="utf-8")
            artifacts = (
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
                self.assertFalse((output / relative).exists(), relative)


if __name__ == "__main__":
    unittest.main()
