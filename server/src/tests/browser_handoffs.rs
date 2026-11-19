use crate::{
    aria2::Aria2Client, browser_transfer::BrowserTransfer, config::ServerConfig, db::Database,
    state::AppState,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use common::{download::DownloadFilter, enums::DownloadStatus};
use serde_json::{Value, json};
use std::path::PathBuf;
use tower::ServiceExt;

const ID: &str = "ae4b45f1-e928-4be6-b569-c61625158f16";
const OTHER_ID: &str = "ae4b45f1-e928-4be6-b569-c61625158f17";
const COOKIE: &str = "session=private-fixture-value";
const REFERRER: &str = "https://example.test/previous?private-referrer=1";
const AGENT: &str = "private-user-agent";
const CHROME: &str = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
const FIREFOX: &str = "moz-extension://ae4b45f1-e928-4be6-b569-c61625158f16";

struct TestFiles(PathBuf);

impl TestFiles {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("ario-browser-test-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> AppState {
        let mut config = ServerConfig::default();
        config.settings.category_locations.clear();
        config.settings.default_download_location =
            self.0.join("downloads").to_string_lossy().into();
        let db = Database::open(self.0.join("ario.db").to_str().unwrap()).unwrap();
        let mut state = AppState::new(
            db,
            Aria2Client::new("http://127.0.0.1:9/jsonrpc", None),
            config,
            false,
        );
        state.browser_transfer =
            Some(BrowserTransfer::new("127.0.0.1:47812".parse().unwrap(), None).unwrap());
        state
    }
}

impl Drop for TestFiles {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn request() -> Value {
    json!({
        "id": ID,
        "request": {
            "url": "https://example.test/download?signature=abc",
            "method": "GET",
            "queue_id": 1,
            "start_immediately": true,
            "suggested_filename": "My résumé.pdf",
            "finetune_override": {"max_retries": 0},
            "session": {"cookie": COOKIE, "referrer": REFERRER, "user_agent": AGENT}
        }
    })
}

fn http_request(method: Method, path: &str, json: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    let body = if let Some(json) = json {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(json.to_string())
    } else {
        Body::empty()
    };
    builder.body(body).unwrap()
}

async fn send(app: &Router, method: Method, path: &str, json: Option<Value>) -> Response {
    app.clone()
        .oneshot(http_request(method, path, json))
        .await
        .unwrap()
}

async fn read(response: Response, status: StatusCode) -> Value {
    let received = response.status();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(received, status, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

async fn stage(app: &Router, payload: Value, status: StatusCode) -> Value {
    read(
        send(app, Method::POST, "/browser-handoffs", Some(payload)).await,
        status,
    )
    .await
}

async fn action(app: &Router, id: &str, action: &str, status: StatusCode) -> Value {
    let path = format!("/browser-handoffs/{id}/{action}");
    read(
        send(app, Method::POST, &path, Some(json!({}))).await,
        status,
    )
    .await
}

#[tokio::test]
async fn staging_and_commit_are_idempotent_across_restart_and_deletion() {
    let files = TestFiles::new();
    let state = files.open();
    let app = crate::router(state.clone());

    let (staged, replay) = tokio::join!(
        stage(&app, request(), StatusCode::OK),
        stage(&app, request(), StatusCode::OK),
    );
    assert_eq!(
        staged,
        json!({"id": ID, "state": "staged", "download_id": null})
    );
    assert_eq!(staged, replay);
    let mut changed = request();
    changed["request"]["session"]["cookie"] = json!("session=other");
    stage(&app, changed, StatusCode::CONFLICT).await;
    assert!(
        state
            .db
            .list_downloads(&DownloadFilter::default())
            .unwrap()
            .is_empty()
    );
    assert!(
        state
            .db
            .list_startable_downloads(1, true)
            .unwrap()
            .is_empty()
    );
    drop(app);
    drop(state);

    let state = files.open();
    let app = crate::router(state.clone());
    let receipt_path = format!("/browser-handoffs/{ID}");
    assert_eq!(
        read(
            send(&app, Method::GET, &receipt_path, None).await,
            StatusCode::OK
        )
        .await,
        staged
    );

    let (committed, replay) = tokio::join!(
        action(&app, ID, "commit", StatusCode::OK),
        action(&app, ID, "commit", StatusCode::OK),
    );
    assert_eq!(committed, replay);
    assert_eq!(committed["state"], "committed");
    let id = committed["download_id"].as_i64().unwrap();
    let downloads = state.db.list_downloads(&DownloadFilter::default()).unwrap();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].filename.as_deref(), Some("My résumé.pdf"));
    assert_eq!(downloads[0].finetune.max_retries, Some(0));
    assert_eq!(downloads[0].finetune.retry_wait_seconds, Some(5));
    assert!(downloads[0].manually_started);
    assert_eq!(downloads[0].status, DownloadStatus::Pending);
    let options = state.db.get_browser_download_options(id).unwrap().unwrap();
    assert_eq!(
        options.session.as_ref().unwrap().cookie.as_deref(),
        Some(COOKIE)
    );
    let listing = read(
        send(&app, Method::GET, "/downloads", None).await,
        StatusCode::OK,
    )
    .await
    .to_string();
    for secret in [
        COOKIE,
        REFERRER,
        AGENT,
        options.relay_token.as_deref().unwrap(),
    ] {
        assert!(!listing.contains(secret));
        assert!(!committed.to_string().contains(secret));
    }
    assert!(
        state
            .db
            .get_browser_handoff(ID)
            .unwrap()
            .unwrap()
            .payload
            .is_none()
    );
    action(&app, ID, "abort", StatusCode::CONFLICT).await;
    drop(app);
    drop(state);

    let state = files.open();
    let app = crate::router(state.clone());
    let removed = send(&app, Method::DELETE, &format!("/downloads/{id}"), None).await;
    assert!(removed.status().is_success());
    assert!(!state.db.has_browser_session(id).unwrap());
    assert!(state.db.get_browser_download_options(id).unwrap().is_none());
    assert_eq!(action(&app, ID, "commit", StatusCode::OK).await, committed);
    assert_eq!(stage(&app, request(), StatusCode::OK).await, committed);
    assert!(
        state
            .db
            .list_downloads(&DownloadFilter::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn abort_and_queue_removal_discard_staged_context() {
    let files = TestFiles::new();
    let state = files.open();
    let app = crate::router(state.clone());
    stage(&app, request(), StatusCode::OK).await;
    let aborted = action(&app, ID, "abort", StatusCode::OK).await;
    assert_eq!(aborted["state"], "aborted");
    assert_eq!(action(&app, ID, "abort", StatusCode::OK).await, aborted);
    assert_eq!(stage(&app, request(), StatusCode::OK).await, aborted);
    action(&app, ID, "commit", StatusCode::CONFLICT).await;
    assert!(
        state
            .db
            .get_browser_handoff(ID)
            .unwrap()
            .unwrap()
            .payload
            .is_none()
    );

    let mut queue = state.db.get_queue(1).unwrap().unwrap();
    queue.name = "Secondary".into();
    let queue_id = state.db.insert_queue(&queue).unwrap();
    let mut queued = request();
    queued["id"] = json!(OTHER_ID);
    queued["request"]["queue_id"] = json!(queue_id);
    stage(&app, queued.clone(), StatusCode::OK).await;
    let removed = send(&app, Method::DELETE, &format!("/queues/{queue_id}"), None).await;
    assert!(removed.status().is_success());
    let receipt = stage(&app, queued.clone(), StatusCode::OK).await;
    assert_eq!(receipt["state"], "aborted");
    assert!(
        state
            .db
            .get_browser_handoff(OTHER_ID)
            .unwrap()
            .unwrap()
            .payload
            .is_none()
    );
    action(&app, OTHER_ID, "commit", StatusCode::CONFLICT).await;
    queued["id"] = json!("d00e0eb2-db89-4dc3-bfb4-f69de67e25a3");
    stage(&app, queued, StatusCode::BAD_REQUEST).await;
    assert!(
        state
            .db
            .list_downloads(&DownloadFilter::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn rejects_unreproducible_requests_and_unsafe_names() {
    let files = TestFiles::new();
    let app = crate::router(files.open());
    for (field, value) in [
        ("method", json!("POST")),
        ("method", Value::Null),
        ("url", json!("blob:https://example.test/id")),
        ("url", json!("https:///example.test/download")),
        ("url", json!("https://user@example.test/download")),
        ("url", json!("https://example.test/download#fragment")),
        ("url", json!("https://example.test:0/download")),
        ("suggested_filename", json!("../private")),
        ("suggested_filename", json!("file\\nested")),
        ("suggested_filename", json!("C:shortcut")),
        ("suggested_filename", json!("NUL.pdf")),
        ("suggested_filename", json!("trailing.")),
        (
            "session",
            json!({"cookie": format!("{COOKIE}\r\nInjected: yes")}),
        ),
        ("session", json!({"referrer": "file:///private"})),
        (
            "session",
            json!({"user_agent": AGENT, "secret_unknown_key": COOKIE}),
        ),
        ("session", json!(AGENT)),
    ] {
        let mut invalid = request();
        invalid["request"][field] = value;
        let response = send(&app, Method::POST, "/browser-handoffs", Some(invalid)).await;
        assert!(matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ));
        let rejection = to_bytes(response.into_body(), 2048).await.unwrap();
        let rejection = std::str::from_utf8(&rejection).unwrap();
        for secret in [COOKIE, REFERRER, AGENT, "secret_unknown_key"] {
            assert!(!rejection.contains(secret), "{rejection}");
        }
    }

    let public_magnet = json!({
        "id": ID,
        "request": {"url": "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                    "queue_id": 1, "start_immediately": false}
    });
    stage(&app, public_magnet, StatusCode::OK).await;
    let committed = action(&app, ID, "commit", StatusCode::OK).await;
    let id = committed["download_id"].as_i64().unwrap();
    let item = read(
        send(&app, Method::GET, &format!("/downloads/{id}"), None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(item["download"]["source_type"], "Magnet");
    assert_eq!(item["download"]["status"], "Pending");
    assert_eq!(item["download"]["manually_started"], false);
}

#[tokio::test]
async fn cors_accepts_extensions_and_originless_clients_only() {
    let files = TestFiles::new();
    let app = crate::router(files.open());
    for origin in [CHROME, FIREFOX] {
        let preflight = Request::builder()
            .method(Method::OPTIONS)
            .uri("/browser-handoffs")
            .header(header::ORIGIN, origin)
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(preflight).await.unwrap();
        assert!(response.status().is_success());
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            origin
        );
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS],
            "content-type"
        );

        let mut actual = http_request(Method::POST, "/browser-handoffs", Some(request()));
        actual
            .headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
        let response = app.clone().oneshot(actual).await.unwrap();
        assert_eq!(
            response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            origin
        );
        read(response, StatusCode::OK).await;
    }
    for origin in [
        "https://example.test",
        "null",
        "chrome-extension://wrong",
        "moz-extension://fake",
    ] {
        let mut actual = http_request(Method::POST, "/browser-handoffs", Some(request()));
        actual
            .headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
        let response = app.clone().oneshot(actual).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            !response
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
    }
    for (name, value) in [
        ("host", "example.test:47812"),
        ("sec-fetch-mode", "no-cors"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/downloads")
                    .header(name, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(
        send(&app, Method::POST, "/browser-handoffs", None)
            .await
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        send(
            &app,
            Method::POST,
            &format!("/browser-handoffs/{ID}/commit"),
            None
        )
        .await
        .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let capabilities = read(
        send(&app, Method::GET, "/browser-capabilities", None).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(capabilities["protocol_version"], 1);
    assert_eq!(capabilities["staged_handoff"], true);
    assert_eq!(capabilities["http_session"], true);
    assert!(
        capabilities["daemon_timezone"].is_null() || capabilities["daemon_timezone"].is_string()
    );
}

#[tokio::test]
async fn existing_database_gains_handoff_tables_and_preserves_downloads() {
    let files = TestFiles::new();
    let previous_schema = include_str!("../../schema.sql")
        .split("-- Receipt IDs")
        .next()
        .unwrap();
    let connection = rusqlite::Connection::open(files.0.join("ario.db")).unwrap();
    connection.execute_batch(previous_schema).unwrap();
    connection.execute(
        "INSERT INTO downloads (url, filename, destination_path, source_type, category, queue_id, created_at)
         VALUES ('https://example.test/old', 'old', '/tmp', 'Http', 'Other', 1, '2030-01-01T00:00:00Z')",
        [],
    ).unwrap();
    drop(connection);

    let state = files.open();
    let app = crate::router(state.clone());
    assert_eq!(
        state
            .db
            .get_download(1)
            .unwrap()
            .unwrap()
            .filename
            .as_deref(),
        Some("old")
    );
    stage(&app, request(), StatusCode::OK).await;
    let committed = action(&app, ID, "commit", StatusCode::OK).await;
    assert_eq!(committed["download_id"], 2);
    assert_eq!(
        state
            .db
            .list_downloads(&DownloadFilter::default())
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn credentialed_relay_streams_ranges_and_refuses_all_redirects() {
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", upstream.local_addr().unwrap());
    let cross_origin = format!("http://{}/destination", target.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let other_seen = seen.clone();
    let cross_task = tokio::spawn(async move {
        axum::serve(
            target,
            Router::new().route(
                "/destination",
                get(move || async move {
                    other_seen.fetch_add(1, Ordering::Relaxed);
                    "redirect was followed"
                }),
            ),
        )
        .await
        .unwrap();
    });
    let same_seen = seen.clone();
    let upstream_task = tokio::spawn(async move {
        let app = Router::new()
            .route(
                "/file",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers[header::COOKIE], COOKIE);
                    assert_eq!(headers[header::REFERER], REFERRER);
                    assert_eq!(headers[header::USER_AGENT], AGENT);
                    assert_eq!(headers[header::RANGE], "bytes=2-4");
                    assert!(!headers.contains_key("x-ario-transfer-token"));
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_RANGE, "bytes 2-4/10"),
                            (header::SET_COOKIE, COOKIE),
                        ],
                        "234",
                    )
                        .into_response()
                }),
            )
            .route(
                "/same",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/destination")]) }),
            )
            .route(
                "/cross",
                get(move || async move {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, cross_origin)],
                    )
                }),
            )
            .route(
                "/destination",
                get(move || async move {
                    same_seen.fetch_add(1, Ordering::Relaxed);
                    "redirect was followed"
                }),
            );
        axum::serve(upstream, app).await.unwrap();
    });

    let files = TestFiles::new();
    let state = files.open();
    let app = crate::router(state.clone());
    for (index, endpoint) in ["file", "same", "cross"].into_iter().enumerate() {
        let id = format!("ae4b45f1-e928-4be6-b569-c61625158f2{index}");
        let mut payload = request();
        payload["id"] = json!(id);
        payload["request"]["url"] = json!(format!("{origin}/{endpoint}"));
        stage(&app, payload, StatusCode::OK).await;
        let receipt = action(&app, &id, "commit", StatusCode::OK).await;
        let id = receipt["download_id"].as_i64().unwrap();
        let path = format!("/internal/browser-transfer/{id}");
        assert_eq!(
            send(&app, Method::GET, &path, None).await.status(),
            StatusCode::NOT_FOUND
        );

        let options = state.db.get_browser_download_options(id).unwrap().unwrap();
        let token = state
            .browser_transfer
            .as_ref()
            .unwrap()
            .aria2_header(options.relay_token.as_deref().unwrap());
        let (name, token) = token.split_once(": ").unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(name, token)
                    .header(header::RANGE, "bytes=2-4")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(!response.headers().contains_key(header::LOCATION));
        assert!(!response.headers().contains_key(header::SET_COOKIE));
        if index == 0 {
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 2-4/10");
            assert_eq!(to_bytes(response.into_body(), 16).await.unwrap(), "234");
        } else {
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        }
    }
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    upstream_task.abort();
    cross_task.abort();
}
