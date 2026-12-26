use crate::chatgpt;
use reqwest::{Client, Response, StatusCode, header, redirect};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use url::{Host, Url};

const SERVICE: &str = "io.github.gildowpersonal.harness2";
const MAX_REPLY: usize = 8 * 1024 * 1024;
const MAX_CLI_FAILURE: &str =
    "Codex did not complete the request. Check the model, sign-in, and usage limits in Settings.";
const STOPPED: &str = "Stopped by you.";
const INTERVAL: Duration = Duration::from_millis(40);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const CLAUDE_VERSION: &str = "2026-10-21";

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
enum Format {
    Chat,
    Responses,
    Claude,
    Gemini,
}

#[derive(Deserialize, Serialize)]
struct Connection {
    provider: String,
    base: String,
    model: String,
    key: String,
    #[serde(default)]
    workspace: String,
    format: Format,
}

fn key_account(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("api-claude-v1"),
        "gemini" => Some("api-gemini-v1"),
        "api" => Some("api-custom-v1"),
        _ => None,
    }
}

fn native_api(provider: &str) -> Option<(&'static str, Format)> {
    match provider {
        "claude" => Some(("https://api.anthropic.com/v1", Format::Claude)),
        "gemini" => Some((GEMINI_BASE, Format::Gemini)),
        _ => None,
    }
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 200
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/@".contains(&byte))
}

fn gemini_slug(model: &str) -> Option<&str> {
    let slug = model.strip_prefix("models/").unwrap_or(model);
    (valid_model(slug) && !slug.contains([':', '/', '@'])).then_some(slug)
}

pub(crate) fn text_gemini(model: &str) -> bool {
    gemini_slug(model).is_some_and(|slug| {
        !slug.split(['-', '_']).any(|part| {
            matches!(
                part,
                "tts" | "audio" | "image" | "music" | "video" | "lyria" | "veo"
            )
        })
    })
}

fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(addr)) => addr == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(addr)) => addr.is_loopback(),
        _ => false,
    }
}

fn endpoint(base: &str) -> Result<Url, String> {
    let invalid = || {
        "Use an HTTPS base URL without embedded credentials, a query, or a fragment. HTTP is supported only for loopback."
            .to_owned()
    };
    let (scheme, tail) = base.split_once("://").ok_or_else(invalid)?;
    if base.len() > 2_048
        || !matches!(scheme, "https" | "http")
        || tail
            .split('/')
            .next()
            .is_some_and(|host| host.contains('@'))
        || base.contains('\\')
        || base.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    let url = Url::parse(base).map_err(|_| invalid())?;
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.scheme() == "http" && !loopback(&url))
    {
        return Err(invalid());
    }
    Ok(url)
}

impl Connection {
    fn new(
        provider: &str,
        base: &str,
        model: &str,
        key: &str,
        format: &str,
    ) -> Result<Self, String> {
        let (base, format) = match native_api(provider) {
            Some(api) => api,
            None => match format {
                "chat" => (base, Format::Chat),
                "responses" => (base, Format::Responses),
                _ => return Err("Choose Chat Completions or Responses in Settings.".into()),
            },
        };
        let url = endpoint(base.trim())?;
        let model = model.trim();
        let key = key.trim();
        if !valid_model(model) || (format == Format::Gemini && gemini_slug(model).is_none()) {
            return Err("Enter a valid model ID in Settings.".into());
        }
        if (key.is_empty() && !loopback(&url))
            || key.len() > 4_096
            || !key.bytes().all(|c| c.is_ascii_graphic())
        {
            return Err("Enter a valid API key in Settings.".into());
        }
        Ok(Self {
            provider: provider.into(),
            base: url.as_str().trim_end_matches('/').into(),
            model: model.into(),
            key: key.into(),
            workspace: String::new(),
            format,
        })
    }

    fn with_workspace(mut self, id: &str) -> Result<Self, String> {
        if id.is_empty() {
            return Ok(self);
        }
        if self.format != Format::Claude
            || id.len() > 128
            || !id
                .strip_prefix("wrkspc_")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err("Enter the Claude workspace ID beginning with wrkspc_ or leave it blank for a workspace key.".into());
        }
        self.workspace = id.into();
        Ok(self)
    }

    fn api(&self) -> Api<'_> {
        Api {
            base: &self.base,
            format: self.format,
            workspace: &self.workspace,
            auth: Auth::Key(&self.key),
        }
    }
}

#[derive(Clone, Copy)]
enum Auth<'a> {
    Key(&'a str),
    Google { token: &'a str, project: &'a str },
}

#[derive(Clone, Copy)]
struct Api<'a> {
    base: &'a str,
    format: Format,
    workspace: &'a str,
    auth: Auth<'a>,
}

impl Api<'_> {
    fn request(
        &self,
        client: &Client,
        model: &str,
        prompt: &str,
        stream: bool,
    ) -> Result<reqwest::RequestBuilder, String> {
        let base = self.base;
        let (suffix, mut body) = match self.format {
            Format::Chat => (
                "/chat/completions",
                json!({"model": model, "messages": [{"role": "user", "content": prompt}]}),
            ),
            Format::Responses => (
                "/responses",
                json!({"model": model, "input": prompt, "store": false}),
            ),
            Format::Claude => (
                "/messages",
                json!({"model": model, "messages": [{"role": "user", "content": prompt}], "max_tokens": 4096}),
            ),
            Format::Gemini => {
                let slug =
                    gemini_slug(model).ok_or("Enter a valid Gemini model ID in Settings.")?;
                let method = if stream {
                    "streamGenerateContent?alt=sse"
                } else {
                    "generateContent"
                };
                let request = client
                    .post(format!("{base}/models/{slug}:{method}"))
                    .json(&json!({"contents":[{"role":"user", "parts":[{"text":prompt}]}]}));
                return self.authenticate(request);
            }
        };
        if stream {
            body["stream"] = json!(true);
        }
        self.authenticate(client.post(format!("{base}{suffix}")).json(&body))
    }

    fn authenticate(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, String> {
        Ok(match (self.format, self.auth) {
            (Format::Gemini, Auth::Google { token, project }) => request
                .bearer_auth(token)
                .header("x-goog-user-project", project),
            (Format::Gemini, Auth::Key(key)) => {
                request.header("x-goog-api-key", private_header(key)?)
            }
            (Format::Claude, Auth::Key(key)) => {
                let request = request
                    .header("anthropic-version", CLAUDE_VERSION)
                    .header("x-api-key", private_header(key)?);
                if self.workspace.is_empty() {
                    request
                } else {
                    request.header("anthropic-workspace-id", self.workspace)
                }
            }
            (_, Auth::Key("")) => request,
            (_, Auth::Key(key)) => request.bearer_auth(key),
            (_, Auth::Google { .. }) => {
                return Err("Google sign-in requires a Gemini model.".into());
            }
        })
    }

    fn status_error(&self, status: StatusCode) -> String {
        if matches!(self.auth, Auth::Google { .. }) && matches!(status.as_u16(), 401 | 403) {
            "Google denied access. Check sign-in, Gemini API enablement, and permissions for the quota project.".into()
        } else {
            http_error(status)
        }
    }
}

fn private_header(key: &str) -> Result<header::HeaderValue, String> {
    let mut value =
        header::HeaderValue::from_str(key).map_err(|_| "Enter a valid API key in Settings.")?;
    value.set_sensitive(true);
    Ok(value)
}

pub fn configure(
    provider: &str,
    base: &str,
    model: &str,
    key: &str,
    format: &str,
    workspace: &str,
) -> Result<(), String> {
    let account = key_account(provider).ok_or("This provider does not use an API key.")?;
    let connection =
        Connection::new(provider, base, model, key, format)?.with_workspace(workspace)?;
    let data = serde_json::to_vec(&connection).map_err(|_| "Could not encode the connection.")?;
    set_generic_password(SERVICE, account, &data)
        .map_err(|_| "Could not save the connection in your Mac’s Keychain.".into())
}

fn connection(provider: &str) -> Result<Connection, String> {
    let account = key_account(provider).ok_or("Unknown provider.")?;
    let data = get_generic_password(SERVICE, account)
        .map_err(|_| "Connect this provider in Settings and unlock your Mac’s Keychain.")?;
    let config: Connection = serde_json::from_slice(&data)
        .map_err(|_| "The saved connection is invalid. Reconnect the provider in Settings.")?;
    if config.provider != provider {
        return Err("The saved connection belongs to a different provider.".into());
    }
    Connection::new(
        provider,
        &config.base,
        &config.model,
        &config.key,
        match config.format {
            Format::Chat | Format::Claude | Format::Gemini => "chat",
            Format::Responses => "responses",
        },
    )?
    .with_workspace(&config.workspace)
}

pub fn installed(provider: &str) -> bool {
    match provider {
        "codex" => codex_path().is_some(),
        "chatgpt" => true,
        _ => key_account(provider).is_some(),
    }
}

pub fn profile(provider: &str, cancel: &AtomicBool) -> Option<String> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    match provider {
        "codex" => codex_connected(cancel).then(|| "Signed in with ChatGPT".into()),
        "chatgpt" => chatgpt::profile(),
        _ => connection(provider).ok().map(|config| config.model),
    }
}

pub fn models(provider: &str) -> Result<Vec<String>, String> {
    match provider {
        "codex" => Ok(codex_models()),
        "chatgpt" => chatgpt::models(),
        _ => Ok(connection(provider)
            .map(|config| vec![config.model])
            .unwrap_or_default()),
    }
}

pub fn discover_models(provider: &str) -> Result<Vec<String>, String> {
    let config = connection(provider)?;
    api_runtime()?.block_on(load_models(config.api()))
}

pub fn discover_google_models(token: &str, project: &str) -> Result<Vec<String>, String> {
    let api = google_api(token, project)?;
    api_runtime()?.block_on(load_models(api))
}

async fn load_models(api: Api<'_>) -> Result<Vec<String>, String> {
    let client = network_client()?;
    let request = client
        .get(format!("{}/models", api.base))
        .timeout(Duration::from_secs(10));
    let request = match api.format {
        Format::Gemini => request.query(&[("pageSize", 64)]),
        Format::Claude => request.query(&[("limit", 64)]),
        _ => request,
    };
    let mut response = api
        .authenticate(request)?
        .send()
        .await
        .map_err(network_error)?;
    if !response.status().is_success() {
        return Err(api.status_error(response.status()));
    }
    let body = read_body(&mut response, 512 * 1024).await?;
    model_ids(api.format, &parse_json(&body)?)
}

fn model_ids(format: Format, body: &Value) -> Result<Vec<String>, String> {
    let entries = &body[if format == Format::Gemini {
        "models"
    } else {
        "data"
    }];
    let entries = entries
        .as_array()
        .ok_or("The API returned an invalid model list.")?;
    let mut ids = Vec::new();
    for entry in entries {
        let id = if format == Format::Gemini {
            if !entry["supportedGenerationMethods"]
                .as_array()
                .is_some_and(|methods| methods.iter().any(|method| method == "generateContent"))
            {
                continue;
            }
            entry["name"]
                .as_str()
                .and_then(gemini_slug)
                .filter(|slug| text_gemini(slug))
        } else {
            entry["id"].as_str().filter(|id| valid_model(id))
        };
        if let Some(id) = id
            && !ids.iter().any(|saved| saved == id)
        {
            ids.push(id.to_owned());
            if ids.len() == 64 {
                break;
            }
        }
    }
    Ok(ids)
}

pub fn login(provider: &str, cancel: &AtomicBool) -> Result<(), String> {
    check_cancel(cancel)?;
    match provider {
        "codex" => {
            let (status, _, _) = run_codex(&["login"], &[], Duration::from_secs(600), cancel)?;
            if status.success() && codex_connected(cancel) {
                Ok(())
            } else if cancel.load(Ordering::Relaxed) {
                Err(STOPPED.into())
            } else {
                Err("Codex sign-in did not finish. Complete the sign-in in your browser.".into())
            }
        }
        "chatgpt" => chatgpt::login(cancel),
        _ => Err("Configure the provider’s API key in Settings.".into()),
    }
}

pub fn logout(provider: &str) -> Result<(), String> {
    if provider == "chatgpt" {
        return chatgpt::logout();
    }
    let account =
        key_account(provider).ok_or("Use Codex’s own sign-out command to disconnect Codex.")?;
    match delete_generic_password(SERVICE, account) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == -25300 => Ok(()), // errSecItemNotFound
        Err(_) => Err("Could not remove the saved connection from your Mac’s Keychain.".into()),
    }
}

pub fn generate(
    provider: &str,
    model: &str,
    prompt: &str,
    cancel: &AtomicBool,
    delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    check_cancel(cancel)?;
    if !model.is_empty() && !valid_model(model) {
        return Err("Enter a valid model ID in Settings.".into());
    }
    let result = match provider {
        "codex" => codex_generate(model, prompt, cancel),
        "chatgpt" => chatgpt::generate(model, prompt, cancel, delta),
        _ => {
            let config = connection(provider)?;
            let model = if model.is_empty() {
                &config.model
            } else {
                model
            };
            run_api(config.api(), model, prompt, cancel, delta)
        }
    }?;
    check_cancel(cancel)?;
    let result = result.trim();
    if result.is_empty() {
        Err("The provider returned no answer.".into())
    } else {
        Ok(result.into())
    }
}

pub fn generate_google(
    model: &str,
    prompt: &str,
    token: &str,
    project: &str,
    cancel: &AtomicBool,
    delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    run_api(google_api(token, project)?, model, prompt, cancel, delta)
}

fn google_api<'a>(token: &'a str, project: &'a str) -> Result<Api<'a>, String> {
    if token.is_empty() || token.len() > 16_384 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Sign in with Google again in Settings.".into());
    }
    let chars = project.as_bytes();
    if chars.len() > 63
        || !chars.first().is_some_and(u8::is_ascii_alphanumeric)
        || !chars.last().is_some_and(u8::is_ascii_alphanumeric)
        || !chars
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("Enter a valid Google Cloud project ID or number in Settings.".into());
    }
    Ok(Api {
        base: GEMINI_BASE,
        format: Format::Gemini,
        workspace: "",
        auth: Auth::Google { token, project },
    })
}

fn run_api(
    api: Api<'_>,
    model: &str,
    prompt: &str,
    cancel: &AtomicBool,
    delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    check_cancel(cancel)?;
    api_runtime()?.block_on(api_generate(api, model, prompt, cancel, delta))
}

fn api_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not start the provider request.".into())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err(STOPPED.into())
    } else {
        Ok(())
    }
}

async fn stopped(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(INTERVAL).await;
    }
}

fn network_client() -> Result<Client, String> {
    Client::builder()
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .resolve(
            "localhost",
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        )
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(60))
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| "Could not initialize the API connection.".into())
}

async fn api_generate(
    api: Api<'_>,
    model: &str,
    prompt: &str,
    cancel: &AtomicBool,
    delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let client = network_client()?;
    tokio::select! {
        biased;
        () = stopped(cancel) => Err(STOPPED.into()),
        result = api_request(&client, api, model, prompt, delta) => result,
    }
}

async fn api_request(
    client: &Client,
    api: Api<'_>,
    model: &str,
    prompt: &str,
    delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    for stream in [true, false] {
        let request = api.request(client, model, prompt, stream)?;
        let mut response = request.send().await.map_err(network_error)?;
        let status = response.status();
        if !status.is_success() {
            if stream && matches!(status.as_u16(), 400 | 422 | 501) {
                let body = read_body(&mut response, 32_768).await.unwrap_or_default();
                if stream_rejected(&body) {
                    continue;
                }
            }
            return Err(api.status_error(status));
        }
        let event_stream = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"));
        if event_stream {
            let mut events = EventStream::new(api.format);
            while let Some(chunk) = response.chunk().await.map_err(network_error)? {
                events.feed(&chunk, delta)?;
                if events.ended {
                    break;
                }
            }
            return events.finish(delta);
        }
        let body = read_body(&mut response, MAX_REPLY).await?;
        return response_text(api.format, &parse_json(&body)?);
    }
    Err("This endpoint did not return a usable response.".into())
}

fn network_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "The API request timed out.".into()
    } else {
        "Could not connect to the API. Check the endpoint and your network.".into()
    }
}

fn http_error(status: StatusCode) -> String {
    match status.as_u16() {
        401 | 403 => "The API rejected this key or model. Check access in Settings.".into(),
        429 => {
            "The API rate limit or account quota was reached. Check your provider’s usage.".into()
        }
        _ => format!(
            "The API returned HTTP {}. Check the endpoint and model in Settings.",
            status.as_u16()
        ),
    }
}

async fn read_body(response: &mut Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if bytes.len() + chunk.len() > limit {
            return Err("The provider response was too large.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn stream_rejected(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let error = &value["error"];
    error["param"] == "stream"
        || error["code"] == "stream_unsupported"
        || error["message"].as_str().is_some_and(|message| {
            let message = message.to_ascii_lowercase();
            message.contains("stream")
                && (message.contains("not supported") || message.contains("unsupported"))
        })
}

fn parse_json(bytes: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(bytes).map_err(|_| "The provider sent an invalid response.".into())
}

fn claude_stop(reason: &Value) -> Result<(), String> {
    match reason.as_str() {
        Some("end_turn" | "stop_sequence") => Ok(()),
        Some("max_tokens" | "model_context_window_exceeded") => {
            Err("Claude reached an output or context limit before completing the answer.".into())
        }
        Some("refusal") => Err("Claude declined this request.".into()),
        _ => Err("Claude did not complete the answer.".into()),
    }
}

fn gemini_parts(value: &Value) -> Result<(impl Iterator<Item = &str>, bool), String> {
    if value["promptFeedback"]["blockReason"]
        .as_str()
        .is_some_and(|reason| reason != "BLOCK_REASON_UNSPECIFIED")
    {
        return Err("Gemini declined this request.".into());
    }
    let candidate = &value["candidates"][0];
    let finished = match candidate["finishReason"].as_str() {
        Some("STOP") => true,
        None | Some("FINISH_REASON_UNSPECIFIED") => false,
        Some("MAX_TOKENS") => {
            return Err("Gemini reached its output limit before completing the answer.".into());
        }
        _ => return Err("Gemini did not complete the answer.".into()),
    };
    let parts = candidate["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["thought"] != true)
        .filter_map(|p| p["text"].as_str());
    Ok((parts, finished))
}

fn response_text(format: Format, value: &Value) -> Result<String, String> {
    if !value["error"].is_null() {
        return Err("The provider reported an error during the response.".into());
    }
    let text = match format {
        Format::Chat => {
            let choice = &value["choices"][0];
            if !choice["finish_reason"].is_null() && choice["finish_reason"] != "stop" {
                return Err("The API did not complete the answer.".into());
            }
            choice["message"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        }
        Format::Responses => {
            if value["status"] != "completed" {
                return Err("The API did not complete the answer.".into());
            }
            value["output"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["type"] == "message")
                .flat_map(|item| item["content"].as_array().into_iter().flatten())
                .filter(|part| part["type"] == "output_text")
                .filter_map(|part| part["text"].as_str())
                .collect()
        }
        Format::Claude => {
            claude_stop(&value["stop_reason"])?;
            value["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "text")
                .filter_map(|part| part["text"].as_str())
                .collect()
        }
        Format::Gemini => {
            let (parts, finished) = gemini_parts(value)?;
            if !finished {
                return Err("Gemini did not complete the answer.".into());
            }
            parts.collect()
        }
    };
    if text.trim().is_empty() {
        Err("The provider returned no answer.".into())
    } else {
        Ok(text)
    }
}

struct EventStream {
    format: Format,
    total: usize,
    line: Vec<u8>,
    data: Vec<u8>,
    text: String,
    ended: bool,
    finished: bool,
}

impl EventStream {
    fn new(format: Format) -> Self {
        Self {
            format,
            total: 0,
            line: Vec::new(),
            data: Vec::new(),
            text: String::new(),
            ended: false,
            finished: false,
        }
    }

    fn feed(&mut self, bytes: &[u8], delta: &mut dyn FnMut(&str)) -> Result<(), String> {
        self.total += bytes.len();
        if self.total > MAX_REPLY {
            return Err("The provider response was too large.".into());
        }
        for segment in bytes.split_inclusive(|&byte| byte == b'\n') {
            self.line.extend_from_slice(segment);
            if segment.ends_with(b"\n") {
                self.read_line(delta)?;
                if self.ended {
                    break;
                }
            }
        }
        Ok(())
    }

    fn read_line(&mut self, delta: &mut dyn FnMut(&str)) -> Result<(), String> {
        let line = self.line.strip_suffix(b"\n").unwrap_or(&self.line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            self.read_event(delta)?;
        } else if let Some(data) = line.strip_prefix(b"data:") {
            if !self.data.is_empty() {
                self.data.push(b'\n');
            }
            self.data
                .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
        }
        self.line.clear();
        Ok(())
    }

    fn read_event(&mut self, delta: &mut dyn FnMut(&str)) -> Result<(), String> {
        let data = std::mem::take(&mut self.data);
        if data.is_empty() {
            return Ok(());
        }
        if data == b"[DONE]" && matches!(self.format, Format::Chat | Format::Responses) {
            self.ended = true;
            self.finished |= self.format == Format::Chat;
            return Ok(());
        }
        let event = parse_json(&data)?;
        if !event["error"].is_null() {
            return Err("The provider reported an error during the response.".into());
        }
        let text = match self.format {
            Format::Chat => {
                let choice = &event["choices"][0];
                if let Some(reason) = choice["finish_reason"].as_str() {
                    if reason != "stop" {
                        return Err("The API did not complete the answer.".into());
                    }
                    self.finished = true;
                }
                choice["delta"]["content"].as_str()
            }
            Format::Responses => match event["type"].as_str() {
                Some("response.output_text.delta") => event["delta"].as_str(),
                Some("response.completed") => {
                    if !event["response"].is_null() {
                        self.text = response_text(self.format, &event["response"])?;
                    }
                    self.finished = true;
                    self.ended = true;
                    None
                }
                Some("response.failed" | "response.incomplete" | "error") => {
                    return Err("The API did not complete the answer.".into());
                }
                _ => None,
            },
            Format::Claude => match event["type"].as_str() {
                Some("content_block_start") if event["content_block"]["type"] == "text" => {
                    event["content_block"]["text"].as_str()
                }
                Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                    event["delta"]["text"].as_str()
                }
                Some("message_delta") if !event["delta"]["stop_reason"].is_null() => {
                    claude_stop(&event["delta"]["stop_reason"])?;
                    self.finished = true;
                    None
                }
                Some("message_stop") if self.finished => {
                    self.ended = true;
                    None
                }
                Some("message_stop" | "error") => {
                    return Err("Claude did not complete the answer.".into());
                }
                _ => None,
            },
            Format::Gemini => {
                let (parts, finished) = gemini_parts(&event)?;
                for text in parts {
                    self.text.push_str(text);
                    delta(text);
                }
                self.finished = finished;
                self.ended = finished;
                None
            }
        };
        if let Some(text) = text {
            self.text.push_str(text);
            delta(text);
        }
        Ok(())
    }

    fn finish(mut self, delta: &mut dyn FnMut(&str)) -> Result<String, String> {
        if !self.line.is_empty() {
            self.read_line(delta)?;
        }
        self.read_event(delta)?;
        if self.finished
            && (self.format != Format::Claude || self.ended)
            && !self.text.trim().is_empty()
        {
            Ok(self.text)
        } else {
            Err("The API stream ended before a complete answer arrived.".into())
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn codex_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = home_dir() {
        dirs.extend([".local/bin", ".cargo/bin", ".npm-global/bin", "bin"].map(|d| home.join(d)));
    }
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path).filter(|p| p.is_absolute()));
    }
    dirs
}

fn is_mach_executable(path: &Path) -> bool {
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    else {
        return false;
    };
    let mut magic = [0; 4];
    file.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        && file.read_exact(&mut magic).is_ok()
        && matches!(
            u32::from_be_bytes(magic),
            0xcffaedfe | 0xcafebabe | 0xcafebabf
        )
}

fn native_codex(launcher: &Path) -> Option<PathBuf> {
    let path = launcher.canonicalize().ok()?;
    if is_mach_executable(&path) {
        return Some(path);
    }
    // The npm installation includes the same native executable behind its JS launcher.
    if !path.ends_with("bin/codex.js") {
        return None;
    }
    let root = path.parent()?.parent()?;
    let (arch, triple) = if cfg!(target_arch = "aarch64") {
        ("arm64", "aarch64-apple-darwin")
    } else {
        ("x64", "x86_64-apple-darwin")
    };
    let package = format!("@openai/codex-darwin-{arch}");
    let vendor = format!("vendor/{triple}/bin/codex");
    [
        root.join("node_modules").join(&package),
        root.join("../..").join(&package),
        root.to_owned(),
    ]
    .into_iter()
    .filter_map(|p| p.join(&vendor).canonicalize().ok())
    .find(|p| is_mach_executable(p))
}

fn codex_path() -> Option<PathBuf> {
    codex_dirs()
        .into_iter()
        .find_map(|dir| native_codex(&dir.join("codex")))
}

fn codex_models() -> Vec<String> {
    fn read() -> Option<Vec<String>> {
        let cached = home_dir()?.join(".codex/models_cache.json");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(cached)
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let value: Value = serde_json::from_reader(file.take(2_000_000)).ok()?;
        let mut models = Vec::new();
        for entry in value["models"].as_array()? {
            if entry["visibility"] == "list"
                && let Some(slug) = entry["slug"].as_str()
                && valid_model(slug)
                && !models.iter().any(|item| item == slug)
            {
                models.push(slug.to_owned());
                if models.len() == 64 {
                    break;
                }
            }
        }
        Some(models)
    }
    read().unwrap_or_default()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let suffix = u128::from_ne_bytes(random);
        let dir = env::temp_dir().join(format!("harness2-codex-{suffix:032x}"));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ProcessGroup {
    child: Child,
    exited: bool,
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if !self.exited {
            // process_group(0) made the child the leader of this job’s process group.
            unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

fn nonblocking(pipe: &impl AsRawFd) -> io::Result<()> {
    let fd = pipe.as_raw_fd();
    // The caller owns an open pipe. Preserve its flags while enabling polling.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drain(reader: &mut impl Read, output: &mut Vec<u8>) -> io::Result<()> {
    let mut buffer = [0; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) if output.len() + n <= MAX_REPLY => output.extend_from_slice(&buffer[..n]),
            Ok(_) => return Err(io::Error::other("CLI output exceeded its limit")),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn cli_job(
    command: &mut Command,
    mut input: &[u8],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    check_cancel(cancel)?;
    let child = command
        .process_group(0)
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Could not start the local Codex CLI.")?;
    let mut job = ProcessGroup {
        child,
        exited: false,
    };
    let mut stdin = job.child.stdin.take();
    let mut stdout = job.child.stdout.take().expect("stdout is piped");
    let mut stderr = job.child.stderr.take().expect("stderr is piped");
    let pipe_error = |_| "Could not communicate with the local Codex CLI.";
    nonblocking(&stdout).map_err(pipe_error)?;
    nonblocking(&stderr).map_err(pipe_error)?;
    if let Some(pipe) = &stdin {
        nonblocking(pipe).map_err(pipe_error)?;
    }
    let deadline = Instant::now() + timeout;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    loop {
        check_cancel(cancel)?;
        if Instant::now() >= deadline {
            return Err("The local Codex CLI timed out.".into());
        }
        if let Some(pipe) = &mut stdin {
            match pipe.write(input) {
                Ok(n) => input = &input[n..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => stdin = None,
                Err(_) => return Err("Could not send the prompt to Codex.".into()),
            }
            if input.is_empty() {
                stdin = None;
            }
        }
        drain(&mut stdout, &mut out).map_err(pipe_error)?;
        drain(&mut stderr, &mut err).map_err(pipe_error)?;
        if let Some(status) = job.child.try_wait().map_err(pipe_error)? {
            job.exited = true;
            drain(&mut stdout, &mut out).map_err(pipe_error)?;
            drain(&mut stderr, &mut err).map_err(pipe_error)?;
            return Ok((status, out, err));
        }
        thread::sleep(INTERVAL);
    }
}

fn run_codex(
    args: &[&str],
    input: &[u8],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), String> {
    let path = codex_path().ok_or("Install the Codex CLI and reopen Harness².")?;
    let scratch = Scratch::new().map_err(|_| "Could not create an isolated folder for Codex.")?;
    let mut command = Command::new(path);
    command.args(args).current_dir(&scratch.0).env_clear();
    for key in ["HOME", "USER", "LOGNAME", "TMPDIR", "LANG", "LC_CTYPE"] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    if let Ok(path) = env::join_paths(codex_dirs()) {
        command.env("PATH", path);
    }
    cli_job(&mut command, input, timeout, cancel)
}

fn codex_connected(cancel: &AtomicBool) -> bool {
    run_codex(&["login", "status"], &[], Duration::from_secs(5), cancel).is_ok_and(
        |(status, out, err)| {
            status.success()
                && [&out, &err].into_iter().any(|bytes| {
                    String::from_utf8_lossy(bytes)
                        .to_ascii_lowercase()
                        .contains("logged in using chatgpt")
                })
        },
    )
}

fn codex_generate(model: &str, prompt: &str, cancel: &AtomicBool) -> Result<String, String> {
    if !codex_connected(cancel) {
        check_cancel(cancel)?;
        return Err("Sign in to Codex with ChatGPT in Settings.".into());
    }
    let mut args = vec![
        "--ask-for-approval",
        "never",
        "exec",
        "--ignore-user-config",
        "--ignore-rules",
        "--skip-git-repo-check",
        "--ephemeral",
        "--no-read-memories",
        "--no-subagents",
        "--disable",
        "shell_tool",
        "--disable",
        "unified_exec",
        "--disable",
        "apps",
        "--disable",
        "computer_use",
        "--disable",
        "plugins",
        "--sandbox",
        "read-only",
        "--web-search",
        "disabled",
        "-c",
        "project_doc_max_bytes=0",
        "--effort",
        "low",
    ];
    if !model.is_empty() {
        args.extend(["--model", model]);
    }
    args.push("-");
    let (status, output, _) = run_codex(&args, prompt.as_bytes(), REQUEST_TIMEOUT, cancel)?;
    if !status.success() {
        return Err(MAX_CLI_FAILURE.into());
    }
    String::from_utf8(output).map_err(|_| "Codex returned an unreadable response.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
    };

    fn fixture_request(stream: &mut TcpStream) -> (String, Value) {
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut request = BufReader::new(stream);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let length = headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap();
        let mut body = vec![0; length];
        request.read_exact(&mut body).unwrap();
        (headers, serde_json::from_slice(&body).unwrap())
    }

    fn fixture_client() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn validates_endpoints_and_separates_provider_credentials() {
        for address in [
            "https://api.example.test/v1",
            "http://[::1]:8123",
            "http://127.0.0.1:9990/v1",
            "http://localhost:9",
        ] {
            assert!(endpoint(address).is_ok(), "{address}");
        }
        for address in [
            "http://remote.invalid",
            "https://user:pass@api.example.test",
            "https://@api.example.test",
            "https://api.example.test?key=secret",
            "https://api.example.test#fragment",
            "file:///tmp/service",
            "https://api.example.test/\\unescaped",
            "https://api.example.test/a b",
        ] {
            assert!(endpoint(address).is_err(), "{address}");
        }
        assert_ne!(key_account("claude"), key_account("gemini"));
        assert_ne!(key_account("gemini"), key_account("api"));
        let config = Connection::new(
            "claude",
            "http://127.0.0.1",
            "test",
            "unit-test",
            "responses",
        )
        .unwrap();
        let request = config
            .api()
            .request(&Client::new(), "selected", "hello", true)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(request.headers()["x-api-key"], "unit-test");
        assert!(request.headers()["x-api-key"].is_sensitive());
        assert!(!request.headers().contains_key("anthropic-workspace-id"));
        let body = parse_json(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body["model"], "selected");
        assert_eq!(body["max_tokens"], 4096);
        assert_eq!(body["stream"], true);
        assert!(Connection::new("api", "https://api.example.test", "test", "", "chat").is_err());
        assert!(Connection::new("api", "http://localhost:9/v1", "test", "", "responses").is_ok());
    }

    #[test]
    fn streams_complete_chat_and_responses_without_exposing_reasoning() {
        let mut partial = String::new();
        let mut stream = EventStream::new(Format::Chat);
        let mut delta = |text: &str| partial.push_str(text);
        let bytes = b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"never render\"}}]}\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"real reply\"},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        for chunk in bytes.chunks(3) {
            stream.feed(chunk, &mut delta).unwrap();
        }
        assert_eq!(stream.finish(&mut delta).unwrap(), "real reply");
        assert_eq!(partial, "real reply");

        let mut stream = EventStream::new(Format::Responses);
        let mut partial = String::new();
        let mut delta = |text: &str| partial.push_str(text);
        stream.feed(b"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"useful\"}\n\n", &mut delta).unwrap();
        assert!(stream.finish(&mut delta).is_err());
        assert_eq!(partial, "useful");
    }

    #[test]
    fn parses_a_plain_response_and_rejects_incomplete_output() {
        assert_eq!(response_text(Format::Responses, &json!({
            "status": "completed", "output": [
                {"type": "reasoning", "content": [{"type": "output_text", "text": "private"}]},
                {"type": "message", "content": [{"type": "output_text", "text": "public"}]}
            ]
        })).unwrap(), "public");
        assert!(
            response_text(
                Format::Chat,
                &json!({"choices":[{"finish_reason":"length","message":{"content":"partial"}}]})
            )
            .is_err()
        );
        assert!(stream_rejected(br#"{"error":{"param":"stream"}}"#));
        assert!(!stream_rejected(br#"{"error":{"param":"model"}}"#));
    }

    #[test]
    fn cancels_an_api_request_before_response_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Connection::new(
            "api",
            &format!("http://{}", listener.local_addr().unwrap()),
            "fixture",
            "",
            "chat",
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                cancel.store(true, Ordering::Relaxed);
            });
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            assert_eq!(
                runtime
                    .block_on(api_generate(
                        config.api(),
                        "fixture",
                        "dummy",
                        &cancel,
                        &mut |_text| {}
                    ))
                    .unwrap_err(),
                STOPPED
            );
        });
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn streams_provider_output_while_the_local_fixture_is_still_writing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Connection::new(
            "api",
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            "saved",
            "unit-fixture-only",
            "chat",
        )
        .unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let (headers, body) = fixture_request(&mut socket);
            assert!(headers.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer unit-fixture-only")
            );
            assert_eq!(body["model"], "override");
            assert_eq!(body["messages"][0]["content"], "fixture prompt");
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"live\"}}]}\n\n").unwrap();
            assert_eq!(
                receive.recv_timeout(Duration::from_secs(4)).unwrap(),
                "live"
            );
            socket.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\" text\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").unwrap();
        });
        let output = fixture_client()
            .block_on(api_generate(
                config.api(),
                "override",
                "fixture prompt",
                &AtomicBool::new(false),
                &mut |delta| {
                    let _ = send.send(delta.to_owned());
                },
            ))
            .unwrap();
        server.join().unwrap();
        assert_eq!(output, "live text");
    }

    #[test]
    fn only_claude_organization_keys_receive_a_workspace_header() {
        let claude = || Connection::new("claude", "", "test", "fixture", "chat").unwrap();
        assert!(claude().with_workspace("wrkspc_invalid\r\nsecond").is_err());
        let c = claude().with_workspace("wrkspc_01Test42").unwrap();
        let r = c
            .api()
            .request(&Client::new(), "test", "hello", true)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(r.headers()["anthropic-workspace-id"], "wrkspc_01Test42");
        assert!(
            Connection::new("gemini", "", "test", "fixture", "chat")
                .unwrap()
                .with_workspace("wrkspc_01Test42")
                .is_err()
        );
    }

    #[test]
    fn streams_both_native_protocols_with_the_correct_headers() {
        for format in [Format::Claude, Format::Gemini] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}/v1", listener.local_addr().unwrap());
            let api = Api {
                base: &base,
                format,
                workspace: "",
                auth: if format == Format::Claude {
                    Auth::Key("fixture-key")
                } else {
                    Auth::Google {
                        token: "fixture-token",
                        project: "test-project",
                    }
                },
            };
            let (send, receive) = std::sync::mpsc::channel();
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let (headers, body) = fixture_request(&mut socket);
                let headers = headers.to_ascii_lowercase();
                let (first, last) = if format == Format::Claude {
                    assert!(headers.starts_with("post /v1/messages http/1.1"));
                    assert!(headers.contains("x-api-key: fixture-key\r\n"));
                    assert!(headers.contains(&format!("anthropic-version: {CLAUDE_VERSION}\r\n")));
                    assert!(!headers.contains("authorization:"));
                    assert_eq!(body["model"], "test-model");
                    assert_eq!(body["messages"][0]["content"], "fixture prompt");
                    assert_eq!(body["stream"], true);
                    (
                        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"content\":[],\"stop_reason\":null}}\n\n\
                         event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"omit\"}}\n\n\
                         event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"live\"}}\n\n",
                        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\" text\"}}\n\n\
                         event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n\
                         event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
                    )
                } else {
                    assert!(headers.starts_with(
                        "post /v1/models/test-model:streamgeneratecontent?alt=sse http/1.1"
                    ));
                    assert!(headers.contains("authorization: bearer fixture-token\r\n"));
                    assert!(headers.contains("x-goog-user-project: test-project\r\n"));
                    assert!(!headers.contains("x-goog-api-key:"));
                    assert_eq!(body["contents"][0]["parts"][0]["text"], "fixture prompt");
                    assert!(body.get("stream").is_none());
                    (
                        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"omit\",\"thought\":true},{\"text\":\"live\"}]}}]}\n\n",
                        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" text\"}]},\"finishReason\":\"STOP\"}]}\n\n",
                    )
                };
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                socket.write_all(first.as_bytes()).unwrap();
                assert_eq!(
                    receive.recv_timeout(Duration::from_secs(4)).unwrap(),
                    "live"
                );
                socket.write_all(last.as_bytes()).unwrap();
            });
            let reply = fixture_client()
                .block_on(api_generate(
                    api,
                    "test-model",
                    "fixture prompt",
                    &AtomicBool::new(false),
                    &mut |text| {
                        let _ = send.send(text.to_owned());
                    },
                ))
                .unwrap();
            server.join().unwrap();
            assert_eq!(reply, "live text");
        }
    }

    #[test]
    fn native_plain_replies_require_a_complete_text_answer() {
        assert_eq!(response_text(Format::Claude, &json!({
            "content":[{"type":"thinking","thinking":"omit"},{"type":"text","text":"answer"}],
            "stop_reason":"end_turn"
        })).unwrap(), "answer");
        let truncated =
            json!({"content":[{"type":"text","text":"partial"}],"stop_reason":"max_tokens"});
        assert!(
            response_text(Format::Claude, &truncated)
                .unwrap_err()
                .contains("limit")
        );
        let mut claude = EventStream::new(Format::Claude);
        claude.feed(b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n", &mut |_| {}).unwrap();
        assert!(claude.finish(&mut |_| {}).is_err());
        assert_eq!(response_text(Format::Gemini, &json!({
            "candidates":[{"content":{"parts":[{"thought":true,"text":"omit"},{"text":"answer"}]},"finishReason":"STOP"}]
        })).unwrap(), "answer");
        assert!(
            response_text(
                Format::Gemini,
                &json!({"promptFeedback":{"blockReason":"SAFETY"}})
            )
            .is_err()
        );
        let mut gemini = EventStream::new(Format::Gemini);
        assert!(
            gemini
                .feed(
                    b"data: {\"candidates\":[{\"finishReason\":\"MAX_TOKENS\"}]}\n\n",
                    &mut |_| {}
                )
                .unwrap_err()
                .contains("limit")
        );
    }

    #[test]
    fn gemini_request_paths_keep_credentials_on_the_fixed_host() {
        let config = Connection::new(
            "gemini",
            "http://localhost:7",
            "models/test-model",
            "fixture",
            "chat",
        )
        .unwrap();
        let client = Client::new();
        let request = config
            .api()
            .request(&client, "models/test-model", "prompt", false)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            format!("{GEMINI_BASE}/models/test-model:generateContent")
        );
        assert_eq!(request.headers()["x-goog-api-key"], "fixture");
        assert!(request.headers()["x-goog-api-key"].is_sensitive());
        for bad in [
            "//evil.invalid/test",
            "models/../test",
            "test:embedContent",
            "models/a%2Fb",
        ] {
            assert!(config.api().request(&client, bad, "prompt", true).is_err());
        }
        assert!(
            generate_google(
                "test-model",
                "test",
                "bad\nheader",
                "project",
                &AtomicBool::new(false),
                &mut |_| {}
            )
            .is_err()
        );
        assert!(
            generate_google(
                "test-model",
                "test",
                "fixture",
                "bad\nproject",
                &AtomicBool::new(false),
                &mut |_| {}
            )
            .is_err()
        );
    }

    #[test]
    fn discovery_returns_only_usable_model_ids_on_each_shape() {
        let gemini = json!({"models":[
            {"name":"models/test-text","supportedGenerationMethods":["generateContent"]},
            {"name":"models/test-embedding","supportedGenerationMethods":["embedContent"]},
            {"name":"models/test-text","supportedGenerationMethods":["generateContent"]},
            {"name":"models/path/escape","supportedGenerationMethods":["generateContent"]},
            {"name":"models/gemini-3.8-flash-tts","supportedGenerationMethods":["generateContent"]},
            {"name":"models/gemini-flash-preview-image","supportedGenerationMethods":["generateContent"]}
        ]});
        assert_eq!(model_ids(Format::Gemini, &gemini).unwrap(), ["test-text"]);
        let list =
            json!({"data":[{"id":"allowed-model"},{"id":"invalid\nmodel"},{"id":"allowed-model"}]});
        assert_eq!(model_ids(Format::Claude, &list).unwrap(), ["allowed-model"]);
        assert_eq!(
            model_ids(Format::Responses, &list).unwrap(),
            ["allowed-model"]
        );
        assert!(model_ids(Format::Chat, &json!({"error":{"message":"invalid"}})).is_err());
        let list = (0..100)
            .map(|i| json!({"id": format!("model-{i}")}))
            .collect::<Vec<_>>();
        assert_eq!(
            model_ids(Format::Chat, &json!({ "data": list }))
                .unwrap()
                .len(),
            64
        );
    }

    #[test]
    fn discovery_uses_the_account_and_model_listing_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1beta", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let headers = BufReader::new(&mut socket)
                .lines()
                .map(|line| line.unwrap())
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\r\n")
                .to_ascii_lowercase();
            assert!(headers.starts_with("get /v1beta/models?pagesize=64 http/1.1\r\n"));
            assert!(headers.contains("\r\nauthorization: bearer fixture-token"));
            assert!(headers.contains("\r\nx-goog-user-project: fixture-project"));
            assert!(!headers.contains("x-goog-api-key"));
            let body = r#"{"models":[{"name":"models/fixture","supportedGenerationMethods":["generateContent"]}]}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let mut api = google_api("fixture-token", "fixture-project").unwrap();
        assert_eq!(api.base, GEMINI_BASE);
        api.base = &base;
        let models = fixture_client().block_on(load_models(api)).unwrap();
        server.join().unwrap();
        assert_eq!(models, ["fixture"]);
    }

    #[test]
    fn never_follows_an_api_redirect() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let unintended = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Connection::new(
            "api",
            &format!("http://{}/v1", server.local_addr().unwrap()),
            "fixture",
            "unit-fixture-only",
            "responses",
        )
        .unwrap();
        let location = unintended.local_addr().unwrap();
        let serving = thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            let (headers, body) = fixture_request(&mut socket);
            assert!(headers.starts_with("POST /v1/responses HTTP/1.1\r\n"));
            assert_eq!(body["store"], false);
            write!(socket, "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{location}/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let error = fixture_client()
            .block_on(api_generate(
                config.api(),
                "fixture",
                "fixture prompt",
                &AtomicBool::new(false),
                &mut |_| {},
            ))
            .unwrap_err();
        serving.join().unwrap();
        assert!(error.contains("307"));
        unintended.set_nonblocking(true).unwrap();
        assert_eq!(
            unintended.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn codex_runs_the_native_binary_and_never_a_script() {
        let dir = Scratch::new().unwrap();
        let launcher = dir.0.join("bin/codex.js");
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, b"#!/usr/bin/env node\n").unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(native_codex(&launcher).is_none());
        let binary = dir
            .0
            .join("vendor")
            .join(format!("{}-apple-darwin", env::consts::ARCH))
            .join("bin/codex");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/bin/cat", &binary).unwrap();
        assert_eq!(native_codex(&launcher), fs::canonicalize("/bin/cat").ok());
    }

    #[test]
    fn cli_io_is_bounded_and_cancellation_does_not_wait_for_children() {
        let mut command = Command::new("/bin/cat");
        let input = vec![b'z'; 125_000];
        let cancel = AtomicBool::new(false);
        let (status, output, _) =
            cli_job(&mut command, &input, Duration::from_secs(4), &cancel).unwrap();
        assert!(status.success());
        assert_eq!(output, input);

        let started = Instant::now();
        let scratch = Scratch::new().unwrap();
        let pid_file = scratch.0.join("child.pid");
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                "/bin/sleep 10 & printf '%s' \"$!\" > \"$1\"; wait",
                "fixture",
            ])
            .arg(&pid_file);
        let child_pid = thread::scope(|scope| {
            let stopper = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(2);
                let pid = loop {
                    if let Ok(text) = fs::read_to_string(&pid_file)
                        && let Ok(pid) = text.parse::<libc::pid_t>()
                    {
                        break Some(pid);
                    }
                    if Instant::now() >= deadline {
                        break None;
                    }
                    thread::sleep(INTERVAL);
                };
                cancel.store(true, Ordering::Relaxed);
                pid
            });
            assert_eq!(
                cli_job(&mut command, &[], Duration::from_secs(10), &cancel).unwrap_err(),
                STOPPED
            );
            stopper.join().unwrap().expect("fixture launched a child")
        });
        assert!(started.elapsed() < Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_secs(2);
        // Signal zero tests whether the stopped fixture still has a process table entry.
        while unsafe { libc::kill(child_pid, 0) } == 0 {
            assert!(
                Instant::now() < deadline,
                "Codex left a child process behind"
            );
            thread::sleep(INTERVAL);
        }
    }
}
