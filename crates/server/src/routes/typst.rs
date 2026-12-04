use super::ApiResult;
use crate::ServerState;
use axum::{Json, Router, extract::DefaultBodyLimit, routing::post};
use serde::{Deserialize, Serialize};
use std::{env, path::Path, process::Stdio, time::Duration};
use t3_core::CoreError;
use tokio::{io::AsyncReadExt, process::Command, sync::Semaphore, time::timeout};

const MAX_SOURCE_BYTES: usize = 16 * 1024;
const MAX_SVG_BYTES: usize = 512 * 1024;
const COMPILE_TIMEOUT: Duration = Duration::from_secs(5);
static COMPILE_SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Inline,
    Display,
    Document,
}

#[derive(Deserialize)]
struct PreviewRequest {
    kind: Kind,
    source: String,
}

#[derive(Serialize)]
struct Preview {
    svg: String,
}

pub(super) fn router() -> Router<ServerState> {
    Router::new().route(
        "/api/render/typst",
        post(render).layer(DefaultBodyLimit::max(128 * 1024)),
    )
}

async fn render(Json(request): Json<PreviewRequest>) -> ApiResult<Json<Preview>> {
    if request.source.len() > MAX_SOURCE_BYTES || request.source.trim().is_empty() {
        return Err(CoreError::InvalidArgument("Typst の入力は1〜16 KiBです".into()).into());
    }
    let _permit = COMPILE_SLOTS
        .try_acquire()
        .map_err(|_| CoreError::Conflict("Typst のプレビューは実行中です".into()))?;
    let svg = compile(&request).await?;
    Ok(Json(Preview { svg }))
}

fn compiler() -> Result<Command, CoreError> {
    let sandbox = Path::new("/usr/bin/sandbox-exec");
    if !cfg!(target_os = "macos") || !sandbox.is_file() {
        return Err(CoreError::ProviderUnavailable(
            "Typst プレビューには macOS の sandbox-exec が必要です".into(),
        ));
    }
    let search_path = env::var_os("PATH").unwrap_or_default();
    let typst = env::split_paths(&search_path)
        .filter(|path| path.is_absolute())
        .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .map(|path| path.join("typst"))
        .find(|path| path.is_file())
        .ok_or_else(|| CoreError::ProviderUnavailable("Typst CLI が見つかりません".into()))?;
    let mut command = Command::new(sandbox);
    command
        .env_clear()
        .args(["-p", "(version 1) (allow default) (deny network*)"])
        .arg(typst);
    Ok(command)
}

async fn compile(request: &PreviewRequest) -> Result<String, CoreError> {
    let mut command = compiler()?;
    let source = &request.source;
    // Typst ends an inline equation's page at the baseline, so a fixed margin keeps
    // subscripts visible and gives the stylesheet a constant baseline offset (6pt).
    let inline_page = "#set page(width: auto, height: auto, margin: (x: 1pt, y: 6pt), fill: none)";
    let math_page = "#set page(width: auto, height: auto, margin: 3pt, fill: none)";
    let document = match request.kind {
        Kind::Inline => format!("{inline_page}\n${}$", source.trim()),
        Kind::Display => format!("{math_page}\n$\n{}\n$", source.trim()),
        Kind::Document => {
            format!("#set page(width: 32em, height: auto, margin: .7em, fill: none)\n{source}")
        }
    };
    let work = tempfile::tempdir().map_err(|_| setup_error())?;
    let root = work.path();
    tokio::fs::write(root.join("preview.typ"), document)
        .await
        .map_err(|_| setup_error())?;
    let mut child = command
        .current_dir(root)
        .args(["compile", "--root"])
        .arg(root)
        .arg("--package-path")
        .arg(root)
        .arg("--package-cache-path")
        .arg(root)
        .args([
            "--jobs",
            "1",
            "--format",
            "svg",
            "--pages",
            "1",
            "preview.typ",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| setup_error())?;
    let mut stdout = child.stdout.take().ok_or_else(setup_error)?;

    timeout(COMPILE_TIMEOUT, async {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take((MAX_SVG_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| setup_error())?;
        if bytes.len() > MAX_SVG_BYTES {
            return Err(CoreError::InvalidArgument(
                "Typst のプレビューが大きすぎます".into(),
            ));
        }
        if !child.wait().await.map_err(|_| setup_error())?.success() {
            return Err(CoreError::InvalidArgument(
                "Typst の入力を描画できません".into(),
            ));
        }
        let svg = String::from_utf8(bytes).map_err(|_| setup_error())?;
        if !svg.starts_with("<svg ") {
            return Err(setup_error());
        }
        Ok(svg)
    })
    .await
    .map_err(|_| CoreError::InvalidArgument("Typst の描画が時間内に終わりませんでした".into()))?
}

fn setup_error() -> CoreError {
    CoreError::Internal("Typst preview setup failed".into())
}
