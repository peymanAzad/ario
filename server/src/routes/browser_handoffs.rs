use crate::{
    browser_handoff::{
        BrowserDownloadOptions, HandoffPayload, HandoffReceipt, HandoffState, StageRequest,
        handoff_id, valid_filename,
    },
    error::AppError,
    routing::{FileCandidate, candidate_from_http_url, route_for_candidates},
    state::AppState,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, rejection::JsonRejection},
    routing::{get, post},
};
use common::{download::Download, enums::DownloadStatus, queue::Queue};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/browser-capabilities", get(capabilities))
        .route("/browser-handoffs", post(stage))
        .route("/browser-handoffs/{id}", get(status))
        .route("/browser-handoffs/{id}/commit", post(commit))
        .route("/browser-handoffs/{id}/abort", post(abort))
        .layer(DefaultBodyLimit::max(32 * 1024))
}

#[derive(Serialize)]
struct Capabilities {
    protocol_version: u32,
    staged_handoff: bool,
    http_session: bool,
    daemon_timezone: Option<String>,
}

async fn capabilities(State(state): State<AppState>) -> Json<Capabilities> {
    Json(Capabilities {
        protocol_version: 1,
        staged_handoff: true,
        http_session: state.browser_transfer.is_some(),
        daemon_timezone: daemon_timezone(),
    })
}

fn daemon_timezone() -> Option<String> {
    #[cfg(unix)]
    if let Some(tz) = std::env::var_os("TZ") {
        let tz = tz.to_str()?;
        let name = tz.strip_prefix(':').unwrap_or(tz);
        let root = if cfg!(target_os = "solaris") || cfg!(target_os = "illumos") {
            "/usr/share/lib/zoneinfo"
        } else {
            "/usr/share/zoneinfo"
        };
        let path = std::path::Path::new(name);
        let relative = if path.is_absolute() {
            path.strip_prefix(root).ok()?
        } else {
            path
        };
        if relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
            && std::path::Path::new(root).join(relative).is_file()
        {
            return Some(relative.to_str()?.into());
        }
        return None;
    }
    iana_time_zone::get_timezone().ok()
}

// Axum's default JSON errors can echo request strings. Keep browser handoff
// errors generic so session data never appears in a reply.
fn json<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    body.map(|Json(value)| value)
        .map_err(|error| AppError::InvalidHandoffJson(error.status()))
}

async fn stage(
    State(state): State<AppState>,
    body: Result<Json<StageRequest>, JsonRejection>,
) -> Result<Json<HandoffReceipt>, AppError> {
    let StageRequest { id, mut request } = json(body)?;
    let id = handoff_id(&id)?;
    request.validate()?;
    let hash = request.fingerprint();

    let _activity = state.activity_guard().await?;
    let _control = state.control.lock().await;
    if let Some(stored) = state.db.get_browser_handoff(&id)? {
        if !bool::from(stored.hash.ct_eq(hash.as_slice())) {
            return Err(AppError::Conflict(
                "handoff ID already belongs to another request".into(),
            ));
        }
        return Ok(Json(stored.receipt));
    }
    if request.session.is_some() && state.browser_transfer.is_none() {
        return Err(AppError::Unavailable(
            "HTTP session handoff is unavailable".into(),
        ));
    }
    let queue = state
        .db
        .get_queue(request.queue_id)?
        .ok_or_else(|| AppError::BadRequest("selected queue does not exist".into()))?;
    if request.start_immediately {
        crate::scheduler::requested_stop(&queue, state.now())?;
    }
    // Check the configured destination before the browser gives up its copy.
    build_download(&state, &queue, &request)?;
    Ok(Json(state.db.stage_browser_handoff(&id, &hash, &request)?))
}

async fn status(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<HandoffReceipt>, AppError> {
    let id = handoff_id(&id)?;
    let stored = state
        .db
        .get_browser_handoff(&id)?
        .ok_or_else(|| AppError::NotFound("browser handoff".into()))?;
    Ok(Json(stored.receipt))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyRequest {}

async fn commit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<EmptyRequest>, JsonRejection>,
) -> Result<Json<HandoffReceipt>, AppError> {
    json(body)?;
    let id = handoff_id(&id)?;
    let _activity = state.activity_guard().await?;
    let _control = state.control.lock().await;
    let stored = state
        .db
        .get_browser_handoff(&id)?
        .ok_or_else(|| AppError::NotFound("browser handoff".into()))?;
    if stored.receipt.state == HandoffState::Committed {
        return Ok(Json(stored.receipt));
    }
    let request = stored
        .payload
        .ok_or_else(|| AppError::Conflict("browser handoff was aborted".into()))?;
    let queue = state
        .db
        .get_queue(request.queue_id)?
        .ok_or_else(|| AppError::Conflict("selected queue was deleted".into()))?;
    let mut download = build_download(&state, &queue, &request)?;
    download.position_in_queue = state.db.next_position_in_queue(queue.id)?;
    if request.start_immediately {
        crate::scheduler::prepare_start(&state, &queue, state.now()).await?;
    }
    let filename = if request.session.is_some() {
        download.filename.clone()
    } else {
        request.suggested_filename
    };
    let relay_token = request
        .session
        .as_ref()
        .map(|_| format!("{:032x}", rand::random::<u128>()));
    let options = BrowserDownloadOptions {
        filename,
        session: request.session,
        relay_token,
    };

    // Scheduling and RPC start on a later reconciliation cycle. Disconnects
    // from this HTTP request cannot interrupt an aria2 add in progress.
    Ok(Json(
        state.db.commit_browser_handoff(&id, &download, &options)?,
    ))
}

fn build_download(
    state: &AppState,
    queue: &Queue,
    request: &HandoffPayload,
) -> Result<Download, AppError> {
    let candidate = match request.suggested_filename.as_ref() {
        Some(filename) => Some(FileCandidate {
            filename: filename.clone(),
            length: 0,
            selected: true,
        }),
        None => candidate_from_http_url(&request.url).filter(|file| valid_filename(&file.filename)),
    };
    let candidate = candidate.or_else(|| {
        request.session.as_ref().map(|_| FileCandidate {
            filename: "download".into(),
            length: 0,
            selected: true,
        })
    });
    let route = route_for_candidates(&state.config.settings, candidate.as_slice())?;
    Ok(Download {
        id: 0,
        aria2_gid: None,
        url: request.url.clone(),
        filename: (!route.filename.is_empty()).then_some(route.filename),
        destination_path: route.destination_path,
        source_type: request.source_type(),
        category: route.category,
        status: DownloadStatus::Pending,
        paused_by_scheduler: false,
        manually_started: request.start_immediately,
        size: None,
        completed_length: None,
        queue_id: queue.id,
        position_in_queue: 0,
        finetune: super::downloads::resolve_finetune(
            &queue.settings,
            request.finetune_override.clone(),
        ),
        created_at: state.now(),
        started_at: None,
        completed_at: None,
    })
}

async fn abort(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<EmptyRequest>, JsonRejection>,
) -> Result<Json<HandoffReceipt>, AppError> {
    json(body)?;
    let id = handoff_id(&id)?;
    let _activity = state.activity_guard().await?;
    let _control = state.control.lock().await;
    let stored = state
        .db
        .get_browser_handoff(&id)?
        .ok_or_else(|| AppError::NotFound("browser handoff".into()))?;
    if stored.receipt.state == HandoffState::Committed {
        return Err(AppError::Conflict(
            "browser handoff was already committed".into(),
        ));
    }
    Ok(Json(state.db.abort_browser_handoff(&id)?))
}
