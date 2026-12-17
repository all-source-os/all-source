use std::fmt;

use super::{error::ChronError, task::LinkKind};

pub const MAX_URL_BYTES: usize = 2048;
pub const MAX_PATH_BYTES: usize = 512;

/// The ADR-024 §8 rule a link target broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkRule {
    Empty,
    ControlChar,
    NotHttps(String),
    BadUrl(String),
    NoHost,
    Userinfo,
    UrlTooLong(usize),
    Absolute,
    ParentSegment,
    PathTooLong(usize),
    Missing,
    UnknownKind(String),
}

impl fmt::Display for LinkRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "a link target may not be empty"),
            Self::ControlChar => write!(f, "a link target may not contain a control character"),
            Self::NotHttps(scheme) => {
                write!(f, "a URL link must use https, not {scheme:?}")
            }
            Self::BadUrl(err) => write!(f, "not a valid https URL: {err}"),
            Self::NoHost => write!(f, "a URL link needs a host"),
            Self::Userinfo => write!(f, "a URL link may not carry a user name or password"),
            Self::UrlTooLong(n) => {
                write!(
                    f,
                    "a URL link is at most {MAX_URL_BYTES} bytes, this one is {n}"
                )
            }
            Self::Absolute => write!(
                f,
                "a path link must be relative to the repository root, not absolute"
            ),
            Self::ParentSegment => write!(f, "a path link may not contain a `..` segment"),
            Self::PathTooLong(n) => {
                write!(
                    f,
                    "a path link is at most {MAX_PATH_BYTES} bytes, this one is {n}"
                )
            }
            Self::Missing => write!(f, "no file at this path under the repository root"),
            Self::UnknownKind(kind) => write!(
                f,
                "unknown link kind {kind:?} (expected adr, doc, report, pr, url)"
            ),
        }
    }
}

/// A link target that passed the §8 grammar; a path still needs its existence checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// The `url` crate's serialization of the target.
    Url(String),
    Path(String),
}

impl LinkTarget {
    pub fn parse(raw: &str) -> Result<Self, LinkRule> {
        if raw.is_empty() {
            return Err(LinkRule::Empty);
        }
        if raw.chars().any(char::is_control) {
            return Err(LinkRule::ControlChar);
        }
        if has_scheme(raw) {
            parse_url(raw).map(Self::Url)
        } else {
            parse_path(raw).map(Self::Path)
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Url(s) | Self::Path(s) => s,
        }
    }

    pub fn is_path(&self) -> bool {
        matches!(self, Self::Path(_))
    }

    pub fn inferred_kind(&self) -> LinkKind {
        match self {
            Self::Path(p) if p.starts_with("docs/adr/") => LinkKind::Adr,
            Self::Path(p) if p.starts_with("docs/reports/") => LinkKind::Report,
            Self::Path(_) => LinkKind::Doc,
            Self::Url(u) if is_github_pull(u) => LinkKind::Pr,
            Self::Url(_) => LinkKind::Url,
        }
    }
}

const QUOTED_CHARS: usize = 120;

/// `raw` quoted with control characters escaped, cut to 120 characters.
pub fn quoted(raw: &str) -> String {
    let mut cut: String = raw.chars().take(QUOTED_CHARS).collect();
    if cut.len() < raw.len() {
        cut.push('…');
    }
    format!("{cut:?}")
}

pub fn invalid(raw: &str, rule: LinkRule) -> ChronError {
    ChronError::InvalidLink {
        target: quoted(raw),
        rule,
    }
}

/// A `--kind` value: the closed write set only.
pub fn parse_write_kind(s: &str) -> Result<LinkKind, LinkRule> {
    match LinkKind::parse(s) {
        LinkKind::Other(raw) => Err(LinkRule::UnknownKind(raw)),
        kind => Ok(kind),
    }
}

/// True when `raw` opens with an RFC 3986 scheme (`alpha *( alpha / digit / + / - / . ) ":"`).
fn has_scheme(raw: &str) -> bool {
    let Some((scheme, _)) = raw.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn parse_url(raw: &str) -> Result<String, LinkRule> {
    let url = url::Url::parse(raw).map_err(|e| LinkRule::BadUrl(e.to_string()))?;
    if url.scheme() != "https" {
        return Err(LinkRule::NotHttps(url.scheme().to_string()));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(LinkRule::NoHost);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(LinkRule::Userinfo);
    }
    let len = raw.len().max(url.as_str().len());
    if len > MAX_URL_BYTES {
        return Err(LinkRule::UrlTooLong(len));
    }
    Ok(url.into())
}

fn parse_path(raw: &str) -> Result<String, LinkRule> {
    if raw.starts_with(['/', '\\']) {
        return Err(LinkRule::Absolute);
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(LinkRule::ParentSegment);
    }
    if raw.len() > MAX_PATH_BYTES {
        return Err(LinkRule::PathTooLong(raw.len()));
    }
    Ok(raw.to_string())
}

/// `https://github.com/<owner>/<repo>/pull/<number>`.
fn is_github_pull(url: &str) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    if url.host_str() != Some("github.com") {
        return false;
    }
    let Some(segments) = url.path_segments() else {
        return false;
    };
    let segments: Vec<_> = segments.filter(|s| !s.is_empty()).collect();
    matches!(
        segments.as_slice(),
        [_, _, "pull", n] if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
    )
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
