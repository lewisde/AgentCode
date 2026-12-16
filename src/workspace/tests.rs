use std::path::{Path, PathBuf};

use crate::kit_test::TestWindowExt as _;
use gpui::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions,
    point, px, size,
};
use gpui_component::{Theme, WindowExt as _};

use super::Workspace;
use crate::storage::{Storage, TabColorMode};
use crate::tab_color::TabColor;

/// A fresh folder for one test's settings, state, and files.
pub(super) fn test_dir(name: &str) -> PathBuf {
    // Unique per call, so two tests that pass the same name cannot share a
    // directory and delete each other's files mid-test. storage.rs had that bug.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "agentcode-ui-{}-{name}-{}",
        std::process::id(),
        CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn open_workspace(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<Workspace>) {
    // The sidebar runs a real `notify` file watcher. Its events arrive on an OS
    // thread, which the deterministic test scheduler would flag as
    // non-deterministic; `allow_parking` is GPUI's escape hatch for real I/O.
    cx.executor().allow_parking();

    let storage = Storage::in_dir(dir);
    cx.update(|cx| {
        crate::kit::init(cx);
        // Dialogs slide in over a 0.25s animation; the gpui-component dialog
        // tests reduce motion so the entrance settles on the first frame, and
        // without this a click computed mid-animation can miss its target.
        // Seen failing on CI (closing_an_unsaved_tab, quitting_asks_about_each)
        // and passing on rerun — a race, not a product bug.
        cx.set_reduce_motion(true);
        crate::theme::init(storage.themes_dir(), cx);
        super::init(cx);

        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(900.), px(600.)));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        crate::kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Workspace::new(storage, window, cx))
        })
        .expect("test window should open")
    })
}

/// Types into the focused editor, then lets the change events settle.
pub(super) fn type_text(cx: &mut TestAppContext, handle: AnyWindowHandle, text: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.input(text, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

pub(super) fn press(cx: &mut TestAppContext, handle: AnyWindowHandle, keys: &str) {
    cx.update_window(handle, |_, window, cx| window.press(keys, cx))
        .unwrap();
    cx.run_until_parked();
}

pub(super) fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn has_dialog(cx: &mut TestAppContext, handle: AnyWindowHandle) -> bool {
    cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))
        .unwrap()
}

fn window_is_open(cx: &mut TestAppContext, handle: AnyWindowHandle) -> bool {
    cx.update_window(handle, |_, _, _| ()).is_ok()
}

fn tab_names(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> Vec<String> {
    cx.update(|cx| {
        workspace
            .read(cx)
            .buffers
            .iter()
            .map(|buffer| buffer.document.display_name())
            .collect()
    })
}

pub(super) fn open_file(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    workspace: &Entity<Workspace>,
    path: &Path,
) {
    let path = path.to_path_buf();
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_path(path, false, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn new_file_opens_a_numbered_tab(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("new-tab"));

    type_text(cx, handle, "first");
    press(cx, handle, "secondary-n");

    assert!(!has_dialog(cx, handle), "a new tab never needs to ask");
    assert_eq!(tab_names(cx, &workspace), ["Untitled", "Untitled 2"]);
    assert_eq!(cx.update(|cx| workspace.read(cx).active), 1);

    press(cx, handle, "ctrl-tab");
    assert_eq!(cx.update(|cx| workspace.read(cx).active), 0);
}

#[gpui::test]
fn closing_an_unsaved_tab_asks_and_cancel_keeps_it(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("close-cancel"));

    type_text(cx, handle, "hello");
    press(cx, handle, "secondary-w");
    assert!(has_dialog(cx, handle));

    click(cx, handle, "dialog-cancel");
    assert!(!has_dialog(cx, handle));
    cx.update(|cx| {
        let buffer = workspace.read(cx).active_buffer();
        assert!(buffer.document.is_dirty());
        assert_eq!(buffer.editor.read(cx).value(), "hello");
    });
}

#[gpui::test]
fn discarding_the_last_tab_leaves_a_fresh_one(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("close-discard"));

    type_text(cx, handle, "scratch");
    press(cx, handle, "secondary-w");
    click(cx, handle, "dialog-discard");

    assert!(window_is_open(cx, handle));
    assert_eq!(tab_names(cx, &workspace), ["Untitled"]);
    cx.update(|cx| assert!(workspace.read(cx).active_buffer().is_pristine(cx)));
}

#[gpui::test]
fn quitting_asks_about_each_unsaved_tab(cx: &mut TestAppContext) {
    let (handle, _workspace) = open_workspace(cx, &test_dir("quit-two"));

    type_text(cx, handle, "one");
    press(cx, handle, "secondary-n");
    type_text(cx, handle, "two");

    press(cx, handle, "secondary-q");
    assert!(has_dialog(cx, handle), "first unsaved tab");
    click(cx, handle, "dialog-discard");
    assert!(has_dialog(cx, handle), "second unsaved tab");
    click(cx, handle, "dialog-discard");

    assert!(!window_is_open(cx, handle));
}

#[gpui::test]
fn quitting_without_edits_closes_right_away(cx: &mut TestAppContext) {
    let (handle, _workspace) = open_workspace(cx, &test_dir("quit-clean"));

    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    press(cx, handle, "secondary-q");

    assert!(!window_is_open(cx, handle));
}

#[gpui::test]
fn opening_a_file_into_pristine_untitled_renames_tab(cx: &mut TestAppContext) {
    let dir = test_dir("open-rename");
    let file = dir.join("hello.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);

    assert_eq!(tab_names(cx, &workspace), ["Untitled"]);
    open_file(cx, handle, &workspace, &file);
    assert_eq!(tab_names(cx, &workspace), ["hello.txt"]);
    cx.update(|cx| {
        assert_eq!(workspace.read(cx).buffers.len(), 1);
        assert_eq!(
            workspace.read(cx).active_buffer().document.display_name(),
            "hello.txt"
        );
    });
}

#[gpui::test]
fn opening_a_file_reuses_the_empty_tab_and_is_remembered(cx: &mut TestAppContext) {
    let dir = test_dir("open");
    let file = dir.join("notes.md");
    std::fs::write(&file, "# Notes\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);

    open_file(cx, handle, &workspace, &file);
    open_file(cx, handle, &workspace, &file);

    assert_eq!(tab_names(cx, &workspace), ["notes.md"]);
    cx.update(|cx| {
        let buffer = workspace.read(cx).active_buffer();
        assert_eq!(buffer.editor.read(cx).value(), "# Notes\n");
        assert_eq!(buffer.document.language().label, "Markdown");
    });

    let state = Storage::in_dir(&dir).load_state();
    assert_eq!(state.recent_files, [file]);
}

#[gpui::test]
fn tab_colors_are_saved_per_file(cx: &mut TestAppContext) {
    let dir = test_dir("colors");
    let file = dir.join("main.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();

    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            let id = workspace.active_buffer().id;
            workspace.set_buffer_color(id, Some(TabColor::Teal), cx);
        })
    });

    // A second window with the same storage picks the color back up.
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);
    cx.update(|cx| {
        assert_eq!(
            workspace.read(cx).active_buffer().color,
            Some(TabColor::Teal)
        )
    });
}

#[gpui::test]
fn dragging_a_tab_reorders_without_changing_the_active_one(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("reorder"));
    press(cx, handle, "secondary-n");
    press(cx, handle, "secondary-n");
    assert_eq!(
        tab_names(cx, &workspace),
        ["Untitled", "Untitled 2", "Untitled 3"]
    );

    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            let first = workspace.buffers[0].id;
            workspace.move_buffer(first, 3, window, cx);
        });
    })
    .unwrap();

    assert_eq!(
        tab_names(cx, &workspace),
        ["Untitled 2", "Untitled 3", "Untitled"]
    );
    cx.update(|cx| {
        assert_eq!(
            workspace.read(cx).active_buffer().document.display_name(),
            "Untitled 3"
        );
    });
}

fn folder_fixture(name: &str) -> PathBuf {
    let dir = test_dir(name);
    std::fs::create_dir_all(dir.join("project/src")).unwrap();
    std::fs::create_dir_all(dir.join("project/.git")).unwrap();
    std::fs::write(dir.join("project/src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("project/README.md"), "# Hi\n").unwrap();
    dir
}

/// The rows the sidebar's tree currently shows.
fn sidebar_labels(cx: &mut TestAppContext, workspace: &Entity<Workspace>) -> Vec<String> {
    cx.run_until_parked();
    cx.update(|cx| {
        let tree_state = workspace.read(cx).sidebar.read(cx).tree_state.clone();
        let tree_state = tree_state.read(cx);
        (0..)
            .map_while(|ix| tree_state.entry(ix))
            .map(|entry| entry.item().label.to_string())
            .collect()
    })
}

#[gpui::test]
fn opening_a_folder_shows_it_in_the_sidebar_without_hidden_files(cx: &mut TestAppContext) {
    let dir = folder_fixture("sidebar");
    let (handle, workspace) = open_workspace(cx, &dir);

    open_file(cx, handle, &workspace, &dir.join("project"));

    cx.update(|cx| assert!(workspace.read(cx).sidebar_open));
    assert_eq!(sidebar_labels(cx, &workspace), ["src", "README.md"]);
}

#[gpui::test]
fn toggle_sidebar_opens_the_active_files_folder(cx: &mut TestAppContext) {
    let dir = folder_fixture("toggle-sidebar");
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &dir.join("project/README.md"));

    cx.update_window(handle, |_, window, cx| {
        window.dispatch_action(Box::new(super::ToggleSidebar), cx)
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let workspace = workspace.read(cx);
        assert!(workspace.sidebar_open);
        assert_eq!(
            workspace.sidebar.read(cx).root(),
            Some(dir.join("project").as_path())
        );
    });
    assert_eq!(sidebar_labels(cx, &workspace), ["src", "README.md"]);

    cx.update_window(handle, |_, window, cx| {
        window.dispatch_action(Box::new(super::ToggleSidebar), cx)
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| assert!(!workspace.read(cx).sidebar_open));
}

#[gpui::test]
fn navigating_up_keeps_the_previous_folder_expanded(cx: &mut TestAppContext) {
    let dir = folder_fixture("navigate-up");
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &dir.join("project/src"));
    assert_eq!(sidebar_labels(cx, &workspace), ["main.rs"]);

    cx.update(|cx| {
        let sidebar = workspace.read(cx).sidebar.clone();
        sidebar.update(cx, |sidebar, cx| sidebar.navigate_to(dir.clone(), cx));
    });

    cx.update(|cx| {
        assert_eq!(
            workspace.read(cx).sidebar.read(cx).root(),
            Some(dir.as_path())
        )
    });
    assert_eq!(
        sidebar_labels(cx, &workspace),
        ["config", "project", "src", "main.rs", "README.md"]
    );
}

fn theme_name(cx: &mut TestAppContext) -> String {
    cx.update(|cx| Theme::global(cx).theme_name().to_string())
}

#[gpui::test]
fn theme_and_font_settings_apply_and_persist(cx: &mut TestAppContext) {
    let dir = test_dir("appearance");
    let (_, workspace) = open_workspace(cx, &dir);
    assert_eq!(theme_name(cx), "Adventure");

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.update_appearance(cx, |settings| {
                settings.theme = Some("Gruvbox Light".into());
                settings.editor_font_size = Some(17.0);
            });
        })
    });
    assert_eq!(theme_name(cx), "Gruvbox Light");
    cx.update(|cx| {
        let theme = Theme::global(cx);
        assert!(!theme.is_dark());
        assert_eq!(theme.mono_font_size, px(17.));
    });

    // A fresh window reads the saved settings and lands on the same theme.
    let settings = Storage::in_dir(&dir).load_settings();
    assert_eq!(settings.theme.as_deref(), Some("Gruvbox Light"));
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.update_appearance(cx, |settings| settings.theme = None)
        })
    });
    assert_eq!(theme_name(cx), "Adventure");
    let (_, _) = open_workspace(cx, &dir);
    assert_eq!(theme_name(cx), "Adventure");
}

#[gpui::test]
fn ai_settings_update_and_persist(cx: &mut TestAppContext) {
    let dir = test_dir("ai-settings");
    let (_, workspace) = open_workspace(cx, &dir);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.update_ai_settings(cx, |ai| {
                ai.enabled = true;
                ai.base_url = "http://localhost:1234/v1".into();
                ai.chat_model = Some("qwen2.5-coder".into());
                ai.completion_model = Some("qwen2.5-coder:1.5b".into());
            });
            let client = workspace
                .ai_client
                .as_ref()
                .expect("the new endpoint should build a client");
            assert_eq!(client.base_url(), "http://localhost:1234/v1");
            assert_eq!(client.model(), Some("qwen2.5-coder"));
            assert_eq!(client.completion_model(), Some("qwen2.5-coder:1.5b"));

            // The client holds the selected model, so changing only the model
            // must rebuild it too.
            workspace.update_ai_settings(cx, |ai| {
                ai.chat_model = Some("llama3.2".into());
            });
            assert_eq!(
                workspace.ai_client.as_ref().unwrap().model(),
                Some("llama3.2")
            );
        })
    });

    let settings = Storage::in_dir(&dir).load_settings();
    assert!(settings.ai.enabled);
    assert_eq!(settings.ai.base_url, "http://localhost:1234/v1");
    assert_eq!(settings.ai.chat_model.as_deref(), Some("llama3.2"));
    assert_eq!(
        settings.ai.completion_model.as_deref(),
        Some("qwen2.5-coder:1.5b")
    );
}

#[gpui::test]
fn ctrl_comma_opens_settings_and_escape_closes_them(cx: &mut TestAppContext) {
    let (handle, _) = open_workspace(cx, &test_dir("settings-sheet"));
    let has_sheet = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.has_active_sheet(cx))
            .unwrap()
    };

    press(cx, handle, "secondary-,");
    assert!(has_sheet(cx));
    press(cx, handle, "escape");
    assert!(!has_sheet(cx));
}

fn settle(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    for _ in 0..10 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }
}

#[gpui::test]
fn with_a_font_list_open_the_first_x_click_closes_the_list(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("sheet-close"));
    let has_sheet = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| window.has_active_sheet(cx))
            .unwrap()
    };
    // The open list has its own "close" button, so aim at the sheet's header.
    let click_sheet_x = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.within("sheet-content").click("close", cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    press(cx, handle, "secondary-,");
    settle(cx, handle);
    cx.update_window(handle, |_, window, cx| {
        let picker = workspace
            .read(cx)
            .font_pickers
            .as_ref()
            .unwrap()
            .editor
            .clone();
        picker.update(cx, |picker, cx| picker.focus(window, cx));
    })
    .unwrap();
    press(cx, handle, "enter");
    settle(cx, handle);

    // Kit's Select swallows the mouse-down that closes its list.
    click_sheet_x(cx);
    assert!(has_sheet(cx));
    settle(cx, handle);
    click_sheet_x(cx);
    assert!(!has_sheet(cx));
}

#[gpui::test]
fn switching_themes_changes_syntax_and_palette_colors(cx: &mut TestAppContext) {
    let (_, workspace) = open_workspace(cx, &test_dir("theme-colors"));
    let snapshot = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let theme = Theme::global(cx);
            let keyword = theme
                .highlight_theme
                .style("keyword")
                .and_then(|style| style.color);
            (theme.highlight_theme.name.clone(), keyword, theme.red)
        })
    };

    let agentcode = snapshot(cx);
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.update_appearance(cx, |settings| settings.theme = Some("Gruvbox Dark".into()))
        })
    });
    let gruvbox = snapshot(cx);

    assert_eq!(gruvbox.0, "Gruvbox Dark");
    assert_ne!(agentcode.1, gruvbox.1);
    assert_ne!(agentcode.2, gruvbox.2);
}

#[gpui::test]
fn tab_colors_follow_the_mode_and_a_picked_color_wins(cx: &mut TestAppContext) {
    let (handle, workspace) = open_workspace(cx, &test_dir("tab-modes"));
    press(cx, handle, "secondary-n");
    press(cx, handle, "secondary-n");
    let colors = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let workspace = workspace.read(cx);
            (0..workspace.buffers.len())
                .map(|ix| workspace.tab_hsla(ix, &workspace.buffers[ix], cx))
                .collect::<Vec<_>>()
        })
    };

    // Theme mode is the default: every tab gets a different syntax color.
    let themed = colors(cx);
    assert!(themed.iter().all(Option::is_some));
    assert_ne!(themed[0], themed[1]);
    assert_ne!(themed[1], themed[2]);

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.set_tab_color_mode(TabColorMode::Off, cx);
            let id = workspace.buffers[1].id;
            workspace.set_buffer_color(id, Some(TabColor::Teal), cx);
        })
    });
    let off = colors(cx);
    assert_eq!(off[0], None);
    assert!(off[1].is_some());
    assert_eq!(off[2], None);
}

#[test]
fn ai_completion_sanitizes_and_gates() {
    use super::completions::{
        ai_allowed, extract_context, sanitize_completion, should_fallback_to_chat,
    };
    use crate::llm::{AiSettings, LlmError};

    assert_eq!(sanitize_completion("", "fn ", ""), None);
    assert_eq!(sanitize_completion("main()", "fn ", "main()"), None);
    let fenced = String::from("```\nname.len()\n```");
    assert_eq!(
        sanitize_completion(&fenced, "let x = ", ""),
        Some("name.len()".into())
    );

    let raw = "let x = name.len()";
    assert_eq!(
        sanitize_completion(raw, "let x = ", ""),
        Some("name.len()".into())
    );
    let raw = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let out = sanitize_completion(&raw, "", "").unwrap();
    assert!(out.lines().count() <= 8);

    let mut s = AiSettings::default();
    // AI is off by default; inline completions are enabled when AI is on.
    assert!(!ai_allowed(&s, "rs"));
    s.enabled = true;
    assert!(ai_allowed(&s, "rs"));
    assert!(!ai_allowed(&s, "markdown"));
    s.inline_completions = false;
    assert!(!ai_allowed(&s, "rs"));
    s.inline_completions = true;
    s.enabled = false;
    assert!(!ai_allowed(&s, "rs"));

    assert!(!should_fallback_to_chat(&LlmError::Config("x".into())));
    assert!(should_fallback_to_chat(&LlmError::HttpStatus {
        status: 404,
        body: String::new()
    }));
    assert!(should_fallback_to_chat(&LlmError::HttpStatus {
        status: 501,
        body: String::new()
    }));

    let text = "prefix BODY suffix".to_string();
    let cursor = "prefix BODY".len();
    let (prefix, suffix) = extract_context(text, cursor, 4, 3);
    assert_eq!(prefix, "BODY");
    assert_eq!(suffix, " su");
}

fn push_staged_proposal(
    cx: &mut TestAppContext,
    workspace: &Entity<Workspace>,
    dir: &Path,
    tool: &str,
    args: &str,
) -> u64 {
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            let result = workspace.build_proposal_from_args(tool, args, dir, cx);
            let proposal = result.proposal.expect("proposal should be built");
            let id = workspace.agent.next_proposal_id;
            workspace.agent.next_proposal_id += 1;
            workspace
                .agent
                .items
                .push(super::agent_panel::AgentItem::Proposal(
                    super::agent_panel::ProposalState {
                        id,
                        proposal,
                        status: super::agent_panel::ProposalStatus::Pending,
                        message: None,
                    },
                ));
            id
        })
    })
}

fn push_test_proposal(
    cx: &mut TestAppContext,
    workspace: &Entity<Workspace>,
    dir: &Path,
    args: &str,
) -> u64 {
    push_staged_proposal(cx, workspace, dir, "propose_edit", args)
}

/// The status a staged proposal ended up with, and the panel's message.
fn proposal_status(
    cx: &mut TestAppContext,
    workspace: &Entity<Workspace>,
    id: u64,
) -> Option<(super::agent_panel::ProposalStatus, Option<String>)> {
    cx.update(|cx| {
        workspace
            .read(cx)
            .agent
            .items
            .iter()
            .find_map(|item| match item {
                super::agent_panel::AgentItem::Proposal(p) if p.id == id => {
                    Some((p.status, p.message.clone()))
                }
                _ => None,
            })
    })
}

#[gpui::test]
fn accepting_an_agent_proposal_tints_the_buffer_and_waits_for_save(cx: &mut TestAppContext) {
    let dir = test_dir("agent-accept");
    let file = dir.join("notes.md");
    std::fs::write(&file, "alpha\nbeta\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);

    let id = push_test_proposal(
        cx,
        &workspace,
        &dir,
        r#"{"path":"notes.md","summary":"tweak","edits":[{"old_text":"beta","new_text":"gamma"}]}"#,
    );
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.accept_agent_proposal(id, false, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let buffer = workspace.read(cx).active_buffer();
        assert_eq!(buffer.editor.read(cx).value(), "alpha\ngamma\n");
        assert!(buffer.document.is_dirty());
        assert!(buffer.agent_change_highlight.is_some());
        assert_eq!(
            workspace
                .read(cx)
                .agent_marks
                .values()
                .copied()
                .collect::<Vec<_>>(),
            [crate::sidebar::AgentMark::Applied]
        );
    });
    // Accept alone must not write the file.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\nbeta\n");
}

#[gpui::test]
fn accept_and_save_an_agent_proposal_writes_and_clears_the_mark(cx: &mut TestAppContext) {
    let dir = test_dir("agent-accept-save");
    let file = dir.join("notes.md");
    std::fs::write(&file, "alpha\nbeta\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);

    let id = push_test_proposal(
        cx,
        &workspace,
        &dir,
        r#"{"path":"notes.md","summary":"tweak","edits":[{"old_text":"beta","new_text":"gamma"}]}"#,
    );
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.accept_agent_proposal(id, true, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\ngamma\n");
    cx.run_until_parked();
    cx.update(|cx| {
        let buffer = workspace.read(cx).active_buffer();
        assert!(!buffer.document.is_dirty());
        assert!(buffer.agent_change_highlight.is_none());
        assert!(workspace.read(cx).agent_marks.is_empty());
    });
}

#[gpui::test]
fn accept_all_applies_every_pending_proposal(cx: &mut TestAppContext) {
    let dir = test_dir("agent-accept-all");
    let one = dir.join("one.md");
    let two = dir.join("two.md");
    std::fs::write(&one, "one\n").unwrap();
    std::fs::write(&two, "two\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &one);

    push_test_proposal(
        cx,
        &workspace,
        &dir,
        r#"{"path":"one.md","summary":"one","edits":[{"old_text":"one","new_text":"ONE"}]}"#,
    );
    push_test_proposal(
        cx,
        &workspace,
        &dir,
        r#"{"path":"two.md","summary":"two","edits":[{"old_text":"two","new_text":"TWO"}]}"#,
    );
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.accept_all_agent_proposals(window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();

    // The open buffer is applied but not saved; the closed file is written.
    cx.update(|cx| {
        assert_eq!(
            workspace.read(cx).active_buffer().editor.read(cx).value(),
            "ONE\n"
        );
    });
    assert_eq!(std::fs::read_to_string(&one).unwrap(), "one\n");
    assert_eq!(std::fs::read_to_string(&two).unwrap(), "TWO\n");
}

#[gpui::test]
fn rejecting_a_pending_proposal_leaves_the_file_alone(cx: &mut TestAppContext) {
    let dir = test_dir("agent-reject");
    let file = dir.join("notes.md");
    std::fs::write(&file, "alpha\nbeta\n").unwrap();
    let (_handle, workspace) = open_workspace(cx, &dir);

    let id = push_test_proposal(
        cx,
        &workspace,
        &dir,
        r#"{"path":"notes.md","summary":"tweak","edits":[{"old_text":"beta","new_text":"gamma"}]}"#,
    );
    // Rejecting an id that isn't pending must not touch this one.
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.reject_agent_proposal(id + 100, cx)
        });
    });
    assert_eq!(
        proposal_status(cx, &workspace, id).map(|(status, _)| status),
        Some(super::agent_panel::ProposalStatus::Pending)
    );

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| workspace.reject_agent_proposal(id, cx));
    });

    let (status, message) = proposal_status(cx, &workspace, id).expect("proposal");
    assert_eq!(status, super::agent_panel::ProposalStatus::Rejected);
    assert_eq!(message.as_deref(), Some("Rejected by user."));
    // Nothing was applied.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\nbeta\n");
}

#[gpui::test]
fn accepting_a_proposal_after_the_file_changed_is_stale(cx: &mut TestAppContext) {
    let dir = test_dir("agent-accept-stale");
    let file = dir.join("notes.md");
    std::fs::write(&file, "alpha\nbeta\n").unwrap();
    // An open file gives the panel a workspace root; notes.md itself stays
    // closed so acceptance reads it from disk.
    let seed = dir.join("seed.md");
    std::fs::write(&seed, "seed\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &seed);

    let id = push_test_proposal(
        cx,
        &workspace,
        &dir,
        r#"{"path":"notes.md","summary":"tweak","edits":[{"old_text":"beta","new_text":"gamma"}]}"#,
    );
    // The file moves on after staging; the proposal must not clobber it.
    std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();

    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.accept_agent_proposal(id, false, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();

    let (status, message) = proposal_status(cx, &workspace, id).expect("proposal");
    assert_eq!(status, super::agent_panel::ProposalStatus::Stale);
    assert!(
        message
            .as_deref()
            .is_some_and(|m| m.contains("File changed")),
        "{message:?}"
    );
    // The changed file stays as it is.
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "alpha\nbeta\ngamma\n"
    );
}

#[gpui::test]
fn accepting_create_and_delete_proposals_updates_the_disk(cx: &mut TestAppContext) {
    let dir = test_dir("agent-accept-create-delete");
    let old = dir.join("old.md");
    std::fs::write(&old, "bye\n").unwrap();
    // An open file gives the panel a workspace root; old.md stays closed so
    // it is staged from and written back to disk.
    let seed = dir.join("seed.md");
    std::fs::write(&seed, "seed\n").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &seed);

    let create = push_staged_proposal(
        cx,
        &workspace,
        &dir,
        "create_file",
        r#"{"path":"fresh.md","summary":"new","content":"hello\n"}"#,
    );
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.accept_agent_proposal(create, false, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(dir.join("fresh.md")).unwrap(),
        "hello\n"
    );
    let (status, _) = proposal_status(cx, &workspace, create).expect("proposal");
    assert_eq!(status, super::agent_panel::ProposalStatus::Accepted);

    let delete = push_staged_proposal(
        cx,
        &workspace,
        &dir,
        "delete_file",
        r#"{"path":"old.md","summary":"gone"}"#,
    );
    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.accept_agent_proposal(delete, false, window, cx)
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert!(!old.exists());
    let (status, message) = proposal_status(cx, &workspace, delete).expect("proposal");
    assert_eq!(status, super::agent_panel::ProposalStatus::Accepted);
    assert_eq!(message.as_deref(), Some("Deleted file."));
}

/// A one-shot-per-response SSE server for agent turn tests.
fn serve_sse_turns(responses: Vec<&'static str>) -> String {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a test port");
    let address = listener.local_addr().expect("test port");
    std::thread::spawn(move || {
        for body in responses {
            let (mut socket, _) = listener.accept().expect("accept a request");
            let mut request = [0u8; 16_384];
            let _ = socket.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });
    format!("http://{address}/v1")
}

#[gpui::test]
fn agent_runs_a_command_only_after_approval(cx: &mut TestAppContext) {
    use super::agent_panel::{AgentItem, AgentRunState, CommandStatus};

    let dir = test_dir("agent-command");
    let file = dir.join("main.rs");
    std::fs::write(&file, "").unwrap();
    let (handle, workspace) = open_workspace(cx, &dir);
    open_file(cx, handle, &workspace, &file);
    let tool_sse = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"run_command","arguments":"{\"command\":\"echo hi\"}"}}]}}]}

data: [DONE]

"#;
    let final_sse = r#"data: {"choices":[{"delta":{"content":"done"}}]}

data: [DONE]

"#;
    let base_url = serve_sse_turns(vec![tool_sse, final_sse]);
    cx.update(|cx| {
        workspace.update(cx, |workspace, _| {
            workspace.settings.ai.enabled = true;
            workspace.settings.ai.base_url = base_url;
            workspace.settings.ai.chat_model = Some("test-model".into());
            workspace.ai_client = crate::llm::Client::new(&workspace.settings.ai);
        });
    });

    cx.update_window(handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            assert!(
                workspace.begin_agent_turn("run the test command".into(), window, cx),
                "{:?}",
                workspace.agent.items
            );
        });
    })
    .unwrap();

    let mut command_id = None;
    for _ in 0..200 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        command_id = cx.update(|cx| {
            workspace
                .read(cx)
                .agent
                .items
                .iter()
                .find_map(|item| match item {
                    AgentItem::Command(command) if command.status == CommandStatus::Pending => {
                        Some(command.id)
                    }
                    _ => None,
                })
        });
        if command_id.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let command_id = command_id.expect("the agent should ask before running a command");

    // Nothing ran while approval was pending.
    cx.update(|cx| {
        let workspace = workspace.read(cx);
        let command = workspace
            .agent
            .items
            .iter()
            .find_map(|item| match item {
                AgentItem::Command(command) => Some(command),
                _ => None,
            })
            .expect("a command card");
        assert_eq!(command.command, "echo hi");
        assert!(workspace.agent.items.iter().all(|item| !matches!(
            item,
            AgentItem::Tool { name, .. } if name == "run_command"
        )));
    });

    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.approve_agent_command(command_id, cx)
        })
    });

    for _ in 0..200 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        let finished = cx.update(|cx| {
            let workspace = workspace.read(cx);
            workspace.agent.run_state == AgentRunState::Idle
                && workspace
                    .agent
                    .items
                    .iter()
                    .any(|item| matches!(item, AgentItem::Assistant(text) if text == "done"))
        });
        if finished {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    cx.update(|cx| {
        let workspace = workspace.read(cx);
        assert_eq!(workspace.agent.run_state, AgentRunState::Idle);
        let command = workspace
            .agent
            .items
            .iter()
            .find_map(|item| match item {
                AgentItem::Command(command) => Some(command),
                _ => None,
            })
            .unwrap();
        assert_eq!(command.status, CommandStatus::Done);
        let (detail, ok) = workspace
            .agent
            .items
            .iter()
            .find_map(|item| match item {
                AgentItem::Tool {
                    name, detail, ok, ..
                } if name == "run_command" => Some((detail.clone(), *ok)),
                _ => None,
            })
            .expect("the command result should be in the transcript");
        assert!(ok);
        assert!(detail.contains("hi"), "{detail}");
    });
}
