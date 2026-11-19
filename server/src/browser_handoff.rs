use axum::http::HeaderValue;
use common::{enums::SourceType, finetune::FineTune};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::AppError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageRequest {
    pub id: String,
    pub request: HandoffPayload,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffPayload {
    pub url: String,
    pub method: Option<String>,
    pub queue_id: i64,
    pub start_immediately: bool,
    pub suggested_filename: Option<String>,
    pub finetune_override: Option<FineTune>,
    pub session: Option<HttpSession>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpSession {
    pub cookie: Option<String>,
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum HandoffState {
    Staged,
    Committed,
    Aborted,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HandoffReceipt {
    pub id: String,
    pub state: HandoffState,
    pub download_id: Option<i64>,
}

pub struct BrowserDownloadOptions {
    pub filename: Option<String>,
    pub session: Option<HttpSession>,
    pub relay_token: Option<String>,
}

pub fn handoff_id(id: &str) -> Result<String, AppError> {
    let uuid = uuid::Uuid::try_parse(id)
        .map_err(|_| AppError::BadRequest("handoff ID must be a UUID".into()))?;
    let canonical = uuid.hyphenated().to_string();
    if !canonical.eq_ignore_ascii_case(id) {
        return Err(AppError::BadRequest("handoff ID must be a UUID".into()));
    }
    Ok(canonical)
}

impl HandoffPayload {
    pub fn validate(&mut self) -> Result<(), AppError> {
        if self.queue_id <= 0 {
            return Err(AppError::BadRequest("select an existing queue".into()));
        }
        if self
            .suggested_filename
            .as_deref()
            .is_some_and(|name| !valid_filename(name))
        {
            return Err(AppError::BadRequest("invalid suggested filename".into()));
        }
        let url = parse_url(&self.url)
            .ok_or_else(|| AppError::BadRequest("invalid download URL".into()))?;
        match url.scheme() {
            "http" | "https" if valid_http_url(&self.url, &url) => {
                if self.method.as_deref() != Some("GET") {
                    return Err(AppError::BadRequest("HTTP handoff requires GET".into()));
                }
                if let Some(session) = &mut self.session {
                    session.validate()?;
                    if session.cookie.is_none()
                        && session.referrer.is_none()
                        && session.user_agent.is_none()
                    {
                        self.session = None;
                    }
                }
            }
            "magnet" if valid_magnet(&url) => {
                if self.method.is_some()
                    || self.session.is_some()
                    || self.suggested_filename.is_some()
                {
                    return Err(AppError::BadRequest(
                        "magnet handoff only supports a public link".into(),
                    ));
                }
            }
            _ => return Err(AppError::BadRequest("invalid download URL".into())),
        }
        self.url = url.to_string();
        Ok(())
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(serde_json::to_vec(self).expect("serializable handoff")).into()
    }

    pub fn source_type(&self) -> SourceType {
        if self.url.starts_with("magnet:") {
            SourceType::Magnet
        } else {
            SourceType::Http
        }
    }
}

impl HttpSession {
    fn validate(&mut self) -> Result<(), AppError> {
        if self
            .cookie
            .as_deref()
            .is_some_and(|value| !valid_header(value, 8192))
        {
            return Err(AppError::BadRequest("invalid Cookie header".into()));
        }
        if self
            .user_agent
            .as_deref()
            .is_some_and(|value| !valid_header(value, 1024))
        {
            return Err(AppError::BadRequest("invalid User-Agent header".into()));
        }
        if let Some(referrer) = &mut self.referrer {
            let url = parse_url(referrer)
                .filter(|url| valid_header(referrer, 8192) && valid_http_url(referrer, url))
                .ok_or_else(|| AppError::BadRequest("invalid Referrer URL".into()))?;
            *referrer = url.to_string();
        }
        Ok(())
    }
}

fn valid_header(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value.trim() == value
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        && HeaderValue::from_str(value).is_ok()
}

fn parse_url(raw: &str) -> Option<Url> {
    (raw.len() <= 8192
        && !raw.contains(|ch: char| ch.is_control() || ch.is_whitespace() || ch == '\\'))
    .then(|| Url::parse(raw).ok())
    .flatten()
}

fn valid_http_url(raw: &str, url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.port() != Some(0)
        && url.fragment().is_none()
        && raw.split_once("://").is_some_and(|(_, rest)| {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            !authority.is_empty() && !authority.contains('@')
        })
}

fn valid_magnet(url: &Url) -> bool {
    url.path().is_empty()
        && url.host().is_none()
        && url.fragment().is_none()
        && url.query_pairs().any(|(name, value)| {
            name == "xt"
                && value.strip_prefix("urn:btih:").is_some_and(|hash| {
                    (hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
                        || (hash.len() == 32
                            && hash.bytes().all(|byte| {
                                byte.is_ascii_alphabetic() || (b'2'..=b'7').contains(&byte)
                            }))
                })
        })
}

pub fn valid_filename(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.ends_with('.')
        || name.contains(|ch: char| ch.is_control() || "/\\:<>|\"?*".contains(ch))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
