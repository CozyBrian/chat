# Chat's patches to gpui-component 0.5.0

Vendored from crates.io 0.5.0 and used through `[patch.crates-io]` in the app's
`Cargo.toml`. Everything else is upstream as published. Changes are marked
`(chat)` in comments. To upgrade, copy the new release over this folder and
re-apply the following.

Most of it serves the file pane, where the code editor replaces a read-only
viewer and has to keep its features; the last section is for the browser tab.

## `src/input/decorations.rs` (new)

`Decorations`, set by the app on `InputState::decorations`:

- gutter slots left of the line numbers (`left`) and between them and the
  text (`right`), an element per visible line;
- blocks: rows drawn above a line that aren't text, with an element to draw them;
- an element after one line's end (`line_end`);
- line backgrounds and text styles over byte ranges;
- `on_mouse`, a hook that sees presses and moves over the text first.

## `src/input/text_wrapper.rs`

`LineLayout::top_rows`: block rows above the line. They're counted in
`size`, `position_for_index`, `closest_index_for_position` (presses over a
block land on the line's first row), `index_for_position` and `paint`, so
anything that stacks lines by their size accounts for them.

## `src/input/element.rs`

- Heights of lines outside the view, the visible range, and the scroll size
  count block rows.
- `layout_lines` sets `top_rows` from the decorations.
- The line-number area is wider by the gutter slots. Numbers sit after the left
  slot, and the active-line and number backgrounds start below a line's blocks.
- `highlight_lines` merges the app's text styles.
- `layout_decorations` lays out the app's elements in prepaint (so they scroll
  and take clicks in the same frame), and paint draws them clipped to the editor.
- Line backgrounds are painted with the active line's.

## `src/input/search.rs`, `src/input/input.rs`

The editor's find panel is a small bar floating over the editor's top right
corner (drawn after the text in `render_editor`), styled as the chat's find
bar is, rather than a strip across the top that covers the first line.

## `src/input/indent.rs`

Indent guides start below a line's blocks.

## `src/input/state.rs`

- `decorations` field.
- Scrolling to an offset and mouse hit-testing count block rows.
- `on_mouse_down` and `on_mouse_move` (without a button held) call the hook
  first; if it takes the event the editor does nothing with it.
- `selected_bytes`, `select_bytes`, `scroll_to_row` and `point_for_offset`.

## `src/webview.rs`

The browser tab's native view gets its edges rounded inward to whole device
pixels in `prepaint`, so a fractional panel width can't make it cover the
pixel of whatever is beside it.

On macOS the WKWebView is moved into a plain host view of its own (`Host`),
which is what gets placed, shown and hidden. `set_scale` lays the page out
larger than the host and draws it scaled down (the host's bounds are scaled),
for the browser's screen-size presets: the page keeps its true size and
devicePixelRatio, and AppKit maps clicks through the scale. `place` and
`set_native_visible` go through the host too. objc2, objc2-app-kit and
objc2-core-foundation are added (macOS, behind `webview`) for it.

`Host::place` leaves the views alone when they're already where it's asked to
put them. `prepaint` asks on every frame the app draws, and each change of
geometry is main-thread work in AppKit and WebKit that the page's scrolling
and typing wait behind.

## `src/lib.rs`

`actions` is public, so the chat composer (its own text element) can handle
`SelectLeft`, `SelectRight`, `SelectUp` and `SelectDown`, which the input's
key bindings dispatch from there.

## Smooth caret: `src/input/caret_glide.rs` (new), `element.rs`, `state.rs`

`CaretGlide` slides a caret from where it was to where it belongs over 100ms,
when `set_smooth_caret(true)` (the app's "Smooth cursor" setting) is on. It's
exported from `input` so the chat composer glides with the same one.

- `InputState::caret_glide`, reset by `set_value` so new text doesn't glide.
- `prepaint` runs it on the caret's place with the scroll and the input's
  origin taken out, and keeps the offset in `PrepaintState::caret_glide`;
  `paint` adds it to the caret it draws. `last_layout.cursor_bounds` (the IME
  and ghost text use it) stays where the caret belongs.
