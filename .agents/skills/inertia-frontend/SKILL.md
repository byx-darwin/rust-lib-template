---
name: inertia-frontend
description: Use when working on Inertia page responses, shared props, forms, or assets in a Laravel Rust project that enables Inertia and has a matching frontend.
---

# Inertia frontend

Check that the server manifest enables Laravel's Inertia feature and that the application has its frontend package and entry point. Inspect the actual layout and scripts.

The template's `laravel_views=true` option selects MiniJinja and provides an embedded preview. For MiniJinja changes, use the [application development skill](../writing-laravel-rust-apps/SKILL.md) and the installed `views.md` guide.

## Inertia page work

- Read `inertia.md` from the [resolved Laravel documentation](../writing-laravel-rust-apps/SKILL.md#locate-documentation-for-the-resolved-version) for Rust page rendering, shared props, validation errors, and SSR. Use the [Inertia docs](https://inertiajs.com/docs/) for client APIs.
- Match server page names to existing client modules. Keep shared props small and omit secrets and unrelated model fields. Apply the application's typed input validation and authorization to forms.
- Follow existing client conventions for state, navigation, and forms. Check project configuration before using deferred props, SSR, or a particular asset tool.
- Run the project's existing frontend typecheck and build scripts. Verify the Laravel page response and form behavior with the applicable tests.
