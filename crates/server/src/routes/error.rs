use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use t3_core::CoreError;

pub(crate) struct ApiError(CoreError);
pub(crate) type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub(crate) fn unauthorized(message: impl Into<String>) -> Self {
        Self(CoreError::Auth(message.into()))
    }
}

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        Self(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self.0 {
            CoreError::NotFound(_) => StatusCode::NOT_FOUND,
            CoreError::InvalidArgument(_) | CoreError::Git(_) => StatusCode::BAD_REQUEST,
            CoreError::Auth(_) => StatusCode::UNAUTHORIZED,
            CoreError::Conflict(_) | CoreError::Provider(_) | CoreError::ProviderUnavailable(_) => {
                StatusCode::CONFLICT
            }
            CoreError::Storage(_) | CoreError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let message = if matches!(self.0, CoreError::Storage(_) | CoreError::Internal(_)) {
            tracing::error!(error = %self.0, "API request failed");
            "Internal server error".to_owned()
        } else {
            if matches!(
                self.0,
                CoreError::Auth(_)
                    | CoreError::Git(_)
                    | CoreError::Provider(_)
                    | CoreError::ProviderUnavailable(_)
            ) {
                tracing::warn!(error = %self.0, "API request failed");
            }
            self.0.to_string()
        };
        (status, Json(json!({"error": message}))).into_response()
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
    async fn api_error_maps_core_error_variants_to_expected_status_and_body() {
        let cases = [
            (
                CoreError::NotFound("thread".into()),
                StatusCode::NOT_FOUND,
                "not found: thread",
            ),
            (
                CoreError::InvalidArgument("bad".into()),
                StatusCode::BAD_REQUEST,
                "invalid argument: bad",
            ),
            (
                CoreError::Conflict("busy".into()),
                StatusCode::CONFLICT,
                "conflict: busy",
            ),
            (
                CoreError::Auth("denied".into()),
                StatusCode::UNAUTHORIZED,
                "auth error: denied",
            ),
            (
                CoreError::Git("dirty".into()),
                StatusCode::BAD_REQUEST,
                "git error: dirty",
            ),
            (
                CoreError::Provider("cli".into()),
                StatusCode::CONFLICT,
                "provider error: cli",
            ),
            (
                CoreError::ProviderUnavailable("shutting down".into()),
                StatusCode::CONFLICT,
                "provider unavailable: shutting down",
            ),
            (
                CoreError::Storage("secret db path".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error",
            ),
            (
                CoreError::Internal("secret stack".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error",
            ),
        ];

        for (core_error, expected_status, expected_message) in cases {
            let response = ApiError::from(core_error).into_response();
            assert_eq!(response.status(), expected_status);
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["error"], expected_message);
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
