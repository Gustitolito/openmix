//! Native media edit commands. Source paths always come from the studio.
use super::titles::{execute, read};
use crate::{ApiError, functions::resolve_input, server::ServerState};
use axum::{
    Router,
    extract::{Path, Request, State},
    response::Response,
    routing::post,
};
use openmix_core::{CoreCommand as C, CueId, CuePoint, MixId, SkipSegment};
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/inputs/{input}/trim", post(edit))
        .route("/api/v1/inputs/{input}/cue", post(jump))
        .route("/api/v1/inputs/{input}/analyze", post(analyze))
        .route("/api/v1/inputs/{input}/export", post(export))
        .route(
            "/api/v1/media-jobs/{kind}/{id}",
            axum::routing::get(status).delete(cancel),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    entry: Option<usize>,
    mark_in_ms: Option<u64>,
    mark_out_ms: Option<u64>,
    #[serde(default)]
    skip_segments: Vec<SkipSegment>,
    #[serde(default)]
    cues: Vec<CuePoint>,
}

async fn edit(
    State(state): State<Arc<ServerState>>,
    Path(key): Path<String>,
    request: Request,
) -> Response {
    let cmd = read::<Edit>(&state, request).await.and_then(|edit| {
        let input = resolve_input(&state.dispatcher().sink().snapshot(), MixId::Main, &key)?;
        Ok(C::SetInputTrim {
            input,
            entry: edit.entry,
            mark_in_ms: edit.mark_in_ms,
            mark_out_ms: edit.mark_out_ms,
            skip_segments: edit.skip_segments,
            cues: edit.cues,
        })
    });
    execute(&state, cmd).await
}

#[derive(Deserialize)]
struct Jump {
    cue: CueId,
}

async fn jump(
    State(state): State<Arc<ServerState>>,
    Path(key): Path<String>,
    request: Request,
) -> Response {
    let cmd = read::<Jump>(&state, request).await.and_then(|job| {
        let input = resolve_input(&state.dispatcher().sink().snapshot(), MixId::Main, &key)?;
        Ok::<_, ApiError>(C::JumpToCue {
            input,
            cue: job.cue,
        })
    });
    execute(&state, cmd).await
}

use axum::{Json, http::StatusCode, response::IntoResponse};
use openmix_core::InputSourceConfig;
use openmix_video::media_job::{
    AudioFadeSpec, BlackDetectConfig, ExportMode, JobId, JobState, MediaAnalysisRequest,
    MediaExportRequest, MediaJobError, SilenceDetectConfig, TrimSpec,
};
use serde_json::json;
use std::path::PathBuf;

fn source(
    state: &ServerState,
    key: &str,
    entry: Option<usize>,
) -> Result<(PathBuf, TrimSpec), ApiError> {
    let snapshot = state.dispatcher().sink().snapshot();
    let id = resolve_input(&snapshot, MixId::Main, key)?;
    let r = snapshot
        .input_by_id(id)
        .ok_or_else(|| ApiError::invalid("input", "missing source"))?;
    let p = &r.playback;
    let (path, v) = match (&r.source, entry) {
        (InputSourceConfig::VideoFile { path } | InputSourceConfig::AudioFile { path }, None) => {
            (path, p.trim_view())
        }
        (InputSourceConfig::Playlist { items, .. }, Some(i)) => {
            let item = items
                .get(i)
                .ok_or_else(|| ApiError::invalid("entry", "unknown entry"))?;
            if openmix_video::preflight::is_still(std::path::Path::new(&item.path)) {
                return Err(ApiError::invalid(
                    "entry",
                    "still images have no media jobs",
                ));
            }
            (&item.path, item.trim_view(p.mark_in_ms, p.mark_out_ms))
        }
        _ => {
            return Err(ApiError::invalid(
                "input",
                "expected a local file or playlist entry",
            ));
        }
    };
    Ok((
        path.into(),
        TrimSpec {
            mark_in_ms: v.mark_in_ms,
            mark_out_ms: v.mark_out_ms,
            skip_segments: v.skip_segments.to_vec(),
        },
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Analysis {
    entry: Option<usize>,
    black: Option<BlackDetectConfig>,
    silence: Option<SilenceDetectConfig>,
}

fn respond<T: IntoResponse>(result: Result<T, ApiError>) -> Response {
    match result {
        Ok(ok) => ok.into_response(),
        Err(e) => super::error(&e, crate::HttpErrorMode::StrictSemantic, true),
    }
}

fn accepted(id: JobId, kind: &str) -> Response {
    (
        StatusCode::ACCEPTED,
        Json(
            json!({"id":id,"kind":kind,"status_url":format!("/api/v1/media-jobs/{kind}/{}",id.0)}),
        ),
    )
        .into_response()
}

fn submission_error(err: MediaJobError) -> ApiError {
    match err {
        MediaJobError::InvalidParameter { field, detail } => ApiError::invalid(field, &detail),
        MediaJobError::ForbiddenPath(_) => ApiError::ForbiddenPath("destination".into()),
        MediaJobError::DestinationExists(_) => ApiError::invalid("destination", "already exists"),
        MediaJobError::SourceUnreadable(_) => ApiError::invalid("input", "source unavailable"),
        MediaJobError::TooManyJobs { .. } => crate::ApiDispatchError::QueueFull.into(),
        _ => ApiError::Io("could not submit media job".into()),
    }
}

async fn analyze(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    let result = read::<Analysis>(&state, request).await.and_then(|opts| {
        let (source, _) = source(&state, &input, opts.entry)?;
        let mut job = MediaAnalysisRequest::new(source);
        if opts.black.is_some() || opts.silence.is_some() {
            job.black = opts.black;
            job.silence = opts.silence;
        }
        state
            .media_jobs
            .analysis
            .submit(job)
            .map(|id| accepted(id, "analysis"))
            .map_err(submission_error)
    });
    respond(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    entry: Option<usize>,
    destination: PathBuf,
    mode: ExportMode,
    #[serde(default)]
    fades: AudioFadeSpec,
}

async fn export(
    State(state): State<Arc<ServerState>>,
    Path(input): Path<String>,
    request: Request,
) -> Response {
    let result = async {
        let opts = read::<Export>(&state, request).await?;
        let (source, trim) = source(&state, &input, opts.entry)?;
        // Only the host can authorize remote writes. Replay settings are client-editable.
        let sandbox = state
            .config
            .preset_sandbox_dir
            .clone()
            .ok_or_else(|| ApiError::ForbiddenPath("destination".into()))?;
        let job = MediaExportRequest {
            source,
            trim,
            destination: opts.destination,
            sandbox_dir: Some(sandbox),
            mode: opts.mode,
            fades: opts.fades,
            timeout: None,
            encode: openmix_video::media_job::FrameAccurateOptions::default(),
        };
        let permit = state
            .export_validations
            .clone()
            .try_acquire_owned()
            .map_err(|_| crate::ApiDispatchError::QueueFull)?;
        let job = tokio::task::spawn_blocking(move || {
            // A dropped HTTP request must not free capacity while its I/O is still running.
            let _permit = permit;
            job.validate_paths()?;
            Ok::<_, MediaJobError>(job)
        })
        .await
        .map_err(|_| crate::ApiDispatchError::Closed)?
        .map_err(submission_error)?;
        state
            .media_jobs
            .export
            .submit(job)
            .map(|id| accepted(id, "export"))
            .map_err(submission_error)
    }
    .await;
    respond(result)
}

fn render_job<T: serde::Serialize>(
    snapshot: &openmix_video::media_job::JobSnapshot<T>,
) -> Response {
    // FFmpeg errors may contain paths and credentials. Keep the public reply opaque.
    if matches!(snapshot.state, JobState::Failed { .. }) {
        return Json(json!({"id":snapshot.id,"state":"failed"})).into_response();
    }
    let Ok(mut reply) = serde_json::to_value(snapshot) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if let Some(result) = reply
        .get_mut("result")
        .and_then(serde_json::Value::as_object_mut)
    {
        result.remove("destination");
    }
    Json(reply).into_response()
}

async fn status(
    State(state): State<Arc<ServerState>>,
    Path((kind, id)): Path<(String, u64)>,
) -> Response {
    let job = match kind.as_str() {
        "analysis" => state
            .media_jobs
            .analysis
            .status(JobId(id))
            .as_ref()
            .map(render_job),
        "export" => state
            .media_jobs
            .export
            .status(JobId(id))
            .as_ref()
            .map(render_job),
        _ => None,
    };
    respond(job.ok_or_else(|| ApiError::invalid("id", "unknown media job")))
}

async fn cancel(
    State(state): State<Arc<ServerState>>,
    Path((kind, id)): Path<(String, u64)>,
) -> Response {
    let cancelled = match kind.as_str() {
        "analysis" => state.media_jobs.analysis.cancel(JobId(id)),
        "export" => state.media_jobs.export.cancel(JobId(id)),
        _ => false,
    };
    respond(
        cancelled
            .then_some(Json(json!({"cancelled":true})))
            .ok_or_else(|| ApiError::invalid("id", "unknown or finished media job")),
    )
}
