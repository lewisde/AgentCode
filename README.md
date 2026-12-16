# AgentCode

A lightweight Rust‑based code editor that uses **GPUI** for its UI and a local LLM inference server to provide inline completions, code‑search, and other “agent”‑style features.

> **Project status:**
> - Working prototype; not yet a full‑featured IDE.
> - Built on Linux, macOS and Windows by CI; runtime-tested on Linux.
> - Uses the experimental `gpui-pre` and `gpui-pre-platform` crates.
> - Requires a local OpenAI‑compatible LLM endpoint (Ollama, LM‑Studio, etc.) with plain HTTP – no TLS or OAuth.

---

## Features

| Feature | Details |
|---------|---------|
| **Editor** | Multi‑file, multi‑tab, syntax‑highlighted (Tree‑Sitter). |
| **Preview** | Markdown preview pane, toggled with `⇧ V` (`secondary‑shift‑v`). |
| **Themes** | > 20 built‑in JSON themes (Tokyonight, Solarized, Gruvbox, Catppuccin, etc.). |
| **Color palette** | Color mode, tab color pickers, per‑file tab colors. |
| **Agent logic** | Runs LLM queries locally, offers completions and context‑aware prompts. |
| **LLM client** | Straight HTTP with SSE streaming; supports `fim` and `chat` endpoints. |
| **Settings** | Persisted in `settings.json` and `state.json` under OS‑appropriate directories. |
| **Testing** | End‑to‑end UI tests (`gpui::test`). |
---

## Getting Started

### Prerequisites

```bash
# Rust toolchain
rustup default stable
rustup component add rust-src

# Dependencies (automatic via Cargo)
```

### Build & Run

```bash
# Build in debug mode
cargo run

# Build for release
cargo run --release
```

The application window will show an editor with the default theme. Open a file via `secondary‑o` (`⇧ O`) or drag‑and‑drop.

### LLM Configuration

1. Install a local LLM endpoint (e.g., Ollama on port 11434).
2. Set the endpoint in the settings panel (or edit `settings.json`):

```json
{
  "ai": {
    "enabled": true,
    "base_url": "http://localhost:11434/v1",
    "chat_model": "llama3:8b",
    "completion_model": "llama3:8b"
  }
}
```

3. Restart AgentCode. With AI enabled, completions and agent features use the configured endpoint.

> **Tip:** AI settings live in the settings panel (`secondary-,`), or open the command palette (`secondary-shift-p`) and search for "Settings".

---

## Project Layout

```
AgentCode/
├── Cargo.toml            # Dependencies & build config
├── src/
│   ├── agent.rs          # Main agent logic
│   ├── workspace/         # UI logic (buffers, tabs, preview, actions)
│   ├── llm/               # HTTP LLM client & SSE parser
│   ├── theme/             # Theme loader & palette
│   ├── storage.rs        # Settings + state persistence
│   ├── kit_test/         # Test harness & helper functions
│   └── ...                # Other modules
├── themes/kit/           # 20+ JSON theme files
└── README.md             # This file
```

---

## Usage

* **Keyboard Shortcuts** – `secondary` is Cmd on macOS and Ctrl elsewhere.
  * `secondary N` – New file
  * `secondary O` – Open file
  * `secondary Shift O` – Open folder
  * `secondary S` – Save
  * `secondary Shift S` – Save As
  * `secondary W` – Close tab
  * `secondary Shift T` – Reopen closed tab
  * `Ctrl Tab` / `Ctrl Shift Tab` – Next / previous tab
  * `secondary P` – Quick Open (file find)
  * `secondary Shift P` – Command palette
  * `secondary Shift F` – Find in Files
  * `secondary F` / `secondary H` – Find / Replace
  * `secondary G` – Go to line
  * `secondary Shift V` – Toggle Markdown preview
  * `secondary Shift A` – Toggle Agent panel
  * `secondary Shift M` – Toggle minimap
  * `secondary Shift D` – Duplicate line
  * `secondary /` – Toggle comment
  * `secondary J` – Join lines
  * `secondary B` – Build
  * `Ctrl`/`Cmd` + backtick – Toggle terminal
  * `secondary ,` – Settings
  * `Alt Z` – Toggle word wrap
  * `secondary =` / `secondary -` / `secondary 0` – Zoom in / out / reset

* **Tab Colors & Themes** –
  * Open the settings panel (`⌘,` or `secondary‑,`).
  * Pick a theme from the **Theme** dropdown.
  * Toggle **Color Mode** – switch between theme‑based, language‑based, or manual per‑file colors.

* **LLM Assistance** –
  * Inline completions appear automatically after you finish typing a line (`completion_debounce_ms`).
  * Use the **Agent** panel (`secondary-shift-a`) for chat or instruction requests.
  * The current model is shown in the settings panel.

---

## Extending

* **Themes** – Add a new JSON file in `themes/kit/`.  It must contain:
  ```json
  {
    "name": "MyTheme",
    "description": "A bright theme",
    "colors": {
      "foreground": "#000000",
      "background": "#FFFFFF",
      "comment": "#888888",
      ...
    }
  }
  ```
  The UI will automatically list it in the theme selector.

* **LLM Endpoint** – The client only enforces that the URL begins with `http://` and points to a local address.  If you want an HTTPS endpoint in the future, you can add TLS support by supplying an `openssl` build feature.

* **Plugins** – The workspace architecture is modular; you can drop a new module into `src/workspace/`, export actions, and register keys in `init` to add new features (e.g. a linter, a new preview format, etc.).

---

## Testing

Run the full test suite:

```bash
cargo test
```

UI tests run in a `gpui::TestAppContext` with a simulated window, using helpers such as `open_workspace`, `press`, and `settle` (debounce helper) in `src/workspace/tests.rs` and `src/kit_test/`. Pure unit tests cover storage, document saving, the agent sandbox, and the LLM client.

---

## Contributing

Feel free to fork, propose changes, or open issues.  If you add a theme, include a small screenshot in `themes/kit/` (optional).  If you want to add a new action or file‑type, use the same action pattern (`actions!`) and the same key‑binding style.

---

## License

```
Apache‑2.0
```

© 2026–2026, David E. Lewis – see `LICENSE` for details.