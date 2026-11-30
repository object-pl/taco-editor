# Review checklist

Every pull request is read against this list. CI checks the first three; the rest are for
the reviewer.

1. `cargo fmt`, `cargo clippy -D warnings` and the tests pass on Linux and Windows, and the
   Android spike still builds.
2. `cargo deny check` passes: permissive licences only (the list in `deny.toml`). A new
   licence is added only with the name of the dependency that needs it.
3. No code from Zed's GPL crates. Code read in GPUI (Apache-2.0) and copied keeps its licence
   notice and goes into `NOTICE`.
4. Every widget emits an accessibility node, and a test asserts on it. A widget without one
   is not merged.
5. Every action is reachable from the keyboard.
6. A trait has two implementations, or the spec plans the second one. The question in review:
   how many implementations does this trait have?
7. No singletons; dependencies are passed through a context.
8. Observers are channels or versioned change logs, not callbacks.
9. Policy first: code that schedules work goes through the filter chain (project policy,
   labels, pins, work-kind exclusions) before any scoring.
10. A change to the session format, the lease or the signed documents says how older devices
    read it.
