use reqwest::StatusCode;
use std::io;
use t3_core::CoreError;
use thiserror::Error;

#[derive(Debug, Error)]
pub(crate) enum CliError {
    #[error("HTTP {status}: {detail}")]
    HttpStatus { status: StatusCode, detail: String },
    #[error("HTTP {status}")]
    HttpEmpty { status: StatusCode },
    #[error("HTTP response exceeds {limit} bytes")]
    ResponseTooLarge { limit: usize },
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
    #[error("{0}")]
    Config(String),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    TomlSer(#[from] toml::ser::Error),
}

pub(crate) type CliResult<T> = Result<T, CliError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_error_preserves_legacy_display_format() {
        assert_eq!(
            CliError::HttpStatus {
                status: StatusCode::BAD_REQUEST,
                detail: "git error: dirty".into(),
            }
            .to_string(),
            "HTTP 400 Bad Request: git error: dirty"
        );
        assert_eq!(
            CliError::HttpEmpty {
                status: StatusCode::CONFLICT,
            }
            .to_string(),
            "HTTP 409 Conflict"
        );
        assert_eq!(
            CliError::Config("invalid config".into()).to_string(),
            "invalid config"
        );
    }
}
