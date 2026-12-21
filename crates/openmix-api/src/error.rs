use crate::HttpErrorMode;
use axum::http::StatusCode;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ApiDispatchError {
    #[error("Call control is unsupported by this runtime")]
    CallControlUnsupported,
    #[error("core rejected command: {0}")]
    Core(#[from] openmix_core::CoreError),
    #[error("core rejected command: {message}")]
    CoreRejected {
        code: &'static str,
        status_strict: StatusCode,
        message: String,
    },
    #[error("control plane queue is full (backpressure)")]
    QueueFull,
    #[error("control plane shut down")]
    Closed,
    #[error("command execution timed out")]
    Timeout,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ApiError {
    #[error("{0}")]
    BadRequest(String),
    #[error("missing required parameter 'Function'")]
    MissingFunction,
    #[error("unknown function: {0}")]
    UnknownFunction(String),
    #[error("input not found: {0}")]
    InputNotFound(String),
    #[error("preview bus is empty")]
    EmptyPreview,
    #[error("program bus is empty")]
    EmptyProgram,
    #[error("dynamic input slot {0} is unassigned")]
    DynamicInputEmpty(u8),
    #[error("invalid parameter '{param}': {detail}")]
    InvalidParameter { param: &'static str, detail: String },
    #[error("invalid parameter '{param}': {detail}")]
    RangeOrValidation { param: &'static str, detail: String },
    #[error("unsupported operation in v1: {0}")]
    Unsupported(String),
    #[error("authentication required or invalid credentials")]
    Unauthorized,
    #[error("path '{0}' is forbidden for preset/output access")]
    ForbiddenPath(String),
    #[error("request body exceeds maximum allowed size")]
    PayloadTooLarge,
    #[error("expected application/json")]
    UnsupportedMediaType,
    #[error("command dispatch error: {0}")]
    Dispatch(#[from] ApiDispatchError),
    #[error("i/o error: {0}")]
    Io(String),
}

#[derive(Debug, Serialize)]
pub struct ApiErrorJson {
    pub ok: bool,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub(crate) fn invalid(param: &'static str, detail: &str) -> Self {
        Self::InvalidParameter {
            param,
            detail: detail.into(),
        }
    }

    pub(crate) fn range(param: &'static str, detail: &str) -> Self {
        Self::RangeOrValidation {
            param,
            detail: detail.into(),
        }
    }

    const fn classification(&self) -> (StatusCode, &'static str) {
        match self {
            Self::BadRequest(_) => (StatusCode::BAD_REQUEST, "BadRequest"),
            Self::MissingFunction | Self::InvalidParameter { .. } => {
                (StatusCode::BAD_REQUEST, "InvalidParameter")
            }
            Self::RangeOrValidation { .. } => {
                (StatusCode::UNPROCESSABLE_ENTITY, "InvalidParameter")
            }
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "Unauthorized"),
            Self::ForbiddenPath(_) => (StatusCode::FORBIDDEN, "ForbiddenPath"),
            Self::UnknownFunction(_) => (StatusCode::NOT_FOUND, "UnknownFunction"),
            Self::InputNotFound(_) => (StatusCode::NOT_FOUND, "InputNotFound"),
            Self::DynamicInputEmpty(_) => (StatusCode::NOT_FOUND, "DynamicInputEmpty"),
            Self::EmptyProgram => (StatusCode::CONFLICT, "EmptyProgram"),
            Self::EmptyPreview => (StatusCode::CONFLICT, "EmptyPreview"),
            Self::PayloadTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "PayloadTooLarge"),
            Self::UnsupportedMediaType => {
                (StatusCode::UNSUPPORTED_MEDIA_TYPE, "UnsupportedMediaType")
            }
            Self::Unsupported(_) => (StatusCode::NOT_IMPLEMENTED, "Unsupported"),
            Self::Dispatch(ApiDispatchError::CallControlUnsupported) => {
                (StatusCode::NOT_IMPLEMENTED, "Unsupported")
            }
            Self::Dispatch(ApiDispatchError::Core(error)) => core_classification(error),
            Self::Dispatch(ApiDispatchError::CoreRejected {
                code,
                status_strict,
                ..
            }) => (*status_strict, code),
            Self::Dispatch(_) => (StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable"),
            Self::Io(_) => (StatusCode::INTERNAL_SERVER_ERROR, "InternalError"),
        }
    }

    #[must_use]
    pub const fn http_status(&self, mode: HttpErrorMode) -> StatusCode {
        if matches!(mode, HttpErrorMode::StrictSemantic)
            || matches!(self, Self::Unauthorized | Self::PayloadTooLarge)
        {
            self.classification().0
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
    #[must_use]
    pub const fn json_code(&self) -> &'static str {
        self.classification().1
    }
    #[must_use]
    pub fn to_json_payload(&self) -> ApiErrorJson {
        ApiErrorJson {
            ok: false,
            code: self.json_code(),
            message: self.to_string(),
        }
    }
    #[must_use]
    pub fn to_tcp_error_line(&self, cmd_verb: Option<&str>) -> String {
        let reason = match self {
            Self::Unauthorized if cmd_verb.is_none() => "Authentication required".into(),
            Self::Unauthorized if cmd_verb.is_some_and(|v| v.eq_ignore_ascii_case("AUTH")) => {
                "Invalid credentials".into()
            }
            Self::PayloadTooLarge => "Line too long".into(),
            Self::ForbiddenPath(_) => "Forbidden path".into(),
            error => error.to_string(),
        };
        crate::tcp::protocol::error_line(cmd_verb, &reason)
    }
}

const fn core_classification(error: &openmix_core::CoreError) -> (StatusCode, &'static str) {
    use openmix_core::CoreError;
    match error {
        CoreError::InputNotFound(_) => (StatusCode::NOT_FOUND, "InputNotFound"),
        CoreError::EmptyPreview { .. } => (StatusCode::CONFLICT, "EmptyPreview"),
        CoreError::TransitionInProgress { .. } => (StatusCode::CONFLICT, "TransitionInProgress"),
        CoreError::Conflict(_)
        | CoreError::ProtectedOutput
        | CoreError::ProtectedInput
        | CoreError::IsoAudioBusesActive
        | CoreError::OverlayChannelBusy { .. }
        | CoreError::NoActiveTransition { .. }
        | CoreError::NoPreviousOverlayInput { .. } => (StatusCode::CONFLICT, "CoreConflict"),
        CoreError::UnsupportedOnAuxMix { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "Unsupported"),
        _ => (StatusCode::UNPROCESSABLE_ENTITY, "CoreValidationError"),
    }
}

impl From<openmix_core::CoreError> for ApiError {
    fn from(error: openmix_core::CoreError) -> Self {
        Self::Dispatch(error.into())
    }
}
