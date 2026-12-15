# `gamecode-edit` and Native Edit Tool — Decision Record

## Intent

Implement Pi-style exact-text edits with a pure, host-independent editing crate, structured preview/result events, and native diff panels instead of inferring edits from shell output.

## Constraints

- No existing diff crate handles Pi's replacement semantics; `similar` is used only for line/word diff computation.
- `gamecode-edit` has no file I/O, agent, terminal, or model dependencies.
- Preview errors must not modify files. Duplicate matches, empty `oldText`, overlaps, and no-change replacements fail explicitly.
- CRLF, BOM, and untouched original bytes are preserved.

## Structure

- `crates/gamecode-edit/src/{types,edits,normalize,diff}.rs`
  - exact/fuzzy replacement, CRLF overlays, display-diff windows, intra-line spans
- `crates/gamecode-core/src/edit.rs`
  - `parse_args`, `preview`, `execute`, atomic writes
- `crates/gamecode-core/src/agent/steps.rs`
  - native `edit` dispatch and `EditPreview` / `EditResult` events
- `crates/gamecode-core/src/codemode/bridge.rs`
  - built-in `tools.edit` returning `{ text, diff }`
- `crates/gamecode/src/tui/edit_render.rs`
  - pending/success/error panel backgrounds, diff context, inverse changed tokens

## Checkpoints

- `just ci` passes with 54 offline tests, license audit, and release build.
- Successful preview returns `DisplayDiff { lines, first_changed_line }`; missing file returns an error panel without writing.
- Single-line replacements show inverse changed tokens; long unchanged regions collapse to `...` with 4 context lines.
