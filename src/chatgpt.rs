//! Open-source ChatGPT plan usage via OpenAI's documented OAuth and Responses endpoints.

use crate::oauth::{self, DYNAMIC_CLIENT, Pending, identifier, random};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::blocking::{Client, Response};
use ring::signature;
use security_framework::passwords::{get_generic_password, set_generic_password};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
#[cfg(test)]
use sha2::{Digest, Sha256};
use url::Url;

const SERVICE: &str = "io.github.gildowpersonal.harness2";
const KEYCHAIN_ACCOUNT: &str = "chatgpt-plan-connections-v1";
const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const DISCOVERY: &str = "https://auth.openai.com/.well-known/openid-configuration";
const API: &str = "https://api.openai.com/v1";
const APP_NAME: &str = "Harness² Desktop";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const SIGN_IN: &str = "Open Settings and select Continue with ChatGPT.";
const KEYCHAIN_ERROR: &str = "Could not access the ChatGPT connection in your Mac's Keychain.";
const VALIDATION_ERROR: &str =
    "OpenAI's sign-in response could not be verified. Try signing in again.";
const NETWORK_ERROR: &str = "ChatGPT could not be reached. Check your connection and try again.";
const CANCELLED: &str = "Cancelled.";
const HTTP_TIMEOUT: Duration = Duration::from_secs(18);
const STREAM_TIMEOUT: Duration = Duration::from_secs(180);
const AUTH_POLL: Duration = Duration::from_millis(65);
const MAX_JSON: usize = 1_048_576;
const MAX_EVENT: usize = 1_048_576;
const MAX_OUTPUT: usize = 65_536;
const MAX_ACCOUNTS: usize = 16;

type Result<T> = std::result::Result<T, String>;

static SIGNING_IN: Mutex<()> = Mutex::new(());
static HTTP: OnceLock<Client> = OnceLock::new();
static MODEL_CACHE: Mutex<Option<ModelCache>> = Mutex::new(None);

#[derive(Default, Deserialize, Serialize)]
struct Store {
    host: String,
    active: Option<String>,
    accounts: Vec<Account>,
}

#[derive(Deserialize, Serialize)]
struct Account {
    client_id: String,
    sub: String,
    label: String,
    plan_granted: bool,
    tokens: Option<Credentials>,
}

#[derive(Deserialize, Serialize)]
struct Credentials {
    id_token: String,
    access_token: String,
    refresh_token: Option<String>,
    expiry: u64,
    earliest_refresh: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Profile {
    pub id: String,
    pub label: String,
    pub signed_in: bool,
    pub connected: bool,
    pub active: bool,
}

struct ModelCache {
    client_id: String,
    at: Instant,
    catalog: Vec<(String, String)>,
}

fn http() -> Result<&'static Client> {
    if let Some(client) = HTTP.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|_| NETWORK_ERROR)?;
    Ok(HTTP.get_or_init(|| client))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn host_id() -> Result<String> {
    let mut bytes = random::<16>()?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::from("urn:uuid:");
    for (i, b) in bytes.iter().enumerate() {
        use std::fmt::Write as _;
        if matches!(i, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        let _ = write!(id, "{b:02x}");
    }
    Ok(id)
}

fn load() -> Result<Store> {
    match get_generic_password(SERVICE, KEYCHAIN_ACCOUNT) {
        Ok(data) => serde_json::from_slice(&data).map_err(|_| KEYCHAIN_ERROR.into()),
        Err(e) if e.code() == -25300 => Ok(Store::default()), // errSecItemNotFound
        Err(_) => Err(KEYCHAIN_ERROR.into()),
    }
}

fn save(store: &Store) -> Result<()> {
    let bytes = serde_json::to_vec(store).map_err(|_| KEYCHAIN_ERROR)?;
    set_generic_password(SERVICE, KEYCHAIN_ACCOUNT, &bytes).map_err(|_| KEYCHAIN_ERROR.into())
}

// An advisory lock also protects rotating refresh tokens across app instances.
fn lock(cancel: &AtomicBool) -> Result<File> {
    let mut dir = std::env::home_dir().ok_or(KEYCHAIN_ERROR)?;
    dir.push("Library/Application Support/Harness2 Desktop");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)
        .map_err(|_| KEYCHAIN_ERROR)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(".chatgpt.lock"))
        .map_err(|_| KEYCHAIN_ERROR)?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(KEYCHAIN_ERROR.into());
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        // flock retains the lock until this owned file descriptor is closed.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        if !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) || Instant::now() >= deadline
        {
            return Err(
                "Another ChatGPT account operation is in progress. Try again shortly.".into(),
            );
        }
        std::thread::sleep(AUTH_POLL);
    }
}

fn active_account(store: &Store) -> Option<&Account> {
    let id = store.active.as_deref()?;
    store.accounts.iter().find(|a| a.client_id == id)
}

fn usable(account: &Account, time: u64) -> bool {
    account.plan_granted
        && account.tokens.as_ref().is_some_and(|t| {
            !t.access_token.is_empty() && (t.expiry > time || t.refresh_token.is_some())
        })
}

pub fn profile() -> Option<String> {
    let store = load().ok()?;
    let account = active_account(&store)?;
    usable(account, now()).then(|| account.label.clone())
}

pub fn profiles() -> Vec<Profile> {
    let Ok(store) = load() else { return Vec::new() };
    let time = now();
    store
        .accounts
        .iter()
        .map(|a| Profile {
            id: a.client_id.clone(),
            label: a.label.clone(),
            signed_in: a.tokens.is_some(),
            connected: usable(a, time),
            active: store.active.as_deref() == Some(a.client_id.as_str()),
        })
        .collect()
}

fn clear_catalog() {
    if let Ok(mut cache) = MODEL_CACHE.lock() {
        *cache = None;
    }
}

pub fn select_profile(id: &str) -> Result<()> {
    let _lock = lock(&AtomicBool::new(false))?;
    let mut store = load()?;
    if !store.accounts.iter().any(|a| a.client_id == id) {
        return Err("That ChatGPT account is no longer saved.".into());
    }
    store.active = Some(id.to_owned());
    save(&store)?;
    clear_catalog();
    Ok(())
}

pub fn login(cancel: &AtomicBool) -> Result<()> {
    login_to(load()?.active.as_deref(), cancel)
}

pub fn login_new(cancel: &AtomicBool) -> Result<()> {
    login_to(None, cancel)
}

pub fn reauthorize_profile(id: &str, cancel: &AtomicBool) -> Result<()> {
    login_to(Some(id), cancel)
}

impl Pending {
    fn authorize(
        &self,
        host: &str,
        client_id: Option<&str>,
        account: Option<&Account>,
    ) -> Result<Url> {
        let mut url = Url::parse(AUTHORIZE).map_err(|_| VALIDATION_ERROR)?;
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", client_id.unwrap_or(DYNAMIC_CLIENT))
            .append_pair("ext_agent_host_id", host)
            .append_pair("redirect_uri", &self.redirect)
            .append_pair("scope", SCOPES)
            .append_pair("resource", API)
            .append_pair("state", &self.state)
            .append_pair("nonce", &self.nonce)
            .append_pair("code_challenge", &self.challenge())
            .append_pair("code_challenge_method", "S256");
        if client_id.is_none() {
            q.append_pair("agent_name_hint", APP_NAME);
        }
        if let Some(account) = account {
            if let Some(tokens) = account.tokens.as_ref() {
                q.append_pair("id_token_hint", &tokens.id_token);
            }
            if !account.plan_granted {
                q.append_pair("prompt", "consent");
            }
        }
        drop(q);
        Ok(url)
    }
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    token_type: String,
    expires_in: u64,
    scope: Option<String>,
    earliest_refresh_at: Option<Value>,
}

impl TokenReply {
    fn credentials(self, id_token: String, granted: bool, time: u64) -> Result<Credentials> {
        if !self.token_type.eq_ignore_ascii_case("bearer")
            || self.access_token.is_empty()
            || self.access_token.len() > 32_768
            || !self
                .access_token
                .bytes()
                .all(|b| (0x21..=0x7e).contains(&b))
            || !(1..=86_400).contains(&self.expires_in)
            || self
                .refresh_token
                .as_ref()
                .is_some_and(|t| t.is_empty() || t.len() > 8192)
            || (granted && self.refresh_token.is_none())
        {
            return Err(VALIDATION_ERROR.into());
        }
        let expiry = time.saturating_add(self.expires_in);
        let earliest_refresh = self.earliest_refresh_at.as_ref().map(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str()?.parse().ok())
                .unwrap_or(expiry)
        });
        Ok(Credentials {
            id_token,
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expiry,
            earliest_refresh,
        })
    }
}

fn plan_granted(scope: &str) -> bool {
    let mut scopes = scope.split_ascii_whitespace();
    scopes.any(|s| s == PLAN_SCOPE)
        && scope
            .split_ascii_whitespace()
            .any(|s| s == "resource.invoke")
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
}

enum TokenError {
    Protocol(String),
    Connection,
    InvalidResponse,
}

impl TokenError {
    fn message(&self) -> String {
        match self {
            Self::Connection => NETWORK_ERROR.into(),
            Self::InvalidResponse => VALIDATION_ERROR.into(),
            Self::Protocol(code) if code == "invalid_client" => {
                "OpenAI didn't accept this registration. Add a new ChatGPT account in Settings."
                    .into()
            }
            Self::Protocol(_) => format!("ChatGPT authorization did not finish. {SIGN_IN}"),
        }
    }
}

fn body_json<T: DeserializeOwned>(response: Response) -> Option<T> {
    let mut data = Vec::new();
    response
        .take((MAX_JSON + 1) as u64)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() <= MAX_JSON)
        .then(|| serde_json::from_slice(&data).ok())
        .flatten()
}

fn token_exchange(fields: &[(&str, &str)]) -> std::result::Result<TokenReply, TokenError> {
    let response = http()
        .map_err(|_| TokenError::Connection)?
        .post(TOKEN)
        .form(fields)
        .send()
        .map_err(|_| TokenError::Connection)?;
    if response.status() == reqwest::StatusCode::OK {
        return body_json(response).ok_or(TokenError::InvalidResponse);
    }
    if response.status().is_server_error() {
        return Err(TokenError::Connection);
    }
    let error: OAuthError = body_json(response).ok_or(TokenError::InvalidResponse)?;
    Err(TokenError::Protocol(error.error))
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct Keyset {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    purpose: Option<String>,
    key_ops: Option<Vec<String>>,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Multiple(Vec<String>),
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    exp: u64,
    iat: u64,
    nbf: Option<u64>,
    azp: Option<String>,
    nonce: String,
    sub: String,
    email: Option<String>,
    name: Option<String>,
}

fn validate_claims(claims: Claims, client_id: &str, nonce: &str, time: u64) -> Result<Claims> {
    let audience_ok = match &claims.aud {
        Audience::One(id) => id == client_id,
        Audience::Multiple(ids) => {
            ids.iter().any(|id| id == client_id)
                && (ids.len() == 1 || claims.azp.as_deref() == Some(client_id))
        }
    };
    if claims.iss != ISSUER
        || !audience_ok
        || claims.exp <= time
        || claims.iat > time + 30
        || claims.exp <= claims.iat
        || claims.nbf.is_some_and(|nbf| nbf > time + 30)
        || claims.azp.as_deref().is_some_and(|azp| azp != client_id)
        || claims.nonce != nonce
        || claims.sub.is_empty()
        || claims.sub.len() > 512
        || claims.sub.chars().any(char::is_control)
    {
        return Err(VALIDATION_ERROR.into());
    }
    Ok(claims)
}

fn verify_id_token(
    token: &str,
    keys: &Keyset,
    client_id: &str,
    nonce: &str,
    time: u64,
) -> Result<Claims> {
    if token.len() > 24_576 {
        return Err(VALIDATION_ERROR.into());
    }
    let (message, sig) = token.rsplit_once('.').ok_or(VALIDATION_ERROR)?;
    let (raw_header, raw_claims) = message.split_once('.').ok_or(VALIDATION_ERROR)?;
    let header: JwtHeader = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(raw_header)
            .map_err(|_| VALIDATION_ERROR)?,
    )
    .map_err(|_| VALIDATION_ERROR)?;
    if header.alg != "RS256" || header.kid.is_empty() || header.kid.len() > 256 {
        return Err(VALIDATION_ERROR.into());
    }
    let mut matching = keys
        .keys
        .iter()
        .filter(|k| k.kid.as_deref() == Some(&header.kid));
    let key = matching.next().ok_or(VALIDATION_ERROR)?;
    if matching.next().is_some()
        || key.kty != "RSA"
        || key.alg.as_deref().is_some_and(|a| a != "RS256")
        || key.purpose.as_deref().is_some_and(|p| p != "sig")
        || key
            .key_ops
            .as_ref()
            .is_some_and(|ops| !ops.iter().any(|op| op == "verify"))
    {
        return Err(VALIDATION_ERROR.into());
    }
    let components = signature::RsaPublicKeyComponents {
        n: URL_SAFE_NO_PAD
            .decode(key.n.as_deref().ok_or(VALIDATION_ERROR)?)
            .map_err(|_| VALIDATION_ERROR)?,
        e: URL_SAFE_NO_PAD
            .decode(key.e.as_deref().ok_or(VALIDATION_ERROR)?)
            .map_err(|_| VALIDATION_ERROR)?,
    };
    let bytes = URL_SAFE_NO_PAD.decode(sig).map_err(|_| VALIDATION_ERROR)?;
    components
        .verify(
            &signature::RSA_PKCS1_2048_8192_SHA256,
            message.as_bytes(),
            &bytes,
        )
        .map_err(|_| VALIDATION_ERROR)?;
    let claims = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(raw_claims)
            .map_err(|_| VALIDATION_ERROR)?,
    )
    .map_err(|_| VALIDATION_ERROR)?;
    validate_claims(claims, client_id, nonce, time)
}

fn display_text(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' |
            '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn sign_in_label(store: &Store, claims: &Claims) -> String {
    let label = claims
        .email
        .as_deref()
        .or(claims.name.as_deref())
        .map(|s| display_text(s, 100))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ChatGPT account".into());
    if store.accounts.iter().all(|a| a.label != label) {
        return label;
    }
    for n in 2..=MAX_ACCOUNTS + 1 {
        let distinct = format!("{label} · {n}");
        if store.accounts.iter().all(|a| a.label != distinct) {
            return distinct;
        }
    }
    label
}

fn login_to(profile_id: Option<&str>, cancel: &AtomicBool) -> Result<()> {
    let _signin = SIGNING_IN
        .try_lock()
        .map_err(|_| "ChatGPT sign-in is already open.")?;
    let store = {
        let _lock = lock(cancel)?;
        let mut store = load()?;
        if store.host.is_empty() {
            store.host = host_id()?;
            save(&store)?;
        }
        store
    };
    let existing = profile_id
        .map(|id| {
            store
                .accounts
                .iter()
                .find(|a| a.client_id == id)
                .ok_or("That ChatGPT account is no longer saved.")
        })
        .transpose()?;
    if existing.is_none() && store.accounts.len() >= MAX_ACCOUNTS {
        return Err("This Mac already has 16 saved ChatGPT registrations.".into());
    }

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| "Could not start the local ChatGPT sign-in listener.")?;
    let port = listener
        .local_addr()
        .map_err(|_| "Could not prepare ChatGPT sign-in.")?
        .port();
    let mut saved_id = existing.map(|a| a.client_id.clone());
    for attempt in 0..=1 {
        let pending = Pending::new(port)?;
        let url = pending.authorize(&store.host, saved_id.as_deref(), existing)?;
        let (id, code) = oauth::receive(&pending, &listener, saved_id.as_deref(), &url, cancel)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let fields = [
            ("grant_type", "authorization_code"),
            ("client_id", &id),
            ("code", &code),
            ("code_verifier", &pending.verifier),
            ("redirect_uri", &pending.redirect),
            ("resource", API),
        ];
        let mut reply = match token_exchange(&fields) {
            Ok(reply) => reply,
            Err(TokenError::Protocol(code)) if code == "invalid_grant" && attempt == 0 => {
                saved_id = Some(id);
                continue;
            }
            Err(error) => return Err(error.message()),
        };
        let time = now();
        let id_token = reply.id_token.take().ok_or(VALIDATION_ERROR)?;
        let response = http()?
            .get(JWKS)
            .send()
            .map_err(|_| NETWORK_ERROR)?
            .error_for_status()
            .map_err(|_| NETWORK_ERROR)?;
        let keys: Keyset = body_json(response).ok_or(VALIDATION_ERROR)?;
        let identity = verify_id_token(&id_token, &keys, &id, &pending.nonce, time)?;
        if existing.is_some_and(|a| a.sub != identity.sub) {
            return Err("This registration belongs to a different ChatGPT account. Use Add Account to switch.".into());
        }
        let granted = reply.scope.as_deref().is_some_and(plan_granted);
        let credentials = reply.credentials(id_token, granted, time)?;
        let _lock = lock(cancel)?;
        let mut current = load()?;
        if current.host != store.host {
            return Err(KEYCHAIN_ERROR.into());
        }
        if let Some(saved) = current.accounts.iter_mut().find(|a| a.client_id == id) {
            if saved.sub != identity.sub {
                return Err(VALIDATION_ERROR.into());
            }
            saved.plan_granted = granted;
            saved.tokens = Some(credentials);
        } else if current.accounts.len() < MAX_ACCOUNTS {
            let label = sign_in_label(&current, &identity);
            current.accounts.push(Account {
                client_id: id.clone(),
                sub: identity.sub,
                label,
                plan_granted: granted,
                tokens: Some(credentials),
            });
        } else {
            return Err("This Mac already has 16 saved ChatGPT registrations.".into());
        }
        current.active = Some(id);
        save(&current)?;
        clear_catalog();
        return if granted {
            Ok(())
        } else {
            Err("You signed in to ChatGPT. Enable ChatGPT plan usage in Settings or choose another provider.".into())
        };
    }
    Err(format!("The authorization code expired. {SIGN_IN}"))
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    revocation_endpoint: String,
}

fn validate_revocation(doc: Discovery) -> Result<Url> {
    let url = Url::parse(&doc.revocation_endpoint).map_err(|_| VALIDATION_ERROR)?;
    if doc.issuer != ISSUER
        || url.scheme() != "https"
        || url.host_str() != Some("auth.openai.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(VALIDATION_ERROR.into());
    }
    Ok(url)
}

fn revoke(client_id: &str, refresh: &str) -> Result<()> {
    let client = http()?;
    let response = client
        .get(DISCOVERY)
        .send()
        .map_err(|_| NETWORK_ERROR)?
        .error_for_status()
        .map_err(|_| NETWORK_ERROR)?;
    let endpoint = validate_revocation(body_json(response).ok_or(VALIDATION_ERROR)?)?;
    let fields = [
        ("token", refresh),
        ("token_type_hint", "refresh_token"),
        ("client_id", client_id),
    ];
    for attempt in 0..=1 {
        let response = client.post(endpoint.clone()).form(&fields).send();
        if response
            .as_ref()
            .is_ok_and(|r| r.status() == reqwest::StatusCode::OK)
        {
            return Ok(());
        }
        if attempt == 0
            && response
                .as_ref()
                .map_or(true, |r| r.status().is_server_error())
        {
            std::thread::sleep(Duration::from_millis(400));
            continue;
        }
        break;
    }
    Err(NETWORK_ERROR.into())
}

pub fn logout() -> Result<()> {
    let _signin = SIGNING_IN
        .try_lock()
        .map_err(|_| "Finish or cancel ChatGPT sign-in before signing out.")?;
    let _lock = lock(&AtomicBool::new(false))?;
    let mut store = load()?;
    let Some(active) = store.active.as_deref() else {
        return Ok(());
    };
    let Some(account) = store.accounts.iter_mut().find(|a| a.client_id == active) else {
        return Ok(());
    };
    let revoked = account
        .tokens
        .take()
        .and_then(|t| t.refresh_token)
        .map_or(Ok(()), |refresh| revoke(&account.client_id, &refresh));
    save(&store)?;
    clear_catalog();
    revoked.map_err(|_| "Signed out on this Mac. Open Manage usage to finish disconnecting this app from ChatGPT.".into())
}

struct Lease {
    id: String,
    token: String,
}

fn active_token(cancel: &AtomicBool) -> Result<Lease> {
    let _lock = lock(cancel)?;
    let mut store = load()?;
    let id = store.active.clone().ok_or(SIGN_IN)?;
    let account = store
        .accounts
        .iter_mut()
        .find(|a| a.client_id == id)
        .ok_or(SIGN_IN)?;
    if !account.plan_granted {
        return Err("Enable ChatGPT plan usage in Settings before sending a message.".into());
    }
    let creds = account.tokens.as_ref().ok_or(SIGN_IN)?;
    let time = now();
    if creds.expiry > time + 120
        || (creds.expiry > time && creds.earliest_refresh.is_some_and(|t| t > time))
    {
        return Ok(Lease {
            id,
            token: creds.access_token.clone(),
        });
    }
    let refresh = creds.refresh_token.as_deref().ok_or(SIGN_IN)?;
    let fields = [
        ("grant_type", "refresh_token"),
        ("client_id", &id),
        ("refresh_token", refresh),
        ("resource", API),
    ];
    let reply = match token_exchange(&fields) {
        Ok(reply) => reply,
        Err(TokenError::Protocol(code))
            if matches!(
                code.as_str(),
                "invalid_grant"
                    | "invalid_refresh_token"
                    | "token_expired"
                    | "refresh_token_expired"
                    | "refresh_token_invalidated"
                    | "refresh_token_reused"
            ) =>
        {
            account.tokens = None;
            save(&store)?;
            clear_catalog();
            return Err(format!("The ChatGPT session has expired. {SIGN_IN}"));
        }
        Err(err) => return Err(err.message()),
    };
    let granted = reply
        .scope
        .as_deref()
        .map_or(account.plan_granted, plan_granted);
    let lease = Lease {
        id,
        token: reply.access_token.clone(),
    };
    account.tokens = Some(reply.credentials(creds.id_token.clone(), granted, now())?);
    account.plan_granted = granted;
    save(&store)?;
    if granted {
        Ok(lease)
    } else {
        clear_catalog();
        Err("Enable ChatGPT plan usage in Settings before sending a message.".into())
    }
}

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    slug: String,
    display_name: String,
    visibility: String,
}

fn catalog_for(lease: &Lease) -> Result<Vec<(String, String)>> {
    if let Ok(cache) = MODEL_CACHE.lock()
        && let Some(cache) = cache.as_ref()
        && cache.client_id == lease.id
        && cache.at.elapsed() < Duration::from_secs(120)
    {
        return Ok(cache.catalog.clone());
    }
    let response = http()?
        .get(format!("{API}/models"))
        .bearer_auth(&lease.token)
        .send()
        .map_err(|_| NETWORK_ERROR)?;
    if !response.status().is_success() {
        return Err(blocking_error(response));
    }
    let catalog: Catalog =
        body_json(response).ok_or("ChatGPT returned an invalid model catalog.")?;
    let mut models = Vec::new();
    for model in catalog.models {
        if model.visibility != "list"
            || !identifier(&model.slug, 200)
            || models.iter().any(|(slug, _)| slug == &model.slug)
        {
            continue;
        }
        let label = display_text(&model.display_name, 90);
        let label = if label.is_empty() {
            model.slug.clone()
        } else {
            label
        };
        models.push((model.slug, label));
        if models.len() == 64 {
            break;
        }
    }
    if let Ok(mut cache) = MODEL_CACHE.lock() {
        *cache = Some(ModelCache {
            client_id: lease.id.clone(),
            at: Instant::now(),
            catalog: models.clone(),
        });
    }
    Ok(models)
}

pub type ModelCatalog = Vec<(String, String)>;

pub fn model_catalog() -> Result<(String, ModelCatalog)> {
    let lease = active_token(&AtomicBool::new(false))?;
    let models = catalog_for(&lease)?;
    Ok((lease.id, models))
}

pub fn models() -> Result<Vec<String>> {
    Ok(model_catalog()?
        .1
        .into_iter()
        .map(|(slug, _)| slug)
        .collect())
}

fn safe_request_id(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let id = headers.get("x-request-id")?.to_str().ok()?;
    (id.starts_with("req_") && identifier(id, 90)).then(|| id.to_owned())
}

fn inference_error(status: u16, error: Option<&Value>, request_id: Option<&str>) -> String {
    let code = error
        .and_then(|err| err.get("code"))
        .and_then(Value::as_str);
    let (message, known) = match code {
        Some("subscription_sharing_user_not_eligible") => (
            "ChatGPT plan usage is unavailable for this account or workspace.",
            true,
        ),
        Some("subscription_sharing_usage_limit_exceeded") => (
            "ChatGPT usage limit reached. Open Manage usage to review your plan or app limit.",
            true,
        ),
        Some(
            "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable",
        ) => (
            "ChatGPT usage is temporarily unavailable. Try again later.",
            true,
        ),
        Some("subscription_sharing_unsupported_capability") => (
            "This request or model is unavailable with ChatGPT plan usage.",
            true,
        ),
        Some("subscription_sharing_route_not_supported") => {
            ("ChatGPT plan usage is unavailable on this route.", true)
        }
        Some("subscription_sharing_invalid_user") => (
            "ChatGPT could not validate this account. Check your connection in Settings.",
            true,
        ),
        Some("chatpass_v2_scope_not_authorized" | "chatpass_v2_invalid_authorization_context") => (
            "This account's ChatGPT permission does not authorize the request. Check Settings.",
            true,
        ),
        _ => (
            match status {
                401 => "ChatGPT did not accept the session. Check your account in Settings.",
                403 => {
                    "ChatGPT plan access was restricted. Check your account, workspace and serving region."
                }
                429 => {
                    "ChatGPT usage is limited. Open Manage usage to review the applicable limit."
                }
                500..=599 => "ChatGPT is temporarily unavailable. Try again later.",
                _ => "ChatGPT could not complete the request. Check the model and try again.",
            },
            false,
        ),
    };
    let mut message = message.to_owned();
    if status > 0 || known || request_id.is_some() {
        let mut detail = Vec::new();
        if status > 0 {
            detail.push(format!("HTTP {status}"));
        }
        if known && let Some(code) = code {
            detail.push(code.to_owned());
        }
        if let Some(id) = request_id {
            detail.push(id.to_owned());
        }
        message = format!("{message} ({})", detail.join(" · "));
    }
    message
}

fn blocking_error(response: Response) -> String {
    let status = response.status().as_u16();
    let id = safe_request_id(response.headers());
    let body: Option<Value> = body_json(response);
    inference_error(
        status,
        body.as_ref().and_then(|b| b.get("error")),
        id.as_deref(),
    )
}

fn output_text(response: &Value) -> String {
    let mut text = String::new();
    if let Some(items) = response.get("output").and_then(Value::as_array) {
        for item in items {
            if item.get("type").and_then(Value::as_str) != Some("message") {
                continue;
            }
            for part in item
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let field = match part.get("type").and_then(Value::as_str) {
                    Some("output_text") => "text",
                    Some("refusal") => "refusal",
                    _ => continue,
                };
                if let Some(chunk) = part.get(field).and_then(Value::as_str) {
                    text.push_str(chunk);
                }
            }
        }
    }
    text
}

#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    text: String,
    received: usize,
}

impl Sse {
    fn push(
        &mut self,
        chunk: &[u8],
        id: Option<&str>,
        delta: &mut dyn FnMut(&str),
    ) -> Result<Option<String>> {
        self.received += chunk.len();
        if self.received > 16 * MAX_EVENT {
            return Err("The ChatGPT stream exceeded the response size limit.".into());
        }
        for segment in chunk.split_inclusive(|b| *b == b'\n') {
            if self.line.len() + segment.len() > MAX_EVENT {
                return Err("The ChatGPT stream contained an oversized event.".into());
            }
            self.line.extend_from_slice(segment);
            if self.line.last() != Some(&b'\n') {
                continue;
            }
            self.line.pop();
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            if let Some(data) = self.line.strip_prefix(b"data:") {
                let data = data.strip_prefix(b" ").unwrap_or(data);
                if self.data.len() + data.len() + 1 > MAX_EVENT {
                    return Err("The ChatGPT stream contained an oversized event.".into());
                }
                self.data.extend_from_slice(data);
                self.data.push(b'\n');
            } else if self.line.is_empty()
                && !self.data.is_empty()
                && let Some(text) = self.event(id, delta)?
            {
                return Ok(Some(text));
            }
            self.line.clear();
        }
        Ok(None)
    }

    fn event(&mut self, id: Option<&str>, delta: &mut dyn FnMut(&str)) -> Result<Option<String>> {
        // A terminal SSE event is required even when a proxy sends [DONE].
        let data = std::mem::take(&mut self.data);
        if data == b"[DONE]\n" {
            return Ok(None);
        }
        let event: Value = serde_json::from_slice(&data)
            .map_err(|_| "ChatGPT sent an invalid streaming event.")?;
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_text.delta" | "response.refusal.delta") => {
                if let Some(chunk) = event.get("delta").and_then(Value::as_str) {
                    if self.text.len() + chunk.len() > MAX_OUTPUT {
                        return Err("ChatGPT's answer exceeded the text size limit.".into());
                    }
                    self.text.push_str(chunk);
                    delta(chunk);
                }
            }
            Some("response.failed" | "error") => {
                let error = event
                    .get("error")
                    .or_else(|| event.pointer("/response/error"))
                    .or(Some(&event));
                return Err(inference_error(0, error, id));
            }
            Some("response.incomplete") => {
                return Err("ChatGPT stopped before completing the answer.".into());
            }
            Some("response.completed") => {
                let full = event.get("response").map(output_text).unwrap_or_default();
                let text = if full.trim().is_empty() {
                    &self.text
                } else {
                    &full
                };
                if text.trim().is_empty() {
                    return Err("ChatGPT returned no answer text.".into());
                }
                if text.len() > MAX_OUTPUT {
                    return Err("ChatGPT's answer exceeded the text size limit.".into());
                }
                return Ok(Some(text.trim().to_owned()));
            }
            _ => {}
        }
        Ok(None)
    }
}

async fn inference(
    lease: &Lease,
    model: &str,
    prompt: &str,
    delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .timeout(STREAM_TIMEOUT)
        .build()
        .map_err(|_| NETWORK_ERROR)?;
    let mut response = client
        .post(format!("{API}/responses"))
        .bearer_auth(&lease.token)
        .json(&json!({
            "model": model,
            "input": [{ "role": "user", "content": prompt }],
            "store": false,
            "stream": true,
        }))
        .send()
        .await
        .map_err(|_| NETWORK_ERROR)?;
    let status = response.status().as_u16();
    let id = safe_request_id(response.headers());
    if !response.status().is_success() {
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| NETWORK_ERROR)? {
            if data.len() + chunk.len() > MAX_JSON {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        let body = serde_json::from_slice::<Value>(&data).ok();
        return Err(inference_error(
            status,
            body.as_ref().and_then(|b| b.get("error")),
            id.as_deref(),
        ));
    }
    let mut sse = Sse::default();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "The ChatGPT stream disconnected.")?
    {
        if let Some(text) = sse.push(&chunk, id.as_deref(), delta)? {
            return Ok(text);
        }
    }
    Err("ChatGPT closed the stream before completing the answer.".into())
}

pub fn generate(
    model: &str,
    prompt: &str,
    cancel: &AtomicBool,
    delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let lease = active_token(cancel)?;
    let default_model;
    let model = if model.is_empty() {
        default_model = catalog_for(&lease)?
            .into_iter()
            .next()
            .ok_or("No ChatGPT models are available for this account.")?
            .0;
        default_model.as_str()
    } else if identifier(model, 200) {
        model
    } else {
        return Err("Choose a valid ChatGPT model.".into());
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    // Each request owns its runtime so dropping the selected future closes its stream promptly.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Could not start the ChatGPT request.")?
        .block_on(async {
            tokio::select! {
                biased;
                _ = async {
                    while !cancel.load(Ordering::Relaxed) {
                        tokio::time::sleep(AUTH_POLL).await;
                    }
                } => Err(CANCELLED.into()),
                result = inference(&lease, model, prompt, delta) => result,
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_uses_random_state_pkce_nonce_and_stable_loopback_uri() {
        let binding = Pending::new(51731).unwrap();
        let another = Pending::new(51013).unwrap();
        assert_ne!(binding.state, another.state);
        assert_ne!(binding.nonce, another.nonce);
        assert_ne!(binding.verifier, another.verifier);
        assert_eq!(binding.verifier.len(), 43);
        let host = host_id().unwrap();
        assert!(host.starts_with("urn:uuid:"));
        assert_eq!(host.len(), 45);
        assert_eq!(host.as_bytes()[23], b'4');
        let uri = binding.authorize(&host, None, None).unwrap();
        assert_eq!(uri.origin().ascii_serialization(), ISSUER);
        let query = uri
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["client_id"], DYNAMIC_CLIENT);
        assert_eq!(query["agent_name_hint"], APP_NAME);
        assert_eq!(
            query["redirect_uri"],
            "http://127.0.0.1:51731/auth/callback"
        );
        assert_eq!(query["ext_agent_host_id"], host);
        assert_eq!(query["code_challenge_method"], "S256");
        assert_eq!(
            query["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(binding.verifier.as_bytes()))
        );
        assert!(!query.contains_key("prompt"));
        let uri = binding
            .authorize(&host, Some("oaiapp_fixture"), None)
            .unwrap();
        let query = uri
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["client_id"], "oaiapp_fixture");
        assert!(!query.contains_key("agent_name_hint"));
        let account = Account {
            client_id: "oaiapp_fixture".into(),
            sub: "test".into(),
            label: "Test".into(),
            plan_granted: false,
            tokens: None,
        };
        let uri = binding
            .authorize(&host, Some("oaiapp_fixture"), Some(&account))
            .unwrap();
        let query = uri
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query["prompt"], "consent");
    }

    #[test]
    fn refresh_uses_server_time_and_requires_separate_plan_and_resource_grants() {
        assert!(plan_granted(SCOPES));
        assert!(!plan_granted("offline_access chatgpt.tokens.use.direct"));
        assert!(!plan_granted("resource.invoke openid"));
        let result: TokenReply = serde_json::from_value(json!({
            "access_token":"fixture-access",
            "refresh_token":"fixture-rotate",
            "token_type":"Bearer",
            "expires_in":3600,
            "earliest_refresh_at":"4000"
        }))
        .unwrap();
        let creds = result.credentials("fixture-id".into(), true, 1000).unwrap();
        assert_eq!(creds.earliest_refresh, Some(4000));
        assert_eq!(creds.expiry, 4600);
        assert_eq!(creds.refresh_token.as_deref(), Some("fixture-rotate"));
    }

    #[test]
    fn stream_reads_split_utf8_and_finishes_only_with_completion() {
        let mut parser = Sse::default();
        let chunks = concat!(
            ": ping\r\n\r\n",
            "event: response.output_text.delta\r\n",
            "data: {\"type\":\"response.output_text.delta\",",
            "\"delta\":\"Héllo\"}\r\n\r\n",
            "data: [DONE]\n\n",
            "data: {\"type\":\"response.completed\"}\n\n"
        );
        let mut deltas = Vec::new();
        let mut final_text = None;
        let mut delta = |s: &str| deltas.push(s.to_owned());
        for byte in chunks.as_bytes().chunks(1) {
            if let Some(text) = parser.push(byte, None, &mut delta).unwrap() {
                final_text = Some(text);
            }
        }
        assert_eq!(deltas, ["Héllo"]);
        assert_eq!(final_text.as_deref(), Some("Héllo"));
        let mut closed = Sse::default();
        assert!(
            closed
                .push(b"data: [DONE]\n\n", None, &mut |_| {})
                .unwrap()
                .is_none()
        );
        let mut incomplete = Sse::default();
        assert!(
            incomplete
                .push(
                    b"data: {\"type\":\"response.incomplete\"}\n\n",
                    None,
                    &mut |_| {}
                )
                .is_err()
        );
    }

    #[test]
    fn diagnostics_keep_known_error_code_without_exposing_raw_message() {
        let body =
            json!({"code":"subscription_sharing_usage_limit_exceeded", "message":"secret-fixture"});
        let msg = inference_error(429, Some(&body), Some("req_fixture"));
        assert!(msg.contains("Manage usage"));
        assert!(msg.contains("subscription_sharing_usage_limit_exceeded"));
        assert!(msg.contains("HTTP 429"));
        assert!(msg.contains("req_fixture"));
        assert!(!msg.contains("secret-fixture"));
        let body = json!({"code":"secret-fixture", "message":"secret-fixture"});
        assert!(!inference_error(401, Some(&body), None).contains("secret-fixture"));
    }

    #[test]
    fn revocation_is_issuer_bound() {
        let doc = |endpoint: &str| Discovery {
            issuer: ISSUER.into(),
            revocation_endpoint: endpoint.into(),
        };
        assert!(
            validate_revocation(doc("https://auth.openai.com/api/accounts/oauth/revoke")).is_ok()
        );
        for endpoint in [
            "http://auth.openai.com/revoke",
            "https://auth.openai.com@example.invalid/revoke",
            "https://user@auth.openai.com/revoke",
            "https://auth.openai.com/revoke?f=1",
            "https://auth.openai.com:4433/revoke",
        ] {
            assert!(validate_revocation(doc(endpoint)).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn signed_identity_requires_valid_signature_audience_nonce_and_expiry() {
        // Offline fixture signed by a generated test key. No private key is kept.
        const N: &str = concat!(
            "z9YrwvxjFt1RFOQXi6dLDlBFsXMu1R7hgiGZjlAObd30w-dW53yXCnBLpUEwhWyJFtm31O3o4-DeIAbOLTPcbbwQUetOR7D_xh_n",
            "1TfY3tr6Ejd4FF6bEgQ7aLWJzSfytiigOWb3uDX3DK-CY2jyAXyGAkVpEV5Ieyiu14DAGZVb5zJuqsb8MHtom-1icIUi5jKXK0ZK",
            "yARlsR3T9Kv0BkPt9cvldwpOFyiu-2XiObOfRMu8rV1GsAbYmCti9SHpqIN2YtC6aVTzS5XMTiDqX_UISoGWreu63sp9q_st1BHf",
            "QCglxUIksrZvUtbWkUJLiTaInvO4agNf8o51CUEusQ",
        );
        const JWT: &str = concat!(
            "eyJhbGciOiJSUzI1NiIsImtpZCI6ImZpeHR1cmUta2V5In0.eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsImF1ZCI6",
            "WyJvYWlhcHBfZml4dHVyZSJdLCJleHAiOjIwMDAsImlhdCI6OTAwLCJuYmYiOjkwMCwibm9uY2UiOiJmaXh0dXJlLW5vbmNlIiwi",
            "c3ViIjoiZml4dHVyZS1zdWJqZWN0IiwiZW1haWwiOiJmaXh0dXJlQGV4YW1wbGUuaW52YWxpZCJ9.yLtcyS9UmIqZaA2tI12UDKe",
            "zWtZP4Ax7SBHVE3d4BowuN6xo2Iw9L5iuV2SzL7nfUWb1cp2hT2reh6a4lYvgaGSAiMMW5fr6BRHOkLsGKIf7qiQ_uX0FkboXkmF",
            "r-0x0OI6YLSiBjS2w744aAXG2nJ6iBKXsqrInGF0QA94btFAEgi_cS9no-hiNyWMgZjukXTCiYYamwlx2DHlmc1D5Kj5VhoUMdNs",
            "Hi0uc6tNO7vcJHqX0EFjd0VBYovEdAjAbBvcRpAUGC1pvZ0D-_qJN_edOLaBfRk7ykkhf9r1CiGD4uI8alsfE3NFyRQ3ZIfhjKZV",
            "xkvmO8pbaiqov3II5Lw",
        );
        let keys: Keyset = serde_json::from_value(json!({"keys":[{
            "kid":"fixture-key", "kty":"RSA", "alg":"RS256", "use":"sig", "n":N, "e":"AQAB"
        }]}))
        .unwrap();
        let identity =
            verify_id_token(JWT, &keys, "oaiapp_fixture", "fixture-nonce", 1000).unwrap();
        assert_eq!(identity.sub, "fixture-subject");
        for (audience, nonce, time) in [
            ("oaiapp_wrong", "fixture-nonce", 1000),
            ("oaiapp_fixture", "wrong", 1000),
            ("oaiapp_fixture", "fixture-nonce", 2000),
            ("oaiapp_fixture", "fixture-nonce", 800),
        ] {
            assert!(verify_id_token(JWT, &keys, audience, nonce, time).is_err());
        }
        let (message, signature) = JWT.rsplit_once('.').unwrap();
        let mut bytes = URL_SAFE_NO_PAD.decode(signature).unwrap();
        bytes[0] ^= 1;
        let changed = format!("{message}.{}", URL_SAFE_NO_PAD.encode(bytes));
        assert!(verify_id_token(&changed, &keys, "oaiapp_fixture", "fixture-nonce", 1000).is_err());
    }
}
