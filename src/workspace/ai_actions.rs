//! AI code actions (Explain / Fix via the chat agent, on-demand review) and
//! the model-produced diagnostics they install.

use std::rc::Rc;

use anyhow::Result;
use gpui::*;
use gpui_base::input::{Diagnostic, DiagnosticSeverity};
use gpui_component::input::{CodeActionProvider, EditorState, Position, RopeExt as _};
use lsp_types::{CodeAction, CodeActionKind};

use super::Workspace;
use super::agent_panel::AgentItem;
use super::buffer::BufferId;
use crate::llm::ChatMessage;

const EXPLAIN: &str = "Explain selection with AI";
const FIX: &str = "Fix selection with AI";
const REVIEW: &str = "Review file with AI";

actions!(agentcode, [ReviewFileWithAi]);

pub(super) fn enable(editor: &mut EditorState, id: BufferId, workspace: WeakEntity<Workspace>) {
    editor
        .lsp_mut()
        .code_action_providers
        .push(Rc::new(AiCodeActions { workspace, id }));
}

struct AiCodeActions {
    workspace: WeakEntity<Workspace>,
    #[allow(dead_code)]
    id: BufferId,
}

fn action(title: &str) -> CodeAction {
    CodeAction {
        title: title.to_string(),
        kind: Some(CodeActionKind::REFACTOR),
        ..Default::default()
    }
}

impl CodeActionProvider for AiCodeActions {
    fn id(&self) -> SharedString {
        "agentcode-ai".into()
    }

    fn code_actions(
        &self,
        _state: Entity<EditorState>,
        range: std::ops::Range<usize>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<CodeAction>>> {
        let enabled = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).settings.ai.enabled);
        let mut actions = Vec::new();
        if enabled {
            if !range.is_empty() {
                actions.push(action(EXPLAIN));
                actions.push(action(FIX));
            }
            actions.push(action(REVIEW));
        }
        Task::ready(Ok(actions))
    }

    fn perform_code_action(
        &self,
        state: Entity<EditorState>,
        action: CodeAction,
        _push_to_history: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Task::ready(Ok(()));
        };
        let selected = state.read(cx).selected_text().to_string();
        workspace.update(cx, |workspace, cx| match action.title.as_str() {
            EXPLAIN => workspace.explain_selection(selected, false, window, cx),
            FIX => workspace.explain_selection(selected, true, window, cx),
            REVIEW => workspace.review_active_file(window, cx),
            _ => {}
        });
        Task::ready(Ok(()))
    }
}

/// One issue returned by the review prompt.
#[derive(Debug, Clone, serde::Deserialize)]
pub(super) struct AiDiagnostic {
    pub line: usize,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub severity: String,
}

/// Extracts the JSON array from a model reply, tolerating a markdown fence or
/// a sentence of prose around it. Malformed replies become no diagnostics
/// rather than an error dialog.
pub(super) fn parse_ai_diagnostics(raw: &str) -> Vec<AiDiagnostic> {
    let Some(start) = raw.find('[') else {
        return Vec::new();
    };
    let Some(end) = raw.rfind(']') else {
        return Vec::new();
    };
    if end <= start {
        return Vec::new();
    }
    serde_json::from_str::<Vec<AiDiagnostic>>(&raw[start..=end])
        .unwrap_or_default()
        .into_iter()
        .filter(|diagnostic| !diagnostic.message.trim().is_empty())
        .collect()
}

impl Workspace {
    pub(super) fn review_file_action(
        &mut self,
        _: &ReviewFileWithAi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.review_active_file(window, cx);
    }

    /// Asks the chat model for issues in the active file, then installs them
    /// as editor diagnostics. Explicitly on demand; never runs after an edit.
    pub(super) fn review_active_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(buffer) = self.buffers.get(self.active) else {
            return;
        };
        let id = buffer.id;
        let path = buffer
            .document
            .path()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "untitled".into());
        let language = buffer.document.language().id.to_string();
        let text: String = buffer
            .editor
            .read(cx)
            .value()
            .chars()
            .take(16_000)
            .collect();
        let client = match self.ai_client.clone() {
            Ok(client) => client,
            Err(err) => {
                self.agent
                    .items
                    .push(AgentItem::Error(format!("AI unavailable: {err}")));
                cx.notify();
                return;
            }
        };
        if !self.settings.ai.enabled {
            self.agent
                .items
                .push(AgentItem::Error("AI is disabled in Settings.".into()));
            cx.notify();
            return;
        }

        self.agent_panel_open = true;
        self.agent
            .items
            .push(AgentItem::Status("Reviewing file with AI...".into()));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let messages = [
                ChatMessage::system(REVIEW_PROMPT),
                ChatMessage::user(format!("File: {path}\nLanguage: {language}\n\n{text}")),
            ];
            let result = client.chat(&messages, &[]).await;
            _ = this.update_in(cx, |workspace, _window, cx| {
                match result {
                    Ok(completion) => {
                        let raw = completion
                            .choices
                            .first()
                            .and_then(|choice| choice.message.content.clone())
                            .unwrap_or_default();
                        let parsed = parse_ai_diagnostics(&raw);
                        let count = workspace.apply_ai_diagnostics(id, parsed, cx);
                        workspace.agent.items.push(AgentItem::Status(format!(
                            "AI review: {count} diagnostic(s)."
                        )));
                    }
                    Err(err) => {
                        workspace
                            .agent
                            .items
                            .push(AgentItem::Error(format!("AI review failed: {err}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_ai_diagnostics(
        &mut self,
        id: BufferId,
        diagnostics: Vec<AiDiagnostic>,
        cx: &mut Context<Self>,
    ) -> usize {
        let Some(buffer) = self.buffer_mut(id) else {
            return 0;
        };
        buffer.editor.update(cx, |state, cx| {
            let text = state.text().clone();
            let line_count = text.lines_len();
            let mut installed = Vec::new();
            for diagnostic in diagnostics {
                if line_count == 0 {
                    break;
                }
                let line = diagnostic.line.saturating_sub(1).min(line_count - 1);
                let line_text = text.slice_line(line).to_string();
                let chars = line_text.chars().count() as u32;
                let severity = match diagnostic.severity.to_ascii_lowercase().as_str() {
                    "error" => DiagnosticSeverity::Error,
                    "warning" => DiagnosticSeverity::Warning,
                    _ => DiagnosticSeverity::Info,
                };
                installed.push(
                    Diagnostic::new(
                        Position::new(line as u32, 0)..Position::new(line as u32, chars),
                        diagnostic.message,
                    )
                    .with_severity(severity)
                    .with_source("AI"),
                );
            }
            let count = installed.len();
            if let Some(set) = state.diagnostics_mut() {
                set.reset(&text);
                set.extend(installed);
            }
            cx.notify();
            count
        })
    }

    /// Opens the agent panel and starts a turn about the current selection.
    pub(super) fn explain_selection(
        &mut self,
        selection: String,
        fix: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selection.trim().is_empty() {
            return;
        }
        let (path, language) = self
            .buffers
            .get(self.active)
            .map(|buffer| {
                (
                    buffer
                        .document
                        .path()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "untitled".into()),
                    buffer.document.language().id.to_string(),
                )
            })
            .unwrap_or_else(|| ("untitled".into(), "text".into()));
        let prompt = if fix {
            format!(
                "Fix the following {language} selection in {path}. Inspect the file, then use propose_edit with the exact current text and the smallest edits that solve the problem. Keep unrelated code unchanged.\n\n```{language}\n{selection}\n```"
            )
        } else {
            format!(
                "Explain the following {language} selection from {path}. Focus on what it does, its assumptions, and anything surprising.\n\n```{language}\n{selection}\n```"
            )
        };
        self.agent_panel_open = true;
        self.begin_agent_turn(prompt, window, cx);
        cx.notify();
    }
}

const REVIEW_PROMPT: &str = "You are a careful code reviewer. Reply with ONLY a JSON array (no markdown fences, no prose). Each item is {\"line\": <1-based line number>, \"severity\": \"error\"|\"warning\"|\"info\", \"message\": \"<short, actionable issue>\"}. Only report real problems visible in the supplied text. If there are none, reply [].";

#[cfg(test)]
mod tests {
    use super::parse_ai_diagnostics;

    #[test]
    fn parses_a_fenced_json_array() {
        let raw =
            "```json\n[{\"line\": 3, \"severity\": \"warning\", \"message\": \"unused\"}]\n```";
        let parsed = parse_ai_diagnostics(raw);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].line, 3);
        assert_eq!(parsed[0].message, "unused");
    }

    #[test]
    fn tolerates_prose_and_ignores_empty_messages() {
        let raw =
            "Here you go: [{\"line\":1,\"message\":\"\"},{\"line\":2,\"message\":\"broken\"}] done";
        let parsed = parse_ai_diagnostics(raw);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].line, 2);
    }

    #[test]
    fn malformed_or_missing_arrays_are_empty() {
        assert!(parse_ai_diagnostics("no issues").is_empty());
        assert!(parse_ai_diagnostics("[not json]").is_empty());
        assert!(parse_ai_diagnostics("[]").is_empty());
    }
}
