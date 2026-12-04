use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use t3_core::CoreError;

#[derive(Debug, Serialize)]
pub(crate) struct ApiErrorBody {
    pub(crate) error: ApiErrorDetail,
}

#[derive(Debug, Serialize)]
pub(crate) struct ApiErrorDetail {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

pub(crate) type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub(crate) fn from_status(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub(crate) fn unauthorized(message: impl Into<String>) -> Self {
        Self::from_status(StatusCode::UNAUTHORIZED, "unauthorized", message)
    }

    pub(crate) fn payload_too_large(message: impl Into<String>) -> Self {
        Self::from_status(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", message)
    }

    pub(crate) fn service_unavailable(message: impl Into<String>) -> Self {
        Self::from_status(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            message,
        )
    }
}

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        let (status, code) = match &error {
            CoreError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            CoreError::InvalidArgument(_) => (StatusCode::BAD_REQUEST, "invalid_argument"),
            CoreError::Git(_) => (StatusCode::BAD_REQUEST, "git_error"),
            CoreError::Auth(_) => (StatusCode::UNAUTHORIZED, "unauthorized"),
            CoreError::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            CoreError::Provider(_) => (StatusCode::BAD_GATEWAY, "provider_error"),
            CoreError::ProviderUnavailable(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
            }
            CoreError::Storage(_) | CoreError::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
        };
        let message = if matches!(error, CoreError::Storage(_) | CoreError::Internal(_)) {
            tracing::error!(error = %error, "API request failed");
            "Internal server error".to_owned()
        } else {
            if matches!(
                error,
                CoreError::Auth(_)
                    | CoreError::Git(_)
                    | CoreError::Provider(_)
                    | CoreError::ProviderUnavailable(_)
            ) {
                tracing::warn!(error = %error, "API request failed");
            }
            error.to_string()
        };
        Self {
            status,
            code,
            message,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(ApiErrorBody {
                error: ApiErrorDetail {
                    code: self.code,
                    message: self.message,
                },
            }),
        )
            .into_response()
    }
}

pub(crate) const MAX_PAGE_LIMIT: usize = 500;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct PageQuery {
    pub(crate) limit: Option<usize>,
    pub(crate) before_ordinal: Option<i64>,
}

impl PageQuery {
    pub(crate) fn clamped_limit(&self, default: usize) -> usize {
        clamp_page_limit(self.limit, default)
    }
}

pub(crate) fn clamp_page_limit(limit: Option<usize>, default: usize) -> usize {
    limit.unwrap_or(default).clamp(1, MAX_PAGE_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn api_error_maps_core_error_variants_to_expected_status_code_and_body() {
        let cases = [
            (
                CoreError::NotFound("thread".into()),
                StatusCode::NOT_FOUND,
                "not_found",
                "not found: thread",
            ),
            (
                CoreError::InvalidArgument("bad".into()),
                StatusCode::BAD_REQUEST,
                "invalid_argument",
                "invalid argument: bad",
            ),
            (
                CoreError::Conflict("busy".into()),
                StatusCode::CONFLICT,
                "conflict",
                "conflict: busy",
            ),
            (
                CoreError::Auth("denied".into()),
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "auth error: denied",
            ),
            (
                CoreError::Git("dirty".into()),
                StatusCode::BAD_REQUEST,
                "git_error",
                "git error: dirty",
            ),
            (
                CoreError::Provider("cli".into()),
                StatusCode::BAD_GATEWAY,
                "provider_error",
                "provider error: cli",
            ),
            (
                CoreError::ProviderUnavailable("shutting down".into()),
                StatusCode::SERVICE_UNAVAILABLE,
                "provider_unavailable",
                "provider unavailable: shutting down",
            ),
            (
                CoreError::Storage("secret db path".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal server error",
            ),
            (
                CoreError::Internal("secret stack".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal server error",
            ),
        ];

        for (core_error, expected_status, expected_code, expected_message) in cases {
            let response = ApiError::from(core_error).into_response();
            assert_eq!(response.status(), expected_status);
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"]["code"], expected_code);
            assert_eq!(body["error"]["message"], expected_message);
        }
    }

    #[tokio::test]
    async fn api_error_constructors_emit_unified_json_envelope() {
        let cases = [
            (
                ApiError::unauthorized("authentication required"),
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "authentication required",
            ),
            (
                ApiError::payload_too_large("too big"),
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "too big",
            ),
            (
                ApiError::service_unavailable("helper down"),
                StatusCode::SERVICE_UNAVAILABLE,
                "service_unavailable",
                "helper down",
            ),
        ];

        for (err, expected_status, expected_code, expected_message) in cases {
            let response = err.into_response();
            assert_eq!(response.status(), expected_status);
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"]["code"], expected_code);
            assert_eq!(body["error"]["message"], expected_message);
        }
    }

    #[test]
    fn clamp_page_limit_enforces_lower_and_upper_bounds() {
        assert_eq!(clamp_page_limit(None, 30), 30);
        assert_eq!(clamp_page_limit(Some(0), 30), 1);
        assert_eq!(clamp_page_limit(Some(1000), 30), MAX_PAGE_LIMIT);
        assert_eq!(clamp_page_limit(Some(42), 30), 42);
    }
}
