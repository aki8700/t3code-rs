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
    TomlDe(#[from] toml::de::Error),
    #[error(transparent)]
    TomlSer(#[from] toml::ser::Error),
}

pub(crate) type CliResult<T> = Result<T, CliError>;
