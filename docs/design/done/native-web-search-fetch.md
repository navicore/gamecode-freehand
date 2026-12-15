# Native Web Search & Fetch — Decision Record

## Intent

Provide Pi-equivalent web capability as a built-in `gc` feature, not an optional plugin: keyed Serper search with DDG fallback and readable URL fetch, available in `codemode` and directly through `gc web`.

## Constraints

- `SERPER_API_KEY` is read only when Serper is called; never written to logs, responses, or `auth.json`.
- No Pi credential-store dependency and no new plugin framework.
- Provider errors must name their cause rather than appearing as successful zero-result searches.
- Offline tests use injected HTTP endpoints; no live provider calls in CI.

## Structure

- `gamecode-core/src/web/{mod,search,serper,ddg,fetch,html}.rs`: provider clients, structured results/events, HTML extraction, proxy handling.
- `codemode/bridge.rs`: built-in `web` namespace with `tools.web.search(args)` and `tools.web.fetch(args)`.
- `crates/gamecode/src/web_cmd.rs`: `gc web search` and `gc web fetch`.
- `crates/gamecode-core/tests/web_tests.rs`: keyed Serper success, DDG fallback with event trail, missing-key error, and single bot-challenge proxy retry.

## Checkpoints

- `just ci` passes formatting, Clippy/Cargo lints, license audit, all offline tests, and release build.
- `source auto` uses Serper then DDG on eligible failures; `source google` never hides missing credentials behind DDG.
- Fetch returns readable text, honors `auto|never|always`, and forwards a bot challenge to the reader proxy only once.
