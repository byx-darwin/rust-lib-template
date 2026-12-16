"""Check a generated workspace using generated-skills-requirements.txt."""

import argparse
import json
import re
import subprocess
from pathlib import Path
from urllib.parse import unquote, urlsplit

from github_slugger import GithubSlugger
from markdown_it import MarkdownIt
import yaml


CLI = {"rust-cli-commands", "rust-cli-configuration", "rust-cli-io-and-errors", "testing-rust-cli"}
LARAVEL = {
    "auth-and-authorization",
    "database-and-models",
    "inertia-frontend",
    "queues-and-workflows",
    "testing-laravel-rust-apps",
    "upgrading-laravel-rust",
    "validation-and-input",
    "writing-laravel-rust-apps",
}
CLI_PAGES = {Path(f"docs/{name}.md") for name in ("cli-patterns", "config", "shell-completions")}
MAINTAINER_FILES = (
    "cargo-generate.toml",
    ".genignore",
    "scripts/check-generated-skills.py",
    "scripts/test-generated-skills.py",
    "scripts/generated-skills-requirements.txt",
    "specs/logging-system-design.md",
)
LOCAL_AGENT_STATE = ("AGENTS.override.md", ".cache/workflows", ".cache/diff-review")
NOTICES = {"UPSTREAM.md", "LICENSE.laravel-rust.md"}
MARKDOWN = MarkdownIt("commonmark").enable("table")
FRONTMATTER = re.compile(r"\A---\n(.*?)\n---(?:\n|\Z)", re.DOTALL)


class SkillLoader(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        mapping = super().construct_mapping(node, deep=deep)
        if len(mapping) != len(node.value):
            raise ValueError("duplicate YAML key")
        return mapping


def destinations(tokens):
    for token in tokens:
        for child in token.children or []:
            if child.type == "link_open":
                yield child.attrs["href"]


def heading_ids(document):
    tokens = MARKDOWN.parse(FRONTMATTER.sub("", document, count=1))
    slugger = GithubSlugger()
    ids = set()
    for index, token in enumerate(tokens):
        if token.type == "heading_open":
            inline = tokens[index + 1]
            title = "".join(
                " " if part.type in ("softbreak", "hardbreak") else part.content
                for part in inline.children or []
                if part.type in ("text", "code_inline", "softbreak", "hardbreak")
            )
            ids.add(slugger.slug(title))
    return ids


def check_guide(file):
    content = file.read_text(encoding="utf-8")
    header = FRONTMATTER.match(content)
    if not header:
        raise ValueError(f"{file}: missing YAML frontmatter")
    try:
        metadata = yaml.load(header[1], Loader=SkillLoader)
    except (yaml.YAMLError, ValueError) as error:
        raise ValueError(f"{file}: invalid frontmatter: {error}") from error
    if not isinstance(metadata, dict) or metadata.get("name") != file.parent.name:
        raise ValueError(f"{file}: name must match its directory")
    description = metadata.get("description")
    if not isinstance(description, str) or not description.strip():
        raise ValueError(f"{file}: description must be a nonempty string")

    check_links(file, content[header.end():])


def check_links(file, content, *, project=None):
    targets = set()
    for link in destinations(MARKDOWN.parse(content)):
        url = urlsplit(link)
        if url.scheme or url.netloc:
            continue
        target = (file.parent / unquote(url.path)).resolve() if url.path else file.resolve()
        if project is not None and not target.is_relative_to(project):
            raise ValueError(f"{file}: link leaves the generated project: {link}")
        if not target.is_file():
            raise ValueError(f"{file}: missing link target: {link}")
        if url.fragment and target.suffix.lower() == ".md":
            if unquote(url.fragment) not in heading_ids(target.read_text(encoding="utf-8")):
                raise ValueError(f"{file}: missing heading: {link}")
        targets.add(target)
    return targets


def check_project_files(kind, project):
    project = project.resolve()
    for name in MAINTAINER_FILES:
        path = project / name
        if path.exists() or path.is_symlink():
            raise ValueError(f"{kind}: unexpected maintainer file: {name}")
    for name in LOCAL_AGENT_STATE:
        path = project / name
        if path.exists() or path.is_symlink():
            raise ValueError(f"{kind}: unexpected local agent state: {name}")
    if not (project / ".env.example").is_file():
        raise ValueError(f"{kind}: missing .env.example")

    for app in ("cli", "server"):
        app_path = project / "apps" / app
        if kind == "both" or app == kind:
            if not (app_path / "Cargo.toml").is_file():
                raise ValueError(f"{kind}: missing apps/{app}/Cargo.toml")
        elif app_path.exists() or app_path.is_symlink():
            raise ValueError(f"{kind}: unexpected apps/{app}")

    if (project / "CLAUDE.md").read_text(encoding="utf-8").splitlines() != ["@AGENTS.md"]:
        raise ValueError(f"{kind}: CLAUDE.md must import AGENTS.md on its only line")

    indexes = {
        "docs/index.md": ("docs", "docs/agents"),
        "specs/index.md": ("specs",),
    }
    guides = ("AGENTS.md", "docs/agents/verification.md", *indexes)
    for name in guides:
        file = project / name
        content = file.read_text(encoding="utf-8")
        if not content.strip() or re.search(r"\{[%{]", content):
            raise ValueError(f"{file}: empty or unrendered instructions")
        targets = check_links(file, content, project=project)
        for folder in indexes.get(name, ()):
            for page in sorted((project / folder).glob("*.md")):
                if page == file or page.name == "README.md":
                    continue
                if kind == "server" and page.relative_to(project) in CLI_PAGES:
                    if page in targets:
                        raise ValueError(f"{kind}: unexpected CLI page in {name}: {page.name}")
                elif page not in targets:
                    raise ValueError(f"{kind}: missing index entry for {page.relative_to(project)}")


def check_homebrew(project):
    file = project / "docs/release.md"
    formulas = [
        token.content
        for token in MARKDOWN.parse(file.read_text(encoding="utf-8"))
        if token.type == "fence" and token.info == "ruby"
        and token.content.lstrip().startswith("# Formula/")
    ]
    if len(formulas) != 1:
        raise ValueError(f"{file}: expected one Homebrew formula example")
    example = formulas[0]
    versions = re.findall(r'^[ \t]*version "([^"/\s]+)"[ \t]*$', example, re.MULTILINE)
    if len(versions) != 1:
        raise ValueError(f"{file}: expected one Homebrew example version")
    version = versions[0]

    try:
        output = subprocess.check_output(
            ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1"],
            cwd=project, stderr=subprocess.PIPE, text=True,
        )
    except subprocess.CalledProcessError as error:
        raise ValueError(f"{file}: could not read release binaries: {error.stderr.strip()}") from error
    binaries = [
        target["name"]
        for package in json.loads(output)["packages"]
        for target in package["targets"]
        if target["kind"] == ["bin"]
    ]
    if not binaries:
        raise ValueError(f"{file}: expected at least one release binary")

    # The workflow uses the first binary name and the tag's version for the archive.
    # This example's version represents that tag.
    binary = min(binaries)
    formula = re.sub(r"[-_]+", "-", binary.lower()).strip("-")
    if re.match(r"[0-9]", formula):
        formula = f"app-{formula}"
    ruby_class = "".join(part.capitalize() for part in formula.split("-"))
    archive = f"v{version}/{binary}-{version}-aarch64-apple-darwin.tar.gz"

    fields = (
        ("formula filename", r"# Formula/([a-z][a-z0-9]*(?:-[a-z0-9]+)*\.rb)", f"{formula}.rb"),
        ("Ruby class", r"class ([A-Z][A-Za-z0-9]*) < Formula", ruby_class),
        ("install binary", r'bin\.install "([^"]+)"', binary),
        ("test binary", r'system bin/"([^"]+)", "--version"', binary),
        ("archive", r'url "[^"]+/releases/download/([^"]+)"', archive),
    )
    for label, pattern, expected in fields:
        actual = re.findall(rf"^[ \t]*{pattern}[ \t]*$", example, re.MULTILINE)
        if actual != [expected]:
            raise ValueError(f"{file}: incorrect Homebrew {label}, expected {expected!r}, found {actual}")


def check(kind, project):
    check_project_files(kind, project)
    check_homebrew(project)
    expected = {"cli": CLI, "server": LARAVEL, "both": CLI | LARAVEL}[kind]
    root = project / ".agents/skills"
    source = Path(__file__).resolve().parents[1] / ".agents/skills"
    guides = {f"{name}/SKILL.md" for name in expected}
    files = set() if kind == "cli" else NOTICES.copy()
    for name in expected:
        files.update(p.relative_to(source).as_posix() for p in (source / name).rglob("*") if p.is_file())
    actual = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}
    if actual != files or guides - actual:
        raise ValueError(f"{kind}: missing {(files | guides) - actual}, unexpected {actual - files}")

    index = (project / "AGENTS.md").read_text(encoding="utf-8")
    prefix = ".agents/skills/"
    links = [url[len(prefix):] for url in destinations(MARKDOWN.parse(index)) if url.startswith(prefix)]
    if sorted(links) != sorted(guides):
        raise ValueError(f"{kind}: incorrect skill index {links}")

    for relative in sorted(files):
        file = root / relative
        if file.read_bytes() != (source / relative).read_bytes():
            raise ValueError(f"modified {file}")
        if relative in guides:
            check_guide(file)

    print(f"{kind}: verified rendered guidance, indexes, Homebrew example, and {len(guides)} skills")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=("cli", "server", "both"))
    parser.add_argument("project", type=Path)
    args = parser.parse_args()
    check(args.kind, args.project)
