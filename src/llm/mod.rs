//! Provider-agnostic LLM client for any OpenAI-compatible endpoint.
//!
//! Works with Ollama (`/v1`), llama.cpp (OpenAI mode), LM Studio, vLLM, and
//! other servers that expose the OpenAI HTTP surface. This build speaks plain
//! HTTP only; cloud providers and TLS come later behind the same client API.

// Phase 0 wired the transport behind the AI settings: model listing, chat,
// and SSE streaming, all covered by tests against a local test server.

pub(crate) mod stream;
mod types;

pub use stream::{SseEvent, SseParser, StreamAccumulator};
pub use types::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionEndpoint {
    Fim,
    Chat,
}

use std::time::Duration;

use futures::StreamExt as _;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CompletionMode {
    #[default]
    Auto,
    Fim,
    Chat,
}

impl CompletionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Fim => "FIM (/completions)",
            Self::Chat => "Chat (/chat/completions)",
        }
    }
}

/// reqwest needs a Tokio reactor, while GPUI tasks run on GPUI's own executor.
/// Every network operation runs inside this small shared runtime, and callers
/// await the result without needing a Tokio context of their own.
fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the AI runtime should start")
    })
}

/// Aborts a spawned request when the caller stops awaiting it, so a dismissed
/// completion or a replaced request doesn't keep the server busy.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// AgentCode's default endpoint: an Ollama install on the local machine.
pub const DEFAULT_BASE_URL: &str = "http://localhost:11434/v1";

/// Local AI configuration, stored under `Settings::ai`.
///
/// `#[serde(default)]` lets an older settings file that has no `ai` object, or
/// only part of one, keep the defaults below instead of failing to load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    /// Master switch. Nothing contacts the server while this is off.
    pub enabled: bool,
    /// Base URL of an OpenAI-compatible endpoint.
    pub base_url: String,
    /// Model used for agent chat and instruction-style requests.
    pub chat_model: Option<String>,
    /// Smaller model for inline suggestions; falls back to `chat_model`.
    pub completion_model: Option<String>,
    /// How long to wait for the connection, in milliseconds.
    pub connect_timeout_ms: u64,
    /// How long to wait for a response, or between stream reads, in milliseconds.
    pub request_timeout_ms: u64,
    /// Show AI ghost-text suggestions in code files.
    pub inline_completions: bool,
    /// Pause after typing before asking for a suggestion, in milliseconds.
    pub completion_debounce_ms: u64,
    /// Hard timeout for one inline suggestion request, in milliseconds.
    pub completion_timeout_ms: u64,
    /// Maximum tokens to ask the local model to generate for one suggestion.
    pub completion_max_tokens: u32,
    /// Which endpoint shape to use for inline suggestions.
    pub completion_mode: CompletionMode,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: DEFAULT_BASE_URL.to_string(),
            chat_model: None,
            completion_model: None,
            connect_timeout_ms: 3_000,
            request_timeout_ms: 60_000,
            inline_completions: true,
            completion_debounce_ms: 300,
            completion_timeout_ms: 1_500,
            completion_max_tokens: 128,
            completion_mode: CompletionMode::Auto,
        }
    }
}

impl AiSettings {
    /// The endpoint without surrounding whitespace or a trailing slash.
    pub fn endpoint(&self) -> &str {
        self.base_url.trim().trim_end_matches('/')
    }
}

/// A configured client for one endpoint.
///
/// Hold one per app and clone it for requests: `reqwest::Client` shares its
/// connection pool across clones, which matters for inline completions.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    model: Option<String>,
    completion_model: Option<String>,
    request_timeout: Duration,
    /// The server's first advertised model, cached once both chat and
    /// completions fall back to it.
    resolved_default_model: std::sync::Arc<tokio::sync::Mutex<Option<String>>>,
}

impl Client {
    pub fn new(settings: &AiSettings) -> Result<Self, LlmError> {
        let base_url = settings.endpoint();
        let parsed = url::Url::parse(base_url)
            .map_err(|err| LlmError::Config(format!("Invalid AI endpoint: {err}")))?;
        match parsed.scheme() {
            "http" => {}
            "https" => {
                return Err(LlmError::Config(
                    "This build connects to local HTTP endpoints only; HTTPS arrives with cloud support."
                        .into(),
                ));
            }
            _ => {
                return Err(LlmError::Config(
                    "The AI endpoint must start with http://.".into(),
                ));
            }
        }
        let Some(host) = parsed.host_str() else {
            return Err(LlmError::Config(
                "The AI endpoint needs a host, such as localhost:11434.".into(),
            ));
        };
        // `url` normalizes IPv4 hosts (127.1 becomes 127.0.0.1) and keeps the
        // brackets on IPv6, so strip them before parsing. A hostname that
        // merely starts with "127." — 127.evil.com, 127.0.0.1.evil.com —
        // resolves somewhere else entirely, so only real loopback IPs count.
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let loopback = host
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(host == "localhost");
        if !loopback {
            return Err(LlmError::Config(
                "The AI endpoint must point to a local server (localhost/127.0.0.1/::1).".into(),
            ));
        }

        let request_timeout = Duration::from_millis(settings.request_timeout_ms.max(1));
        // A read timeout, not a total timeout: a long streamed answer may take
        // minutes, but silence should fail quickly. Non-streaming requests add
        // their own total timeout.
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(settings.connect_timeout_ms.max(1)))
            .read_timeout(request_timeout)
            // The base URL is validated as loopback above; a 3xx response
            // must not forward source code or chat history to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| LlmError::Config(format!("Couldn't build the HTTP client: {err}")))?;

        Ok(Self {
            http,
            base_url: base_url.to_string(),
            model: non_empty(settings.chat_model.as_deref()).map(str::to_string),
            completion_model: non_empty(settings.completion_model.as_deref()).map(str::to_string),
            request_timeout,
            resolved_default_model: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The model for inline suggestions, falling back to the chat model.
    pub fn completion_model(&self) -> Option<&str> {
        self.completion_model.as_deref().or(self.model.as_deref())
    }

    /// The model name to send for an inline completion request.
    ///
    /// Like chat, an unset model means "use the server's first model".
    pub async fn request_completion_model(&self) -> Result<String, LlmError> {
        if let Some(model) = self.completion_model.clone().or_else(|| self.model.clone()) {
            return Ok(model);
        }
        if let Some(model) = self.resolved_default_model.lock().await.clone() {
            return Ok(model);
        }
        let mut models = self.list_models().await?;
        if models.is_empty() {
            return Err(LlmError::Config(
                "The AI server offers no models. Start a model there or set one in Settings → AI."
                    .into(),
            ));
        }
        let model = models.remove(0);
        *self.resolved_default_model.lock().await = Some(model.clone());
        Ok(model)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// Lists the models the server advertises (`GET /models`).
    pub async fn list_models(&self) -> Result<Vec<String>, LlmError> {
        let http = self.http.clone();
        let url = self.url("/models");
        let timeout = self.request_timeout;
        Self::on_runtime(async move {
            let response = send_checked(http.get(url).timeout(timeout)).await?;
            let body = response
                .text()
                .await
                .map_err(|err| LlmError::Protocol(err.to_string()))?;
            let parsed: ModelsResponse = serde_json::from_str(&body)
                .map_err(|err| LlmError::Protocol(format!("{err}: {}", snippet(&body))))?;
            Ok(parsed.data.into_iter().map(|model| model.id).collect())
        })
        .await
    }

    /// Sends one chat-completions request and waits for the whole answer.
    pub async fn chat(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
    ) -> Result<ChatCompletion, LlmError> {
        let model = self.request_model().await?;
        let body = build_request(&model, messages, tools, false);
        let http = self.http.clone();
        let url = self.url("/chat/completions");
        let timeout = self.request_timeout;
        Self::on_runtime(async move {
            let response = send_checked(http.post(url).timeout(timeout).json(&body)).await?;
            response
                .json::<ChatCompletion>()
                .await
                .map_err(|err| LlmError::Protocol(err.to_string()))
        })
        .await
    }

    /// Sends a streaming request, reporting each parsed event as it arrives.
    ///
    /// Dropping the returned future cancels the request. The client's read
    /// timeout still bounds a server that stops sending without closing.
    pub async fn chat_stream<F>(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        mut on_event: F,
    ) -> Result<StreamAccumulator, LlmError>
    where
        F: FnMut(SseEvent),
    {
        let model = self.request_model().await?;
        let body = build_request(&model, messages, tools, true);
        let http = self.http.clone();
        let url = self.url("/chat/completions");
        let (sender, mut receiver) =
            futures::channel::mpsc::unbounded::<Result<SseEvent, LlmError>>();

        let handle = runtime().spawn(async move {
            let outcome = async {
                let response = send_checked(http.post(url).json(&body)).await?;
                let mut parser = SseParser::default();
                let mut bytes = response.bytes_stream();
                while let Some(chunk) = bytes.next().await {
                    let chunk = chunk.map_err(LlmError::from)?;
                    for event in parser.push(&chunk) {
                        let done = matches!(event, SseEvent::Done);
                        if sender.unbounded_send(Ok(event)).is_err() {
                            return Ok(());
                        }
                        if done {
                            return Ok(());
                        }
                    }
                }
                // Some servers close the stream without `[DONE]`; the answer still arrived.
                Ok(())
            }
            .await;
            if let Err(err) = outcome {
                let _ = sender.unbounded_send(Err(err));
            }
        });

        let _abort = AbortOnDrop(handle.abort_handle());
        let mut accumulator = StreamAccumulator::default();
        let mut saw_done = false;
        while let Some(event) = receiver.next().await {
            let event = event?;
            if let SseEvent::Chunk(chunk) = &event {
                accumulator.apply(chunk);
            }
            let done = matches!(event, SseEvent::Done);
            on_event(event);
            if done {
                saw_done = true;
                break;
            }
        }

        if saw_done {
            handle.abort();
        } else {
            // No [DONE]: either the server closed the stream or the task
            // panicked. Awaiting tells those apart; a completed stream is fine.
            handle.await.map_err(|_| {
                LlmError::Protocol("The streaming response stopped unexpectedly.".into())
            })?;
        }
        Ok(accumulator)
    }
    /// Compresses older conversation text with the completion model, so a
    /// local model with a small context window can keep a compact memory of
    /// turns that no longer fit in the prompt.
    pub async fn summarize(&self, transcript: &str) -> Result<String, LlmError> {
        let model = self.request_completion_model().await?;
        let messages = [
            ChatMessage::system(
                "You compress conversation history for a coding agent. Preserve file paths, decisions, open tasks, and tool results that still matter. Reply with a short plain-text summary, at most 200 words.",
            ),
            ChatMessage::user(transcript),
        ];
        let mut body = build_request(&model, &messages, &[], false);
        body["max_tokens"] = serde_json::json!(512);
        let http = self.http.clone();
        let url = self.url("/chat/completions");
        let timeout = self.request_timeout;
        Self::on_runtime(async move {
            let response = send_checked(http.post(url).timeout(timeout).json(&body)).await?;
            let completion = response
                .json::<ChatCompletion>()
                .await
                .map_err(|err| LlmError::Protocol(err.to_string()))?;
            Ok(completion
                .choices
                .into_iter()
                .next()
                .and_then(|choice| choice.message.content)
                .unwrap_or_default())
        })
        .await
    }

    /// A short inline completion using the FIM-style `/completions` endpoint.
    ///
    /// `prefix` is the text before the cursor, `suffix` after it. Returns the
    /// raw inserted text (possibly empty) on success.
    pub async fn complete_fim(
        &self,
        prefix: &str,
        suffix: &str,
        max_tokens: u32,
        timeout: Duration,
    ) -> Result<String, LlmError> {
        let model = self.request_completion_model().await?;
        let body = serde_json::json!({
            "model": model,
            "prompt": prefix,
            "suffix": suffix,
            "max_tokens": max_tokens.max(1),
            "temperature": 0.1,
            "stream": false,
        });
        let http = self.http.clone();
        let url = self.url("/completions");
        Self::on_runtime(async move {
            let response = send_checked(http.post(url).timeout(timeout).json(&body)).await?;
            let completion = response
                .json::<TextCompletion>()
                .await
                .map_err(|err| LlmError::Protocol(err.to_string()))?;
            Ok(completion
                .choices
                .into_iter()
                .next()
                .map(|choice| choice.text)
                .unwrap_or_default())
        })
        .await
    }

    /// A short inline completion using chat completions as a fallback.
    pub async fn complete_chat(
        &self,
        prefix: &str,
        suffix: &str,
        language: &str,
        path: Option<&str>,
        max_tokens: u32,
        timeout: Duration,
    ) -> Result<String, LlmError> {
        let model = self.request_completion_model().await?;
        let file = path.unwrap_or("untitled");
        let system = "You are a code completion engine. Output only the text to insert at the cursor. Do not repeat the prefix. Do not use markdown fences. Do not explain.";
        let user = format!(
            "File: {file}\nLanguage: {language}\n\nComplete the code at <CURSOR>. Return only the inserted text.\n\n<PREFIX>\n{prefix}\n</PREFIX>\n<SUFFIX>\n{suffix}\n</SUFFIX>"
        );
        let body = serde_json::json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user}
            ],
            "max_tokens": max_tokens.max(1),
            "temperature": 0.1,
            "stream": false,
        });
        let http = self.http.clone();
        let url = self.url("/chat/completions");
        Self::on_runtime(async move {
            let response = send_checked(http.post(url).timeout(timeout).json(&body)).await?;
            let completion = response
                .json::<ChatCompletion>()
                .await
                .map_err(|err| LlmError::Protocol(err.to_string()))?;
            Ok(completion
                .choices
                .into_iter()
                .next()
                .and_then(|choice| choice.message.content)
                .unwrap_or_default())
        })
        .await
    }
    /// Runs a Send future on the AI runtime. Awaiting the join handle works on
    /// any executor, including GPUI's, because the request itself runs on Tokio.
    async fn on_runtime<F, T>(future: F) -> Result<T, LlmError>
    where
        F: std::future::Future<Output = Result<T, LlmError>> + Send + 'static,
        T: Send + 'static,
    {
        let handle = runtime().spawn(future);
        let _abort = AbortOnDrop(handle.abort_handle());
        handle.await.map_err(|_| LlmError::Cancelled)?
    }

    /// The configured chat model, or the server's first advertised model.
    ///
    /// `None` in settings means "whatever the server offers", which keeps a
    /// fresh install usable without making the user copy a model name.
    async fn request_model(&self) -> Result<String, LlmError> {
        if let Some(model) = &self.model {
            return Ok(model.clone());
        }
        // The same "server's first model" fallback completions use, so share
        // the cache rather than asking for the model list on every turn.
        if let Some(model) = self.resolved_default_model.lock().await.clone() {
            return Ok(model);
        }
        let mut models = self.list_models().await?;
        if models.is_empty() {
            return Err(LlmError::Config(
                "The AI server offers no models. Start a model there or set one in Settings → AI."
                    .into(),
            ));
        }
        let model = models.remove(0);
        *self.resolved_default_model.lock().await = Some(model.clone());
        Ok(model)
    }
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
}

/// The request body shared by chat and streaming chat.
fn build_request(
    model: &str,
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    stream: bool,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": model,
        "messages": messages,
        "stream": stream,
    });
    if !tools.is_empty() {
        body["tools"] = serde_json::json!(tools);
    }
    body
}

async fn send_checked(request: reqwest::RequestBuilder) -> Result<reqwest::Response, LlmError> {
    let response = request.send().await.map_err(LlmError::from)?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    Err(LlmError::HttpStatus {
        status: status.as_u16(),
        body: snippet(&body),
    })
}

/// Trims whitespace and treats an empty string as no value.
fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// A short, character-safe excerpt for an error message.
fn snippet(body: &str) -> String {
    let cleaned = body.trim().replace(['\n', '\r'], " ");
    let mut short: String = cleaned.chars().take(300).collect();
    if short.chars().count() < cleaned.chars().count() {
        short.push('…');
    }
    short
}

#[derive(Debug, Clone)]
pub enum LlmError {
    /// Connection refused, DNS failure, TLS failure, or a dropped connection.
    Unreachable(String),
    Timeout,
    HttpStatus {
        status: u16,
        body: String,
    },
    /// A local setting or URL is wrong, so no request was attempted.
    Config(String),
    /// A response that wasn't the JSON or SSE shape we expect.
    Protocol(String),
    /// The caller dropped or replaced the request.
    Cancelled,
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(message) => {
                write!(f, "Couldn't reach the AI server: {message}")
            }
            Self::Timeout => write!(f, "The AI server took too long to respond."),
            Self::HttpStatus { status, body } if body.is_empty() => {
                write!(f, "The AI server returned HTTP {status}.")
            }
            Self::HttpStatus { status, body } => {
                write!(f, "The AI server returned HTTP {status}: {body}")
            }
            Self::Config(message) => f.write_str(message),
            Self::Protocol(message) => {
                write!(f, "The AI server sent an unexpected response: {message}")
            }
            Self::Cancelled => f.write_str("The AI request was cancelled."),
        }
    }
}

impl std::error::Error for LlmError {}

impl From<reqwest::Error> for LlmError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else {
            Self::Unreachable(err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    use super::*;

    /// A small HTTP server, so the client is exercised without a live model.
    fn serve_many(
        responses: Vec<(&'static str, &'static str, &'static str)>,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a test port");
        let address = listener.local_addr().expect("test port");
        let handle = std::thread::spawn(move || {
            for (status, content_type, body) in responses {
                let (mut socket, _) = listener.accept().expect("accept a request");
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request);
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .expect("write the test response");
            }
        });
        (format!("http://{address}/v1"), handle)
    }

    fn serve_once(
        status: &'static str,
        content_type: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<()>) {
        serve_many(vec![(status, content_type, body)])
    }

    fn client_for(base_url: String) -> Client {
        Client::new(&AiSettings {
            base_url,
            chat_model: Some("test-model".into()),
            ..AiSettings::default()
        })
        .expect("a valid test client")
    }

    #[test]
    fn list_models_reads_the_openai_shape() {
        let (base_url, server) = serve_once(
            "200 OK",
            "application/json",
            r#"{"data":[{"id":"qwen2.5-coder"},{"id":"llama3.2"}]}"#,
        );
        let client = client_for(base_url);
        let models = futures::executor::block_on(client.list_models()).unwrap();
        assert_eq!(models, ["qwen2.5-coder", "llama3.2"]);
        server.join().unwrap();
    }

    #[test]
    fn summarize_returns_the_completion_content() {
        let (base_url, server) = serve_once(
            "200 OK",
            "application/json",
            r#"{"choices":[{"message":{"role":"assistant","content":"short summary"},"finish_reason":"stop"}]}"#,
        );
        let client = client_for(base_url);
        let summary = futures::executor::block_on(client.summarize("old conversation")).unwrap();
        assert_eq!(summary, "short summary");
        server.join().unwrap();
    }

    #[test]
    fn redirects_are_not_followed() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind a test port");
        let address = listener.local_addr().expect("test port");
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept a request");
            let mut request = [0u8; 4096];
            let _ = socket.read(&mut request);
            let response = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            socket
                .write_all(response.as_bytes())
                .expect("write the test response");
        });
        let client = client_for(format!("http://{address}/v1"));
        let err = futures::executor::block_on(client.chat(&[ChatMessage::user("hello")], &[]))
            .expect_err("a redirect must not be followed");
        assert!(
            matches!(err, LlmError::HttpStatus { status: 302, .. }),
            "expected the 302 itself to surface, got {err:?}"
        );
        server.join().unwrap();
    }

    #[test]
    fn chat_returns_the_assistant_message() {
        let (base_url, server) = serve_once(
            "200 OK",
            "application/json",
            r#"{"choices":[{"message":{"role":"assistant","content":"Hi there"},"finish_reason":"stop"}]}"#,
        );
        let client = client_for(base_url);
        let response =
            futures::executor::block_on(client.chat(&[ChatMessage::user("hello")], &[])).unwrap();
        assert_eq!(
            response.choices[0].message.content.as_deref(),
            Some("Hi there")
        );
        assert_eq!(response.choices[0].finish_reason.as_deref(), Some("stop"));
        server.join().unwrap();
    }

    #[test]
    fn chat_stream_delivers_events_and_returns_the_full_text() {
        let (base_url, server) = serve_once(
            "200 OK",
            "text/event-stream",
            concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
                "data: [DONE]\n\n",
            ),
        );
        let client = client_for(base_url);
        let mut events = Vec::new();
        let accumulator = futures::executor::block_on(client.chat_stream(
            &[ChatMessage::user("hello")],
            &[],
            |event| events.push(event),
        ))
        .unwrap();
        assert_eq!(accumulator.text, "Hello");
        assert!(matches!(events.first(), Some(SseEvent::Chunk(_))));
        assert_eq!(events.last(), Some(&SseEvent::Done));
        server.join().unwrap();
    }

    #[test]
    fn chat_stream_accepts_a_closed_stream_without_done() {
        let (base_url, server) = serve_once(
            "200 OK",
            "text/event-stream",
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        );
        let client = client_for(base_url);
        let accumulator = futures::executor::block_on(client.chat_stream(
            &[ChatMessage::user("hello")],
            &[],
            |_| {},
        ))
        .unwrap();
        assert_eq!(accumulator.text, "partial");
        server.join().unwrap();
    }

    #[test]
    fn chat_falls_back_to_the_first_advertised_model() {
        let (base_url, server) = serve_many(vec![
            (
                "200 OK",
                "application/json",
                r#"{"data":[{"id":"first-model"},{"id":"second-model"}]}"#,
            ),
            (
                "200 OK",
                "application/json",
                r#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#,
            ),
        ]);
        let client = Client::new(&AiSettings {
            base_url,
            ..AiSettings::default()
        })
        .unwrap();
        let response =
            futures::executor::block_on(client.chat(&[ChatMessage::user("hello")], &[])).unwrap();
        assert_eq!(response.choices[0].message.content.as_deref(), Some("ok"));
        server.join().unwrap();
    }

    #[test]
    fn a_non_success_status_keeps_the_body_for_the_error() {
        let (base_url, server) = serve_once("404 Not Found", "text/plain", "not found");
        let client = client_for(base_url);
        let error = futures::executor::block_on(client.list_models()).unwrap_err();
        match error {
            LlmError::HttpStatus { status, body } => {
                assert_eq!(status, 404);
                assert!(body.contains("not found"));
            }
            other => panic!("expected an HTTP error, got {other:?}"),
        }
        server.join().unwrap();
    }

    #[test]
    fn the_endpoint_is_normalized_and_validated() {
        let settings = AiSettings {
            base_url: "  http://localhost:11434/v1/  ".into(),
            ..AiSettings::default()
        };
        let client = Client::new(&settings).unwrap();
        assert_eq!(client.base_url(), "http://localhost:11434/v1");

        let settings = AiSettings {
            base_url: "localhost:11434".into(),
            ..AiSettings::default()
        };
        assert!(matches!(Client::new(&settings), Err(LlmError::Config(_))));

        // No TLS backend is compiled in yet, so say that plainly instead of
        // failing later with a transport error.
        let settings = AiSettings {
            base_url: "https://api.example.com/v1".into(),
            ..AiSettings::default()
        };
        let error = Client::new(&settings).unwrap_err();
        assert!(error.to_string().contains("local HTTP"));

        // Loopback means loopback: hosts that merely start with "127." are
        // real domain names and must be rejected like any remote host.
        for base_url in [
            "http://10.0.0.5:11434/v1",
            "http://127.evil.com/v1",
            "http://127.0.0.1.evil.com/v1",
        ] {
            let settings = AiSettings {
                base_url: base_url.into(),
                ..AiSettings::default()
            };
            assert!(
                matches!(Client::new(&settings), Err(LlmError::Config(_))),
                "{base_url} should be rejected"
            );
        }
        for base_url in [
            "http://127.0.0.1:11434/v1",
            "http://127.1:11434/v1",
            "http://[::1]:11434/v1",
        ] {
            let settings = AiSettings {
                base_url: base_url.into(),
                ..AiSettings::default()
            };
            assert!(
                Client::new(&settings).is_ok(),
                "{base_url} should be accepted"
            );
        }
    }

    #[test]
    fn completion_model_falls_back_to_the_chat_model() {
        let settings = AiSettings {
            chat_model: Some("chat-model".into()),
            completion_model: None,
            ..AiSettings::default()
        };
        let client = Client::new(&settings).unwrap();
        assert_eq!(client.model(), Some("chat-model"));
        assert_eq!(client.completion_model(), Some("chat-model"));
    }

    #[test]
    fn tool_definitions_use_the_openai_type_key() {
        let definition = ToolDefinition {
            kind: "function".into(),
            function: ToolFunction {
                name: "read_file".into(),
                description: "Read a file".into(),
                parameters: serde_json::json!({"type": "object"}),
            },
        };
        let json = serde_json::to_value(definition).unwrap();
        assert_eq!(json["type"], "function");
        assert!(json.get("kind").is_none());
    }
}
