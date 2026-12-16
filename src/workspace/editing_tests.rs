use crate::kit_test::TestWindowExt as _;
use gpui::{
    AnyWindowHandle, AppContext as _, Entity, InputEvent as _, Modifiers, MouseMoveEvent,
    ScrollDelta, ScrollEvent, TestAppContext, point, px,
};
use gpui_component::{ActiveTheme as _, WindowExt as _};

use super::Workspace;
use super::tests::{open_file, open_workspace, press, test_dir, type_text};
use crate::text_format::{Indent, LineEnding};

fn editor_text(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> String {
    cx.update(|cx| {
        workspace
            .read(cx)
            .active_buffer()
            .editor
            .read(cx)
            .value()
            .to_string()
    })
}

fn active_indent(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> Indent {
    cx.update(|cx| workspace.read(cx).active_buffer().indent)
}

fn cursor_line(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> u32 {
    cx.update(|cx| {
        workspace
            .read(cx)
            .active_buffer()
            .editor
            .read(cx)
            .cursor_position()
            .line
    })
}

fn dialog_open(cx: &mut TestAppContext, handle: AnyWindowHandle) -> bool {
    cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))
        .unwrap()
}

fn editor_font_size(cx: &mut TestAppContext) -> f32 {
    cx.update(|cx| f32::from(cx.theme().mono_font_size))
}

/// Moves the pointer over the editor and sends one wheel event there.
fn scroll_editor(cx: &mut TestAppContext, handle: AnyWindowHandle, lines: f32, control: bool) {
    let position = point(px(450.), px(300.));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.dispatch_event(
            MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: Default::default(),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            ScrollEvent {
                position,
                delta: ScrollDelta::Lines(point(0., lines)),
                modifiers: Modifiers {
                    control,
                    ..Default::default()
                },
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// A Rust tab holding `text`, cursor at the start.
fn rust_tab(
    cx: &mut TestAppContext,
    name: &str,
    text: &str,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let dir = test_dir(name);
    let file = dir.join("main.rs");
    std::fs::write(&file, text).unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);
    (handle, workspace)
}

#[gpui::test]
fn line_shortcuts_duplicate_move_and_undo(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("line-ops"));
    type_text(cx, handle, "a\nb\nc");
    press(cx, handle, "secondary-home");

    press(cx, handle, "secondary-shift-d");
    assert_eq!(editor_text(cx, &workspace), "a\na\nb\nc");
    assert_eq!(
        cursor_line(cx, &workspace),
        1,
        "the cursor follows the copy"
    );

    press(cx, handle, "alt-down");
    press(cx, handle, "alt-down");
    assert_eq!(editor_text(cx, &workspace), "a\nb\nc\na");
    press(cx, handle, "alt-up");
    assert_eq!(editor_text(cx, &workspace), "a\nb\na\nc");

    press(cx, handle, "secondary-z");
    assert_eq!(
        editor_text(cx, &workspace),
        "a\nb\nc\na",
        "each move is one undo step"
    );
    assert!(cx.update(|cx| workspace.read(cx).active_buffer().document.is_dirty()));
}

#[gpui::test]
fn cmd_home_moves_the_cursor_to_the_start(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("cmd-home"));
    type_text(cx, handle, "a\nb\nc");
    // `cmd-home` is the macOS spelling of the chord the tests send as
    // `secondary-home`; it must move the cursor to the start on every OS.
    press(cx, handle, "cmd-home");
    press(cx, handle, "secondary-shift-d");
    assert_eq!(editor_text(cx, &workspace), "a\na\nb\nc");
}

#[gpui::test]
fn ctrl_slash_toggles_comments_for_the_language(cx: &mut TestAppContext) {
    let (handle, workspace) = rust_tab(cx, "comment", "let x = 1;\n");
    press(cx, handle, "secondary-/");
    assert_eq!(editor_text(cx, &workspace), "// let x = 1;\n");
    press(cx, handle, "secondary-/");
    assert_eq!(editor_text(cx, &workspace), "let x = 1;\n");

    // Plain text has no comment syntax, so nothing happens.
    press(cx, handle, "secondary-n");
    type_text(cx, handle, "plain");
    press(cx, handle, "secondary-/");
    assert_eq!(editor_text(cx, &workspace), "plain");
}

#[gpui::test]
fn line_shortcuts_stay_out_of_the_find_bar(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("line-ops-find"));
    type_text(cx, handle, "one\ntwo");
    press(cx, handle, "secondary-f");
    press(cx, handle, "secondary-shift-d");
    press(cx, handle, "alt-up");
    assert_eq!(editor_text(cx, &workspace), "one\ntwo");
}

#[gpui::test]
fn ctrl_g_jumps_to_a_line(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("go-to-line"));
    type_text(cx, handle, "1\n2\n3\n4\n5");

    press(cx, handle, "secondary-g");
    assert!(dialog_open(cx, handle));
    type_text(cx, handle, "nope");
    press(cx, handle, "enter");
    assert!(
        dialog_open(cx, handle),
        "not a line number, so it stays open"
    );

    press(cx, handle, "secondary-a");
    type_text(cx, handle, "3");
    press(cx, handle, "enter");
    assert!(!dialog_open(cx, handle));
    assert_eq!(cursor_line(cx, &workspace), 2);

    press(cx, handle, "secondary-g");
    type_text(cx, handle, "99");
    press(cx, handle, "enter");
    assert_eq!(
        cursor_line(cx, &workspace),
        4,
        "past the end lands on the last line"
    );
}

#[gpui::test]
fn zoom_changes_the_editor_font_without_saving_it(cx: &mut TestAppContext) {
    let dir = test_dir("zoom");
    let (handle, workspace) = open_workspace(cx, &dir);
    let base = editor_font_size(cx);

    press(cx, handle, "secondary-=");
    press(cx, handle, "secondary-=");
    assert_eq!(editor_font_size(cx), base + 2.);
    press(cx, handle, "secondary--");
    assert_eq!(editor_font_size(cx), base + 1.);

    // Changing the theme keeps the zoom.
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace
                .update_appearance(cx, |settings| settings.theme = Some("Gruvbox Dark".into()));
        })
    });
    assert_eq!(editor_font_size(cx), base + 1.);
    let saved =
        std::fs::read_to_string(crate::storage::Storage::in_dir(&dir).settings_path()).unwrap();
    assert!(!saved.contains("zoom"));

    press(cx, handle, "secondary-0");
    assert_eq!(editor_font_size(cx), base);
}

#[gpui::test]
fn ctrl_wheel_zooms_the_editor(cx: &mut TestAppContext) {
    let (handle, _workspace) = open_workspace(cx, &test_dir("wheel-zoom"));
    let base = editor_font_size(cx);

    // A line of wheel travel is one step, like pressing Ctrl+=.
    scroll_editor(cx, handle, 1., true);
    assert_eq!(editor_font_size(cx), base + 1.);

    // Without Ctrl the wheel scrolls; the font stays put.
    scroll_editor(cx, handle, -1., false);
    assert_eq!(editor_font_size(cx), base + 1.);

    scroll_editor(cx, handle, -1., true);
    assert_eq!(editor_font_size(cx), base);
}

#[gpui::test]
fn quick_open_finds_a_file_in_the_folder(cx: &mut TestAppContext) {
    let dir = test_dir("quick-open");
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src/workspace")).unwrap();
    std::fs::write(project.join("README.md"), "readme").unwrap();
    std::fs::write(project.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(project.join("src/workspace/tab_strip.rs"), "// tabs").unwrap();

    let (handle, workspace) = open_workspace(cx, &dir);
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.show_folder(project.clone(), cx)
        });
    });
    cx.run_until_parked();

    press(cx, handle, "secondary-p");
    assert!(dialog_open(cx, handle));
    assert_eq!(
        cx.update(|cx| workspace.read(cx).quick_open.matches.len()),
        3
    );

    type_text(cx, handle, "tabst");
    assert_eq!(
        cx.update(|cx| workspace.read(cx).quick_open.matches.clone()),
        [std::path::PathBuf::from("src/workspace/tab_strip.rs")]
    );
    press(cx, handle, "enter");
    assert!(!dialog_open(cx, handle));
    assert_eq!(editor_text(cx, &workspace), "// tabs");
}

#[gpui::test]
fn quick_open_needs_somewhere_to_look(cx: &mut TestAppContext) {
    let (handle, _) = open_workspace(cx, &test_dir("quick-open-none"));
    press(cx, handle, "secondary-p");
    assert!(!dialog_open(cx, handle));
}

#[gpui::test]
fn crlf_files_stay_crlf_and_can_be_switched(cx: &mut TestAppContext) {
    let dir = test_dir("crlf");
    let file = dir.join("dos.txt");
    std::fs::write(&file, "one\r\ntwo\r\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);

    assert_eq!(editor_text(cx, &workspace), "one\ntwo\n");
    assert_eq!(
        cx.update(|cx| workspace.read(cx).active_buffer().document.line_ending()),
        LineEnding::Crlf
    );

    type_text(cx, handle, "zero\n");
    press(cx, handle, "secondary-s");
    assert_eq!(std::fs::read(&file).unwrap(), b"zero\r\none\r\ntwo\r\n");

    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.set_active_line_ending(LineEnding::Lf, window, cx)
        });
    })
    .unwrap();
    assert!(cx.update(|cx| workspace.read(cx).active_buffer().document.is_dirty()));
    press(cx, handle, "secondary-s");
    assert_eq!(std::fs::read(&file).unwrap(), b"zero\none\ntwo\n");
}

#[gpui::test]
fn indentation_is_detected_and_drives_the_tab_key(cx: &mut TestAppContext) {
    let (handle, workspace) = rust_tab(cx, "indent", "fn a() {\n\tb();\n}\n");
    let indent = cx.update(|cx| workspace.read(cx).active_buffer().indent);
    assert_eq!(
        indent,
        Indent {
            hard_tabs: true,
            width: 4
        }
    );

    press(cx, handle, "tab");
    assert!(editor_text(cx, &workspace).starts_with("\tfn a()"));

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.set_active_indent(
                Indent {
                    hard_tabs: false,
                    width: 2,
                },
                cx,
            )
        })
    });
    press(cx, handle, "tab");
    assert!(editor_text(cx, &workspace).starts_with("\t  fn a()"));
}

#[gpui::test]
fn tab_width_setting_sets_defaults_without_overriding_files(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("tab-width"));
    assert_eq!(
        active_indent(cx, &workspace),
        Indent {
            hard_tabs: false,
            width: 4
        }
    );

    // An empty, unindented tab follows the preference.
    cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.set_indent_width(2, cx)));
    assert_eq!(
        active_indent(cx, &workspace),
        Indent {
            hard_tabs: false,
            width: 2
        }
    );
    press(cx, handle, "tab");
    assert_eq!(editor_text(cx, &workspace), "  ");

    // A file with its own space indentation keeps that width.
    let dir = test_dir("tab-width-detected");
    let spaces = dir.join("spaces.rs");
    let tabs = dir.join("tabs.rs");
    std::fs::write(&spaces, "fn a() {\n    b();\n}\n").unwrap();
    std::fs::write(&tabs, "fn b() {\n\tc();\n}\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &spaces);
    assert_eq!(
        active_indent(cx, &workspace),
        Indent {
            hard_tabs: false,
            width: 4
        }
    );
    cx.update(|cx| workspace.update(cx, |workspace, cx| workspace.set_indent_width(2, cx)));
    assert_eq!(
        active_indent(cx, &workspace),
        Indent {
            hard_tabs: false,
            width: 4
        },
        "a detected width is the file's, not the preference"
    );

    // Hard tabs don't carry a width, so they use the preference.
    open_file(cx, handle, &workspace, &tabs);
    assert_eq!(
        active_indent(cx, &workspace),
        Indent {
            hard_tabs: true,
            width: 2
        }
    );
}

/// Lets Kit's inline completion debounce run and the suggestion land.
fn wait_for_suggestion(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
}

#[gpui::test]
fn tab_accepts_a_word_from_the_same_file(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("word-complete"));
    type_text(cx, handle, "counter = 1\ncou");
    wait_for_suggestion(cx);
    press(cx, handle, "tab");
    assert_eq!(editor_text(cx, &workspace), "counter = 1\ncounter");
    assert!(cx.update(|cx| workspace.read(cx).active_buffer().document.is_dirty()));
}

#[gpui::test]
fn tab_indents_when_word_completion_is_off(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("word-complete-off"));
    cx.update(|cx| workspace.update(cx, |workspace, _| workspace.settings.word_complete = false));
    type_text(cx, handle, "counter = 1\ncou");
    wait_for_suggestion(cx);
    press(cx, handle, "tab");
    assert_ne!(editor_text(cx, &workspace), "counter = 1\ncounter");
    assert!(editor_text(cx, &workspace).starts_with("counter = 1\ncou"));
}

#[gpui::test]
fn word_completion_falls_back_to_other_tabs(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("word-complete-tabs"));
    type_text(cx, handle, "counter_value = 1");
    press(cx, handle, "secondary-n");
    type_text(cx, handle, "cou");
    wait_for_suggestion(cx);
    press(cx, handle, "tab");
    assert_eq!(editor_text(cx, &workspace), "counter_value");
}

/// A one-shot OpenAI-compatible endpoint for an inline completion response.
fn serve_completion(body: &'static str) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a test port");
    let address = listener.local_addr().expect("test port");
    let handle = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept a completion request");
        let mut request = [0u8; 8192];
        let _ = socket.read(&mut request);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket
            .write_all(response.as_bytes())
            .expect("write the completion response");
    });
    (format!("http://{address}/v1"), handle)
}

#[gpui::test]
fn ai_ghost_text_appears_and_tab_accepts_it(cx: &mut TestAppContext) {
    let dir = test_dir("ai-ghost-text");
    let file = dir.join("main.rs");
    std::fs::write(&file, "").unwrap();
    let (base_url, server) = serve_completion(r#"{"choices":[{"text":"in() {}"}]}"#);

    let (handle, workspace) = open_workspace(cx, &dir);
    cx.update(|cx| {
        workspace.update(cx, |workspace, _| {
            workspace.settings.ai.enabled = true;
            workspace.settings.ai.base_url = base_url;
            workspace.settings.ai.chat_model = Some("test-model".into());
            workspace.settings.ai.completion_mode = crate::llm::CompletionMode::Fim;
            workspace.ai_client = crate::llm::Client::new(&workspace.settings.ai);
        });
    });
    open_file(cx, handle, &workspace, &file);
    type_text(cx, handle, "fn ma");

    // The debounce runs on GPUI's clock, but the request itself runs on Tokio.
    // Give both a few short rounds to finish so the suggestion lands.
    for _ in 0..40 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    press(cx, handle, "tab");
    assert_eq!(editor_text(cx, &workspace), "fn main() {}");
    server.join().unwrap();
}

#[gpui::test]
fn ctrl_j_joins_lines(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("join-lines"));
    type_text(cx, handle, "one\n    two\nthree");
    press(cx, handle, "secondary-home");
    press(cx, handle, "secondary-j");
    assert_eq!(editor_text(cx, &workspace), "one two\nthree");
    press(cx, handle, "secondary-z");
    assert_eq!(
        editor_text(cx, &workspace),
        "one\n    two\nthree",
        "one undo step"
    );
}
