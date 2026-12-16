//! The integrated terminal panel and its PTY session.

use std::cell::Cell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Input;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, Theme, WindowExt as _,
    h_flex, v_flex,
};

use super::{ToggleTerminal, Workspace};
use crate::terminal::{self, Color, Style, Terminal};

/// Panel height in logical pixels.
const TERMINAL_HEIGHT: f32 = 260.;

enum TerminalEvent {
    Data(Vec<u8>),
    Exit(Option<i32>),
}

struct Session {
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Box<dyn std::io::Write + Send>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}

/// Everything the terminal panel owns. The PTY is only started when the panel
/// is first shown, so opening AgentCode never spawns a shell.
pub(super) struct TerminalState {
    terminal: Terminal,
    session: Option<Session>,
    next_id: u64,
    active_id: u64,
    running: bool,
    started: bool,
    exit_code: Option<i32>,
    shell: String,
    cwd: PathBuf,
    /// Set by the body's prepaint listener and read on the next frame.
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    applied_size: Option<(usize, usize)>,
}

impl TerminalState {
    pub(super) fn new() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            terminal: Terminal::new(80, 24),
            session: None,
            next_id: 0,
            active_id: 0,
            running: false,
            started: false,
            exit_code: None,
            shell: String::new(),
            cwd,
            bounds: Rc::default(),
            applied_size: None,
        }
    }
}

impl Workspace {
    pub(super) fn toggle_terminal(
        &mut self,
        _: &ToggleTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_open = !self.terminal_open;
        if self.terminal_open && !self.terminal.started {
            let cwd = self.terminal_cwd(cx);
            self.start_terminal(cwd, window, cx);
        }
        cx.notify();
    }

    /// Build sends its detected command here. The panel opens, the shell
    /// starts when needed, and the command is written as if typed.
    pub(super) fn run_in_terminal(
        &mut self,
        cwd: PathBuf,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.terminal_open = true;
        if !self.terminal.running {
            self.start_terminal(cwd, window, cx);
        } else if self.terminal.cwd != cwd {
            let mut cd = cd_command(&cwd).into_bytes();
            cd.push(b'\r');
            self.write_terminal(&cd);
            self.terminal.cwd = cwd;
        }
        let mut line = command.into_bytes();
        line.push(b'\r');
        self.write_terminal(&line);
        self.terminal.terminal.scroll_to_bottom();
        self.terminal_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    pub(super) fn start_terminal(
        &mut self,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui_component::notification::Notification;
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};

        if let Some(mut session) = self.terminal.session.take() {
            let _ = session.killer.kill();
        }
        self.terminal.running = false;
        self.terminal.next_id = self.terminal.next_id.wrapping_add(1);
        let id = self.terminal.next_id;

        let (shell, args) = default_shell();
        let mut command = CommandBuilder::new(&shell);
        for arg in &args {
            command.arg(arg);
        }
        command.cwd(&cwd);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "AgentCode");

        let (cols, rows) = self.terminal.applied_size.unwrap_or((80, 24));
        let size = PtySize {
            rows: rows.min(u16::MAX as usize) as u16,
            cols: cols.min(u16::MAX as usize) as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = match native_pty_system().openpty(size) {
            Ok(pair) => pair,
            Err(err) => {
                window.push_notification(
                    Notification::error(format!("Terminal: couldn't open a PTY: {err}")),
                    cx,
                );
                return;
            }
        };
        let mut child = match pair.slave.spawn_command(command) {
            Ok(child) => child,
            Err(err) => {
                window.push_notification(
                    Notification::error(format!("Terminal: couldn't start {shell}: {err}")),
                    cx,
                );
                return;
            }
        };
        let reader = match pair.master.try_clone_reader() {
            Ok(reader) => reader,
            Err(err) => {
                // Don't leave the shell running without a reader or writer.
                let _ = child.kill();
                window.push_notification(
                    Notification::error(format!("Terminal: couldn't read from the PTY: {err}")),
                    cx,
                );
                return;
            }
        };
        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(err) => {
                let _ = child.kill();
                window.push_notification(
                    Notification::error(format!("Terminal: couldn't write to the PTY: {err}")),
                    cx,
                );
                return;
            }
        };

        // Dropping the slave lets the master see EOF when the shell exits.
        drop(pair.slave);
        let killer = child.clone_killer();
        self.terminal.session = Some(Session {
            master: pair.master,
            writer,
            killer,
        });
        self.terminal.active_id = id;
        self.terminal.started = true;
        self.terminal.running = true;
        self.terminal.exit_code = None;
        self.terminal.shell = shell;
        self.terminal.cwd = cwd;
        self.terminal.terminal = Terminal::new(cols, rows);
        self.terminal.terminal.clear();
        self.terminal_input
            .update(cx, |input, cx| input.set_value("", window, cx));

        // Bounded, so a command that writes faster than the UI can render
        // backpressures through the PTY instead of growing a queue until the
        // process runs out of memory.
        let (tx, rx) = futures::channel::mpsc::channel::<TerminalEvent>(256);
        let mut data_tx = tx.clone();
        let mut reader = reader;
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            'read: loop {
                match std::io::Read::read(&mut reader, &mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let mut event = TerminalEvent::Data(buffer[..count].to_vec());
                        loop {
                            match data_tx.try_send(event) {
                                Ok(()) => break,
                                Err(err) if err.is_full() => {
                                    std::thread::sleep(std::time::Duration::from_millis(5));
                                    event = err.into_inner();
                                }
                                Err(_) => break 'read,
                            }
                        }
                    }
                }
            }
        });

        let mut tx = tx;
        std::thread::spawn(move || {
            let code = child.wait().ok().map(|status| status.exit_code() as i32);
            let mut event = TerminalEvent::Exit(code);
            loop {
                match tx.try_send(event) {
                    Ok(()) => break,
                    Err(err) if err.is_full() => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        event = err.into_inner();
                    }
                    Err(_) => break,
                }
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            let mut rx = rx;
            while let Some(event) = rx.next().await {
                let updated = this.update_in(cx, |workspace, _window, cx| {
                    workspace.apply_terminal_event(id, event, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        cx.notify();
    }

    fn apply_terminal_event(&mut self, id: u64, event: TerminalEvent, cx: &mut Context<Self>) {
        if id != self.terminal.active_id {
            return;
        }
        match event {
            TerminalEvent::Data(bytes) => {
                self.terminal.terminal.feed(&bytes);
            }
            TerminalEvent::Exit(code) => {
                self.terminal.running = false;
                self.terminal.exit_code = code;
            }
        }
        cx.notify();
    }

    fn write_terminal(&mut self, bytes: &[u8]) {
        let result = self.terminal.session.as_mut().map(|session| {
            session
                .writer
                .write_all(bytes)
                .and_then(|_| session.writer.flush())
        });
        if matches!(result, Some(Err(_))) {
            self.terminal.running = false;
        }
    }

    pub(super) fn send_terminal_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.terminal_input.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        let mut payload = text.into_bytes();
        payload.push(b'\r');
        self.write_terminal(&payload);
        self.terminal.terminal.scroll_to_bottom();
        self.terminal_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn interrupt_terminal(&mut self, cx: &mut Context<Self>) {
        self.write_terminal(b"\x03");
        self.terminal.terminal.scroll_to_bottom();
        cx.notify();
    }

    fn terminal_cwd(&self, cx: &mut Context<Self>) -> PathBuf {
        self.sidebar
            .read(cx)
            .root()
            .map(Path::to_path_buf)
            .or_else(|| {
                self.active_buffer()
                    .document
                    .path()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn restart_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = if self.terminal.started {
            self.terminal.cwd.clone()
        } else {
            self.terminal_cwd(cx)
        };
        self.start_terminal(cwd, window, cx);
        cx.notify();
    }

    fn on_terminal_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let delta = f32::from(event.delta.pixel_delta(px(20.)).y);
        if delta == 0. {
            return;
        }
        let rows = ((delta.abs() / 20.).round() as usize).clamp(1, 8);
        if delta > 0. {
            self.terminal.terminal.scroll_up(rows);
        } else {
            self.terminal.terminal.scroll_down(rows);
        }
        cx.notify();
    }

    /// Reconciles the emulator and PTY with the last measured body size.
    fn sync_terminal_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bounds) = self.terminal.bounds.get() else {
            return;
        };
        let theme = cx.theme();
        let font_size = f32::from(theme.mono_font_size);
        let font = Font {
            family: theme.mono_font_family.clone(),
            ..Default::default()
        };
        let font_id = window.text_system().resolve_font(&font);
        let advance = window
            .text_system()
            .advance(font_id, px(font_size), 'M')
            .map(|size| f32::from(size.width))
            .unwrap_or(font_size * 0.6);
        let cell_width = advance.max(1.);
        let line_height = font_size * 1.35;
        let cols = (f32::from(bounds.size.width) / cell_width).floor().max(1.) as usize;
        let rows = (f32::from(bounds.size.height) / line_height)
            .floor()
            .max(1.) as usize;
        if self.terminal.applied_size == Some((cols, rows)) {
            return;
        }
        self.terminal.applied_size = Some((cols, rows));
        self.terminal.terminal.resize(cols, rows);
        if let Some(session) = &self.terminal.session {
            let _ = session.master.resize(portable_pty::PtySize {
                rows: rows.min(u16::MAX as usize) as u16,
                cols: cols.min(u16::MAX as usize) as u16,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        // Re-render once so the next frame can measure the new layout.
        cx.notify();
    }

    /// The terminal panel, when open.
    pub(super) fn render_terminal_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.terminal_open {
            return None;
        }
        self.sync_terminal_size(window, cx);

        let (text, runs) = terminal_text(&self.terminal.terminal, cx.theme());
        let theme = cx.theme();
        let font_size = theme.mono_font_size;
        let line_height = px(f32::from(font_size) * 1.35);
        let mono = theme.mono_font_family.clone();
        let status = if !self.terminal.started {
            "stopped".to_string()
        } else if self.terminal.running {
            "running".to_string()
        } else if let Some(code) = self.terminal.exit_code {
            if code == 0 {
                "exited".to_string()
            } else {
                format!("exit {code}")
            }
        } else {
            "exited".to_string()
        };
        let shell = self
            .terminal
            .shell
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("shell")
            .to_string();
        let header = format!("Terminal — {shell} ({status})");
        let input = self.terminal_input.clone();
        let can_interrupt = self.terminal.running;
        let bounds = self.terminal.bounds.clone();

        Some(
            v_flex()
                .w_full()
                .h(px(TERMINAL_HEIGHT))
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(header),
                        )
                        .child(
                            Button::new("terminal-clear")
                                .ghost()
                                .xsmall()
                                .label("Clear")
                                .tooltip("Clear Terminal")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.terminal.terminal.clear();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("terminal-interrupt")
                                .ghost()
                                .xsmall()
                                .label("Ctrl-C")
                                .tooltip("Send Ctrl-C")
                                .disabled(!can_interrupt)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.interrupt_terminal(cx)),
                                ),
                        )
                        .child(
                            Button::new("terminal-restart")
                                .ghost()
                                .xsmall()
                                .label("Restart")
                                .tooltip("Restart Shell")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.restart_terminal(window, cx)
                                })),
                        )
                        .child(
                            Button::new("terminal-close")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Close))
                                .tooltip("Close Terminal")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.terminal_open = false;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px_2()
                        .py_1()
                        .font_family(mono)
                        .text_size(font_size)
                        .line_height(line_height)
                        .on_scroll(
                            cx.listener(|this, event, _, cx| this.on_terminal_scroll(event, cx)),
                        )
                        .on_children_prepainted(move |children, _, _| {
                            if let Some(child) = children.first() {
                                bounds.set(Some(*child));
                            }
                        })
                        .child(
                            div()
                                .size_full()
                                .child(StyledText::new(text).with_runs(runs)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_1()
                        .gap_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(div().flex_1().min_w_0().child(Input::new(&input).small()))
                        .child(
                            Button::new("terminal-send")
                                .ghost()
                                .xsmall()
                                .label("Send")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.send_terminal_input(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn default_shell() -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        ("powershell.exe".to_string(), vec!["-NoLogo".to_string()])
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty() && Path::new(shell).exists())
            .or_else(|| {
                ["/bin/bash", "/bin/sh"]
                    .into_iter()
                    .find(|shell| Path::new(shell).exists())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "/bin/sh".to_string());
        (shell, Vec::new())
    }
}

pub(super) fn quote_os(value: &std::ffi::OsStr) -> String {
    quote_path(Path::new(value))
}

fn quote_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn cd_command(path: &Path) -> String {
    if cfg!(windows) {
        format!("Set-Location -LiteralPath {}", quote_path(path))
    } else {
        format!("cd -- {}", quote_path(path))
    }
}

fn terminal_text(terminal: &Terminal, theme: &Theme) -> (String, Vec<TextRun>) {
    let mono = theme.mono_font_family.clone();
    let cursor = terminal.cursor_position();
    let lines = terminal.visible_lines();
    let mut text = String::new();
    let mut runs: Vec<(usize, (Style, bool))> = Vec::new();

    for (row, line) in lines.iter().enumerate() {
        let cursor_col = cursor
            .filter(|(cursor_row, _)| *cursor_row == row)
            .map(|(_, col)| col);
        let mut end = line.len();
        while end > 0 && is_default_blank(&line[end - 1]) {
            end -= 1;
        }
        if let Some(col) = cursor_col {
            end = end.max(col + 1).min(line.len());
        }
        if end == 0 {
            // Empty rows still need one character so the line keeps its height.
            push_terminal_char(&mut text, &mut runs, ' ', (Style::default(), false));
        }
        for col in 0..end {
            let cell = line[col];
            if cell.width == 0 {
                continue;
            }
            push_terminal_char(
                &mut text,
                &mut runs,
                cell.ch,
                (cell.style, cursor_col == Some(col)),
            );
        }
        if row + 1 < lines.len() {
            let style = runs.last().map(|(_, key)| key.0).unwrap_or_default();
            push_terminal_char(&mut text, &mut runs, '\n', (style, false));
        }
    }

    let mut text_runs = Vec::with_capacity(runs.len());
    for (index, (start, key)) in runs.iter().enumerate() {
        let end = runs
            .get(index + 1)
            .map(|(next, _)| *next)
            .unwrap_or(text.len());
        text_runs.push(make_run(end - start, *key, &mono, theme));
    }
    (text, text_runs)
}

fn push_terminal_char(
    text: &mut String,
    runs: &mut Vec<(usize, (Style, bool))>,
    ch: char,
    key: (Style, bool),
) {
    if runs.last().map(|(_, current)| *current) != Some(key) {
        runs.push((text.len(), key));
    }
    text.push(ch);
}

fn is_default_blank(cell: &terminal::Cell) -> bool {
    cell.ch == ' ' && cell.width > 0 && cell.style == Style::default()
}

fn make_run(len: usize, key: (Style, bool), mono: &SharedString, theme: &Theme) -> TextRun {
    let (style, cursor) = key;
    let mut fg = resolve_color(style.fg, theme.foreground, theme);
    let mut bg = if style.bg == Color::Default {
        None
    } else {
        Some(resolve_color(style.bg, theme.background, theme))
    };
    if style.reverse {
        let reversed_fg = bg.unwrap_or(theme.background);
        bg = Some(fg);
        fg = reversed_fg;
    }
    if cursor {
        fg = theme.background;
        bg = Some(theme.foreground);
    }
    if style.dim {
        fg = fg.opacity(0.55);
    }
    TextRun {
        len,
        font: Font {
            family: mono.clone(),
            weight: if style.bold {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            },
            style: if style.italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            ..Default::default()
        },
        color: fg,
        background_color: bg,
        underline: style.underline.then(|| UnderlineStyle {
            thickness: px(1.),
            color: Some(fg),
            wavy: false,
        }),
        strikethrough: None,
    }
}

fn resolve_color(color: Color, default: Hsla, theme: &Theme) -> Hsla {
    match color {
        Color::Default => default,
        Color::Indexed(index) => indexed_color(index, theme),
        Color::Rgb(red, green, blue) => Rgba {
            r: red as f32 / 255.,
            g: green as f32 / 255.,
            b: blue as f32 / 255.,
            a: 1.,
        }
        .into(),
    }
}

fn indexed_color(index: u8, theme: &Theme) -> Hsla {
    match index {
        0 => theme.background,
        1 => theme.red,
        2 => theme.green,
        3 => theme.yellow,
        4 => theme.blue,
        5 => theme.magenta,
        6 => theme.cyan,
        7 => theme.foreground,
        8 => theme.muted_foreground,
        9 => theme.red_light,
        10 => theme.green_light,
        11 => theme.yellow_light,
        12 => theme.blue_light,
        13 => theme.magenta_light,
        14 => theme.cyan_light,
        15 => theme.foreground,
        16..=231 => {
            let value = index - 16;
            let steps = [0., 95., 135., 175., 215., 255.];
            let component = |slot: u8| steps[(value / slot % 6) as usize] / 255.;
            Rgba {
                r: component(36),
                g: component(6),
                b: component(1),
                a: 1.,
            }
            .into()
        }
        232..=255 => {
            let level = (8. + 10. * f32::from(index - 232)) / 255.;
            Rgba {
                r: level,
                g: level,
                b: level,
                a: 1.,
            }
            .into()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{cd_command, quote_path};

    #[test]
    fn shell_quotes_are_escaped_for_the_host_shell() {
        #[cfg(unix)]
        assert_eq!(quote_path(Path::new("/tmp/a b'c")), "'/tmp/a b'\\''c'");
        #[cfg(windows)]
        assert_eq!(quote_path(Path::new("C:\\a b'c")), "'C:\\a b''c'");
    }

    #[test]
    fn cd_command_quotes_the_directory() {
        let command = cd_command(Path::new("/tmp/a b"));
        assert!(command.contains("'/tmp/a b'"));
        #[cfg(unix)]
        assert!(command.starts_with("cd -- "));
        #[cfg(windows)]
        assert!(command.starts_with("Set-Location -LiteralPath "));
    }
}
