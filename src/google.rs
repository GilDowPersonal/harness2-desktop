//! Use a user-selected Google Desktop client and its Cloud project's Gemini quota.
//! The imported JSON never chooses the authorization or data endpoints.
use crate::{
    oauth::{self, Pending},
    providers,
};
use reqwest::blocking::Client;
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::Read,
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

type Result<T> = std::result::Result<T, String>;
const SERVICE: &str = "io.github.gildowpersonal.harness2";
const ACCOUNT: &str = "google-gemini-oauth-v1";
const AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const REVOKE: &str = "https://oauth2.googleapis.com/revoke";
const SCOPE: &str = "https://www.googleapis.com/auth/generative-language.retriever";
const INVALID: &str = "Choose the JSON file for a Desktop app from Google Auth Platform. It should contain an installed client and its Cloud project ID.";
const NETWORK: &str = "Could not reach Google. Check your connection and try again.";
const KEYCHAIN: &str = "Could not access the Google connection in Keychain.";
const RECONNECT: &str =
    "Google could not authorize this connection. Reconnect your Desktop client in Settings.";
const STOPPED: &str = "Stopped by you.";
static REFRESH: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize)]
pub struct DesktopClient {
    client_id: String,
    pub project_id: String,
    #[serde(default)]
    client_secret: String,
}

impl DesktopClient {
    pub fn read(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| INVALID)?;
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 65_536)
        {
            return Err(INVALID.into());
        }
        Self::parse(file.take(65_537))
    }
    fn parse(reader: impl Read) -> Result<Self> {
        #[derive(Deserialize)]
        struct CredentialsFile {
            installed: DesktopClient,
        }
        let doc: CredentialsFile = serde_json::from_reader(reader).map_err(|_| INVALID)?;
        let client = doc.installed;
        if !client.valid() {
            return Err(INVALID.into());
        }
        Ok(client)
    }
    fn valid(&self) -> bool {
        oauth::identifier(&self.client_id, 240)
            && self
                .client_id
                .strip_suffix(".apps.googleusercontent.com")
                .is_some_and(|prefix| {
                    !prefix.is_empty()
                        && prefix
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            && (6..=30).contains(&self.project_id.len())
            && self.project_id.as_bytes()[0].is_ascii_lowercase()
            && self
                .project_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !self.project_id.ends_with('-')
            && self.client_secret.len() <= 1024
            && self.client_secret.bytes().all(|b| b.is_ascii_graphic())
    }
    fn authorization_url(&self, flow: &Pending) -> Result<Url> {
        let mut url = Url::parse(AUTH).map_err(|_| INVALID)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("scope", SCOPE)
            .append_pair("redirect_uri", &flow.redirect)
            .append_pair("state", &flow.state)
            .append_pair("code_challenge", &flow.challenge())
            .append_pair("code_challenge_method", "S256")
            .append_pair("access_type", "offline")
            .append_pair("prompt", "select_account consent");
        Ok(url)
    }
    fn exchange(&self, fields: &[(&str, &str)], previous: Option<String>) -> Result<Tokens> {
        let mut body = fields.to_vec();
        body.push(("client_id", &self.client_id));
        if !self.client_secret.is_empty() {
            body.push(("client_secret", &self.client_secret))
        }
        let response = client()?
            .post(TOKEN)
            .form(&body)
            .send()
            .map_err(|_| NETWORK)?;
        if !response.status().is_success() {
            return Err(RECONNECT.into());
        }
        let reply: TokenReply =
            serde_json::from_reader(response.take(65_536)).map_err(|_| RECONNECT)?;
        reply.validate(previous, now())
    }
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    refresh_token: Option<String>,
    token_type: String,
    expires_in: u64,
    scope: Option<String>,
}
#[derive(Deserialize, Serialize)]
struct Tokens {
    access: String,
    refresh: String,
    expiry: u64,
}
#[derive(Deserialize, Serialize)]
struct Session {
    client: DesktopClient,
    tokens: Tokens,
    models: Vec<String>,
}

fn safe_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 16_384 && s.bytes().all(|c| c.is_ascii_graphic())
}
impl TokenReply {
    fn validate(self, previous: Option<String>, now: u64) -> Result<Tokens> {
        let refresh = self.refresh_token.or(previous).ok_or(RECONNECT)?;
        if !safe_token(&self.access_token)
            || !safe_token(&refresh)
            || !self.token_type.eq_ignore_ascii_case("bearer")
            || !(60..=86_400).contains(&self.expires_in)
            || self
                .scope
                .as_deref()
                .is_some_and(|list| !list.split_ascii_whitespace().any(|s| s == SCOPE))
        {
            return Err(RECONNECT.into());
        }
        Ok(Tokens {
            access: self.access_token,
            refresh,
            expiry: now.saturating_add(self.expires_in),
        })
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn client() -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(18))
        .build()
        .map_err(|_| NETWORK.into())
}
fn load() -> Result<Session> {
    let data = get_generic_password(SERVICE, ACCOUNT).map_err(|_| KEYCHAIN)?;
    let session: Session = serde_json::from_slice(&data).map_err(|_| KEYCHAIN)?;
    if !session.client.valid()
        || !safe_token(&session.tokens.refresh)
        || !safe_token(&session.tokens.access)
    {
        return Err(RECONNECT.into());
    }
    Ok(session)
}
fn save(session: &Session) -> Result<()> {
    let data = serde_json::to_vec(session).map_err(|_| KEYCHAIN)?;
    set_generic_password(SERVICE, ACCOUNT, &data).map_err(|_| KEYCHAIN.into())
}
fn active(cancel: &AtomicBool) -> Result<Session> {
    let _guard = REFRESH.lock().map_err(|_| RECONNECT)?;
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    let mut session = load()?;
    if session.tokens.expiry <= now() + 60 {
        let fields = [
            ("grant_type", "refresh_token"),
            ("refresh_token", session.tokens.refresh.as_str()),
        ];
        session.tokens = session
            .client
            .exchange(&fields, Some(session.tokens.refresh.clone()))?;
        save(&session)?;
    }
    Ok(session)
}

pub fn account() -> Option<(String, Vec<String>)> {
    let session = load().ok()?;
    Some((session.client.project_id, session.models))
}
pub fn login(client: DesktopClient, cancel: &AtomicBool) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Could not start local sign-in.")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not prepare local sign-in.")?
        .port();
    let pending = Pending::for_path(port, "/")?;
    let url = client.authorization_url(&pending)?;
    let (_, code) = oauth::receive(&pending, &listener, Some(&client.client_id), &url, cancel)?;
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    let tokens = client.exchange(
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &pending.redirect),
            ("code_verifier", &pending.verifier),
        ],
        None,
    )?;
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    let models=providers::discover_google_models(&tokens.access,&client.project_id)
        .map_err(|_|"Google sign-in succeeded but this project cannot list Gemini models. Enable the Generative Language API and check your project's quota permissions.")?;
    if models.is_empty() {
        return Err("This project has no available Gemini text models.".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    save(&Session {
        client,
        tokens,
        models,
    })
}
pub fn discover_models(cancel: &AtomicBool) -> Result<Vec<String>> {
    let mut session = active(cancel)?;
    let models =
        providers::discover_google_models(&session.tokens.access, &session.client.project_id)?;
    if models.is_empty() {
        return Err("No text models were returned.".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    session.models = models.clone();
    save(&session)?;
    Ok(models)
}
pub fn logout() -> Result<()> {
    let _guard = REFRESH.lock().map_err(|_| RECONNECT)?;
    let session = load()?;
    delete_generic_password(SERVICE, ACCOUNT).map_err(|_| KEYCHAIN)?;
    let revoked = client().is_ok_and(|http| {
        http.post(REVOKE)
            .form(&[("token", session.tokens.refresh.as_str())])
            .send()
            .is_ok_and(|r| r.status().is_success())
    });
    if revoked {
        Ok(())
    } else {
        Err("The connection was removed from your Mac. Review and remove this project in your Google Account connections as well.".into())
    }
}
pub fn generate(
    model: &str,
    prompt: &str,
    cancel: &AtomicBool,
    delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let session = active(cancel)?;
    let id = if model.is_empty() {
        session
            .models
            .iter()
            .filter(|id| providers::text_gemini(id))
            .min_by_key(|id| (id.contains("preview"), !id.contains("flash")))
            .ok_or("Choose a Gemini model in Settings.")?
    } else {
        model
    };
    providers::generate_google(
        id,
        prompt,
        &session.tokens.access,
        &session.client.project_id,
        cancel,
        delta,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn config() -> serde_json::Value {
        json!({"installed":{"client_id":"12345-desktop.apps.googleusercontent.com",
        "project_id":"demo-project","client_secret":"sample-placeholder","auth_uri":"https://example.invalid/"}})
    }
    #[test]
    fn client_files_cannot_move_oauth_endpoints_or_smuggle_headers() {
        let c = DesktopClient::parse(config().to_string().as_bytes()).unwrap();
        let flow = Pending::for_path(51000, "/").unwrap();
        let url = c.authorization_url(&flow).unwrap();
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://accounts.google.com"
        );
        assert!(!url.as_str().contains("sample-placeholder"));
        let fields = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(fields["scope"], SCOPE);
        assert_eq!(fields["redirect_uri"], "http://127.0.0.1:51000/");
        assert_eq!(fields["code_challenge_method"], "S256");
        assert_eq!(fields["state"], flow.state);
        for (key, value) in [
            ("project_id", "bad\r\nheader"),
            ("client_id", "not-google.invalid"),
            ("client_secret", "new\nline"),
        ] {
            let mut v = config();
            v["installed"][key] = json!(value);
            assert!(DesktopClient::parse(v.to_string().as_bytes()).is_err());
        }
        assert!(DesktopClient::parse(br#"{"web":{}}"#.as_slice()).is_err());
    }
    #[test]
    fn refresh_preserves_the_refresh_token_and_checks_the_granted_scope() {
        let reply = || TokenReply {
            access_token: "local-fixture".into(),
            refresh_token: None,
            expires_in: 3600,
            token_type: "Bearer".into(),
            scope: Some(SCOPE.into()),
        };
        let t = reply().validate(Some("existing".into()), 10).unwrap();
        assert_eq!(t.refresh, "existing");
        assert_eq!(t.expiry, 3610);
        assert!(reply().validate(None, 10).is_err());
        assert!(
            TokenReply {
                scope: Some("openid".into()),
                ..reply()
            }
            .validate(Some("x".into()), 10)
            .is_err()
        );
    }
}
