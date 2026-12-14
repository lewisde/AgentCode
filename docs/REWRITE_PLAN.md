# InkStone → agentcode rewrite plan

## Status: port complete (2026-12-13)

The plan below was written when the assumption was that dropping `gpui-kit`
also meant dropping its widget layer. That turned out to be wrong, and the
project changed shape as a result.

**Decision: depend on the crates the Kit wraps, not on the Kit.**

```toml
gpui            = { package = "gpui-pre", version = "=0.3.10" }
gpui_platform   = { package = "gpui-pre-platform", version = "=0.3.10", features = [...] }
gpui-base       = "0.8.1"
gpui-component  = { version = "0.8.1", features = [ /* 22 tree-sitter grammars */ ] }
gpui-kit-assets = "0.8.1"
```

`gpui-kit` is a facade, not a layer: it is `pub use ::gpui::*;` plus three
bootstrap helpers (`application`, `init`, `open_window`) and a test
observation harness. Nothing in InkStone's architecture depended on it.
Removing it costs:

- `src/kit.rs` (31 lines) with those three helpers on `gpui_platform`,
  `gpui_component` and `gpui_base::Root`;
- `src/kit_test/` (921 lines, `#[cfg(test)]` only) vendoring
  `TestWindowExt` and friends from the Kit;
- import renames (`gpui_kit::component::*` → `gpui_component::*`, and so on)
  across 53 files.

One trap: `gpui-pre-macros` looks for *any* crate named `gpui-kit` in the
manifest — including a dev-dependency — and rewrites `gpui::` paths in every
macro expansion to `gpui_kit::`. So the Kit cannot stay behind "just for
tests"; the test harness has to be vendored. That is the only reason
`src/kit_test` exists.

Verified at `2e38192`: `cargo fmt --check`, `cargo clippy --all-targets --
-D warnings`, `cargo build`, `cargo test` (256 lib + 5 bin). `gpui-kit`
appears nowhere in `Cargo.lock`.

Sections §4 (API migration map), §5.10 (ropey), §6 (phases) and §7 (checklist)
are kept for history; the port superseded them.

## 1. Purpose and constraints

`agentcode` is a rewrite of InkStone (a fast, minimal text editor) without the
`gpui-kit` crate. It depends on `gpui-pre` (GPUI), `gpui-base` and
`gpui-component` by name, and keeps `tree-sitter` highlighting through
`gpui-component`'s grammar features.

Constraints (as revised):

- No `gpui-kit` in the dependency graph, no `gpui_kit::` paths, and no
  reliance on its bootstrap or test helpers. The widgets, editor and theme
  system come from `gpui-base`/`gpui-component` directly.
- The feature set of InkStone must be preserved (see the inventory below).
- The pure-logic modules (document, line ops, diff, color values, links, language
  detection, file index/search, session, storage, agent tools) should be carried
  over with their tests, since agentcode's value is in those hot paths.
- agentcode starts with gpui + tree-sitter; other InkStone dependencies
  (serde, serde_json, reqwest, tokio, notify, futures, lsp-types, url,
  anyhow, raw-window-handle) are re-added as needed.

## 2. Feature inventory

| # | Feature | InkStone modules | Notes |
|---|---|---|---|
| 1 | Tabs: open/close/reorder/drag, reopen closed, dirty dot | `workspace/buffer.rs`, `workspace/mod.rs`, `workspace/tab_strip.rs`, `workspace/tab_menu.rs` | Buffers are `Buffer` structs in a `Vec`; drag reorder; `Ctrl+Shift+T` reopens closed (newest first, capped at 20) |
| 2 | Color-coded tabs (theme cycle, by language, off, custom color) | `tab_color.rs`, `workspace/tab_strip.rs`, `workspace/tab_menu.rs`, `storage.rs` | `TabColorMode`: Theme / Language / Off; custom color per path persisted in state |
| 3 | Open/save files, native dialogs, Save As, untitled numbering | `workspace/files.rs`, `workspace/mod.rs`, `document.rs` | Binary/non-UTF-8 refused; trim trailing whitespace on save (except Markdown); final newline added; CRLF preserved on save |
| 4 | Open Recent | `storage.rs`, `workspace/chrome.rs`, `workspace/mod.rs` | recent files persisted, limit 10 |
| 5 | File sidebar (browse, hidden toggle, watch, drag width, breadcrumb, context menu) | `sidebar/*`, `workspace/folders.rs`, `workspace/mod.rs` | Hidden files skipped unless enabled; `.git` always skipped; sidebar width persisted |
| 6 | Build (`Ctrl+B`) | `workspace/mod.rs` | cargo build / npm run build --if-present / make / rustc (standalone .rs) / python3; output panel with stdin; cwd from sidebar root or active file parent |
| 7 | Syntax highlighting (23 languages) | `language.rs`, gpui-kit tree-sitter grammars | Language detection by special file names and extensions; comment styles per language |
| 8 | Line numbers, folding, undo/redo, multiple cursors | gpui-kit EditorState (line_number, folding), input events | Alt+Click multiple cursors; Alt+Shift+Up/Down extend selection |
| 9 | Line shortcuts: duplicate, move up/down, toggle comment, join, sort, case change | `editing.rs`, `line_ops.rs`, `language.rs` | Each edit is one undo step; comment style from `Language::comment()`; block comments wrap each line for HTML/CSS/Markdown |
| 10 | Links: Ctrl+click URL/path; relative resolution; `~` expansion | `links.rs`, `workspace/links.rs` | Boundary chars; relative paths resolved against current file dir then sidebar folder |
| 11 | Go to Line (`Ctrl+G`) | `go_to_line.rs` | Accepts `42` or `42:10` |
| 12 | Quick Open (`Ctrl+P`) | `quick_open.rs`, `file_index.rs` | Fuzzy rank; falls back to recent files when no folder |
| 13 | Find in Files (`Ctrl+Shift+F`) | `find_in_files.rs`, `file_search.rs`, `file_index.rs` | Plain-text search over the file list; skip binary/large files |
| 14 | Reopen closed tab | `workspace/mod.rs` | `Ctrl+Shift+T` |
| 15 | Zoom (Ctrl+=, Ctrl+-, Ctrl+0, Ctrl+wheel) | `editing.rs` | Zoom not persisted; clamped to theme font size bounds |
| 16 | Find and replace bar (`Ctrl+F`, `Ctrl+H`) | `find_bar.rs` | Match counter, match-case toggle, replace next/all; seeded from selection |
| 17 | Session restore | `session.rs`, `workspace/session.rs`, `storage.rs` | Tabs + unsaved text + folder + sidebar open; only when launched without args and setting on |
| 18 | Disk change detection | `disk_watch.rs`, `workspace/disk_watch.rs`, `workspace/mod.rs` | Reload clean tabs; unsaved edits prompt (reload/keep); deleted file stays open as unsaved; Compare with Disk |
| 19 | Unsaved dot; close/save dialogs | `document.rs`, `workspace/unsaved.rs`, `workspace/tab_strip.rs` | Dirty dot on tab; close asks Save/Don't Save/Cancel; window close asks per unsaved tab |
| 20 | Word wrap (`Alt+Z`), show whitespace, word count (prose tabs) | `text_format`? no: `workspace/mod.rs`, `editing.rs` | Word count debounced 200 ms; status bar shows cursor, selection count, word count for markdown/text |
| 21 | Indent detection (tabs/spaces/width) and line ending | `text_format.rs`, `document.rs`, `workspace/format_menus.rs`, `buffer.rs` | Indent guessed from first 2000 lines; status bar buttons to change; CRLF detected by majority, kept on save |
| 22 | Single instance (socket/pipe IPC, activation token) | `single_instance.rs`, `activation.rs` | NUL-separated message; unix socket in XDG_RUNTIME_DIR or temp; Windows named pipe; Wayland token activation |
| 23 | Themes (39 built-in + custom folder, hot reload) | `theme/*`, `storage.rs`, `themes/*.json` | Custom overrides bundled with same name; theme hot reload watcher |
| 24 | Minimap (`Ctrl+Shift+M`) | `minimap.rs`, `workspace/minimap.rs`, `buffer.rs` | Syntax colors; click/drag to scroll |
| 25 | Markdown preview (`Ctrl+Shift+V`) | `preview.rs`, `workspace/preview.rs`, `buffer.rs` | Split view, debounced sync (200 ms) |
| 26 | Color swatches (hex/rgb()/hsl()) | `color_values.rs`, `workspace/color_swatches.rs` | Scan on text change (async); click swatch or Edit Color to pick; rewrite in same format |
| 27 | Word completion (ghost text, Tab accepts) | `word_complete.rs`, `workspace/completions.rs`, `buffer.rs` | From same file or other open tabs; AI-gated; debounce setting |
| 28 | Local AI: settings, model list, chat (SSE), inline completions, agent panel, agent tools, proposals | `llm/*`, `agent.rs`, `workspace/agent_panel.rs`, `workspace/ai_actions.rs`, `workspace/completions.rs` | Ollama default endpoint; loopback only; chat + completion models; agent tools: list_files, read_file, search_files, find_relevant_files, run_command (approval-gated), propose_edit, create_file, delete_file; prompted tool mode |
| 29 | Command palette (`Ctrl+Shift+P`) | `palette.rs` | Fuzzy command search, groups, shortcut hints, toggles |
| 30 | Settings panel (`Ctrl+,`) | `settings_panel.rs`, `prefs.rs`, `storage.rs` | Theme, fonts, sizes, tab width, word wrap, minimap, color swatches, word complete, trim whitespace, session restore, tab color mode, hidden files, AI |
| 31 | Menus (title bar menus, tab context menu, format menus) | `workspace/chrome.rs`, `main.rs`, `tab_menu.rs`, `format_menus.rs` | File/Edit/Selection/Find/View/Goto/Preferences |

## 3. Architecture map

InkStone is a library (`inkstone::…`) plus a thin binary shell
(`src/main.rs`). The library is organized as top-level feature modules plus
`workspace/` (window chrome and per-feature UI wiring) and `sidebar/`.

Proposed agentcode layout mirrors the InkStone module structure so the
reimplementation is a 1:1 module transplant plus a UI layer built on gpui.

| InkStone path | Responsibility | agentcode target |
|---|---|---|
| `src/lib.rs` | module registry, `kb()` keybinding helper | `src/lib.rs` (module registry; gpui `KeyBinding::load`) |
| `src/main.rs` | CLI parse, single-instance claim, window creation, menus | `src/main.rs` (mostly unchanged; gpui window API) |
| `src/activation.rs` | Wayland activation token plumbing | `src/activation.rs` (same, gpui window handles) |
| `src/single_instance.rs` | IPC socket/pipe, request encode/decode | `src/single_instance.rs` (same, platform APIs) |
| `src/storage.rs` | settings/state persistence, platform dirs | `src/storage.rs` (same; serde) |
| `src/session.rs` | session snapshot types | `src/session.rs` (same; serde) |
| `src/document.rs` | Document model, load/save, indent interplay | `src/document.rs` (same; no gpui types) |
| `src/text_format.rs` | line endings, indent guessing, normalization | `src/text_format.rs` (same) |
| `src/language.rs` | language detection, comment styles | `src/language.rs` (same) |
| `src/line_ops.rs` | pure text edits (duplicate, move, sort, join, case, comment, tidy) | `src/line_ops.rs` (same; no gpui types) |
| `src/diff.rs` | unified diff, line stats, changed ranges | `src/diff.rs` (same) |
| `src/color_values.rs` | color value scanning/formatting | `src/color_values.rs` (same) |
| `src/links.rs` | link detection at a byte offset | `src/links.rs` (same) |
| `src/word_complete.rs` | word suggestion helpers | `src/word_complete.rs` (same) |
| `src/minimap.rs` | minimap model (lines, viewports) | `src/minimap.rs` (same; rendering moves to workspace/minimap.rs) |
| `src/tab_color.rs` | tab colors, theme cycle | `src/tab_color.rs` (same) |
| `src/file_index.rs` | file listing + fuzzy rank (Quick Open) | `src/file_index.rs` (same) |
| `src/file_search.rs` | plain-text search across files (Find in Files) | `src/file_search.rs` (same) |
| `src/file_tree.rs` | folder tree model | `src/file_tree.rs` (same) |
| `src/agent.rs` | agent tool definitions, tool execution, proposals | `src/agent.rs` (same) |
| `src/llm/mod.rs`, `src/llm/stream.rs`, `src/llm/types.rs` | LLM client, SSE stream, wire types | `src/llm/*` (same; reqwest) |
| `src/theme/mod.rs`, `src/theme/fonts.rs`, `src/theme/watcher.rs` | theme catalog, font lists, hot reload | `src/theme/*` (same; gpui theme instead of gpui-kit Theme) |
| `src/workspace/mod.rs` | Workspace entity, layout, actions, cross-feature wiring | `src/workspace/mod.rs` (same; gpui entities) |
| `src/workspace/buffer.rs` | Buffer: editor state binding, indent/word-count/color caches | `src/workspace/buffer.rs` (same; gpui EditorState replacement) |
| `src/workspace/editing.rs` | line editing commands, zoom, wheel zoom | `src/workspace/editing.rs` (same) |
| `src/workspace/chrome.rs` | title bar, menus, status bar | `src/workspace/chrome.rs` (same; gpui elements) |
| `src/workspace/tab_strip.rs`, `tab_menu.rs` | tab strip, per-tab context menu | `src/workspace/tab_strip.rs`, `tab_menu.rs` (same)| 
| `src/workspace/find_bar.rs` | find/replace bar | `src/workspace/find_bar.rs` (same) |
| `src/workspace/quick_open.rs` | Quick Open dialog | `src/workspace/quick_open.rs` (same) |
| `src/workspace/palette.rs` | command palette | `src/workspace/palette.rs` (same) |
| `src/workspace/find_in_files.rs`, `go_to_line.rs` | Find in Files, Go to Line dialogs | same |
| `src/workspace/compare.rs`, `preview.rs`, `unsaved.rs` | compare diff tab, markdown preview, save dialogs | same |
| `src/workspace/disk_watch.rs`, `disk_watch` top-level? (file watching) | `src/workspace/disk_watch.rs` | same |
| `src/workspace/color_swatches.rs`, `src/workspace/links.rs`, `src/workspace/word_complete.rs`, `src/workspace/minimap.rs`, `src/workspace/files.rs`, `src/workspace/folders.rs`, `src/workspace/format_menus.rs`, `src/workspace/prefs.rs`, `src/workspace/settings_panel.rs`, `src/workspace/ai_actions.rs`, `src/workspace/completions.rs`, `src/workspace/session.rs` | feature wiring | same |
| `src/sidebar/mod.rs`, `view.rs`, `git.rs`, `breadcrumb.rs`, `watcher.rs` | sidebar UI | `src/sidebar/*` (same) |

## 4. Dependency and API migration map (superseded)

InkStone dependencies and their disposition:

| InkStone dep | Used for | agentcode action |
|---|---|---|
| gpui-kit 0.8.1 (+ gpui-component/gpui-base) | all UI widgets, actions, keymaps, theme, dialogs, status bar, trees, color picker | remove; re-express on gpui 0.3 primitives |
| ropey 2.0.0-beta.1 | text buffer type (`Rope`) used by editor text access in ~7 modules | add as a direct dependency with the exact pin `=2.0.0-beta.1`; the gpui-base `RopeExt` trait methods must be ported into agentcode (see §5.10) |
| tree-sitter-* (23 grammars, via gpui-kit features) | syntax highlighting | add as direct deps (tree-sitter runtime 0.27 + matching grammar crates) |
| notify | file watching (disk watch, sidebar, theme) | keep |
| reqwest | LLM HTTP (chat, models, completions) | keep |
| tokio | reqwest runtime | keep (dedicated runtime, see `llm::runtime`) |
| serde / serde_json | settings, session, themes, tool args | keep |
| futures | channels (single instance, build output) | keep |
| lsp-types | CodeAction/CodeActionKind (ai_actions), CompletionItem/TextEdit/Range/Uri/LocationLink (completions, links) | keep |
| url | endpoint parse | keep |
| anyhow | ai_actions result | keep |
| raw-window-handle | activation token (Wayland) | keep |

API map (gpui-kit → gpui), to be verified against the gpui 0.3 source:

| InkStone (gpui-kit) | gpui 0.3 equivalent / note |
|---|---|
| `gpui_kit::App`, `Window`, `Context`, `Entity`, `Subscription`, `FocusHandle` | same names exist in `gpui` (App, Window, Context, Entity, Subscription, FocusHandle) |
| `actions!(name, [A, B])` + action structs | `actions!` macro also exists in gpui's `gpui_macros`; Action trait in `gpui` |
| `cx.bind_keys([...])` | `App::bind_keys` (`gpui::App::bind_keys`) |
| `crate::kb("ctrl-p", Action, Some("Workspace"), cx)` | `KeyBinding::load("ctrl-p", Box::new(Action), context, true, None, cx)`; gpui resolves `secondary-` via `use_key_equivalents = true` |
| `KeyBindingContextPredicate::parse("Input && mode==editor")` | `gpui::KeyBindingContextPredicate` (same syntax) |
| `div()`, `h_flex()`, `v_flex()`, `ResizablePanel`, `resizable_panel()`, `h_resizable()` | only `div`, `canvas`, `fill`, `notification`, `border` exist in gpui; h_flex/v_flex and resizable panels must be re-implemented on gpui's layout (taffy) or hand-rolled with `canvas` + hitboxes |
| `Editor`, `Input`, `InputState`, `TextView`, `TextViewState`, `EditorState` | do not exist in gpui; agentcode must host its own editor/input/text-view model (InkStone's buffer/editor state layer becomes the base) |
| `Button`, `PopupMenu`, `DropdownMenu`, `Menu`, `PopupMenuItem` | re-express with gpui elements; InkStone has many hand-written menu builders in `chrome.rs`, `tab_menu.rs`, `format_menus.rs` that can be ported as custom render code |
| `ColorPickerState`, `ColorSelect` | re-implement (color_values.rs logic ports) |
| `Command`/`CommandState`, `IndexPath`, `Kbd` | re-implement palette/quick-open list rendering on gpui elements |
| `StatusBar`, `TitleBar` | re-implement (chrome.rs has full control of layout) |
| `Notification` | `gpui::notification` exists; verify API |
| `Theme`/`ThemeConfig`/`ThemeSet` (gpui-kit) | gpui has appearance/theme APIs; verify names in gpui 0.3 (`gpui::theme`?) |
| `Rope`/`RopeExt` | no gpui equivalent found in gpui 0.3; port the gpui-base `RopeExt` trait methods into agentcode (see §5.10) |
| `WindowExt::open_dialog`, `prompt_for_paths`, `has_active_dialog`, `insert_hitbox`, `on_mouse_event`, `with_content_mask` | verify against gpui `Window`; several were found (`insert_hitbox`, `on_mouse_event`, `with_content_mask`, `prompt_for_paths` exist) |
| `HitboxBehavior`, `DispatchPhase`, `ContentMask` | verify in gpui |

## 5. Behavior invariants to preserve

These are the non-obvious rules from the InkStone source that a rewrite must
replicate (the tests in each module pin them).

### 5.1 Text model

- The editor holds text with `\n` only; CRLF is converted on load
  (`text_format::normalize`) and converted back on save using the document's
  detected `LineEnding`.
- `LineEnding::detect`: CRLF when `crlf > 0 && crlf >= lf` (lf = `\n` count minus crlf).
- `Document::read_text` refuses files containing a NUL byte and non-UTF-8
  content, so saving can't corrupt them.
- Save writes through a temp file renamed over the target (or in place when
  the file has other hard links, is read-only, or the swap would change
  owner/group). Symlinks are preserved by canonicalizing the path first.

### 5.2 Indent detection (`Indent::detect_with`)

- Sample at most the first 2000 lines; skip blank lines.
- Lines starting with `\t` count as tab lines; other leading-space counts as space
  lines.
- If there are no tab and no space lines, return `None` (caller keeps the
  default width).
- If tab lines outnumber space lines, indent is tabs with the default width.
- Otherwise derive the width from the histogram of space-step deltas
  (`steps[delta] += 1` for `delta = spaces - previous` when `0 < delta < 9`),
  preferring the largest width in 2..=8 with any counts; a one-space step only
  counts when no wider step does; fallback is the default width.
- Widths are clamped to 1..=8 (`MIN_INDENT_WIDTH`/`MAX_INDENT_WIDTH`).

### 5.3 Diff (`diff.rs`)

- Unified diff with 3 lines of context; changes whose context would touch are
  grouped into one hunk (gap rule: a change joins the previous group when it
  starts within `2 * CONTEXT + 1` of the group's end).
- `unified` returns `None` when texts are equal; a final-newline-only change
  gets a special `@@ Only the final newline differs @@` hunk.
- `changed_ranges` returns byte ranges in `new` for added/replaced lines,
  merging adjacent changed lines, and caps the result at 200 ranges.

### 5.4 Line ops (`line_ops.rs`)

- Each op returns one `LineEdit { range, text, selection }` so the editor can
  apply it as a single undo step.
- `duplicate` duplicates the selected line block; `move_up`/`move_down` swap a
  block with its neighbor; `sort_lines` sorts selected lines (whole document
  when nothing is selected) case-insensitively, ties keep order; `join_lines`
  joins with single spaces (no space next to an empty line); `change_case`
  acts on the word under the cursor when nothing is selected; `toggle_comment`
  uses the language's comment style, wrapping each line for block comments
  (HTML, CSS, Markdown).

### 5.5 Find/Quick Open ranking (`file_index.rs`)

- `score`: every query character must appear in order (case-folded);
  points: +1 per char, +6 if it continues the previous match, +4 if it starts
  a path segment (or is at index 0), +3 if the byte offset is at/after the
  file name start; total is scaled by 1000 and shortened by the candidate
  length, so shorter paths win ties.

### 5.6 Agent tool limits (`agent.rs`)

- `MAX_READ_BYTES = 64 * 1024`, `MAX_READ_LINES = 400`,
  `MAX_LIST_ENTRIES = 400`, `MAX_SEARCH_HITS = 40`,
  `MAX_TOOL_OUTPUT_CHARS = 12_000`, `COMMAND_TIMEOUT = 30 s`,
  `MAX_COMMAND_CHARS = 2_000`, `MAX_RETRIEVAL_SCAN_FILES = 4_000`,
  `MAX_RETRIEVAL_SCAN_BYTES = 256 * 1024`.

### 5.7 Single instance protocol (`single_instance.rs`)

- Message: token bytes, then `0x00`, then each path's bytes, each followed by
  `0x00`. Paths are OS-native bytes (unix: `OsStrExt::as_bytes`).
- Unix socket path: `$XDG_RUNTIME_DIR/agentcode.sock`, else
  `$TMPDIR/agentcode-{user}.sock`. Windows: `\\.\pipe\agentcode-{user}`.
- Settings live under the `agentcode` directory, so agentcode can run beside
  InkStone without sharing a config or a single-instance socket.

### 5.8 Timing constants

- Word count debounce: 200 ms (`WORD_COUNT_DELAY`).
- Markdown preview sync debounce: 200 ms (`PREVIEW_SYNC_DELAY`).
- Find bar search after tab switch: 50 ms (`TAB_SEARCH_DELAY`).
- Disk watch settle: 150 ms (`SETTLE`).

### 5.9 Settings defaults (`storage.rs`)

- `tab_color_mode: Theme`, `show_hidden_files: false`, `word_wrap: false`,
  `indent_width: 4`, `restore_session: true`, `show_minimap: true`,
  `color_swatches: false`, `trim_whitespace_on_save: false`,
  `word_complete: true`, `menu_style: Text`, `theme: None`.
- AI defaults: `enabled: false`, `base_url: http://localhost:11434/v1`,
  timeouts 3000 ms / 60000 ms, `inline_completions: true`,
  `completion_debounce_ms: 300`, `completion_timeout_ms: 1500`,
  `completion_max_tokens: 128`, mode `Auto`.
- Editor font size bounds: 6..=48 px; editor zoom (transient) is clamped to
  those bounds and is not persisted.


### 5.10 Text buffer choice (ropey) (superseded)

Verified empirically against the crates.io sources:

- ropey **1.6.1** does not provide the methods InkStone calls on a `Rope`
  (`len`, `is_char_boundary`, `len_chars`, `slice`, and all of
  `lines_len`, `line_start_offset`, `line_end_offset`, `slice_line`,
  `slice_lines`). It is not a drop-in replacement.
- ropey **2.0.0-beta.1** provides the inherent ones (`len`, `len_chars`,
  `is_char_boundary`, `slice`, ...) but the line/offset helpers
  (`lines_len`, `line_start_offset`, `line_end_offset`, `slice_line`,
  `slice_lines`, `iter_lines`, `line_len`, `char_at`, `word_range`,
  `word_at`, `clip_offset`, `char_index_to_offset`, `offset_to_char_index`,
  `offset_to_point`, `point_to_offset`, `position_to_offset`,
  `offset_to_position`, `replace`) live in the **gpui-base `RopeExt`
  trait**, which is dropped with gpui-kit.

Decision: keep ropey **2.0.0-beta.1** as a direct dependency of agentcode
(exact pin `=2.0.0-beta.1`) and port the `RopeExt` trait methods into
agentcode (a small `src/text_ext.rs` defining `pub trait RopeExt` with
those methods, `impl RopeExt for ropey::Rope`), replacing the
`use gpui_kit::component::input::RopeExt as _;` imports. InkStone uses only a
subset (`slice`, `len`, `len_chars`, `is_char_boundary`, `lines_len`,
  `line_start_offset`, `line_end_offset`, `slice_line`, `slice_lines`, `replace`).

Alternative: drop ropey entirely and store editor text as `String`,
rewriting the ~7 call sites (chrome selection summary, color swatches viewport
math, go-to-line, links, minimap, session, word_complete) over byte offsets.
That is the cleaner long-term option but touches more code.

## 8. Update log

- 2026-12-13: Pivot. `gpui-kit` is a facade over `gpui-pre`/`gpui-base`/
  `gpui-component`, not an architectural layer. The whole InkStone tree was
  ported to those crates directly and verified green (261 tests), so the
  editor, widgets and theme system are reused rather than rewritten. Rope
  now comes from `gpui_component::input::{Rope, RopeExt}`; the ropey decision
  in §5.10 no longer applies.

- 2026-12-13: Verified ropey empirically. ropey 1.6.1 does not provide
  `len`, `is_char_boundary`, `len_chars`, `slice`, `lines_len`,
  `line_start_offset`, `line_end_offset`, `slice_line`, `slice_lines`;
  ropey 2.0.0-beta.1 provides the inherent ones but the line/offset
  helpers live in the gpui-base `RopeExt` trait. Decision: keep
  ropey `=2.0.0-beta.1` as a direct dependency of agentcode (with features
  `metric_chars`, `metric_lines_lf`, `metric_utf16`) and port the
  `RopeExt` trait methods into agentcode (see §5.10). `agentcode/Cargo.toml`
  updated accordingly and the lockfile refreshed.

## 6. Phased plan (superseded)

Phase 0 — crate skeleton and gpui foundation

- Update `agentcode/Cargo.toml`: keep `gpui = "0.3"` and `tree-sitter = "0.27"`, add the
  InkStone dependencies that are still needed (serde, serde_json, reqwest,
  tokio, notify, futures, lsp-types, url, anyhow, raw-window-handle) and the
  tree-sitter grammar crates for the 23 InkStone languages.
- `src/lib.rs`: port the module registry; replace `kb()` with a gpui
  `KeyBinding::load`-based helper that passes `use_key_equivalents = true`
  (so `secondary-` chords resolve per host OS), and port the InkStone
  platform chords (`cmd-home`, `cmd-end`, `cmd-shift-home`, `cmd-shift-end`).
- Port `src/main.rs` bootstrap: arg parsing, single-instance `claim`, activation
  token, window creation, menus. Verify gpui `Window` API names against the
  gpui 0.3 source.
- Port `src/theme` baseline (ThemeCatalog, bundled themes, custom folder) onto
  the gpui theme API (verify `gpui::theme` equivalents).

Phase 1 — core editor (pure logic first, no gpui)

- Transplant `document.rs`, `text_format.rs`, `language.rs`, `line_ops.rs`,
  `diff.rs`, `color_values.rs`, `links.rs`, `word_complete.rs`, `tab_color.rs`,
  `file_index.rs`, `file_search.rs`, `file_tree.rs`, `session.rs`, `storage.rs`,
  `agent.rs`, `llm/*` with their unit tests. These have no gpui-kit types
  except `Rope`-adjacent usage in a few call sites (links, completions,
  go_to_line, chrome, color_swatches, word_complete) which will need the
  ropey `Rope` plus the ported `RopeExt` trait (see §5.10).
- Build the editor host: a `Buffer`/`EditorState` replacement on top of gpui
  (text, cursor, selection, undo stack, decorations, search index). Port
  `workspace/buffer.rs` behavior: indent detection on load, tab size, word
  count debounce, color scan, render-key observer, agent change highlight.

Phase 2 — chrome (tabs, title bar, menus, status bar)

- Port tab strip, tab context menu, title bar (icon and text menu styles),
  status bar, unsaved dialogs, open recent, folder open, layout resizers
  (re-implement `h_resizable`/`resizable_panel` behavior on gpui layout).
- Port editing commands and zoom (editing.rs) and the line-editing action
  wiring.

Phase 3 — navigation and find

- Quick Open, Find in Files, Go to Line, Find/Replace bar, command palette,
  Compare with Disk, Markdown preview, minimap, color swatches, link handling,
  word completion wiring, disk watch, unsaved/reload behavior.

Phase 4 — agent and AI

- LLM client (models, chat, SSE stream, completions), AiSettings, agent tools
  (list_files, read_file, search_files, find_relevant_files, run_command,
  propose_edit, create_file, delete_file), proposal staging/apply, agent panel
  chat UI, AI ghost text, AI code actions/diagnostics, prompted tool mode.

Phase 5 — persistence and platform

- Settings/state/session storage, theme hot reload, single instance, activation.

Phase 6 — verification

- Port the InkStone UI test suites (they drive windows, dialogs, keystrokes)
  to gpui's test support. Port benches (color scans, session serialization,
  indent detection).
- Run clippy and `cargo fmt`.

## 7. Module transplant checklist

Status legend: [ ] not started, [x] ported.

| Module | Status |
|---|---|
| src/lib.rs, main.rs, activation.rs, single_instance.rs | [x] |
| src/storage.rs, session.rs | [x] |
| src/document.rs, text_format.rs, language.rs | [x] |
| src/line_ops.rs, diff.rs, color_values.rs, links.rs, word_complete.rs | [x] |
| src/tab_color.rs, file_index.rs, file_search.rs, file_tree.rs | [x] |
| src/minimap.rs | [x] |
| src/agent.rs, llm/* | [x] |
| src/theme/* | [x] |
| src/workspace/mod.rs, buffer.rs, editing.rs | [x] |
| src/workspace/chrome.rs, tab_strip.rs, tab_menu.rs | [x] |
| src/workspace/find_bar.rs, quick_open.rs, palette.rs, find_in_files.rs, go_to_line.rs | [x] |
| src/workspace/compare.rs, preview.rs, unsaved.rs, disk_watch.rs | [x] |
| src/workspace/color_swatches.rs, links.rs, word_complete.rs, minimap.rs, files.rs, folders.rs, format_menus.rs, prefs.rs, settings_panel.rs, ai_actions.rs, completions.rs, session.rs | [x] |
| src/sidebar/* | [x] |
