use std::path::PathBuf;

use gpui::*;
use gpui_component::button::Button;
use gpui_component::notification::Notification;
use gpui_component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage,
    Settings as SettingsView,
};
use gpui_component::{ActiveTheme as _, Sizable as _, WindowExt as _};

use super::chrome::display_dir;
use super::{
    OpenAiSettings, OpenAppearanceSettings, OpenEditorSettings, OpenSettings, SettingsPageKind,
    Workspace,
};
use crate::llm::{AiSettings, CompletionMode, DEFAULT_BASE_URL, LlmError};
use crate::storage::{MenuStyle, Settings, TabColorMode};
use crate::text_format::{DEFAULT_INDENT_WIDTH, MAX_INDENT_WIDTH, MIN_INDENT_WIDTH};
use crate::theme::{DEFAULT_THEME_NAME, FontLists, ThemeCatalog};

type FontSelect = Entity<SelectState<SearchableVec<SharedString>>>;

const PANEL_WIDTH: f32 = 820.;
const MIN_FONT_SIZE: f64 = 8.;
const MAX_FONT_SIZE: f64 = 32.;

/// The searchable font pickers. Built the first time the panel opens, since
/// listing fonts asks fontconfig.
pub(super) struct FontPickers {
    pub(super) ui: FontSelect,
    pub(super) editor: FontSelect,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub(super) fn open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPageKind::Appearance, window, cx);
    }

    pub(super) fn open_appearance_settings(
        &mut self,
        _: &OpenAppearanceSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPageKind::Appearance, window, cx);
    }

    pub(super) fn open_editor_settings(
        &mut self,
        _: &OpenEditorSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPageKind::General, window, cx);
    }

    pub(super) fn open_ai_settings_action(
        &mut self,
        _: &OpenAiSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPageKind::Ai, window, cx);
    }

    /// Opens the settings sheet on the requested page, or closes it if it's
    /// already open.
    fn open_settings_page(
        &mut self,
        page: SettingsPageKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_sheet(cx) {
            window.close_sheet(cx);
            return;
        }
        if self.font_pickers.is_none() {
            self.font_pickers = Some(self.build_font_pickers(window, cx));
        }
        let Some(pickers) = self.font_pickers.as_ref() else {
            return;
        };
        let (ui_fonts, editor_fonts) = (pickers.ui.clone(), pickers.editor.clone());
        let this = cx.entity().downgrade();
        let page_ix = page.page_ix();

        window.open_sheet(cx, move |sheet, _, cx| {
            sheet
                .title("Settings")
                .size(px(PANEL_WIDTH))
                .child(settings_view(&this, &ui_fonts, &editor_fonts, page_ix, cx))
        });
    }

    fn build_font_pickers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> FontPickers {
        let fonts = FontLists::installed(cx);
        let ui = font_select(fonts.all, self.settings.ui_font.clone(), window, cx);
        let editor = font_select(fonts.mono, self.settings.editor_font.clone(), window, cx);

        let subscriptions = vec![
            cx.subscribe_in(&ui, window, |this, _, event: &SelectEvent<_>, _, cx| {
                let SelectEvent::Confirm(font) = event;
                let font = font.as_ref().map(ToString::to_string);
                this.update_appearance(cx, |settings| settings.ui_font = font);
            }),
            cx.subscribe_in(&editor, window, |this, _, event: &SelectEvent<_>, _, cx| {
                let SelectEvent::Confirm(font) = event;
                let font = font.as_ref().map(ToString::to_string);
                this.update_appearance(cx, |settings| settings.editor_font = font);
            }),
        ];
        FontPickers {
            ui,
            editor,
            _subscriptions: subscriptions,
        }
    }
}

fn font_select(
    fonts: Vec<SharedString>,
    current: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> FontSelect {
    cx.new(|cx| {
        let mut state =
            SelectState::new(SearchableVec::new(fonts), None, window, cx).searchable(true);
        if let Some(font) = current {
            state.set_selected_value(&SharedString::from(font), window, cx);
        }
        state
    })
}

/// A copy of the workspace's settings, for the panel's getters.
fn current(this: &WeakEntity<Workspace>, cx: &App) -> Settings {
    this.upgrade()
        .map(|workspace| workspace.read(cx).settings.clone())
        .unwrap_or_default()
}

fn edit(this: &WeakEntity<Workspace>, cx: &mut App, change: impl FnOnce(&mut Settings)) {
    _ = this.update(cx, |workspace, cx| workspace.update_appearance(cx, change));
}

fn settings_view(
    this: &WeakEntity<Workspace>,
    ui_fonts: &FontSelect,
    editor_fonts: &FontSelect,
    page_ix: usize,
    cx: &App,
) -> SettingsView {
    SettingsView::new("agentcode-settings")
        .sidebar_width(px(150.))
        .default_selected_index(gpui_component::setting::SelectIndex {
            page_ix,
            group_ix: None,
        })
        .pages([
            SettingPage::new("Appearance").default_open(true).groups([
                theme_group(this, cx),
                font_group(this, ui_fonts, editor_fonts),
                window_group(this),
            ]),
            SettingPage::new("General").groups(general_groups(this)),
            ai_page(this),
        ])
}

fn theme_group(this: &WeakEntity<Workspace>, cx: &App) -> SettingGroup {
    let catalog = ThemeCatalog::global(cx);
    let themes = catalog
        .names()
        .into_iter()
        .map(|name| (name.clone(), name))
        .collect();
    let dir = catalog.custom_dir().to_path_buf();

    let get = this.clone();
    let set = this.clone();
    let theme = SettingField::scrollable_dropdown(
        themes,
        move |cx| {
            let theme = current(&get, cx).theme;
            theme.unwrap_or_else(|| DEFAULT_THEME_NAME.into()).into()
        },
        move |name: SharedString, cx| {
            edit(&set, cx, |settings| settings.theme = Some(name.to_string()))
        },
    )
    .default_value(DEFAULT_THEME_NAME);

    SettingGroup::new().title("Theme").items([
        SettingItem::new("Theme", theme),
        SettingItem::new("Custom themes", open_folder_field(dir.clone()))
            .description(display_dir(&dir)),
    ])
}

fn open_folder_field(dir: PathBuf) -> SettingField<SharedString> {
    SettingField::render(move |_, _, _| {
        let dir = dir.clone();
        Button::new("open-themes-folder")
            .outline()
            .small()
            .label("Open Folder")
            .on_click(move |_, _, cx| cx.open_with_system(&dir))
    })
}

fn font_group(
    this: &WeakEntity<Workspace>,
    ui_fonts: &FontSelect,
    editor_fonts: &FontSelect,
) -> SettingGroup {
    SettingGroup::new().title("Fonts").items([
        SettingItem::new(
            "Interface font",
            font_field(this, ui_fonts, |settings| &mut settings.ui_font),
        ),
        SettingItem::new(
            "Interface size",
            size_field(
                this,
                |theme| theme.font_size,
                |settings| &mut settings.ui_font_size,
            ),
        ),
        SettingItem::new(
            "Editor font",
            font_field(this, editor_fonts, |settings| &mut settings.editor_font),
        ),
        SettingItem::new(
            "Editor size",
            size_field(
                this,
                |theme| theme.mono_font_size,
                |settings| &mut settings.editor_font_size,
            ),
        ),
    ])
}

fn font_field(
    this: &WeakEntity<Workspace>,
    picker: &FontSelect,
    slot: fn(&mut Settings) -> &mut Option<String>,
) -> SettingField<SharedString> {
    let render_picker = picker.clone();
    let reset_picker = picker.clone();
    let get = this.clone();
    let set = this.clone();

    SettingField::render(move |_, _, _| {
        Select::new(&render_picker)
            .w(px(220.))
            .menu_max_h(px(320.))
            .placeholder("Theme default")
            .search_placeholder("Search fonts")
    })
    .on_reset(
        move |cx| slot(&mut current(&get, cx)).is_some(),
        move |window, cx| {
            reset_picker.update(cx, |picker, cx| picker.set_selected_index(None, window, cx));
            edit(&set, cx, |settings| *slot(settings) = None);
        },
    )
}

fn size_field(
    this: &WeakEntity<Workspace>,
    effective: fn(&gpui_component::Theme) -> Pixels,
    slot: fn(&mut Settings) -> &mut Option<f32>,
) -> SettingField<f64> {
    let get = this.clone();
    let set = this.clone();
    let dirty = this.clone();
    let reset = this.clone();
    let options = NumberFieldOptions {
        min: MIN_FONT_SIZE,
        max: MAX_FONT_SIZE,
        step: 1.,
    };

    SettingField::number_input(
        options,
        move |cx| {
            slot(&mut current(&get, cx))
                .map_or_else(|| f32::from(effective(cx.theme())), |size| size) as f64
        },
        move |size, cx| edit(&set, cx, |settings| *slot(settings) = Some(size as f32)),
    )
    .on_reset(
        move |cx| slot(&mut current(&dirty, cx)).is_some(),
        move |_, cx| edit(&reset, cx, |settings| *slot(settings) = None),
    )
}

fn indent_width_field(this: &WeakEntity<Workspace>) -> SettingField<f64> {
    let get = this.clone();
    let set = this.clone();
    SettingField::number_input(
        NumberFieldOptions {
            min: MIN_INDENT_WIDTH as f64,
            max: MAX_INDENT_WIDTH as f64,
            step: 1.,
        },
        move |cx| {
            current(&get, cx)
                .indent_width
                .clamp(MIN_INDENT_WIDTH, MAX_INDENT_WIDTH) as f64
        },
        move |width, cx| {
            let width = width.round() as usize;
            _ = set.update(cx, |workspace, cx| workspace.set_indent_width(width, cx));
        },
    )
    .default_value(DEFAULT_INDENT_WIDTH as f64)
}

fn window_group(this: &WeakEntity<Workspace>) -> SettingGroup {
    let (get_menu, set_menu) = (this.clone(), this.clone());
    let menu_style = SettingField::dropdown(
        vec![
            ("icons".into(), "Icons".into()),
            ("text".into(), "Text menu".into()),
        ],
        move |cx| match current(&get_menu, cx).menu_style {
            MenuStyle::Icons => "icons".into(),
            MenuStyle::Text => "text".into(),
        },
        move |mode: SharedString, cx| {
            let mode = match mode.as_ref() {
                "text" => MenuStyle::Text,
                _ => MenuStyle::Icons,
            };
            _ = set_menu.update(cx, |workspace, cx| workspace.set_menu_style(mode, cx));
        },
    )
    .default_value("text");

    SettingGroup::new().title("Window").item(
        SettingItem::new("Title bar menu", menu_style)
            .description("Show icon buttons or a text menu bar"),
    )
}

fn general_groups(this: &WeakEntity<Workspace>) -> [SettingGroup; 3] {
    let indent_width = indent_width_field(this);
    let (get_mode, set_mode) = (this.clone(), this.clone());
    let tab_colors = SettingField::dropdown(
        vec![
            ("theme".into(), "Theme".into()),
            ("language".into(), "By language".into()),
            ("off".into(), "Off".into()),
        ],
        move |cx| match current(&get_mode, cx).tab_color_mode {
            TabColorMode::Theme => "theme".into(),
            TabColorMode::Language => "language".into(),
            TabColorMode::Off => "off".into(),
        },
        move |mode: SharedString, cx| {
            let mode = match mode.as_ref() {
                "language" => TabColorMode::Language,
                "off" => TabColorMode::Off,
                _ => TabColorMode::Theme,
            };
            _ = set_mode.update(cx, |workspace, cx| workspace.set_tab_color_mode(mode, cx));
        },
    )
    .default_value("theme");

    let (get_hidden, set_hidden) = (this.clone(), this.clone());
    let hidden = SettingField::switch(
        move |cx| current(&get_hidden, cx).show_hidden_files,
        move |show, cx| {
            _ = set_hidden.update(cx, |workspace, cx| workspace.set_show_hidden(show, cx));
        },
    )
    .default_value(false);

    let (get_wrap, set_wrap) = (this.clone(), this.clone());
    let wrap = SettingField::switch(
        move |cx| current(&get_wrap, cx).word_wrap,
        move |wrap, cx| {
            _ = set_wrap.update(cx, |workspace, cx| workspace.set_word_wrap(wrap, cx));
        },
    )
    .default_value(false);

    let (get_minimap, set_minimap) = (this.clone(), this.clone());
    let minimap = SettingField::switch(
        move |cx| current(&get_minimap, cx).show_minimap,
        move |show, cx| {
            _ = set_minimap.update(cx, |workspace, cx| workspace.set_show_minimap(show, cx));
        },
    )
    .default_value(true);

    let (get_swatches, set_swatches) = (this.clone(), this.clone());
    let swatches = SettingField::switch(
        move |cx| current(&get_swatches, cx).color_swatches,
        move |show, cx| {
            _ = set_swatches.update(cx, |workspace, cx| workspace.set_color_swatches(show, cx));
        },
    )
    .default_value(true);

    let (get_trim, set_trim) = (this.clone(), this.clone());
    let trim = SettingField::switch(
        move |cx| current(&get_trim, cx).trim_whitespace_on_save,
        move |trim, cx| {
            _ = set_trim.update(cx, |workspace, _| {
                workspace.settings.trim_whitespace_on_save = trim;
                workspace.save_settings();
            });
        },
    )
    .default_value(false);

    let (get_complete, set_complete) = (this.clone(), this.clone());
    let complete = SettingField::switch(
        move |cx| current(&get_complete, cx).word_complete,
        move |complete, cx| {
            _ = set_complete.update(cx, |workspace, _| {
                workspace.settings.word_complete = complete;
                workspace.save_settings();
            });
        },
    )
    .default_value(true);

    let (get_restore, set_restore) = (this.clone(), this.clone());
    let restore = SettingField::switch(
        move |cx| current(&get_restore, cx).restore_session,
        move |restore, cx| {
            _ = set_restore.update(cx, |workspace, cx| {
                workspace.set_restore_session(restore, cx)
            });
        },
    )
    .default_value(true);

    [
        SettingGroup::new()
            .title("Editor")
            .item(
                SettingItem::new("Tab width", indent_width).description(
                    "Spaces per indentation level and how wide a tab is drawn. Files with their own indentation keep it",
                ),
            )
            .item(SettingItem::new("Word wrap", wrap))
            .item(SettingItem::new("Minimap", minimap))
            .item(SettingItem::new("Color swatches", swatches).description("Click one to pick a new color"))
            .item(SettingItem::new("Word completion", complete).description("Press Tab to accept a suggestion"))
            .item(
                SettingItem::new("Trim whitespace on save", trim)
                    .description("Also adds a final newline. Markdown keeps trailing spaces"),
            )
            .item(
                SettingItem::new("Restore last session", restore)
                    .description("Reopens your tabs, unsaved edits included, when AgentCode starts without files"),
            ),
        SettingGroup::new().title("Tabs").item(SettingItem::new("Tab colors", tab_colors)),
        SettingGroup::new()
            .title("Sidebar")
            .item(SettingItem::new("Show hidden files", hidden)),
    ]
}

fn ai_page(this: &WeakEntity<Workspace>) -> SettingPage {
    let (get_enabled, set_enabled) = (this.clone(), this.clone());
    let enabled = SettingField::switch(
        move |cx| current(&get_enabled, cx).ai.enabled,
        move |enabled, cx| edit_ai(&set_enabled, cx, |ai| ai.enabled = enabled),
    )
    .default_value(false);

    let (get_url, set_url) = (this.clone(), this.clone());
    let base_url = SettingField::input(
        move |cx| current(&get_url, cx).ai.base_url.clone().into(),
        move |url: SharedString, cx| {
            edit_ai(&set_url, cx, |ai| {
                ai.base_url = url.as_ref().trim().to_string()
            })
        },
    )
    .default_value(DEFAULT_BASE_URL);

    let (get_chat, set_chat) = (this.clone(), this.clone());
    let chat_model = SettingField::input(
        move |cx| {
            current(&get_chat, cx)
                .ai
                .chat_model
                .clone()
                .unwrap_or_default()
                .into()
        },
        move |model: SharedString, cx| {
            let model = model.as_ref().trim().to_string();
            edit_ai(&set_chat, cx, |ai| {
                ai.chat_model = (!model.is_empty()).then_some(model);
            });
        },
    );

    let (get_completion, set_completion) = (this.clone(), this.clone());
    let completion_model = SettingField::input(
        move |cx| {
            current(&get_completion, cx)
                .ai
                .completion_model
                .clone()
                .unwrap_or_default()
                .into()
        },
        move |model: SharedString, cx| {
            let model = model.as_ref().trim().to_string();
            edit_ai(&set_completion, cx, |ai| {
                ai.completion_model = (!model.is_empty()).then_some(model);
            });
        },
    );

    let (get_inline, set_inline) = (this.clone(), this.clone());
    let inline_completions = SettingField::switch(
        move |cx| current(&get_inline, cx).ai.inline_completions,
        move |value, cx| edit_ai(&set_inline, cx, |ai| ai.inline_completions = value),
    )
    .default_value(true);

    let (get_mode, set_mode) = (this.clone(), this.clone());
    let completion_mode = SettingField::dropdown(
        vec![
            ("auto".into(), "Auto".into()),
            ("fim".into(), "FIM (/completions)".into()),
            ("chat".into(), "Chat (/chat/completions)".into()),
        ],
        move |cx| match current(&get_mode, cx).ai.completion_mode {
            CompletionMode::Auto => "auto".into(),
            CompletionMode::Fim => "fim".into(),
            CompletionMode::Chat => "chat".into(),
        },
        move |mode: SharedString, cx| {
            let mode = match mode.as_ref() {
                "fim" => CompletionMode::Fim,
                "chat" => CompletionMode::Chat,
                _ => CompletionMode::Auto,
            };
            edit_ai(&set_mode, cx, |ai| ai.completion_mode = mode);
        },
    )
    .default_value("auto");

    let (get_debounce, set_debounce) = (this.clone(), this.clone());
    let debounce = SettingField::number_input(
        NumberFieldOptions {
            min: 50.,
            max: 5000.,
            step: 50.,
        },
        move |cx| current(&get_debounce, cx).ai.completion_debounce_ms as f64,
        move |value, cx| {
            edit_ai(&set_debounce, cx, |ai| {
                ai.completion_debounce_ms = (value as u64).clamp(50, 5000)
            })
        },
    )
    .default_value(300.0);

    let (get_timeout, set_timeout) = (this.clone(), this.clone());
    let timeout = SettingField::number_input(
        NumberFieldOptions {
            min: 100.,
            max: 30000.,
            step: 100.,
        },
        move |cx| current(&get_timeout, cx).ai.completion_timeout_ms as f64,
        move |value, cx| {
            edit_ai(&set_timeout, cx, |ai| {
                ai.completion_timeout_ms = (value as u64).clamp(100, 30000)
            })
        },
    )
    .default_value(1500.0);

    SettingPage::new("AI").groups([
        SettingGroup::new().title("Local model").items([
            SettingItem::new("Enable AI", enabled).description(
                "Inline completions and the agent contact this server only while it is on",
            ),
            SettingItem::new("Endpoint", base_url).description(
                "OpenAI-compatible base URL. Ollama's default is http://localhost:11434/v1",
            ),
        ]),
        SettingGroup::new().title("Models").items([
            SettingItem::new("Chat model", chat_model).description(
                "Instruction and tool-calling model. Empty uses the server's first model",
            ),
            SettingItem::new("Completion model", completion_model).description(
                "Smaller model for inline suggestions. Empty falls back to the chat model",
            ),
        ]),
        SettingGroup::new().title("Inline completions").items([
            SettingItem::new("AI inline completions", inline_completions).description(
                "Show ghost-text suggestions in code files; Tab accepts, Escape dismisses",
            ),
            SettingItem::new("Completion mode", completion_mode)
                .description("Auto tries FIM (/completions) then falls back to chat"),
            SettingItem::new("Debounce (ms)", debounce)
                .description("Pause after typing before requesting a suggestion"),
            SettingItem::new("Timeout (ms)", timeout)
                .description("Give up on a slow local model after this long"),
        ]),
        SettingGroup::new()
            .title("Connection")
            .items([
                SettingItem::new("Test connection", test_connection_field(this))
                    .description("Check that the server answers and see which models it offers"),
            ]),
    ])
}

fn edit_ai(this: &WeakEntity<Workspace>, cx: &mut App, change: impl FnOnce(&mut AiSettings)) {
    _ = this.update(cx, |workspace, cx| workspace.update_ai_settings(cx, change));
}

fn test_connection_field(this: &WeakEntity<Workspace>) -> SettingField<SharedString> {
    let this = this.clone();
    SettingField::render(move |_, _, _| {
        let this = this.clone();
        Button::new("ai-test-connection")
            .outline()
            .small()
            .label("Test Connection")
            .on_click(move |_, window, cx| test_connection(&this, window, cx))
    })
}

/// Asks the configured server for its model list and reports the outcome once,
/// as a notification, rather than leaving a status line to go stale.
fn test_connection(this: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let client = match this.upgrade() {
        Some(workspace) => workspace.read(cx).ai_client.clone(),
        None => Err(LlmError::Config("AgentCode's window is closing.".into())),
    };
    let client = match client {
        Ok(client) => client,
        Err(err) => {
            window.push_notification(Notification::error(err.to_string()).title("AI"), cx);
            return;
        }
    };

    let base = client.base_url().to_string();
    let handle = window.window_handle();
    window.push_notification(
        Notification::info(format!("Checking {base}…")).title("AI"),
        cx,
    );

    cx.spawn(async move |cx| {
        let result = client.list_models().await;
        _ = handle.update(cx, |_, window, cx| {
            let note = match result {
                Ok(models) if models.is_empty() => Notification::warning(format!(
                    "Connected to {base}, but the server listed no models."
                )),
                Ok(models) => {
                    let shown = models.iter().take(4).cloned().collect::<Vec<_>>();
                    let remaining = models.len().saturating_sub(shown.len());
                    let listed = shown.join(", ");
                    let more = if remaining > 0 {
                        format!(", and {remaining} more")
                    } else {
                        String::new()
                    };
                    Notification::success(format!("Connected to {base}. Models: {listed}{more}"))
                }
                Err(err) => Notification::error(err.to_string()),
            };
            window.push_notification(note.title("AI"), cx);
        });
    })
    .detach();
}
