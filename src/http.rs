//! Blocking HTTP to the local services (ureq), with urllib's semantics: per-socket-operation timeouts, redirects
//! followed, any final status outside 2xx is an HTTPError, and errors keep their established class names and texts (`URLError`, `HTTPError`, ...).

use crate::system;
use crate::text;
use serde_json::{Map, Value};
use std::io::Read;
use std::time::Duration;

#[derive(Debug)]
pub enum HttpErr {
    /// HTTPError: a response outside 2xx.
    Status {
        code: u16,
        reason: String,
        url: String,
        body: String,
    },
    /// URLError: the request could not be sent (connect, send); the text is the reason.
    Url(String),
    /// Any other exception, as (type name, str(e)): a read timeout, a dropped connection, bad JSON.
    Other(&'static str, String),
}

impl HttpErr {
    /// "<class>: <message>", as `test --json` reports a failed check.
    pub fn type_and_message(&self) -> String {
        match self {
            HttpErr::Status { code, reason, .. } => {
                format!("HTTPError: HTTP Error {code}: {reason}")
            }
            HttpErr::Url(reason) => format!("URLError: <urlopen error {reason}>"),
            HttpErr::Other(t, m) => format!("{t}: {m}"),
        }
    }
}

fn agent(timeout: f64) -> ureq::Agent {
    let t = Some(Duration::from_secs_f64(timeout));
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .timeout_connect(t)
        .timeout_per_read(t)
        .timeout_per_write(t)
        .build()
        .into()
}

fn map_err(e: ureq::Error) -> HttpErr {
    use ureq::Timeout as T;
    match e {
        ureq::Error::Timeout(
            T::Connect | T::Resolve | T::SendRequest | T::SendBody | T::PerWrite | T::Await100,
        ) => HttpErr::Url("timed out".into()),
        ureq::Error::Timeout(_) => HttpErr::Other("TimeoutError", "timed out".into()),
        ureq::Error::Io(io) => match io.kind() {
            std::io::ErrorKind::ConnectionRefused => HttpErr::Url(system::errno_text(&io)),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
                HttpErr::Other("TimeoutError", "timed out".into())
            }
            std::io::ErrorKind::UnexpectedEof => HttpErr::Other(
                "RemoteDisconnected",
                "Remote end closed connection without response".into(),
            ),
            _ if io.raw_os_error().is_some() => {
                HttpErr::Other(system::os_error_name(&io), system::errno_text(&io))
            }
            _ => HttpErr::Other("OSError", io.to_string()),
        },
        ureq::Error::ConnectionFailed => HttpErr::Url("[Errno 111] Connection refused".into()),
        ureq::Error::HostNotFound => HttpErr::Url("[Errno -2] Name or service not known".into()),
        ureq::Error::Protocol(p) => HttpErr::Other("RemoteDisconnected", p.to_string()),
        other => HttpErr::Other("URLError", other.to_string()),
    }
}

struct Resp {
    status: u16,
    reason: String,
    url: String,
    res: ureq::http::Response<ureq::Body>,
}

impl Resp {
    fn body(self) -> Result<Vec<u8>, HttpErr> {
        let mut buf = Vec::new();
        self.res
            .into_body()
            .into_reader()
            .read_to_end(&mut buf)
            .map_err(|e| map_err(ureq::Error::Io(e)))?;
        Ok(buf)
    }
}

/// Control characters, spaces and non-ASCII text cannot go into a request line.
fn check_url(url: &str) -> Result<(), HttpErr> {
    if let Some(c) = url.chars().find(|c| (*c as u32) <= 0x20 || *c == '\x7f') {
        return Err(HttpErr::Other(
            "InvalidURL",
            format!(
                "URL can't contain control characters. {} (found at least {})",
                text::quoted(url),
                text::quoted(&c.to_string())
            ),
        ));
    }
    if let Some((pos, c)) = url.chars().enumerate().find(|(_, c)| !c.is_ascii()) {
        return Err(HttpErr::Other(
            "UnicodeEncodeError",
            format!(
                "'ascii' codec can't encode character '\\x{:02x}' in position {pos}: ordinal not in range(128)",
                c as u32
            ),
        ));
    }
    Ok(())
}

/// Resolve a Location header against the URL that answered with it.
fn join_url(base: &str, loc: &str) -> String {
    let loc = loc.replace(' ', "%20");
    if loc.contains("://") {
        let (scheme, rest) = loc.split_once("://").unwrap();
        return if rest.contains('/') {
            loc.clone()
        } else {
            format!("{scheme}://{rest}/")
        };
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let host = rest.split('/').next().unwrap_or("");
    if let Some(r) = loc.strip_prefix("//") {
        return format!("{scheme}://{r}");
    }
    if loc.starts_with('/') {
        return format!("{scheme}://{host}{loc}");
    }
    let path = &rest[host.len()..];
    let path = path.split(['?', '#']).next().unwrap_or("");
    let dir = match path.rfind('/') {
        Some(i) => &path[..=i],
        None => "/",
    };
    format!("{scheme}://{host}{dir}{loc}")
}

const INFINITE_LOOP: &str = "The HTTP server returned a redirect error that would lead to an infinite loop.\nThe last 30x error message was:\n";

/// One request with urllib's redirect rules: GET follows 301/302/303/307/308, POST follows 301/302/303 as a GET
/// without body and stops at 307/308; a URL visited 4 times or 10 redirects end in an HTTPError with the 30x code.
/// The response comes back unread: the caller reads the body only when it needs it.
fn request(url: &str, body: Option<&Value>, timeout: f64, mut json: bool) -> Result<Resp, HttpErr> {
    let agent = agent(timeout);
    let mut url = url.to_string();
    let mut body = body.cloned();
    let mut visited: Vec<(String, u32)> = Vec::new();
    loop {
        check_url(&url)?;
        // One connection per request, closed by the server after its answer (what urllib always sent). Without it
        // a keep-alive server waits for the next request on a socket we close with the body unread, and logs a
        // ConnectionResetError for every health check.
        let res = match &body {
            Some(b) => agent
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Connection", "close")
                .send(serde_json::to_vec(b).unwrap_or_default()),
            // health checks and the monitor's reads send no Content-Type, as they never did
            None if json => agent
                .get(&url)
                .header("Content-Type", "application/json")
                .header("Connection", "close")
                .call(),
            None => agent.get(&url).header("Connection", "close").call(),
        };
        let res = res.map_err(map_err)?;
        let status = res.status();
        let code = status.as_u16();
        let reason = status.canonical_reason().unwrap_or("").to_string();
        let redirect = matches!(code, 301 | 302 | 303 | 307 | 308);
        let loc = res
            .headers()
            .get("location")
            .or_else(|| res.headers().get("uri"));
        if !redirect || loc.is_none() {
            return Ok(Resp {
                status: code,
                reason,
                url,
                res,
            });
        }
        let new = join_url(&url, &String::from_utf8_lossy(loc.unwrap().as_bytes()));
        let scheme = new.split_once("://").map(|x| x.0).unwrap_or("");
        let err = |res, reason: String, url: String| {
            Ok(Resp {
                status: code,
                reason,
                url,
                res,
            })
        };
        if !matches!(scheme, "http" | "https" | "ftp" | "") {
            return err(
                res,
                format!("{reason} - Redirection to url '{new}' is not allowed"),
                new,
            );
        }
        if body.is_some() && matches!(code, 307 | 308) {
            return err(res, reason, url);
        }
        let seen = visited
            .iter()
            .find(|(u, _)| *u == new)
            .map(|x| x.1)
            .unwrap_or(0);
        if seen >= 4 || visited.len() >= 10 {
            return err(res, format!("{INFINITE_LOOP}{reason}"), url);
        }
        match visited.iter_mut().find(|(u, _)| *u == new) {
            Some(e) => e.1 += 1,
            None => visited.push((new.clone(), 1)),
        }
        url = new;
        body = None;
        json = false; // a redirected request drops the content headers
    }
}

/// A JSON parse error worded as it always was: "Expecting value: line 1 column 1 (char 0)".
fn json_error(text: &str, e: &serde_json::Error) -> String {
    let msg = e.to_string();
    let kind = msg.split(" at line ").next().unwrap_or(&msg);
    let chars: Vec<char> = text.chars().collect();
    let pos = if e.is_eof() {
        chars.len()
    } else {
        let mut line_start = 0usize;
        for _ in 1..e.line() {
            match chars[line_start..].iter().position(|c| *c == '\n') {
                Some(i) => line_start += i + 1,
                None => break,
            }
        }
        (line_start + e.column().saturating_sub(1)).min(chars.len())
    };
    let line = chars[..pos].iter().filter(|c| **c == '\n').count() + 1;
    let col = pos
        - chars[..pos]
            .iter()
            .rposition(|c| *c == '\n')
            .map(|i| i + 1)
            .unwrap_or(0)
        + 1;
    let what = match kind {
        k if k.starts_with("expected value") || k.starts_with("EOF while parsing a value") => {
            "Expecting value"
        }
        k if k.starts_with("trailing characters") => "Extra data",
        k if k.starts_with("expected `,` or") => "Expecting ',' delimiter",
        k if k.starts_with("key must be a string")
            || k.starts_with("EOF while parsing an object") =>
        {
            "Expecting property name enclosed in double quotes"
        }
        k if k.starts_with("expected `:`") => "Expecting ':' delimiter",
        k if k.starts_with("EOF while parsing a string") => "Unterminated string starting at",
        k if k.starts_with("control character") => "Invalid control character at",
        k => k,
    };
    format!("{what}: line {line} column {col} (char {pos})")
}

/// Bytes -> JSON value: a UTF-8 BOM is skipped; errors carry the JSONDecodeError/UnicodeDecodeError wording.
fn parse_json(body: &[u8]) -> Result<Value, HttpErr> {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    let text = std::str::from_utf8(body).map_err(|e| {
        let at = e.valid_up_to();
        HttpErr::Other(
            "UnicodeDecodeError",
            format!(
                "'utf-8' codec can't decode byte 0x{:02x} in position {at}: invalid start byte",
                body[at]
            ),
        )
    })?;
    serde_json::from_str(text).map_err(|e| HttpErr::Other("JSONDecodeError", json_error(text, &e)))
}

/// POST when there is a body, JSON in and out, `{}` for an empty body.
pub fn http_json(url: &str, body: Option<&Value>, timeout: f64) -> Result<Value, HttpErr> {
    let r = request(url, body, timeout, true)?;
    let (status, reason, url) = (r.status, r.reason.clone(), r.url.clone());
    let bytes = r.body()?;
    if !(200..300).contains(&status) {
        return Err(HttpErr::Status {
            code: status,
            reason,
            url,
            body: text::head(&String::from_utf8_lossy(&bytes), 300),
        });
    }
    if bytes.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    parse_json(&bytes)
}

/// The service answers on its health path with a status below 500 (the body is not read).
pub fn healthy(port: &str, health: &str) -> bool {
    match request(
        &format!("http://127.0.0.1:{port}{health}"),
        None,
        2.0,
        false,
    ) {
        Ok(r) => r.status < 500,
        Err(_) => false,
    }
}

/// The monitor's fetch: JSON if it parses, else the body as text; None on any error or non-2xx status.
pub fn get(url: &str, timeout: f64) -> Option<Value> {
    let r = request(url, None, timeout, false).ok()?;
    if !(200..300).contains(&r.status) {
        return None;
    }
    let bytes = r.body().ok()?;
    match parse_json(&bytes) {
        Ok(v) => Some(v),
        Err(_) => Some(Value::String(String::from_utf8_lossy(&bytes).into_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_errors_keep_their_wording() {
        let err = |s: &str| match parse_json(s.as_bytes()) {
            Err(HttpErr::Other(c, m)) => format!("{c}: {m}"),
            other => format!("{other:?}"),
        };
        assert_eq!(
            err("<html>"),
            "JSONDecodeError: Expecting value: line 1 column 1 (char 0)"
        );
        assert_eq!(
            err("  "),
            "JSONDecodeError: Expecting value: line 1 column 3 (char 2)"
        );
        assert_eq!(
            err("{} x"),
            "JSONDecodeError: Extra data: line 1 column 4 (char 3)"
        );
        assert!(parse_json(b"\xef\xbb\xbf{\"a\": 1}").is_ok());
    }

    #[test]
    fn redirect_targets() {
        assert_eq!(
            join_url("http://127.0.0.1:1/a/b", "/x"),
            "http://127.0.0.1:1/x"
        );
        assert_eq!(
            join_url("http://127.0.0.1:1/a/b", "c"),
            "http://127.0.0.1:1/a/c"
        );
        assert_eq!(
            join_url("http://127.0.0.1:1/a", "http://h:2"),
            "http://h:2/"
        );
    }
}
