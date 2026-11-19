use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::stream;
use reqwest::{Client, Url, redirect::Policy};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, time::Duration};
use subtle::ConstantTimeEq;

use crate::state::AppState;

const PATH: &str = "/internal/browser-transfer";
const TOKEN: &str = "x-ario-transfer-token";

#[derive(Clone)]
pub struct BrowserTransfer {
    origin: String,
    loopback_host: String,
    http: Client,
}

impl BrowserTransfer {
    pub fn new(address: SocketAddr, proxy: Option<&Url>) -> reqwest::Result<Self> {
        let mut builder = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(60));
        if let Some(proxy) = proxy {
            builder = builder.proxy(reqwest::Proxy::all(proxy.as_str())?);
        }
        Ok(Self {
            origin: format!("http://{address}"),
            loopback_host: address.ip().to_string(),
            http: builder.build()?,
        })
    }

    pub fn url(&self, id: i64) -> String {
        format!("{}{PATH}/{id}", self.origin)
    }

    pub fn aria2_header(&self, secret: &str) -> String {
        format!("{TOKEN}: {}", self.token(secret))
    }

    pub fn loopback_host(&self) -> &str {
        &self.loopback_host
    }

    fn token(&self, secret: &str) -> String {
        // A token persisted by aria2 only works at the daemon address that
        // issued it, including after a restart on that same address.
        let mut digest = Sha256::new();
        digest.update(secret);
        digest.update(self.origin.as_bytes());
        format!("{:x}", digest.finalize())
    }
}

pub fn router() -> Router<AppState> {
    Router::new().route(&format!("{PATH}/{{id}}"), get(transfer))
}

async fn transfer(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    match proxy_download(&state, id, method, headers).await {
        Ok(response) => response,
        Err(status) => status.into_response(),
    }
}

async fn proxy_download(
    state: &AppState,
    id: i64,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let hidden = StatusCode::NOT_FOUND;
    if method != Method::GET
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-mode")
    {
        return Err(hidden);
    }
    let mut tokens = headers.get_all(TOKEN).iter();
    let token = tokens.next().ok_or(hidden)?;
    if tokens.next().is_some() {
        return Err(hidden);
    }
    let relay = state.browser_transfer.as_ref().ok_or(hidden)?;
    let options = state
        .db
        .get_browser_download_options(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(hidden)?;
    let expected = relay.token(options.relay_token.as_deref().ok_or(hidden)?);
    if !bool::from(token.as_bytes().ct_eq(expected.as_bytes())) {
        return Err(hidden);
    }
    let session = options.session.ok_or(hidden)?;
    let download = state
        .db
        .get_download(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(hidden)?;
    // The only destination used here is the validated, browser-observed final URL
    // stored at commit. Neither aria2 nor an upstream response can change it.
    let mut request = relay
        .http
        .get(download.url)
        .header(header::ACCEPT_ENCODING, "identity");
    if let Some(range) = headers.get(header::RANGE) {
        request = request.header(header::RANGE, range);
    }
    for (name, value) in [
        (header::COOKIE, session.cookie),
        (header::REFERER, session.referrer),
        (header::USER_AGENT, session.user_agent),
    ] {
        if let Some(value) = value {
            let mut value = header::HeaderValue::from_str(&value)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            value.set_sensitive(true);
            request = request.header(name, value);
        }
    }

    let upstream = request.send().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let status = upstream.status();
    match status {
        StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE => {}
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        _ => return Err(StatusCode::BAD_GATEWAY),
    }
    if upstream
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(StatusCode::BAD_GATEWAY);
    }

    let mut forwarded = HeaderMap::new();
    for name in [
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
    ] {
        if let Some(value) = upstream.headers().get(&name) {
            forwarded.insert(name, value.clone());
        }
    }
    let body = Body::from_stream(stream::try_unfold(upstream, |mut response| async move {
        let chunk = response
            .chunk()
            .await
            .map_err(|_| std::io::Error::other("browser download stream interrupted"))?;
        Ok::<_, std::io::Error>(chunk.map(|chunk| (chunk, response)))
    }));
    Ok((status, forwarded, body).into_response())
}
