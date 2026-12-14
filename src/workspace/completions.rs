use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::*;
use gpui_component::input::{CompletionProvider, EditorState, Rope, RopeExt as _};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    InlineCompletionContext, InlineCompletionItem, InlineCompletionResponse, TextEdit,
};

use super::Workspace;
use super::buffer::BufferId;
use crate::llm::{self, AiSettings, CompletionMode};
use crate::word_complete;

#[cfg(test)]
pub(super) fn extract_context(
    text: String,
    offset: usize,
    max_prefix: usize,
    max_suffix: usize,
) -> (String, String) {
    let offset = offset.min(text.len());
    let prefix_start = text[..offset]
        .char_indices()
        .rev()
        .nth(max_prefix.saturating_sub(1))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let suffix_end = text[offset..]
        .char_indices()
        .nth(max_suffix)
        .map(|(i, _)| offset + i)
        .unwrap_or(text.len());
    (
        text[prefix_start..offset].to_string(),
        text[offset..suffix_end].to_string(),
    )
}

pub(super) fn ai_allowed(settings: &AiSettings, language: &str) -> bool {
    settings.enabled && settings.inline_completions && !matches!(language, "markdown" | "plain")
}

const WORD_SEARCH_LINES: usize = 2000;
const OTHER_TAB_LINES: usize = 5000;
const MAX_PREFIX_CHARS: usize = 2000;
const MAX_SUFFIX_CHARS: usize = 1000;

#[derive(Debug, Clone)]
struct CompletionRequest {
    prefix: String,
    suffix: String,
    language: String,
    path: Option<String>,
    mode: CompletionMode,
    max_tokens: u32,
    timeout: Duration,
}

pub(super) fn enable(
    editor: &mut EditorState,
    id: BufferId,
    workspace: WeakEntity<Workspace>,
    debounce_ms: Arc<AtomicU64>,
) {
    editor.lsp_mut().completion_provider = Some(Rc::new(CompositeCompleter {
        workspace,
        id,
        debounce_ms,
    }));
}

struct CompositeCompleter {
    workspace: WeakEntity<Workspace>,
    id: BufferId,
    debounce_ms: Arc<AtomicU64>,
}

impl CompositeCompleter {
    fn read_workspace<R>(&self, cx: &App, f: impl FnOnce(&Workspace) -> R) -> Option<R> {
        let workspace = self.workspace.upgrade()?;
        Some(f(workspace.read(cx)))
    }

    fn ai_context(&self, cx: &App) -> Option<(llm::Client, AiSettings, String, Option<String>)> {
        self.read_workspace(cx, |workspace| {
            let settings = workspace.settings.ai.clone();
            if !settings.enabled || !settings.inline_completions {
                return None;
            }
            let client = workspace.ai_client.clone().ok()?;
            let buffer = workspace
                .buffers
                .iter()
                .find(|buffer| buffer.id == self.id)?;
            let language = buffer.document.language().id.to_string();
            if !ai_allowed(&settings, &language) {
                return None;
            }
            let path = buffer.document.path().map(|p| p.display().to_string());
            Some((client, settings, language, path))
        })?
    }

    fn word_enabled(&self, cx: &App) -> bool {
        self.read_workspace(cx, |workspace| workspace.settings.word_complete)
            .unwrap_or(false)
    }

    fn word_suggestion(
        &self,
        text: &Rope,
        offset: usize,
        cx: &mut App,
    ) -> Task<Result<InlineCompletionResponse>> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
        };
        let workspace = workspace.read(cx);
        if !workspace.settings.word_complete {
            return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
        }
        let others: Vec<Rope> = workspace
            .buffers
            .iter()
            .filter(|buffer| buffer.id != self.id)
            .map(|buffer| buffer.editor.read(cx).text().clone())
            .collect();
        let text = text.clone();
        cx.background_spawn(async move {
            Ok(InlineCompletionResponse::Array(word_items(
                text, offset, others,
            )))
        })
    }
}

impl CompletionProvider for CompositeCompleter {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let text = text.clone();
        let word_items = word_completion_items(&text, offset);
        let Some((client, settings, language, path)) = self.ai_context(cx) else {
            return Task::ready(Ok(CompletionResponse::Array(word_items)));
        };
        let request = CompletionRequest {
            prefix: String::new(),
            suffix: String::new(),
            language,
            path,
            mode: settings.completion_mode,
            max_tokens: settings.completion_max_tokens.clamp(1, 256),
            timeout: Duration::from_millis(settings.completion_timeout_ms.clamp(100, 30_000)),
        };
        cx.background_spawn(async move {
            let (prefix, suffix) = slice_context(&text, offset);
            if prefix.trim().is_empty() {
                return Ok(CompletionResponse::Array(word_items));
            }
            let mut request = request;
            request.prefix = prefix;
            request.suffix = suffix;
            let mut items = word_items;
            if let Ok(Some(insert_text)) = request_completion(&client, &request).await
                && !items
                    .iter()
                    .any(|item| item.insert_text.as_deref() == Some(insert_text.as_str()))
            {
                let range = replacement_range(&text, offset);
                items.push(CompletionItem {
                    label: insert_text
                        .lines()
                        .next()
                        .unwrap_or(&insert_text)
                        .to_string(),
                    detail: Some("AI completion".into()),
                    kind: Some(CompletionItemKind::SNIPPET),
                    insert_text: Some(insert_text.clone()),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, insert_text))),
                    ..Default::default()
                });
            }
            Ok(CompletionResponse::Array(items))
        })
    }

    fn inline_completion(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: InlineCompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<InlineCompletionResponse>> {
        let Some((client, settings, language, path)) = self.ai_context(cx) else {
            return self.word_suggestion(text, offset, cx);
        };

        let rope = text.clone();
        let word_fallback = self.word_enabled(cx);
        let others: Vec<Rope> = self
            .workspace
            .upgrade()
            .map(|workspace| {
                let workspace = workspace.read(cx);
                workspace
                    .buffers
                    .iter()
                    .filter(|buffer| buffer.id != self.id)
                    .map(|buffer| buffer.editor.read(cx).text().clone())
                    .collect()
            })
            .unwrap_or_default();
        let request = CompletionRequest {
            prefix: String::new(),
            suffix: String::new(),
            language,
            path,
            mode: settings.completion_mode,
            max_tokens: settings.completion_max_tokens.clamp(1, 256),
            timeout: Duration::from_millis(settings.completion_timeout_ms.clamp(100, 30_000)),
        };

        cx.background_spawn(async move {
            let (prefix, suffix) = slice_context(&rope, offset);
            if prefix.trim().is_empty() {
                return Ok(word_fallback_items(word_fallback, rope, offset, others));
            }
            let mut request = request;
            request.prefix = prefix;
            request.suffix = suffix;

            match request_completion(&client, &request).await {
                Ok(Some(insert_text)) => Ok(InlineCompletionResponse::Array(vec![
                    InlineCompletionItem {
                        insert_text,
                        filter_text: None,
                        range: None,
                        command: None,
                        insert_text_format: None,
                    },
                ])),
                Ok(None) | Err(_) => Ok(word_fallback_items(word_fallback, rope, offset, others)),
            }
        })
    }

    fn inline_completion_debounce(&self) -> Duration {
        Duration::from_millis(self.debounce_ms.load(Ordering::Relaxed).max(50))
    }

    fn is_completion_trigger(&self, _: usize, _: &str, _: &mut App) -> bool {
        false
    }
}

fn word_items(text: Rope, offset: usize, others: Vec<Rope>) -> Vec<InlineCompletionItem> {
    let others: Vec<String> = others
        .iter()
        .map(|other| {
            other
                .slice_lines(0..other.lines_len().min(OTHER_TAB_LINES))
                .to_string()
        })
        .collect();
    let row = text.offset_to_point(offset).row;
    let first = row.saturating_sub(WORD_SEARCH_LINES);
    let last = (row + WORD_SEARCH_LINES + 1).min(text.lines_len());
    let window = text.slice_lines(first..last).to_string();
    let cursor = offset - text.line_start_offset(first);
    word_complete::suggest(&window, cursor, &others)
        .map(|insert_text| InlineCompletionItem {
            insert_text,
            filter_text: None,
            range: None,
            command: None,
            insert_text_format: None,
        })
        .into_iter()
        .collect()
}

/// Candidate words for the completion popup, as full replacements of the word
/// being typed. The AI item (when it arrives) is appended by the caller.
fn word_completion_items(text: &Rope, offset: usize) -> Vec<CompletionItem> {
    let full = text.to_string();
    let offset = floor_char_boundary(&full, offset.min(full.len()));
    let prefix_start = full[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word_char(c))
        .last()
        .map_or(offset, |(i, _)| i);
    let prefix = &full[prefix_start..offset];
    if prefix.chars().count() < 2 {
        return Vec::new();
    }

    let row = text.offset_to_point(offset).row;
    let first = row.saturating_sub(WORD_SEARCH_LINES);
    let last = (row + WORD_SEARCH_LINES + 1).min(text.lines_len());
    let window = text.slice_lines(first..last).to_string();
    let base = text.line_start_offset(first);
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut index = 0usize;
    while index < window.len() {
        let c = window[index..].chars().next().unwrap();
        if !is_word_char(c) {
            index += c.len_utf8();
            continue;
        }
        let start = index;
        while index < window.len() {
            let c = window[index..].chars().next().unwrap();
            if !is_word_char(c) {
                break;
            }
            index += c.len_utf8();
        }
        let word = &window[start..index];
        if word.len() > prefix.len() && word.starts_with(prefix) && seen.insert(word.to_string()) {
            found.push((base + start, word.to_string()));
        }
    }
    found.sort_by_key(|(start, _)| start.abs_diff(offset));
    let range = replacement_range(text, offset);
    found
        .into_iter()
        .take(20)
        .map(|(_, word)| CompletionItem {
            label: word.clone(),
            detail: Some("Word".into()),
            kind: Some(CompletionItemKind::TEXT),
            insert_text: Some(word.clone()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, word))),
            ..Default::default()
        })
        .collect()
}

/// The current identifier prefix, as an LSP range, so a popup item replaces it
/// instead of only inserting after the caret.
fn replacement_range(text: &Rope, offset: usize) -> lsp_types::Range {
    let full = text.to_string();
    let offset = floor_char_boundary(&full, offset.min(full.len()));
    let start = full[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word_char(c))
        .last()
        .map_or(offset, |(i, _)| i);
    lsp_types::Range {
        start: text.offset_to_position(start),
        end: text.offset_to_position(offset),
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn word_fallback_items(
    enabled: bool,
    text: Rope,
    offset: usize,
    others: Vec<Rope>,
) -> InlineCompletionResponse {
    if !enabled {
        return InlineCompletionResponse::Array(Vec::new());
    }
    InlineCompletionResponse::Array(word_items(text, offset, others))
}

fn slice_context(text: &Rope, offset: usize) -> (String, String) {
    let text = text.to_string();
    let offset = offset.min(text.len());
    let offset = floor_char_boundary(&text, offset);
    let prefix_start = floor_char_boundary(&text, offset.saturating_sub(MAX_PREFIX_CHARS));
    let suffix_end = ceil_char_boundary(&text, (offset + MAX_SUFFIX_CHARS).min(text.len()));
    (
        text[prefix_start..offset].to_string(),
        text[offset..suffix_end].to_string(),
    )
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

async fn request_completion(
    client: &llm::Client,
    request: &CompletionRequest,
) -> Result<Option<String>, llm::LlmError> {
    let raw = match request.mode {
        CompletionMode::Fim => {
            client
                .complete_fim(
                    &request.prefix,
                    &request.suffix,
                    request.max_tokens,
                    request.timeout,
                )
                .await?
        }
        CompletionMode::Chat => {
            client
                .complete_chat(
                    &request.prefix,
                    &request.suffix,
                    &request.language,
                    request.path.as_deref(),
                    request.max_tokens,
                    request.timeout,
                )
                .await?
        }
        CompletionMode::Auto => {
            match client
                .complete_fim(
                    &request.prefix,
                    &request.suffix,
                    request.max_tokens,
                    request.timeout,
                )
                .await
            {
                Ok(text) => text,
                Err(err) if should_fallback_to_chat(&err) => {
                    client
                        .complete_chat(
                            &request.prefix,
                            &request.suffix,
                            &request.language,
                            request.path.as_deref(),
                            request.max_tokens,
                            request.timeout,
                        )
                        .await?
                }
                Err(err) => return Err(err),
            }
        }
    };

    Ok(sanitize_completion(&raw, &request.prefix, &request.suffix))
}

pub(super) fn should_fallback_to_chat(err: &llm::LlmError) -> bool {
    matches!(
        err,
        llm::LlmError::HttpStatus {
            status: 400 | 404 | 405 | 415 | 501,
            ..
        }
    )
}

pub(super) fn sanitize_completion(raw: &str, prefix: &str, suffix: &str) -> Option<String> {
    let mut text = raw.replace("\r\n", "\n");
    if text.is_empty() {
        return None;
    }

    if text.trim_start().starts_with("```")
        && let Some(first_newline) = text.find('\n')
    {
        let rest = &text[first_newline + 1..];
        if let Some(end) = rest.rfind("```") {
            text = rest[..end].trim_end_matches('\n').to_string();
        } else {
            text = rest.to_string();
        }
    }

    if !prefix.is_empty() && text.starts_with(prefix) {
        text = text[prefix.len()..].to_string();
    }
    let prefix_tail = prefix
        .rsplit_once('\n')
        .map(|(_, tail)| tail)
        .unwrap_or(prefix);
    if !prefix_tail.is_empty() && text.starts_with(prefix_tail) {
        text = text[prefix_tail.len()..].to_string();
    }

    if prefix.ends_with('\n') && text.starts_with('\n') {
        text = text[1..].to_string();
    }

    if text.trim().is_empty() {
        return None;
    }

    let suffix_prefix = suffix
        .chars()
        .take(text.chars().count())
        .collect::<String>();
    if !suffix_prefix.is_empty() && suffix_prefix == text {
        return None;
    }
    if !suffix.is_empty() && suffix.starts_with(&text) {
        return None;
    }

    let mut lines: Vec<&str> = text.lines().collect();
    if lines.len() > 8 {
        lines.truncate(8);
        text = lines.join("\n");
    }
    if text.chars().count() > 300 {
        text = text.chars().take(300).collect();
    }

    let text = text.trim_end_matches('\n').to_string();
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use super::{replacement_range, word_completion_items};
    use gpui_component::input::Rope;
    use lsp_types::CompletionTextEdit;

    fn labels(items: &[lsp_types::CompletionItem]) -> Vec<String> {
        items.iter().map(|item| item.label.clone()).collect()
    }

    #[test]
    fn word_items_replace_the_whole_prefix() {
        let text = Rope::from("let count = 1;\nlet color = co");
        let offset = text.len();
        let items = word_completion_items(&text, offset);
        assert!(labels(&items).contains(&"count".to_string()));
        assert!(labels(&items).contains(&"color".to_string()));
        let Some(CompletionTextEdit::Edit(edit)) = items[0].text_edit.as_ref() else {
            panic!("expected a text edit");
        };
        // "co" starts after "let color = " on the second line.
        assert_eq!(edit.range.start.character, 12);
        assert_eq!(edit.range.end.character, 14);
        assert_eq!(edit.range.start.line, 1);
    }

    #[test]
    fn short_prefixes_and_missing_earlier_words_give_nothing() {
        let text = Rope::from("a");
        assert!(word_completion_items(&text, 1).is_empty());
        let text = Rope::from("zz");
        assert!(word_completion_items(&text, 2).is_empty());
    }

    #[test]
    fn replacement_range_covers_the_identifier_before_the_caret() {
        let text = Rope::from("fn main() { value }");
        let range = replacement_range(&text, 12);
        assert_eq!(range.start.character, 12);
        assert_eq!(range.end.character, 12);
    }
}
