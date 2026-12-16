# Release Process

This document describes the release workflow for `{{ project-name }}`.

## Prerequisites

- Push access to the main repository.
- `cargo-release` and `git-cliff` installed (run `make install-tools`).
- `GITHUB_TOKEN` set for GitHub API access (changelog generation, release uploads).

## Release Checklist

1. **Ensure the branch is clean and up to date**

   ```bash
   git checkout master
   git pull --rebase origin master
   git status  # should be clean
   ```

2. **Run the full CI gate locally**

   ```bash
   make build
   make test
   make lint
   cargo audit
   cargo deny check
   ```

3. **Check that changelog is current**

   ```bash
   git cliff --unreleased --preview
   ```

   Verify all merged changes are represented and well-phrased.

4. **Bump version and update changelog**

   Use `cargo-release` to handle version bump, tag, and push:

   ```bash
   make release
   ```

   This runs `cargo release patch` (or `minor`/`major` as appropriate), which:
   - Bumps the version in `Cargo.toml` files.
   - Updates inter-crate dependency versions.
   - Commits the version bump.
   - Creates a signed tag.
   - Pushes the commit and tag.

5. **Verify CI release build**

   The CI pipeline triggers on tags matching `v*`. Verify the build passes and binaries are attached to the GitHub Release.

6. **Publish to crates.io (if applicable)**

   ```bash
   cargo publish -p core
   ```

   Wait for `core` to be available before publishing dependent crates.

7. **Update Homebrew formula (if applicable)**

   See [Homebrew](#homebrew-formula) below.

## Conventional Commits

This project uses [Conventional Commits](https://www.conventionalcommits.org/) for machine-readable changelogs.

| Type       | Usage                                      | Semver Bump |
|------------|--------------------------------------------|-------------|
| `feat:`    | New feature                                | MINOR       |
| `fix:`     | Bug fix                                    | PATCH       |
| `docs:`    | Documentation only                         | none        |
| `style:`   | Formatting, no code change                 | none        |
| `refactor:`| Code change, no feature/fix                | PATCH       |
| `perf:`    | Performance improvement                    | PATCH       |
| `test:`    | Adding or fixing tests                     | none        |
| `chore:`   | CI, deps, tooling                          | none        |
| `revert:`  | Revert a previous commit                   | PATCH       |

Breaking changes: add `!` after the type/scope or add `BREAKING CHANGE:` in the footer. This triggers a MAJOR bump.

Examples:

```
feat: add support for JSON output
fix(config): handle missing config directory gracefully
docs: add CLI patterns guide
chore(deps): bump clap to 4.5
feat!: drop support for legacy TOML format
```

## git-cliff Configuration

`git-cliff` generates the changelog from conventional commit history. Minimal `cliff.toml`:

{% raw %}
```toml
[changelog]
header = "# Changelog\n"
body = """
{% for group, commits in commits | group_by(attribute="group") %}
## {{ group | upper_first }}
{% for commit in commits %}
- {{ commit.message | upper_first }}
{%- endfor %}
{% endfor %}
"""
trim = true

[git]
conventional_commits = true
filter_unconventional = true
split_commits = false
commit_parsers = [
    { message = "^feat", group = "Features" },
    { message = "^fix", group = "Bug Fixes" },
    { message = "^docs", group = "Documentation" },
    { message = "^perf", group = "Performance" },
    { message = "^refactor", group = "Refactor" },
    { message = "^style", group = "Styling" },
    { message = "^test", group = "Testing" },
    { message = "^chore", group = "Chores" },
    { message = "^revert", group = "Reverts" },
]
```
{% endraw %}

Generate a preview:

```bash
git cliff --unreleased --preview
```

## cargo-release Workflow

`cargo-release` is configured in `release.toml` at the workspace root:

{% raw %}
```toml
# release.toml
consolidate-commits = true
pre-release-commit-message = "chore: release {{ version }}"
tag-message = "{{ version }}"
tag-name = "v{{ version }}"
push = true
sign-commit = true
sign-tag = true
```
{% endraw %}

Release commands:

```bash
# Patch release (0.1.0 -> 0.1.1)
cargo release patch --execute

# Minor release (0.1.1 -> 0.2.0)
cargo release minor --execute

# Major release (0.2.0 -> 1.0.0)
cargo release major --execute

# Dry run (no changes)
cargo release patch
```

## Homebrew Formula

### Option 1: Manual formula

{% assign homebrew_binary = project-name -%}
{% if project_kind == "server" -%}
{% assign homebrew_binary = project-name | append: "-server" -%}
{% endif -%}
{% assign homebrew_binary_parts = homebrew_binary | downcase | replace: "_", "-" | split: "-" -%}
{% capture homebrew_formula -%}
  {%- for part in homebrew_binary_parts -%}
    {%- if part != "" -%}-{{ part }}{%- endif -%}
  {%- endfor -%}
{%- endcapture -%}
{% assign homebrew_formula = homebrew_formula | remove_first: "-" -%}
{% assign homebrew_initial = homebrew_formula | slice: 0, 1 -%}
{% if "0123456789" contains homebrew_initial -%}
{% assign homebrew_formula = homebrew_formula | prepend: "app-" -%}
{% endif -%}
{% assign homebrew_formula_parts = homebrew_formula | split: "-" -%}
This Apple Silicon example installs `{{ homebrew_binary }}`. Replace
`OWNER/REPOSITORY` with your release repository, update the version to match the
tag and archive name, and use the SHA-256 of that archive.

```ruby
# Formula/{{ homebrew_formula }}.rb
class {% for part in homebrew_formula_parts %}{{ part | capitalize }}{% endfor %} < Formula
  desc "Short description of {{ homebrew_binary }}"
  homepage "https://github.com/OWNER/REPOSITORY"
  url "https://github.com/OWNER/REPOSITORY/releases/download/v0.1.0/{{ homebrew_binary }}-0.1.0-aarch64-apple-darwin.tar.gz"
  sha256 "<sha256>"
  version "0.1.0"
  license "MIT"

  depends_on :macos
  depends_on arch: :arm64

  def install
    bin.install "{{ homebrew_binary }}"
  end

  test do
    system bin/"{{ homebrew_binary }}", "--version"
  end
end
```

### Option 2: cargo-dist

Use `cargo-dist` for automated release building and Homebrew formula generation. Configure `dist.toml`:

```toml
# dist.toml
[dist]
targets = ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu"]
installers = ["homebrew"]
tap = "byx-darwin/homebrew-tap"
```

Then release with:

```bash
cargo dist build
cargo dist plan
```

{% if project_kind != "server" -%}
## cargo-binstall Metadata

Set `workspace.package.repository` in the workspace `Cargo.toml` to the repository
that hosts the release assets. Replace the existing `[package.metadata.binstall]`
section in `apps/cli/Cargo.toml` with the following example to match the archives
created by the release workflow:

```toml
[package.metadata.binstall]
pkg-url = "{ repo }/releases/download/v{ version }/{{ project-name }}-{ version }-{ target }.tar.gz"
bin-dir = "{ bin }{ binary-ext }"
pkg-fmt = "tgz"

[package.metadata.binstall.overrides.x86_64-pc-windows-msvc]
pkg-url = "{ repo }/releases/download/v{ version }/{{ project-name }}-{ version }-{ target }.zip"
pkg-fmt = "zip"
```

After the CLI crate is published to crates.io and its release assets are available,
install it by package name:

```bash
cargo binstall {{ project-name }}-cli
```

{% endif -%}
## Post-Release

- Verify the GitHub Release has correct binaries and changelog.
- Announce on relevant channels.
- Update downstream projects that depend on the library crates.
