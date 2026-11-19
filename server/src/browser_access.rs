use axum::{
    extract::Request,
    http::{HeaderValue, Method, StatusCode, header, uri::Authority},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::net::IpAddr;
use tower_http::cors::{AllowOrigin, CorsLayer};

pub fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(|origin, _| extension_origin(origin)))
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE])
}

fn extension_origin(origin: &HeaderValue) -> bool {
    origin.to_str().is_ok_and(|origin| {
        if let Some(id) = origin.strip_prefix("chrome-extension://") {
            return id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte));
        }
        origin
            .strip_prefix("moz-extension://")
            .is_some_and(|id| id.len() == 36 && uuid::Uuid::try_parse(id).is_ok())
    })
}

fn loopback_authority(authority: &Authority) -> bool {
    let host = authority.host();
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

pub async fn require_local_client(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let allowed_origin = match origins.next() {
        Some(origin) => extension_origin(origin) && origins.next().is_none(),
        // Native clients and privileged extension fetches can omit Origin.
        // Browser navigations, forms and subresources cannot use that exception.
        None => headers
            .get("sec-fetch-mode")
            .is_none_or(|mode| mode == "cors" || mode == "same-origin"),
    };
    let mut hosts = headers.get_all(header::HOST).iter();
    let allowed_host = hosts.next().is_none_or(|host| {
        Authority::try_from(host.as_bytes()).is_ok_and(|host| loopback_authority(&host))
            && hosts.next().is_none()
    }) && request.uri().authority().is_none_or(loopback_authority);

    if !allowed_origin || !allowed_host {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}
