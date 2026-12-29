//! One error type for the whole CLI. Each variant knows its exit code and a short machine-readable type name
//! (used in the `--json` error envelope).

use serde_json::Value;
use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// Bad arguments (exit 2).
    Usage { message: String, hint: Option<String> },
    /// Order / request rejected by client-side validation before anything was sent (exit 2).
    Validation(String),
    /// Non-2xx or `status:false` from the gateway. `status` 0 = transport failure.
    Api { status: u16, code: Option<String>, message: String, body: Option<Value>, transport: Option<Transport> },
    /// No usable session for the profile.
    Session { expired: bool, profile: String },
    /// Generic failure with a type tag and an optional hint.
    Other { kind: &'static str, message: String, hint: Option<String> },
    /// Ctrl+C / user declined (exit 130).
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Network,
    Timeout,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn usage(message: impl Into<String>) -> Self {
        Error::Usage { message: message.into(), hint: None }
    }
    pub fn usage_hint(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Error::Usage { message: message.into(), hint: Some(hint.into()) }
    }
    pub fn other(kind: &'static str, message: impl Into<String>) -> Self {
        Error::Other { kind, message: message.into(), hint: None }
    }
    pub fn hinted(kind: &'static str, message: impl Into<String>, hint: impl Into<String>) -> Self {
        Error::Other { kind, message: message.into(), hint: Some(hint.into()) }
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Error::other("NotFound", message)
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Error::Usage { .. } | Error::Validation(_) => 2,
            Error::Cancelled => 130,
            _ => 1,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Error::Usage { .. } => "UsageError",
            Error::Validation(_) => "ValidationError",
            Error::Api { transport: Some(Transport::Timeout), .. } => "Timeout",
            Error::Api { transport: Some(Transport::Network), .. } => "NetworkError",
            Error::Api { .. } if self.session_expired() => "SessionExpired",
            Error::Api { .. } => "ApiError",
            Error::Session { expired: true, .. } => "SessionExpired",
            Error::Session { .. } => "MissingSession",
            Error::Other { kind, .. } => kind,
            Error::Cancelled => "Cancelled",
        }
    }

    /// 401 or "INVALID TOKEN" from the gateway.
    pub fn session_expired(&self) -> bool {
        match self {
            Error::Api { status, message, .. } => *status == 401 || message.to_ascii_lowercase().contains("invalid token"),
            _ => false,
        }
    }

    /// A failed write that may still have been applied (no answer, timeout, 5xx).
    pub fn outcome_unknown(&self) -> bool {
        match self {
            Error::Api { status, transport, .. } => transport.is_some() || *status >= 500,
            _ => false,
        }
    }

    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Api { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    pub fn hint(&self) -> Option<String> {
        match self {
            Error::Usage { hint, .. } | Error::Other { hint, .. } => hint.clone(),
            Error::Session { profile, .. } => {
                Some(if profile == "default" { "run `pf login`".into() } else { format!("run `pf login --profile {profile}`") })
            }
            Error::Api { .. } if self.session_expired() => Some("run `pf login`".into()),
            Error::Api { code: Some(c), .. } if c == "49007" => Some("no Pocketful account for this id".into()),
            Error::Api { code: Some(c), .. } if c == "49001" => Some("account blocked: `pf login --unblock`".into()),
            Error::Api { transport: Some(Transport::Network), .. } => Some("check your internet connection (or `pf doctor`)".into()),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Usage { message, .. } => f.write_str(message),
            Error::Validation(m) => f.write_str(m),
            Error::Api { message, .. } => f.write_str(message),
            Error::Session { expired: true, .. } => f.write_str("Session expired"),
            Error::Session { .. } => f.write_str("Not logged in"),
            Error::Other { message, .. } => f.write_str(message),
            Error::Cancelled => f.write_str("Cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Error::Cancelled;
        }
        Error::other("IoError", e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::other("JsonError", e.to_string())
    }
}
