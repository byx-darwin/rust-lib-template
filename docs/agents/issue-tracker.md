# GitHub Issues

Use `rgf` for issue operations. Check `git remote get-url origin` and confirm the target repository before publishing, especially in a fork. Generated workspaces use their own issue tracker.

- List open issues with `rgf issue list --state open`.
- Load a selected issue and its discussion with `rgf issue view <number>` and `rgf issue comments <number>`.
- Reuse an existing issue when its scope and acceptance criteria cover the same work. Use `rgf issue create` to publish a new issue after approval.
- For related tickets, include `Part of #<number>` in the description. Record dependencies with `Blocked by: #<number>` when the tracker workflow uses issue text to express them.
- Read the [triage label mapping](triage-labels.md) before triaging issues.

**PRs as a request surface** · no.
