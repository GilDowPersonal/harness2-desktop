//! Shared PKCE state and loopback callback for user-initiated desktop sign-in.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use url::Url;
type Result<T> = std::result::Result<T, String>;
pub(crate) const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
const AUTH_TIMEOUT: Duration = Duration::from_secs(300);
const AUTH_POLL: Duration = Duration::from_millis(65);
const CANCELLED: &str = "Cancelled.";
pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| "Could not start secure sign-in.")?;
    Ok(bytes)
}

pub(crate) struct Pending {
    path: &'static str,
    pub(crate) redirect: String,
    pub(crate) state: String,
    pub(crate) nonce: String,
    pub(crate) verifier: String,
}

impl Pending {
    pub(crate) fn new(port: u16) -> Result<Self> {
        Self::for_path(port, "/auth/callback")
    }
    pub(crate) fn for_path(port: u16, path: &'static str) -> Result<Self> {
        Ok(Self {
            path,
            redirect: format!("http://127.0.0.1:{port}{path}"),
            state: URL_SAFE_NO_PAD.encode(random::<24>()?),
            nonce: URL_SAFE_NO_PAD.encode(random::<24>()?),
            verifier: URL_SAFE_NO_PAD.encode(random::<32>()?),
        })
    }

    pub(crate) fn challenge(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()))
    }
}

fn open_browser(url: &Url) -> Result<()> {
    let opened = autoreleasepool(|_| {
        NSURL::URLWithString(&NSString::from_str(url.as_str()))
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
    });
    if !opened {
        return Err("Could not open sign-in in your browser.".into());
    }
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
enum Callback {
    Ignore,
    Denied,
    Code { client_id: String, code: String },
}

fn callback_target(target: &str, pending: &Pending, expected_id: Option<&str>) -> Callback {
    let Some(query) = target
        .strip_prefix(pending.path)
        .and_then(|s| s.strip_prefix('?'))
    else {
        return Callback::Ignore;
    };
    if query.contains(['#', '\\']) {
        return Callback::Ignore;
    }
    let mut state = None;
    let mut error = None;
    let mut code = None;
    let mut client_id = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let slot = match k.as_ref() {
            "state" => &mut state,
            "error" => &mut error,
            "code" => &mut code,
            "client_id" => &mut client_id,
            _ => continue,
        };
        if slot.replace(v).is_some() {
            return Callback::Ignore;
        }
    }
    if state.as_deref() != Some(pending.state.as_str()) {
        return Callback::Ignore;
    }
    if error.is_some() {
        return Callback::Denied;
    }
    let issued_id = match (expected_id, client_id.as_deref()) {
        (None, Some(issued)) => issued,
        (Some(expected), None) => expected,
        (Some(expected), Some(issued)) if expected == issued => expected,
        _ => return Callback::Ignore,
    };
    if issued_id == DYNAMIC_CLIENT || !identifier(issued_id, 240) {
        return Callback::Ignore;
    }
    let Some(code) =
        code.filter(|c| !c.is_empty() && c.len() <= 4096 && !c.chars().any(char::is_control))
    else {
        return Callback::Ignore;
    };
    Callback::Code {
        client_id: issued_id.to_owned(),
        code: code.into_owned(),
    }
}

pub(crate) fn identifier(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn read_callback(
    socket: &mut TcpStream,
    port: u16,
    pending: &Pending,
    id: Option<&str>,
) -> Callback {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(350)));
    let _ = socket.set_write_timeout(Some(Duration::from_millis(350)));
    let deadline = Instant::now() + Duration::from_millis(700);
    let mut buffer = [0u8; 12_288];
    let mut len = 0;
    let headers = loop {
        let n = match socket.read(&mut buffer[len..]) {
            Ok(0) | Err(_) => return Callback::Ignore,
            Ok(n) => n,
        };
        len += n;
        if let Some(end) = buffer[..len].windows(4).position(|w| w == b"\r\n\r\n") {
            break &buffer[..end];
        }
        if len == buffer.len() || Instant::now() >= deadline {
            return Callback::Ignore;
        }
    };
    let Ok(headers) = std::str::from_utf8(headers) else {
        return Callback::Ignore;
    };
    let mut lines = headers.split("\r\n");
    let mut words = lines.next().unwrap_or_default().split(' ');
    let host = format!("127.0.0.1:{port}");
    let mut hosts = lines.filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("host").then(|| value.trim())
    });
    let result = match (words.next(), words.next(), words.next(), words.next()) {
        (Some("GET"), Some(target), Some("HTTP/1.1"), None)
            if hosts.next() == Some(host.as_str()) && hosts.next().is_none() =>
        {
            callback_target(target, pending, id)
        }
        _ => Callback::Ignore,
    };
    let (status, body) = match &result {
        Callback::Ignore => ("400 Bad Request", "This sign-in callback is invalid."),
        Callback::Denied => (
            "200 OK",
            "sign-in was declined. Return to Harness² Desktop.",
        ),
        Callback::Code { .. } => ("200 OK", "Return to Harness² Desktop to finish signing in."),
    };
    let _ = write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    result
}

pub(crate) fn receive(
    pending: &Pending,
    listener: &TcpListener,
    client_id: Option<&str>,
    url: &Url,
    cancel: &AtomicBool,
) -> Result<(String, String)> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    let port = listener
        .local_addr()
        .map_err(|_| "Could not prepare sign-in.")?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|_| "Could not prepare sign-in.")?;
    open_browser(url)?;
    let deadline = Instant::now() + AUTH_TIMEOUT;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        match listener.accept() {
            Ok((mut socket, _)) => match read_callback(&mut socket, port, pending, client_id) {
                Callback::Code { client_id, code } => return Ok((client_id, code)),
                Callback::Denied => {
                    return Err(
                        "sign-in was declined. Try again or select a different provider.".into(),
                    );
                }
                Callback::Ignore => {}
            },
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(AUTH_POLL),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err("The local sign-in listener stopped.".into()),
        }
    }
    Err("sign-in timed out. Try again.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    #[test]
    fn callback_accepts_only_bound_state_and_client() {
        let pending = Pending::new(51731).unwrap();
        let check = |query: &str, id| {
            callback_target(&query.replace("$STATE", &pending.state), &pending, id)
        };
        let success = Callback::Code {
            client_id: "oaiapp_fixture".into(),
            code: "test+code".into(),
        };
        for (query, id) in [
            (
                "/callback?state=$STATE&client_id=oaiapp_fixture&code=test%2Bcode",
                None,
            ),
            (
                "/auth/callback?state=wrong&client_id=oaiapp_fixture&code=test%2Bcode",
                None,
            ),
            (
                "/auth/callback?state=$STATE&state=$STATE&client_id=oaiapp_fixture&code=test%2Bcode",
                None,
            ),
            ("/auth/callback?state=$STATE&code=test%2Bcode", None),
            (
                "/auth/callback?state=$STATE&client_id=dynamic_agent_client&code=test%2Bcode",
                None,
            ),
            (
                "/auth/callback?state=$STATE&client_id=oaiapp_other&code=test%2Bcode",
                Some("oaiapp_fixture"),
            ),
        ] {
            assert_eq!(check(query, id), Callback::Ignore);
        }
        assert_eq!(
            check(
                "/auth/callback?state=$STATE&client_id=oaiapp_fixture&code=test%2Bcode",
                None
            ),
            success
        );
        assert_eq!(
            check(
                "/auth/callback?state=$STATE&code=test%2Bcode",
                Some("oaiapp_fixture")
            ),
            success
        );
        assert_eq!(
            check("/auth/callback?state=$STATE&error=access_denied", None),
            Callback::Denied
        );
    }

    #[test]
    fn loopback_callback_rejects_foreign_host_and_keeps_code_out_of_response() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let pending = Pending::new(address.port()).unwrap();
        let state = pending.state.clone();
        let worker = std::thread::spawn(move || {
            let (mut request, _) = listener.accept().unwrap();
            assert_eq!(
                read_callback(&mut request, address.port(), &pending, None),
                Callback::Ignore
            );
            drop(request);
            let (mut request, _) = listener.accept().unwrap();
            assert_eq!(
                read_callback(&mut request, address.port(), &pending, None),
                Callback::Code {
                    client_id: "oaiapp_fixture".into(),
                    code: "callback-fixture-code".into()
                }
            );
        });
        for (host, status) in [
            ("example.invalid".into(), "400"),
            (address.to_string(), "200"),
        ] {
            let mut client = TcpStream::connect(address).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(client, "GET /auth/callback?state={state}&client_id=oaiapp_fixture&code=callback-fixture-code HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {status}")));
            assert!(response.contains("Cache-Control: no-store"));
            assert!(!response.contains("callback-fixture-code"));
        }
        worker.join().unwrap();
    }

    #[test]
    fn fixed_desktop_clients_accept_only_their_own_callback() {
        let pending = Pending::for_path(8181, "/").unwrap();
        let target = format!("/?state={}&code=sample&scope=example", pending.state);
        let id = "12345-abc.apps.googleusercontent.com";
        assert_eq!(
            callback_target(&target, &pending, Some(id)),
            Callback::Code {
                client_id: id.into(),
                code: "sample".into()
            }
        );
        assert_eq!(
            callback_target(&format!("{target}&client_id=other"), &pending, Some(id)),
            Callback::Ignore
        );
        assert_eq!(
            callback_target(&target.replace("/?", "/auth/callback?"), &pending, Some(id)),
            Callback::Ignore
        );
    }
}
