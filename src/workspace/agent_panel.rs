use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};

use super::Workspace;
use super::ai_actions::ReviewFileWithAi;
use crate::agent::{self, ToolMode};
use crate::llm::{ChatMessage, LlmError};
use crate::sidebar::AgentMark;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProposalStatus {
    Pending,
    Accepted,
    Rejected,
    Stale,
}

#[derive(Debug, Clone)]
pub(super) struct ProposalState {
    pub id: u64,
    pub proposal: crate::agent::EditProposal,
    pub status: ProposalStatus,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandStatus {
    Pending,
    Running,
    Done,
    Failed,
    Rejected,
    Cancelled,
}

#[derive(Debug, Clone)]
pub(super) struct CommandState {
    pub id: u64,
    pub command: String,
    pub reason: String,
    pub status: CommandStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandDecision {
    Approved,
    Rejected,
}

/// The live side of one approval prompt. Dropping this sender without a
/// decision cancels the command and unblocks the agent loop.
pub(super) struct PendingCommand {
    pub id: u64,
    pub decision: futures::channel::oneshot::Sender<CommandDecision>,
}

#[derive(Debug, Clone)]
pub(super) enum AgentItem {
    User(String),
    Assistant(String),
    Tool {
        name: String,
        summary: String,
        detail: String,
        ok: bool,
    },
    Proposal(ProposalState),
    Command(CommandState),
    Error(String),
    Status(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentRunState {
    Idle,
    Running,
}

pub(super) struct AgentPanelState {
    pub input: Entity<InputState>,
    pub items: Vec<AgentItem>,
    pub run_state: AgentRunState,
    pub cancel: Option<Arc<AtomicBool>>,
    pub tool_mode: Option<ToolMode>,
    pub models: Vec<String>,
    pub models_loading: bool,
    pub next_proposal_id: u64,
    pub next_command_id: u64,
    pub pending_command: Option<PendingCommand>,
}

impl AgentPanelState {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_placeholder(
                "Ask the agent about this project... (Enter to send)",
                window,
                cx,
            );
            state
        });
        Self {
            input,
            items: vec![AgentItem::Status(
                "Agent is ready. Tools: list_files, read_file, search_files, find_relevant_files, run_command (each command needs approval), propose_edit (edits need approval).".into(),
            )],
            run_state: AgentRunState::Idle,
            cancel: None,
            tool_mode: None,
            models: Vec::new(),
            models_loading: false,
            next_proposal_id: 1,
            next_command_id: 1,
            pending_command: None,
        }
    }
}

actions!(
    agentcode,
    [ToggleAgentPanel, NewAgentChat, StopAgent, SendAgentPrompt]
);

pub(super) fn init(cx: &mut App) {
    cx.bind_keys([crate::kb(
        "secondary-shift-a",
        ToggleAgentPanel,
        Some(super::KEY_CONTEXT),
        cx,
    )]);
}

pub(super) fn paths_match(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
impl Workspace {
    pub(super) fn accept_agent_proposal(
        &mut self,
        proposal_id: u64,
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((idx, proposal)) =
            self.agent
                .items
                .iter()
                .enumerate()
                .find_map(|(i, item)| match item {
                    AgentItem::Proposal(p) if p.id == proposal_id => Some((i, p.proposal.clone())),
                    _ => None,
                })
        else {
            return;
        };
        let Some(root) = self.agent_root(cx) else {
            self.set_proposal_status(
                idx,
                ProposalStatus::Stale,
                Some("No workspace root.".into()),
                cx,
            );
            return;
        };

        match proposal.kind {
            agent::ProposalKind::Edit => {
                let path = match agent::resolve_existing(&root, &proposal.path) {
                    Ok(p) => p,
                    Err(e) => {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Stale,
                            Some(format!("Path error: {e}")),
                            cx,
                        );
                        return;
                    }
                };
                let current = if let Some(buf) = self
                    .buffers
                    .iter()
                    .find(|b| b.document.path().is_some_and(|p| paths_match(p, &path)))
                {
                    buf.editor.read(cx).value().to_string()
                } else {
                    match std::fs::read_to_string(&path) {
                        Ok(t) => crate::text_format::normalize(t),
                        Err(e) => {
                            self.set_proposal_status(
                                idx,
                                ProposalStatus::Stale,
                                Some(format!("Couldn't read file: {e}")),
                                cx,
                            );
                            return;
                        }
                    }
                };
                if agent::hash_text(&current) != proposal.base_hash || current != proposal.base_text
                {
                    self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some("File changed since proposal was created.".into()),
                        cx,
                    );
                    return;
                }
                if let Some(pos) = self
                    .buffers
                    .iter()
                    .position(|b| b.document.path().is_some_and(|p| paths_match(p, &path)))
                {
                    let id = self.buffers[pos].id;
                    let was_clean = !self.buffers[pos].document.is_dirty();
                    let editor = self.buffers[pos].editor.clone();
                    editor.update(cx, |state, cx| {
                        let len = state.value().len();
                        state.set_selected_range(0..len, cx);
                        state.replace(proposal.new_text.clone(), window, cx);
                    });
                    let ranges =
                        crate::diff::changed_ranges(&proposal.base_text, &proposal.new_text);
                    let tint = cx.theme().success.opacity(0.16);
                    self.buffers[pos].set_agent_change_highlight(ranges, tint, cx);
                    self.activate(pos, window, cx);
                    if save && was_clean {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Accepted,
                            Some("Applied and saved.".into()),
                            cx,
                        );
                        // Save after this effect cycle so the editor's change
                        // event bumps the document revision first; otherwise
                        // the write records the pre-edit revision and the tab
                        // stays marked dirty.
                        cx.defer_in(window, move |this, window, cx| {
                            this.save_then(id, None, window, cx)
                        });
                    } else if save {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Accepted,
                            Some("Applied (buffer had unsaved edits, so it was not saved).".into()),
                            cx,
                        );
                    } else {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Accepted,
                            Some("Applied to open buffer (unsaved).".into()),
                            cx,
                        );
                    }
                    return;
                }
                match crate::document::write_text(
                    &path,
                    &proposal.new_text,
                    crate::text_format::LineEnding::default(),
                ) {
                    Ok(()) => self.set_proposal_status(
                        idx,
                        ProposalStatus::Accepted,
                        Some("Applied to file on disk.".into()),
                        cx,
                    ),
                    Err(e) => self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some(format!("Write failed: {e}")),
                        cx,
                    ),
                }
            }
            agent::ProposalKind::CreateFile => {
                let rel_path = std::path::PathBuf::from(&proposal.path);
                let joined = if rel_path.is_absolute() {
                    rel_path
                } else {
                    root.join(&rel_path)
                };
                let Some(parent) = joined.parent() else {
                    self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some("Invalid file path.".into()),
                        cx,
                    );
                    return;
                };
                let parent = match parent.canonicalize() {
                    Ok(p) => p,
                    Err(e) => {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Stale,
                            Some(format!("Parent directory unavailable: {e}")),
                            cx,
                        );
                        return;
                    }
                };
                let root_canon = match root.canonicalize() {
                    Ok(p) => p,
                    Err(e) => {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Stale,
                            Some(format!("Workspace root unavailable: {e}")),
                            cx,
                        );
                        return;
                    }
                };
                if !parent.starts_with(&root_canon) {
                    self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some("Path escapes workspace root.".into()),
                        cx,
                    );
                    return;
                }
                let Some(name) = joined.file_name() else {
                    self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some("Invalid file path.".into()),
                        cx,
                    );
                    return;
                };
                let path = parent.join(name);
                if path.exists()
                    || self
                        .buffers
                        .iter()
                        .any(|b| b.document.path().is_some_and(|p| paths_match(p, &path)))
                {
                    self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some("File already exists.".into()),
                        cx,
                    );
                    return;
                }
                match crate::document::write_text(
                    &path,
                    &proposal.new_text,
                    crate::text_format::LineEnding::default(),
                ) {
                    Ok(()) => {
                        self.open_path(path, false, window, cx);
                        // re-find proposal index
                        if let Some((i, _)) =
                            self.agent
                                .items
                                .iter()
                                .enumerate()
                                .find_map(|(i, item)| match item {
                                    AgentItem::Proposal(p) if p.id == proposal_id => Some((i, ())),
                                    _ => None,
                                })
                        {
                            self.set_proposal_status(
                                i,
                                ProposalStatus::Accepted,
                                Some("Created file and opened it.".into()),
                                cx,
                            );
                        }
                    }
                    Err(e) => self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some(format!("Write failed: {e}")),
                        cx,
                    ),
                }
            }
            agent::ProposalKind::DeleteFile => {
                let path = match agent::resolve_existing(&root, &proposal.path) {
                    Ok(p) => p,
                    Err(e) => {
                        self.set_proposal_status(
                            idx,
                            ProposalStatus::Stale,
                            Some(format!("Path error: {e}")),
                            cx,
                        );
                        return;
                    }
                };
                let current = if let Some(buf) = self
                    .buffers
                    .iter()
                    .find(|b| b.document.path() == Some(path.as_path()))
                {
                    buf.editor.read(cx).value().to_string()
                } else {
                    match std::fs::read_to_string(&path) {
                        Ok(t) => crate::text_format::normalize(t),
                        Err(e) => {
                            self.set_proposal_status(
                                idx,
                                ProposalStatus::Stale,
                                Some(format!("Couldn't read file: {e}")),
                                cx,
                            );
                            return;
                        }
                    }
                };
                if agent::hash_text(&current) != proposal.base_hash || current != proposal.base_text
                {
                    self.set_proposal_status(
                        idx,
                        ProposalStatus::Stale,
                        Some("File changed since proposal was created.".into()),
                        cx,
                    );
                    return;
                }
                if let Some(pos) = self
                    .buffers
                    .iter()
                    .position(|b| b.document.path().is_some_and(|p| paths_match(p, &path)))
                {
                    self.remove_buffer(self.buffers[pos].id, window, cx);
                    // Re-find index for status update after potential item shifts? keep by id.
                }
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        // find proposal index again (items may be unchanged, but safe)
                        if let Some((i, _)) =
                            self.agent
                                .items
                                .iter()
                                .enumerate()
                                .find_map(|(i, item)| match item {
                                    AgentItem::Proposal(p) if p.id == proposal_id => Some((i, ())),
                                    _ => None,
                                })
                        {
                            self.set_proposal_status(
                                i,
                                ProposalStatus::Accepted,
                                Some("Deleted file.".into()),
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        if let Some((i, _)) =
                            self.agent
                                .items
                                .iter()
                                .enumerate()
                                .find_map(|(i, item)| match item {
                                    AgentItem::Proposal(p) if p.id == proposal_id => Some((i, ())),
                                    _ => None,
                                })
                        {
                            self.set_proposal_status(
                                i,
                                ProposalStatus::Stale,
                                Some(format!("Delete failed: {e}")),
                                cx,
                            );
                        }
                    }
                }
            }
        }
    }

    /// Applies every pending proposal it can. Proposals whose base changed
    /// become stale and stay for review; the rest are applied in turn.
    pub(super) fn accept_all_agent_proposals(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids: Vec<u64> = self
            .agent
            .items
            .iter()
            .filter_map(|item| match item {
                AgentItem::Proposal(p) if p.status == ProposalStatus::Pending => Some(p.id),
                _ => None,
            })
            .collect();
        if ids.is_empty() {
            return;
        }
        for id in &ids {
            self.accept_agent_proposal(*id, false, window, cx);
        }
        let mut applied = 0usize;
        let mut stale = 0usize;
        let mut pending = 0usize;
        for item in &self.agent.items {
            let AgentItem::Proposal(p) = item else {
                continue;
            };
            if !ids.contains(&p.id) {
                continue;
            }
            match p.status {
                ProposalStatus::Accepted => applied += 1,
                ProposalStatus::Stale => stale += 1,
                ProposalStatus::Pending => pending += 1,
                ProposalStatus::Rejected => {}
            }
        }
        self.agent.items.push(AgentItem::Status(format!(
            "Accept all: applied {applied}; {pending} pending; {stale} need review."
        )));
        cx.notify();
    }

    pub(super) fn reject_agent_proposal(&mut self, proposal_id: u64, cx: &mut Context<Self>) {
        if let Some((idx, _)) = self
            .agent
            .items
            .iter()
            .enumerate()
            .find_map(|(i, item)| match item {
                AgentItem::Proposal(p)
                    if p.id == proposal_id && p.status == ProposalStatus::Pending =>
                {
                    Some((i, ()))
                }
                _ => None,
            })
        {
            self.set_proposal_status(
                idx,
                ProposalStatus::Rejected,
                Some("Rejected by user.".into()),
                cx,
            );
        }
    }

    pub(super) fn open_agent_proposal_diff(
        &mut self,
        proposal_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(proposal) = self.agent.items.iter().find_map(|item| match item {
            AgentItem::Proposal(p) if p.id == proposal_id => Some(p.proposal.clone()),
            _ => None,
        }) else {
            return;
        };
        let name = std::path::Path::new(&proposal.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&proposal.path);
        self.show_comparison(
            format!("{name} (agent proposal)"),
            proposal.diff,
            window,
            cx,
        );
    }

    fn set_proposal_status(
        &mut self,
        index: usize,
        status: ProposalStatus,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let changed = if let Some(AgentItem::Proposal(p)) = self.agent.items.get_mut(index) {
            p.status = status;
            p.message = message;
            Some(p.proposal.clone())
        } else {
            None
        };
        if let Some(proposal) = changed {
            self.refresh_agent_mark_for(&proposal, cx);
        }
        cx.notify();
    }

    /// Resolves a proposal's relative path the same way the sidebar names rows.
    fn proposal_path(root: &Path, rel: &str) -> PathBuf {
        let path = PathBuf::from(rel);
        let joined = if path.is_absolute() {
            path
        } else {
            root.join(path)
        };
        joined.canonicalize().unwrap_or(joined)
    }

    /// Recomputes the mark for one file from every proposal that targets it,
    /// so rejecting or applying one proposal does not hide another.
    fn refresh_agent_mark_for(&mut self, proposal: &agent::EditProposal, cx: &mut Context<Self>) {
        let Some(root) = self.agent_root(cx) else {
            return;
        };
        let path = Self::proposal_path(&root, &proposal.path);
        let mut best: Option<AgentMark> = None;
        for item in &self.agent.items {
            let AgentItem::Proposal(p) = item else {
                continue;
            };
            if Self::proposal_path(&root, &p.proposal.path) != path {
                continue;
            }
            let mark = match p.status {
                ProposalStatus::Pending => Some(AgentMark::Proposed),
                ProposalStatus::Accepted => Some(AgentMark::Applied),
                ProposalStatus::Stale => Some(AgentMark::Stale),
                ProposalStatus::Rejected => None,
            };
            if let Some(mark) = mark {
                best = Some(best.map_or(mark, |current: AgentMark| current.max(mark)));
            }
        }
        self.stage_agent_mark_path(path, best, cx);
    }

    /// Records or clears a mark for `proposal`, then mirrors the map so the
    /// sidebar redraws.
    pub(super) fn stage_agent_mark(
        &mut self,
        root: &Path,
        proposal: &agent::EditProposal,
        mark: Option<AgentMark>,
        cx: &mut App,
    ) {
        let path = Self::proposal_path(root, &proposal.path);
        self.stage_agent_mark_path(path, mark, cx);
    }

    fn stage_agent_mark_path(&mut self, path: PathBuf, mark: Option<AgentMark>, cx: &mut App) {
        let changed = match mark {
            Some(mark) => self.agent_marks.insert(path, mark) != Some(mark),
            None => self.agent_marks.remove(&path).is_some(),
        };
        if changed {
            self.push_agent_marks(cx);
        }
    }

    pub(super) fn push_agent_marks(&mut self, cx: &mut App) {
        let marks: HashMap<PathBuf, AgentMark> = self.agent_marks.clone();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_agent_marks(marks, cx));
    }

    /// Clears marks and applied-change tints without touching files.
    pub(super) fn clear_agent_activity(&mut self, cx: &mut Context<Self>) {
        self.agent_marks.clear();
        self.push_agent_marks(cx);
        for buffer in &mut self.buffers {
            buffer.clear_agent_change_highlight(cx);
        }
    }
    pub(super) fn build_proposal_from_args(
        &mut self,
        tool_name: &str,
        args_json: &str,
        root: &std::path::Path,
        cx: &App,
    ) -> agent::ToolResult {
        let args: serde_json::Value =
            serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);

        if tool_name == "propose_edit" {
            let (rel, summary, edits) = match agent::parse_proposal_args(&args) {
                Ok(v) => v,
                Err(e) => {
                    return agent::ToolResult {
                        ok: false,
                        name: "propose_edit".into(),
                        summary: format!("propose_edit: {e}"),
                        content: format!("error: {e}"),
                        proposal: None,
                    };
                }
            };
            let path = match agent::resolve_existing(root, &rel) {
                Ok(p) => p,
                Err(e) => {
                    return agent::ToolResult {
                        ok: false,
                        name: "propose_edit".into(),
                        summary: format!("propose_edit {rel}: {e}"),
                        content: format!("error: {e}"),
                        proposal: None,
                    };
                }
            };
            if path.is_dir() {
                return agent::ToolResult {
                    ok: false,
                    name: "propose_edit".into(),
                    summary: format!("propose_edit {rel}: is a directory"),
                    content: "error: is a directory".into(),
                    proposal: None,
                };
            }
            let (base_text, source_note) = if let Some(buf) = self
                .buffers
                .iter()
                .find(|b| b.document.path().is_some_and(|p| paths_match(p, &path)))
            {
                (buf.editor.read(cx).value().to_string(), "open buffer")
            } else {
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        return agent::ToolResult {
                            ok: false,
                            name: "propose_edit".into(),
                            summary: format!("propose_edit {rel}: {e}"),
                            content: format!("error: {e}"),
                            proposal: None,
                        };
                    }
                };
                if bytes.contains(&0) {
                    return agent::ToolResult {
                        ok: false,
                        name: "propose_edit".into(),
                        summary: format!("propose_edit {rel}: binary file"),
                        content: "error: binary file".into(),
                        proposal: None,
                    };
                }
                let text = match String::from_utf8(bytes) {
                    Ok(t) => t,
                    Err(_) => {
                        return agent::ToolResult {
                            ok: false,
                            name: "propose_edit".into(),
                            summary: format!("propose_edit {rel}: not UTF-8"),
                            content: "error: not UTF-8".into(),
                            proposal: None,
                        };
                    }
                };
                (crate::text_format::normalize(text), "disk")
            };
            return match agent::build_edit_proposal(&rel, &summary, &edits, &base_text) {
                Ok(proposal) => {
                    let content = format!(
                        "PROPOSAL (not applied): {rel}\nsource: {source_note}\nsummary: {summary}\nstatus: pending user review\n\n{}\n\nTell the user to Accept or Reject this proposal in the Agent panel.",
                        proposal.diff
                    );
                    agent::ToolResult {
                        ok: true,
                        name: "propose_edit".into(),
                        summary: format!("proposed edit to {rel}"),
                        content,
                        proposal: Some(proposal),
                    }
                }
                Err(e) => agent::ToolResult {
                    ok: false,
                    name: "propose_edit".into(),
                    summary: format!("propose_edit {rel}: {e}"),
                    content: format!("error: {e}"),
                    proposal: None,
                },
            };
        }

        if tool_name == "create_file" {
            let Some(rel) = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return agent::ToolResult {
                    ok: false,
                    name: "create_file".into(),
                    summary: "create_file: missing path".into(),
                    content: "error: missing path".into(),
                    proposal: None,
                };
            };
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("Create file");
            let Some(content) = args.get("content").and_then(|v| v.as_str()) else {
                return agent::ToolResult {
                    ok: false,
                    name: "create_file".into(),
                    summary: "create_file: missing content".into(),
                    content: "error: missing content".into(),
                    proposal: None,
                };
            };
            let rel_path = std::path::PathBuf::from(rel);
            let joined = if rel_path.is_absolute() {
                rel_path
            } else {
                root.join(&rel_path)
            };
            let parent = joined.parent().unwrap_or(root);
            let parent = match parent.canonicalize() {
                Ok(p) => p,
                Err(e) => {
                    return agent::ToolResult {
                        ok: false,
                        name: "create_file".into(),
                        summary: format!("create_file {rel}: {e}"),
                        content: format!("error: parent directory unavailable: {e}"),
                        proposal: None,
                    };
                }
            };
            let root_canon = match root.canonicalize() {
                Ok(p) => p,
                Err(e) => {
                    return agent::ToolResult {
                        ok: false,
                        name: "create_file".into(),
                        summary: format!("create_file: {e}"),
                        content: format!("error: workspace root unavailable: {e}"),
                        proposal: None,
                    };
                }
            };
            if !parent.starts_with(&root_canon) {
                return agent::ToolResult {
                    ok: false,
                    name: "create_file".into(),
                    summary: format!("create_file {rel}: escapes workspace root"),
                    content: "error: path escapes workspace root".into(),
                    proposal: None,
                };
            }
            let Some(name) = joined.file_name() else {
                return agent::ToolResult {
                    ok: false,
                    name: "create_file".into(),
                    summary: format!("create_file {rel}: invalid path"),
                    content: "error: invalid file path".into(),
                    proposal: None,
                };
            };
            let path = parent.join(name);
            if path.exists()
                || self
                    .buffers
                    .iter()
                    .any(|b| b.document.path() == Some(path.as_path()))
            {
                return agent::ToolResult {
                    ok: false,
                    name: "create_file".into(),
                    summary: format!("create_file {rel}: file already exists"),
                    content: "error: file already exists (use propose_edit)".into(),
                    proposal: None,
                };
            }
            let new_text = crate::text_format::normalize(content.to_string());
            let diff =
                crate::diff::unified("", &new_text, &format!("a/{rel}"), &format!("b/{rel}"))
                    .unwrap_or_else(|| "(no diff)".into());
            let proposal = agent::EditProposal {
                kind: agent::ProposalKind::CreateFile,
                path: rel.to_string(),
                summary: summary.to_string(),
                base_text: String::new(),
                new_text,
                diff: diff.clone(),
                base_hash: agent::hash_text(""),
                existed: false,
            };
            let content = format!(
                "PROPOSAL (not applied): {rel}\nsummary: {summary}\nstatus: pending user review\n\n{}\n\nTell the user to Accept or Reject this proposal in the Agent panel.",
                proposal.diff
            );
            return agent::ToolResult {
                ok: true,
                name: "create_file".into(),
                summary: format!("proposed create {rel}"),
                content,
                proposal: Some(proposal),
            };
        }

        if tool_name == "delete_file" {
            let Some(rel) = args
                .get("path")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return agent::ToolResult {
                    ok: false,
                    name: "delete_file".into(),
                    summary: "delete_file: missing path".into(),
                    content: "error: missing path".into(),
                    proposal: None,
                };
            };
            let summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("Delete file");
            let path = match agent::resolve_existing(root, rel) {
                Ok(p) => p,
                Err(e) => {
                    return agent::ToolResult {
                        ok: false,
                        name: "delete_file".into(),
                        summary: format!("delete_file {rel}: {e}"),
                        content: format!("error: {e}"),
                        proposal: None,
                    };
                }
            };
            if path.is_dir() {
                return agent::ToolResult {
                    ok: false,
                    name: "delete_file".into(),
                    summary: format!("delete_file {rel}: is a directory"),
                    content: "error: refusing to delete a directory".into(),
                    proposal: None,
                };
            }
            let (base_text, source_note) = if let Some(buf) = self
                .buffers
                .iter()
                .find(|b| b.document.path() == Some(path.as_path()))
            {
                (buf.editor.read(cx).value().to_string(), "open buffer")
            } else {
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        return agent::ToolResult {
                            ok: false,
                            name: "delete_file".into(),
                            summary: format!("delete_file {rel}: {e}"),
                            content: format!("error: {e}"),
                            proposal: None,
                        };
                    }
                };
                if bytes.contains(&0) {
                    return agent::ToolResult {
                        ok: false,
                        name: "delete_file".into(),
                        summary: format!("delete_file {rel}: binary file"),
                        content: "error: binary file (v1 supports UTF-8 text only)".into(),
                        proposal: None,
                    };
                }
                let text = match String::from_utf8(bytes) {
                    Ok(t) => crate::text_format::normalize(t),
                    Err(_) => {
                        return agent::ToolResult {
                            ok: false,
                            name: "delete_file".into(),
                            summary: format!("delete_file {rel}: not UTF-8"),
                            content: "error: not UTF-8".into(),
                            proposal: None,
                        };
                    }
                };
                (text, "disk")
            };
            let diff =
                crate::diff::unified(&base_text, "", &format!("a/{rel}"), &format!("b/{rel}"))
                    .unwrap_or_else(|| "(no diff)".into());
            let proposal = agent::EditProposal {
                kind: agent::ProposalKind::DeleteFile,
                path: rel.to_string(),
                summary: summary.to_string(),
                base_text: base_text.clone(),
                new_text: String::new(),
                diff: diff.clone(),
                base_hash: agent::hash_text(&base_text),
                existed: true,
            };
            let content = format!(
                "PROPOSAL (not applied): {rel}\nsource: {source_note}\nsummary: {summary}\nstatus: pending user review\n\n{}\n\nTell the user to Accept or Reject this proposal in the Agent panel.",
                proposal.diff
            );
            return agent::ToolResult {
                ok: true,
                name: "delete_file".into(),
                summary: format!("proposed delete {rel}"),
                content,
                proposal: Some(proposal),
            };
        }

        agent::ToolResult {
            ok: false,
            name: tool_name.into(),
            summary: format!("unsupported proposal tool: {tool_name}"),
            content: format!("error: unsupported proposal tool: {tool_name}"),
            proposal: None,
        }
    }

    pub(super) fn toggle_agent_panel(
        &mut self,
        _: &ToggleAgentPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_panel_open = !self.agent_panel_open;
        if self.agent_panel_open && self.agent.models.is_empty() && !self.agent.models_loading {
            self.refresh_agent_models(window, cx);
        }
        self.schedule_session_save(cx);
        cx.notify();
    }

    pub(super) fn refresh_agent_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.models_loading {
            return;
        }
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
        self.agent.models_loading = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = client.list_models().await;
            _ = this.update_in(cx, |workspace, _window, cx| {
                workspace.agent.models_loading = false;
                match result {
                    Ok(models) => {
                        let count = models.len();
                        workspace.agent.models = models;
                        workspace
                            .agent
                            .items
                            .push(AgentItem::Status(format!("Loaded {count} model(s).")));
                    }
                    Err(err) => {
                        workspace
                            .agent
                            .items
                            .push(AgentItem::Error(format!("Could not list models: {err}")));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_agent_chat_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        let label = model
            .clone()
            .unwrap_or_else(|| "Server default".to_string());
        self.update_ai_settings(cx, |ai| ai.chat_model = model);
        self.agent
            .items
            .push(AgentItem::Status(format!("Chat model: {label}")));
        cx.notify();
    }

    pub(super) fn new_agent_chat(
        &mut self,
        _: &NewAgentChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_agent_run();
        self.agent.items.clear();
        self.agent.items.push(AgentItem::Status("New chat.".into()));
        self.clear_agent_activity(cx);
        self.agent
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    pub(super) fn stop_agent_action(
        &mut self,
        _: &StopAgent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent.run_state == AgentRunState::Running {
            self.stop_agent_run();
            self.agent.items.push(AgentItem::Status("Stopped.".into()));
            cx.notify();
        }
    }

    fn set_command_status(&mut self, id: u64, status: CommandStatus) {
        for item in &mut self.agent.items {
            if let AgentItem::Command(command) = item
                && command.id == id
            {
                command.status = status;
            }
        }
    }

    pub(super) fn approve_agent_command(&mut self, id: u64, cx: &mut Context<Self>) {
        self.resolve_agent_command(id, true, cx);
    }

    pub(super) fn reject_agent_command(&mut self, id: u64, cx: &mut Context<Self>) {
        self.resolve_agent_command(id, false, cx);
    }

    fn resolve_agent_command(&mut self, id: u64, approved: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.agent.pending_command.take() else {
            return;
        };
        if pending.id != id {
            self.agent.pending_command = Some(pending);
            return;
        }
        self.set_command_status(
            id,
            if approved {
                CommandStatus::Running
            } else {
                CommandStatus::Rejected
            },
        );
        let _ = pending.decision.send(if approved {
            CommandDecision::Approved
        } else {
            CommandDecision::Rejected
        });
        cx.notify();
    }

    fn stop_agent_run(&mut self) {
        if let Some(cancel) = self.agent.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(pending) = self.agent.pending_command.take() {
            self.set_command_status(pending.id, CommandStatus::Cancelled);
        }
        self.agent.run_state = AgentRunState::Idle;
    }

    pub(super) fn send_agent_prompt_action(
        &mut self,
        _: &SendAgentPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_agent_prompt(window, cx);
    }

    pub(super) fn send_agent_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agent.run_state == AgentRunState::Running {
            return;
        }
        let prompt = self.agent.input.read(cx).value().to_string();
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        if self.begin_agent_turn(prompt, window, cx) {
            self.agent
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    /// Starts a turn from an already-built prompt. Returns false when AI is
    /// unavailable, disabled, or there is no workspace root, after recording
    /// why in the transcript.
    pub(super) fn begin_agent_turn(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.agent.run_state == AgentRunState::Running {
            return false;
        }
        let client = match self.ai_client.clone() {
            Ok(client) => client,
            Err(err) => {
                self.agent
                    .items
                    .push(AgentItem::Error(format!("AI unavailable: {err}")));
                cx.notify();
                return false;
            }
        };
        if !self.settings.ai.enabled {
            self.agent
                .items
                .push(AgentItem::Error("AI is disabled in Settings.".into()));
            cx.notify();
            return false;
        }

        let Some(root) = self.agent_root(cx) else {
            self.agent.items.push(AgentItem::Error(
                "Open a folder or file first so the agent has a workspace root.".into(),
            ));
            cx.notify();
            return false;
        };

        self.agent.items.push(AgentItem::User(prompt.clone()));
        self.agent.items.push(AgentItem::Assistant(String::new()));
        let assistant_index = self.agent.items.len() - 1;
        self.agent.run_state = AgentRunState::Running;
        let cancel = Arc::new(AtomicBool::new(false));
        self.agent.cancel = Some(cancel.clone());
        cx.notify();

        let show_hidden = self.settings.show_hidden_files;
        let tool_mode = self.agent.tool_mode.unwrap_or(ToolMode::Native);
        let history = self.build_agent_messages(&root, tool_mode);

        cx.spawn_in(window, async move |this, cx| {
            let result = run_agent_turn(
                this.clone(),
                cx.clone(),
                AgentTurnRequest {
                    client,
                    root,
                    show_hidden,
                    mode: tool_mode,
                    messages: history,
                    cancel: cancel.clone(),
                    assistant_index,
                },
            )
            .await;
            _ = this.update_in(cx, |workspace, _window, cx| {
                let mine = workspace
                    .agent
                    .cancel
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &cancel));
                if !mine && workspace.agent.run_state == AgentRunState::Running {
                    return;
                }
                workspace.agent.cancel = None;
                workspace.agent.run_state = AgentRunState::Idle;
                match result {
                    Ok(mode_used) => {
                        workspace.agent.tool_mode = Some(mode_used);
                    }
                    Err(AgentRunError::Cancelled) => {}
                    Err(AgentRunError::Failed(msg)) => {
                        workspace.agent.items.push(AgentItem::Error(msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    fn agent_root(&self, cx: &App) -> Option<PathBuf> {
        if let Some(root) = self.sidebar.read(cx).root().map(|p| p.to_path_buf()) {
            return Some(root);
        }
        self.active_buffer()
            .document
            .path()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
    }

    fn build_agent_messages(&self, root: &std::path::Path, mode: ToolMode) -> Vec<ChatMessage> {
        let mut messages = vec![ChatMessage::system(agent::system_prompt(root, mode))];
        for item in &self.agent.items {
            match item {
                AgentItem::User(text) => messages.push(ChatMessage::user(text.clone())),
                AgentItem::Assistant(text)
                    if !text.trim().is_empty() && text != "…" && text != "Using tool..." =>
                {
                    messages.push(ChatMessage::assistant(text.clone()));
                }
                _ => {}
            }
        }
        fit_messages_to_budget(&mut messages, MAX_PROMPT_CHARS);
        messages
    }

    pub(super) fn render_agent_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.agent.run_state == AgentRunState::Running;
        let items = self.agent.items.clone();
        let input = self.agent.input.clone();
        let weak = cx.entity().downgrade();
        let current_model = self
            .settings
            .ai
            .chat_model
            .clone()
            .unwrap_or_else(|| "Server default".to_string());
        let models = self.agent.models.clone();
        let models_loading = self.agent.models_loading;
        let pending: Vec<&ProposalState> = self
            .agent
            .items
            .iter()
            .filter_map(|item| match item {
                AgentItem::Proposal(p) if p.status == ProposalStatus::Pending => Some(p),
                _ => None,
            })
            .collect();
        let pending_count = pending.len();
        let mut pending_files: Vec<&str> = Vec::new();
        for proposal in &pending {
            let path = proposal.proposal.path.as_str();
            if !pending_files.contains(&path) {
                pending_files.push(path);
            }
        }
        let pending_file_count = pending_files.len();
        let theme = cx.theme().clone();
        let groups = proposal_groups(&items);
        let mut seen_paths: Vec<String> = Vec::new();
        let mut rendered: Vec<AnyElement> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            if let (AgentItem::Proposal(p), Some(groups)) = (item, &groups) {
                if seen_paths.iter().any(|path| path == &p.proposal.path) {
                    continue;
                }
                seen_paths.push(p.proposal.path.clone());
                let indices = groups
                    .iter()
                    .find(|(path, _)| path == &p.proposal.path)
                    .map(|(_, indices)| indices)
                    .expect("a group exists for every proposal path");
                let mut group = v_flex()
                    .w_full()
                    .gap_2()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{} · {} proposal{}",
                                p.proposal.path,
                                indices.len(),
                                if indices.len() == 1 { "" } else { "s" }
                            )),
                    );
                for &index in indices {
                    group = group.child(render_agent_item(index, items[index].clone(), cx));
                }
                rendered.push(group.into_any_element());
                continue;
            }
            rendered.push(render_agent_item(i, item.clone(), cx));
        }
        let border = theme.border;

        v_flex()
            .size_full()
            .bg(theme.background)
            .border_l_1()
            .border_color(border)
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Agent"),
                    )
                    .child(
                        Button::new("agent-model")
                            .ghost()
                            .xsmall()
                            .label(if models_loading {
                                "Loading models...".to_string()
                            } else {
                                current_model.clone()
                            })
                            .dropdown_menu({
                                let weak = weak.clone();
                                let models = models.clone();
                                let current_model = current_model.clone();
                                move |mut menu, _window, _cx| {
                                    let pick = weak.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new("Server default")
                                            .checked(current_model == "Server default")
                                            .on_click(move |_, _window, cx| {
                                                _ = pick.update(cx, |this, cx| {
                                                    this.set_agent_chat_model(None, cx)
                                                });
                                            }),
                                    );
                                    for model in &models {
                                        let pick = weak.clone();
                                        let model_name = model.clone();
                                        let checked = current_model == model_name;
                                        menu = menu.item(
                                            PopupMenuItem::new(model_name.clone())
                                                .checked(checked)
                                                .on_click(move |_, _window, cx| {
                                                    _ = pick.update(cx, |this, cx| {
                                                        this.set_agent_chat_model(
                                                            Some(model_name.clone()),
                                                            cx,
                                                        )
                                                    });
                                                }),
                                        );
                                    }
                                    let refresh = weak.clone();
                                    menu.separator().item(
                                        PopupMenuItem::new("Refresh models").on_click(
                                            move |_, window, cx| {
                                                _ = refresh.update(cx, |this, cx| {
                                                    this.refresh_agent_models(window, cx)
                                                });
                                            },
                                        ),
                                    )
                                }
                            }),
                    )
                    .child(
                        Button::new("agent-review")
                            .ghost()
                            .xsmall()
                            .label("Review File")
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    _ = weak.update(cx, |this, cx| {
                                        this.review_file_action(&ReviewFileWithAi, window, cx)
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("agent-accept-all")
                            .outline()
                            .xsmall()
                            .label(if pending_file_count > 1 {
                                format!(
                                    "Accept All ({pending_count} in {pending_file_count} files)"
                                )
                            } else {
                                format!("Accept All ({pending_count})")
                            })
                            .disabled(pending_count == 0)
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    _ = weak.update(cx, |this, cx| {
                                        this.accept_all_agent_proposals(window, cx)
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("agent-new-chat")
                            .ghost()
                            .xsmall()
                            .label("New Chat")
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    _ = weak.update(cx, |this, cx| {
                                        this.new_agent_chat(&NewAgentChat, window, cx)
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("agent-stop")
                            .ghost()
                            .xsmall()
                            .label("Stop")
                            .disabled(!running)
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    _ = weak.update(cx, |this, cx| {
                                        this.stop_agent_action(&StopAgent, window, cx)
                                    });
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .id("agent-transcript")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .child(v_flex().gap_2().children(rendered)),
            )
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&input).small().disabled(running)),
                    )
                    .child(
                        Button::new("agent-send")
                            .primary()
                            .xsmall()
                            .label(if running { "Running..." } else { "Send" })
                            .disabled(running)
                            .on_click({
                                let weak = weak.clone();
                                move |_, window, cx| {
                                    _ = weak
                                        .update(cx, |this, cx| this.send_agent_prompt(window, cx));
                                }
                            }),
                    ),
            )
    }
}

/// Groups proposal items by file, keeping first-appearance order. Returns
/// `None` when every proposal targets the same file, so single-file
/// transcripts keep their original item-by-item layout.
fn proposal_groups(items: &[AgentItem]) -> Option<Vec<(String, Vec<usize>)>> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let AgentItem::Proposal(proposal) = item else {
            continue;
        };
        match groups
            .iter_mut()
            .find(|(path, _)| path == &proposal.proposal.path)
        {
            Some((_, indices)) => indices.push(index),
            None => groups.push((proposal.proposal.path.clone(), vec![index])),
        }
    }
    (groups.len() > 1).then_some(groups)
}

fn render_agent_item(index: usize, item: AgentItem, cx: &mut Context<Workspace>) -> AnyElement {
    let theme = cx.theme().clone();
    match item {
        AgentItem::Proposal(p) => {
            let status_label = match p.status {
                ProposalStatus::Pending => "Pending (review required)",
                ProposalStatus::Accepted => "Accepted",
                ProposalStatus::Rejected => "Rejected",
                ProposalStatus::Stale => "Stale (not applied)",
            };
            let kind_label = p.proposal.kind.label();
            let color = match p.status {
                ProposalStatus::Pending => theme.warning,
                ProposalStatus::Accepted => theme.success,
                ProposalStatus::Rejected => theme.muted_foreground,
                ProposalStatus::Stale => theme.danger,
            };
            let id = p.id;
            let diff = p.proposal.diff.clone();
            let (added, removed) =
                crate::diff::line_stats(&p.proposal.base_text, &p.proposal.new_text);
            let body = format!(
                "{}\n{}{}",
                p.proposal.path,
                p.proposal.summary,
                p.message
                    .as_ref()
                    .map(|m| format!("\n{m}"))
                    .unwrap_or_default()
            );
            let mut card = v_flex()
                .id(("agent-proposal", index))
                .w_full()
                .gap_2()
                .p_2()
                .rounded(px(6.))
                .bg(theme.muted.opacity(0.25))
                .border_1()
                .border_color(color.opacity(0.35))
                .child(div().text_xs().text_color(color).child(format!(
                    "Proposal ({kind_label}): {status_label}  +{added} -{removed}"
                )))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.foreground)
                        .whitespace_normal()
                        .child(body),
                )
                .child(
                    div()
                        .id(("agent-proposal-diff", index))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .max_h(px(180.))
                        .overflow_hidden()
                        .whitespace_normal()
                        .child(diff),
                );
            if p.status == ProposalStatus::Pending {
                let view = cx.entity();
                let view_save = view.clone();
                let view_reject = view.clone();
                let view_open = view.clone();
                card = card.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new(("agent-accept", index))
                                .primary()
                                .xsmall()
                                .label("Accept")
                                .on_click(move |_, window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.accept_agent_proposal(id, false, window, cx)
                                    });
                                }),
                        )
                        .child(
                            Button::new(("agent-accept-save", index))
                                .outline()
                                .xsmall()
                                .label("Accept & Save")
                                .on_click(move |_, window, cx| {
                                    view_save.update(cx, |this, cx| {
                                        this.accept_agent_proposal(id, true, window, cx)
                                    });
                                }),
                        )
                        .child(
                            Button::new(("agent-reject", index))
                                .ghost()
                                .xsmall()
                                .label("Reject")
                                .on_click(move |_, _window, cx| {
                                    view_reject
                                        .update(cx, |this, cx| this.reject_agent_proposal(id, cx));
                                }),
                        )
                        .child(
                            Button::new(("agent-open-diff", index))
                                .ghost()
                                .xsmall()
                                .label("Open Diff")
                                .on_click(move |_, window, cx| {
                                    view_open.update(cx, |this, cx| {
                                        this.open_agent_proposal_diff(id, window, cx)
                                    });
                                }),
                        ),
                );
            }
            card.into_any_element()
        }
        AgentItem::Command(c) => {
            let (label, color) = match c.status {
                CommandStatus::Pending => ("Pending approval", theme.warning),
                CommandStatus::Running => ("Running", theme.warning),
                CommandStatus::Done => ("Done", theme.success),
                CommandStatus::Failed => ("Failed", theme.danger),
                CommandStatus::Rejected => ("Rejected", theme.muted_foreground),
                CommandStatus::Cancelled => ("Cancelled", theme.muted_foreground),
            };
            let id = c.id;
            let mut card = v_flex()
                .id(("agent-command", index))
                .w_full()
                .gap_2()
                .p_2()
                .rounded(px(6.))
                .bg(theme.muted.opacity(0.25))
                .border_1()
                .border_color(color.opacity(0.35))
                .child(
                    div()
                        .text_xs()
                        .text_color(color)
                        .child(format!("Command: {label}")),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.foreground)
                        .whitespace_normal()
                        .child(c.command.clone()),
                );
            if !c.reason.is_empty() {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .whitespace_normal()
                        .child(c.reason.clone()),
                );
            }
            if c.status == CommandStatus::Pending {
                let view = cx.entity().downgrade();
                let view_reject = view.clone();
                card = card.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new(("agent-command-approve", index))
                                .primary()
                                .xsmall()
                                .label("Run Command")
                                .on_click(move |_, _window, cx| {
                                    _ = view
                                        .update(cx, |this, cx| this.approve_agent_command(id, cx));
                                }),
                        )
                        .child(
                            Button::new(("agent-command-reject", index))
                                .ghost()
                                .xsmall()
                                .label("Reject")
                                .on_click(move |_, _window, cx| {
                                    _ = view_reject
                                        .update(cx, |this, cx| this.reject_agent_command(id, cx));
                                }),
                        ),
                );
            }
            card.into_any_element()
        }
        other => {
            let (label, body, color) = match other {
                AgentItem::User(text) => ("You".to_string(), text, theme.foreground),
                AgentItem::Assistant(text) => (
                    "Agent".to_string(),
                    if text.is_empty() { "…".into() } else { text },
                    theme.foreground,
                ),
                AgentItem::Tool {
                    name,
                    summary,
                    detail,
                    ok,
                } => (
                    format!("tool: {name}"),
                    if detail.is_empty() {
                        summary
                    } else {
                        format!("{summary}\n{detail}")
                    },
                    if ok {
                        theme.muted_foreground
                    } else {
                        theme.danger
                    },
                ),
                AgentItem::Error(text) => ("Error".to_string(), text, theme.danger),
                AgentItem::Status(text) => ("Status".to_string(), text, theme.muted_foreground),
                AgentItem::Proposal(_) => unreachable!(),
                AgentItem::Command(_) => unreachable!(),
            };
            v_flex()
                .id(("agent-item", index))
                .w_full()
                .gap_1()
                .p_2()
                .rounded(px(6.))
                .bg(theme.muted.opacity(0.25))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(color)
                        .whitespace_normal()
                        .child(body),
                )
                .into_any_element()
        }
    }
}

#[derive(Debug)]
enum AgentRunError {
    Cancelled,
    Failed(String),
}

struct AgentTurnRequest {
    client: crate::llm::Client,
    root: PathBuf,
    show_hidden: bool,
    mode: ToolMode,
    messages: Vec<ChatMessage>,
    cancel: Arc<AtomicBool>,
    assistant_index: usize,
}

/// Shows an approval card for `run_command`, waits for the user, then runs
/// the command on a worker thread. Rejection is returned to the model as a
/// tool error so it can choose another approach.
async fn run_command_with_approval(
    this: &WeakEntity<Workspace>,
    cx: &mut gpui::AsyncWindowContext,
    root: &Path,
    args: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<agent::ToolResult, AgentRunError> {
    let parsed: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
    let (command, reason) = match agent::parse_command_args(&parsed) {
        Ok(value) => value,
        Err(err) => {
            return Ok(agent::ToolResult {
                ok: false,
                name: "run_command".into(),
                summary: format!("run_command: {err}"),
                content: format!("error: {err}"),
                proposal: None,
            });
        }
    };
    let (decision_tx, decision_rx) = futures::channel::oneshot::channel();
    let id = this
        .update(cx, |workspace, cx| {
            let id = workspace.agent.next_command_id;
            workspace.agent.next_command_id += 1;
            workspace.agent.items.push(AgentItem::Command(CommandState {
                id,
                command: command.clone(),
                reason,
                status: CommandStatus::Pending,
            }));
            workspace.agent.pending_command = Some(PendingCommand {
                id,
                decision: decision_tx,
            });
            cx.notify();
            id
        })
        .map_err(|_| AgentRunError::Cancelled)?;

    let decision = decision_rx.await;
    if cancel.load(Ordering::Relaxed) {
        _ = this.update(cx, |workspace, cx| {
            workspace.agent.pending_command = None;
            workspace.set_command_status(id, CommandStatus::Cancelled);
            cx.notify();
        });
        return Err(AgentRunError::Cancelled);
    }

    match decision {
        Ok(CommandDecision::Approved) => {
            this.update(cx, |workspace, cx| {
                workspace.agent.pending_command = None;
                workspace.set_command_status(id, CommandStatus::Running);
                cx.notify();
            })
            .map_err(|_| AgentRunError::Cancelled)?;

            let root = root.to_path_buf();
            let command_for_thread = command.clone();
            let result = std::thread::spawn(move || {
                agent::run_command_tool(&command_for_thread, &root, agent::COMMAND_TIMEOUT)
            })
            .join()
            .unwrap_or_else(|_| agent::ToolResult {
                ok: false,
                name: "run_command".into(),
                summary: "command panicked".into(),
                content: "error: command panicked".into(),
                proposal: None,
            });

            _ = this.update(cx, |workspace, cx| {
                workspace.set_command_status(
                    id,
                    if result.ok {
                        CommandStatus::Done
                    } else {
                        CommandStatus::Failed
                    },
                );
                cx.notify();
            });
            Ok(result)
        }
        _ => {
            this.update(cx, |workspace, cx| {
                workspace.agent.pending_command = None;
                workspace.set_command_status(id, CommandStatus::Rejected);
                cx.notify();
            })
            .map_err(|_| AgentRunError::Cancelled)?;
            Ok(agent::ToolResult {
                ok: false,
                name: "run_command".into(),
                summary: "command rejected".into(),
                content: "error: the user rejected this command; it did not run".into(),
                proposal: None,
            })
        }
    }
}
async fn run_agent_turn(
    this: WeakEntity<Workspace>,
    mut cx: gpui::AsyncWindowContext,
    request: AgentTurnRequest,
) -> Result<ToolMode, AgentRunError> {
    let AgentTurnRequest {
        client,
        root,
        show_hidden,
        mut mode,
        mut messages,
        cancel,
        assistant_index,
    } = request;
    let tools = agent::tool_definitions();
    let mut steps = 0usize;
    if !cancel.load(Ordering::Relaxed) {
        summarize_history(&client, &mut messages).await;
    }

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AgentRunError::Cancelled);
        }
        steps += 1;
        if steps > 8 {
            return Err(AgentRunError::Failed(
                "Agent stopped after too many tool steps.".into(),
            ));
        }

        let use_tools = mode == ToolMode::Native;
        let mut streamed = 0usize;
        let result = client
            .chat_stream(&messages, if use_tools { &tools } else { &[] }, |event| {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let crate::llm::stream::SseEvent::Chunk(chunk) = event {
                    for choice in &chunk.choices {
                        if let Some(content) = &choice.delta.content {
                            if content.is_empty() {
                                continue;
                            }
                            let delta = content.clone();
                            streamed += delta.len();
                            _ = this.update(&mut cx, |workspace, cx| {
                                if let Some(AgentItem::Assistant(text)) =
                                    workspace.agent.items.get_mut(assistant_index)
                                {
                                    if text == "…" {
                                        text.clear();
                                    }
                                    text.push_str(&delta);
                                    // Coalesce notifications a bit.
                                    if streamed < 64 || streamed.is_multiple_of(48) {
                                        cx.notify();
                                    }
                                }
                            });
                        }
                    }
                }
            })
            .await;
        // Ensure final streamed content is painted.
        _ = this.update(&mut cx, |workspace, cx| {
            if workspace.agent.items.get(assistant_index).is_some() {
                cx.notify();
            }
        });

        if cancel.load(Ordering::Relaxed) {
            return Err(AgentRunError::Cancelled);
        }

        let accumulated = match result {
            Ok(acc) => acc,
            Err(err) => {
                if mode == ToolMode::Native && agent::looks_like_tool_unsupported(&err) {
                    mode = ToolMode::Prompted;
                    if let Some(first) = messages.first_mut() {
                        *first = ChatMessage::system(agent::system_prompt(&root, mode));
                    }
                    _ = this.update(&mut cx, |workspace, cx| {
                        workspace.agent.items.push(AgentItem::Status(
                            "Model/server rejected tool calls; falling back to prompted tool mode."
                                .into(),
                        ));
                        if let Some(AgentItem::Assistant(text)) =
                            workspace.agent.items.get_mut(assistant_index)
                        {
                            text.clear();
                        }
                        cx.notify();
                    });
                    continue;
                }
                return Err(AgentRunError::Failed(format_llm_error(&err)));
            }
        };

        // Native tool calls.
        if !accumulated.tool_calls.is_empty() {
            let mut assistant_msg = ChatMessage::assistant(accumulated.text.clone());
            let tool_calls = accumulated
                .tool_calls
                .iter()
                .map(|c| crate::llm::ToolCall {
                    id: if c.id.is_empty() {
                        format!("call_{}", c.name)
                    } else {
                        c.id.clone()
                    },
                    kind: "function".into(),
                    function: crate::llm::FunctionCall {
                        name: c.name.clone(),
                        arguments: c.arguments.clone(),
                    },
                })
                .collect::<Vec<_>>();
            assistant_msg.tool_calls = Some(tool_calls);
            messages.push(assistant_msg);

            for call in &accumulated.tool_calls {
                if cancel.load(Ordering::Relaxed) {
                    return Err(AgentRunError::Cancelled);
                }
                let name = call.name.clone();
                let args = call.arguments.clone();
                let tool_call_id = if call.id.is_empty() {
                    format!("call_{}", call.name)
                } else {
                    call.id.clone()
                };
                let (result, proposal_state) = if name == "run_command" {
                    (
                        run_command_with_approval(&this, &mut cx, &root, &args, &cancel).await?,
                        None,
                    )
                } else if name == "propose_edit" || name == "create_file" || name == "delete_file" {
                    let root2 = root.clone();
                    let args2 = args.clone();
                    let name2tool = name.clone();
                    let result = this
                        .update(&mut cx, |workspace, cx| {
                            workspace.build_proposal_from_args(&name2tool, &args2, &root2, cx)
                        })
                        .unwrap_or_else(|_| agent::ToolResult {
                            ok: false,
                            name: "proposal".into(),
                            summary: "workspace unavailable".into(),
                            content: "error: workspace unavailable".into(),
                            proposal: None,
                        });
                    let made = result.proposal.clone().map(|proposal| {
                        let id = this
                            .update(&mut cx, |workspace, _cx| {
                                let id = workspace.agent.next_proposal_id;
                                workspace.agent.next_proposal_id += 1;
                                id
                            })
                            .unwrap_or(0);
                        ProposalState {
                            id,
                            proposal,
                            status: ProposalStatus::Pending,
                            message: None,
                        }
                    });
                    (result, made)
                } else {
                    let root2 = root.clone();
                    let name2 = name.clone();
                    let args2 = args.clone();
                    let result = std::thread::spawn(move || {
                        agent::execute_tool(&name2, &args2, &root2, show_hidden)
                    })
                    .join()
                    .unwrap_or_else(|_| agent::ToolResult {
                        ok: false,
                        name: "tool".into(),
                        summary: "tool panicked".into(),
                        content: "error: tool panicked".into(),
                        proposal: None,
                    });
                    (result, None)
                };

                let summary = result.summary.clone();
                // A command's output is the useful part even when it succeeds.
                let detail = if result.ok && result.name != "run_command" {
                    String::new()
                } else {
                    result.content.clone()
                };
                let ok = result.ok;
                let name2 = result.name.clone();
                let content = result.content.clone();
                _ = this.update(&mut cx, |workspace, cx| {
                    workspace.agent.items.push(AgentItem::Tool {
                        name: name2.clone(),
                        summary: summary.clone(),
                        detail,
                        ok,
                    });
                    if let Some(proposal) = proposal_state.as_ref() {
                        workspace.stage_agent_mark(
                            &root,
                            &proposal.proposal,
                            Some(AgentMark::Proposed),
                            cx,
                        );
                    }
                    if let Some(proposal) = proposal_state.clone() {
                        workspace.agent.items.push(AgentItem::Proposal(proposal));
                    }
                    cx.notify();
                });
                messages.push(ChatMessage::tool_result(tool_call_id, content));
                fit_messages_to_budget(&mut messages, MAX_PROMPT_CHARS);
            }
            continue;
        }

        // Prompted mode JSON tool-call fallback.
        if mode == ToolMode::Prompted
            && let Some(call) = agent::parse_prompted_tool_call(&accumulated.text)
        {
            _ = this.update(&mut cx, |workspace, cx| {
                if let Some(AgentItem::Assistant(text)) =
                    workspace.agent.items.get_mut(assistant_index)
                {
                    *text = "Using tool...".into();
                }
                cx.notify();
            });
            messages.push(ChatMessage::assistant(accumulated.text.clone()));
            let name = call.name.clone();
            let args = call.arguments.clone();
            let (result, proposal_state) = if name == "run_command" {
                (
                    run_command_with_approval(&this, &mut cx, &root, &args, &cancel).await?,
                    None,
                )
            } else if name == "propose_edit" || name == "create_file" || name == "delete_file" {
                let root2 = root.clone();
                let args2 = args.clone();
                let name2tool = name.clone();
                let result = this
                    .update(&mut cx, |workspace, cx| {
                        workspace.build_proposal_from_args(&name2tool, &args2, &root2, cx)
                    })
                    .unwrap_or_else(|_| agent::ToolResult {
                        ok: false,
                        name: "proposal".into(),
                        summary: "workspace unavailable".into(),
                        content: "error: workspace unavailable".into(),
                        proposal: None,
                    });
                let made = result.proposal.clone().map(|proposal| {
                    let id = this
                        .update(&mut cx, |workspace, _cx| {
                            let id = workspace.agent.next_proposal_id;
                            workspace.agent.next_proposal_id += 1;
                            id
                        })
                        .unwrap_or(0);
                    ProposalState {
                        id,
                        proposal,
                        status: ProposalStatus::Pending,
                        message: None,
                    }
                });
                (result, made)
            } else {
                let root2 = root.clone();
                let name2 = name.clone();
                let args2 = args.clone();
                let result = std::thread::spawn(move || {
                    agent::execute_tool(&name2, &args2, &root2, show_hidden)
                })
                .join()
                .unwrap_or_else(|_| agent::ToolResult {
                    ok: false,
                    name: "tool".into(),
                    summary: "tool panicked".into(),
                    content: "error: tool panicked".into(),
                    proposal: None,
                });
                (result, None)
            };
            let summary = result.summary.clone();
            // A command's output is the useful part even when it succeeds.
            let detail = if result.ok && result.name != "run_command" {
                String::new()
            } else {
                result.content.clone()
            };
            let ok = result.ok;
            let name2 = result.name.clone();
            let content = result.content.clone();
            _ = this.update(&mut cx, |workspace, cx| {
                workspace.agent.items.push(AgentItem::Tool {
                    name: name2.clone(),
                    summary,
                    detail,
                    ok,
                });
                if let Some(proposal) = proposal_state.as_ref() {
                    workspace.stage_agent_mark(
                        &root,
                        &proposal.proposal,
                        Some(AgentMark::Proposed),
                        cx,
                    );
                }
                if let Some(proposal) = proposal_state.clone() {
                    workspace.agent.items.push(AgentItem::Proposal(proposal));
                }
                if let Some(AgentItem::Assistant(text)) =
                    workspace.agent.items.get_mut(assistant_index)
                {
                    text.clear();
                }
                cx.notify();
            });
            messages.push(ChatMessage::user(format!(
                "Tool result for {name2}:\n{content}\n\nNow answer the user's request using this result."
            )));
            fit_messages_to_budget(&mut messages, MAX_PROMPT_CHARS);
            continue;
        }

        let final_text = accumulated.text.trim().to_string();
        _ = this.update(&mut cx, |workspace, cx| {
            if let Some(AgentItem::Assistant(text)) = workspace.agent.items.get_mut(assistant_index)
            {
                *text = if final_text.is_empty() {
                    "(No response from model.)".into()
                } else {
                    final_text
                };
            }
            cx.notify();
        });
        return Ok(mode);
    }
}

/// Character budget for one agent request. Local models have small context
/// windows, and oversized prompts fail or get silently truncated.
const MAX_PROMPT_CHARS: usize = 48_000;

fn message_chars(message: &ChatMessage) -> usize {
    let content = message.content.as_deref().map_or(0, str::len);
    let calls: usize = message
        .tool_calls
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|call| call.function.arguments.len() + call.function.name.len())
        .sum();
    content + calls
}

/// Trims a conversation to `budget` characters. Oldest tool results go first
/// (with the assistant tool-call message that introduced them, so the pairs
/// stay valid), then oldest assistant reasoning, then oldest other messages.
/// The system prompt and the most recent user request are never removed.
fn fit_messages_to_budget(messages: &mut Vec<ChatMessage>, budget: usize) {
    let total = |messages: &Vec<ChatMessage>| -> usize { messages.iter().map(message_chars).sum() };
    if total(messages) <= budget {
        return;
    }
    let protect_user = messages.iter().rposition(|m| m.role == "user");
    while total(messages) > budget {
        if let Some(i) = messages.iter().position(|m| m.role == "tool") {
            let start = if i > 1 && messages[i - 1].role == "assistant" {
                i - 1
            } else {
                i
            };
            messages.drain(start..=i);
            continue;
        }
        let assistant = messages.iter().enumerate().find_map(|(i, m)| {
            (m.role == "assistant" && Some(i) != protect_user && i != 0).then_some(i)
        });
        if let Some(i) = assistant {
            messages.remove(i);
            continue;
        }
        let removable = messages
            .iter()
            .enumerate()
            .find_map(|(i, _)| (i != 0 && Some(i) != protect_user).then_some(i));
        match removable {
            Some(i) => {
                messages.remove(i);
            }
            None => break,
        }
    }
}
/// Characters kept from a summarizer response, so a chatty model cannot
/// replace one oversized history with another.
const SUMMARY_CHAR_BUDGET: usize = 2_000;

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("…[truncated]");
    out
}

/// A plain-text view of the messages being compressed, with per-message limits.
fn render_transcript(messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    for message in messages {
        if let Some(content) = message
            .content
            .as_deref()
            .filter(|text| !text.trim().is_empty())
        {
            out.push_str(&message.role);
            out.push_str(": ");
            out.push_str(&clip_chars(content, 4_000));
            out.push('\n');
        }
        if let Some(calls) = &message.tool_calls {
            for call in calls {
                out.push_str(&message.role);
                out.push_str(" called ");
                out.push_str(&call.function.name);
                out.push_str(": ");
                out.push_str(&clip_chars(&call.function.arguments, 1_000));
                out.push('\n');
            }
        }
        if let Some(id) = &message.tool_call_id {
            out.push_str("tool result for ");
            out.push_str(id);
            out.push('\n');
        }
    }
    out
}

/// Before a long turn is sent, compress the conversation before the latest
/// user request into one system-prompt summary. Falls back to plain trimming
/// when the summarizer is unavailable or returns nothing.
async fn summarize_history(client: &crate::llm::Client, messages: &mut Vec<ChatMessage>) {
    let total: usize = messages.iter().map(message_chars).sum();
    if total <= MAX_PROMPT_CHARS {
        return;
    }
    let Some(last_user) = messages.iter().rposition(|m| m.role == "user") else {
        return;
    };
    // Keep the system prompt and the request being answered; there is nothing
    // useful to summarize when they are all that exist.
    if last_user < 2 || messages.first().is_none_or(|m| m.role != "system") {
        return;
    }
    let transcript = render_transcript(&messages[1..last_user]);
    if transcript.trim().is_empty() {
        return;
    }
    if let Ok(summary) = client.summarize(&transcript).await {
        let summary = clip_chars(summary.trim(), SUMMARY_CHAR_BUDGET);
        if !summary.is_empty() {
            let system = messages[0].content.get_or_insert_with(String::new);
            system.push_str("\n\nEarlier conversation summary:\n");
            system.push_str(&summary);
            messages.drain(1..last_user);
        }
    }
    fit_messages_to_budget(messages, MAX_PROMPT_CHARS);
}

fn format_llm_error(err: &LlmError) -> String {
    match err {
        LlmError::Config(msg) => format!("AI config error: {msg}"),
        LlmError::Unreachable(msg) => format!(
            "AI server unreachable: {msg}. Check Settings > AI endpoint/port and that the local model server is running."
        ),
        LlmError::Timeout => "AI request timed out. The local model may still be loading or too slow; try again or increase the timeout.".into(),
        LlmError::HttpStatus { status, body } => format!(
            "AI HTTP {status}: {body}. Check the selected model is loaded and the endpoint matches the server (Ollama/llama.cpp/LM Studio)."
        ),
        LlmError::Protocol(msg) => format!("AI protocol error: {msg}"),
        LlmError::Cancelled => "AI request cancelled.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AgentItem, MAX_PROMPT_CHARS, ProposalState, ProposalStatus, fit_messages_to_budget,
        proposal_groups, summarize_history,
    };
    use crate::agent::{EditProposal, ProposalKind};
    use crate::llm::{AiSettings, ChatMessage, Client, FunctionCall, ToolCall};

    /// A one-shot chat-completions endpoint for summarization tests.
    fn serve_summary(body: &'static str) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a test port");
        let address = listener.local_addr().expect("test port");
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept a summary request");
            let mut request = [0u8; 8192];
            let _ = socket.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .expect("write the summary response");
        });
        (format!("http://{address}/v1"), handle)
    }

    fn test_client(base_url: String) -> Client {
        Client::new(&AiSettings {
            base_url,
            chat_model: Some("test-model".into()),
            ..AiSettings::default()
        })
        .expect("a valid test client")
    }

    fn proposal(path: &str) -> AgentItem {
        AgentItem::Proposal(ProposalState {
            id: 0,
            proposal: EditProposal {
                kind: ProposalKind::Edit,
                path: path.into(),
                summary: String::new(),
                base_text: String::new(),
                new_text: String::new(),
                diff: String::new(),
                base_hash: 0,
                existed: true,
            },
            status: ProposalStatus::Pending,
            message: None,
        })
    }

    #[test]
    fn proposals_group_by_file_in_first_seen_order() {
        let items = vec![
            AgentItem::Status("thinking".into()),
            proposal("src/a.rs"),
            AgentItem::Status("more".into()),
            proposal("src/b.rs"),
            proposal("src/a.rs"),
        ];
        let groups = proposal_groups(&items).expect("two files should group");
        assert_eq!(
            groups,
            vec![
                ("src/a.rs".to_string(), vec![1, 4]),
                ("src/b.rs".to_string(), vec![3]),
            ]
        );

        // One file keeps the original transcript layout.
        assert!(proposal_groups(&[proposal("src/a.rs"), proposal("src/a.rs")]).is_none());
    }

    fn tool_call(id: &str) -> ChatMessage {
        let mut message = ChatMessage::assistant("");
        message.tool_calls = Some(vec![ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: "{}".into(),
            },
        }]);
        message
    }

    fn transcript() -> Vec<ChatMessage> {
        vec![
            ChatMessage::system("system"),
            ChatMessage::user("old request"),
            ChatMessage::assistant("old answer"),
            tool_call("call_1"),
            ChatMessage::tool_result("call_1", "r".repeat(200)),
            tool_call("call_2"),
            ChatMessage::tool_result("call_2", "r".repeat(200)),
            ChatMessage::user("current request"),
        ]
    }

    #[test]
    fn under_budget_is_untouched() {
        let mut messages = transcript();
        let before = messages.len();
        fit_messages_to_budget(&mut messages, MAX_PROMPT_CHARS);
        assert_eq!(messages.len(), before);
    }

    #[test]
    fn over_budget_drops_oldest_tool_results_first() {
        let mut messages = transcript();
        // Big enough for everything except both tool results.
        fit_messages_to_budget(&mut messages, 400);
        assert_eq!(messages.first().unwrap().role, "system");
        assert_eq!(messages.last().unwrap().role, "user");
        assert_eq!(
            messages.last().unwrap().content.as_deref(),
            Some("current request")
        );
        // The newest tool pair survives; the oldest one and its call are gone.
        assert!(
            messages
                .iter()
                .any(|m| m.tool_call_id.as_deref() == Some("call_2"))
        );
        assert!(
            !messages
                .iter()
                .any(|m| m.tool_call_id.as_deref() == Some("call_1"))
        );
        assert!(!messages.iter().any(|m| {
            m.tool_calls
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .any(|c| c.id == "call_1")
        }));
    }

    #[test]
    fn summaries_replace_older_turns_before_the_latest_request() {
        let (base_url, server) = serve_summary(
            r#"{"choices":[{"message":{"role":"assistant","content":"short summary"},"finish_reason":"stop"}]}"#,
        );
        let client = test_client(base_url);
        let mut messages = vec![
            ChatMessage::system("system"),
            ChatMessage::user("old request"),
            ChatMessage::assistant("a".repeat(MAX_PROMPT_CHARS + 1)),
            ChatMessage::user("current request"),
        ];
        futures::executor::block_on(summarize_history(&client, &mut messages));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].content.as_deref(), Some("current request"));
        let system = messages[0].content.as_deref().unwrap();
        assert!(system.contains("Earlier conversation summary"));
        assert!(system.contains("short summary"));
        server.join().unwrap();
    }

    #[test]
    fn short_histories_are_not_summarized() {
        // No server is running; the helper must return before any request.
        let client = test_client("http://127.0.0.1:1/v1".into());
        let mut messages = vec![
            ChatMessage::system("system"),
            ChatMessage::user("current request"),
        ];
        futures::executor::block_on(summarize_history(&client, &mut messages));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content.as_deref(), Some("system"));
    }

    #[test]
    fn over_budget_then_drops_oldest_assistant_and_old_user() {
        let mut messages = vec![
            ChatMessage::system("system"),
            ChatMessage::user("old"),
            ChatMessage::assistant("a".repeat(400)),
            ChatMessage::user("current request"),
        ];
        fit_messages_to_budget(&mut messages, 22);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "system");
        assert_eq!(messages[1].content.as_deref(), Some("current request"));
    }
}
