# Mouse Selection & Clipboard Copy — Decision Record

## Intent

Allow selecting transcript text with the mouse, including after scrolling back, and copy the selected range to the system clipboard.

## Structure

- `tui/mouse_select.rs`: normalized drag ranges, Unicode display-column slicing, selected-cell highlighting, OSC 52 generation.
- `tui/scrollback.rs`: `MouseSelection` integrated into visible-line rendering; button+drag+SGR mouse capture enabled (`1000`, `1002`, `1006`).
- `tui/mod.rs`: left-button down/drag/up maps screen coordinates to wrapped transcript rows and copies on release, with `Copied N characters` activity feedback.

## Checkpoints

- Single-line, multiline, backward, and UTF-8 selections preserve content while excluding panel padding.
- Selected cells use Pi-style reverse video while retaining existing text attributes.
- Mouse release emits `\x1b]52;c;<base64>\x07` (tmux `set-clipboard on`).
- `just ci` passes with 57 offline tests and a synthetic mouse-event smoke test.
