//! Blocking HTTP to the local services (ureq), with urllib's semantics: per-socket-operation timeouts, redirects
//! followed, any final status outside 2xx is an HTTPError, and errors keep their established class names and texts (`URLError`, `HTTPError`, ...).

use crate::system;
use crate::text;
use serde_json::{Map, Value};
use std::io::Read;
use std::time::Duration;
use ureq::ResponseExt;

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
    body: Vec<u8>,
}

fn request(url: &str, body: Option<&Value>, timeout: f64) -> Result<Resp, HttpErr> {
    let agent = agent(timeout);
    let res = match body {
        Some(b) => agent
            .post(url)
            .header("Content-Type", "application/json")
            .send(serde_json::to_vec(b).unwrap_or_default()),
        None => agent
            .get(url)
            .header("Content-Type", "application/json")
            .call(),
    };
    let res = res.map_err(map_err)?;
    let status = res.status();
    let reason = status.canonical_reason().unwrap_or("").to_string();
    let final_url = res.get_uri().to_string();
    let mut buf = Vec::new();
    res.into_body()
        .into_reader()
        .read_to_end(&mut buf)
        .map_err(|e| map_err(ureq::Error::Io(e)))?;
    Ok(Resp {
        status: status.as_u16(),
        reason,
        url: if final_url.is_empty() {
            url.into()
        } else {
            final_url
        },
        body: buf,
    })
}

/// POST when there is a body, JSON in and out, `{}` for an empty body.
pub fn http_json(url: &str, body: Option<&Value>, timeout: f64) -> Result<Value, HttpErr> {
    let r = request(url, body, timeout)?;
    if !(200..300).contains(&r.status) {
        return Err(HttpErr::Status {
            code: r.status,
            reason: r.reason,
            url: r.url,
            body: text::head(&String::from_utf8_lossy(&r.body), 300),
        });
    }
    if r.body.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_slice(&r.body).map_err(|e| HttpErr::Other("JSONDecodeError", e.to_string()))
}

/// The service answers on its health path with a status below 500.
pub fn healthy(port: &str, health: &str) -> bool {
    match request(&format!("http://127.0.0.1:{port}{health}"), None, 2.0) {
        Ok(r) => r.status < 500,
        Err(_) => false,
    }
}

/// The monitor's fetch: JSON if it parses, else the body as text; None on any error or non-2xx status.
pub fn get(url: &str, timeout: f64) -> Option<Value> {
    let r = request(url, None, timeout).ok()?;
    if !(200..300).contains(&r.status) {
        return None;
    }
    match serde_json::from_slice(&r.body) {
        Ok(v) => Some(v),
        Err(_) => Some(Value::String(String::from_utf8_lossy(&r.body).into_owned())),
    }
}
