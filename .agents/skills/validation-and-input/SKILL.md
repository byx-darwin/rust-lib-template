---
name: validation-and-input
description: Use when adding or changing Laravel request bodies, query filters, form validation, partial updates, or uploaded input in the server template.
---

# Validation and typed request input

Read `validation.md`, `requests.md`, and `errors.md` from the [resolved Laravel documentation](../writing-laravel-rust-apps/SKILL.md#locate-documentation-for-the-resolved-version).

- Use Laravel typed body input (`#[laravel::input]` and `Valid<T>`) and typed query input (`#[laravel::query]` and `Query<T>`) in Laravel handlers. Laravel then produces the appropriate validation response for the route group. The Volo adapter forwards the HTTP body.
- Keep path parameters, query filters, and body data distinct. Put the body-consuming extractor last. Check the installed guide for `ValidRequest<T>` when a handler also needs request metadata.
- Declare who can submit each request input using the applicable `#[validate(...)]` or authorization hook. Enforce resource permissions independently of field validity.
- For PATCH requests, preserve the difference between an omitted field and explicit null. Use `Sometimes<T>` when the contract requires that distinction, and test both cases.
- Reuse framework validation rules for common cases. Keep a custom rule next to its input until another handler needs it.

For an API change, verify the expected field error and the persisted change on success. For a browser form, verify the redirect and session behavior of the actual route group. See the [testing skill](../testing-laravel-rust-apps/SKILL.md).
