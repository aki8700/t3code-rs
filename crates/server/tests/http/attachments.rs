use crate::common::*;
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use t3_core::{AuthConfig, Store};
use t3_server::router;
use uuid::Uuid;

#[tokio::test]
async fn attachment_download_sanitizes_and_encodes_stored_filename() {
    let tmp = TempDir::new();
    let state = tmp.state(AuthConfig::LocalOnly);
    let bytes = b"legacy attachment";
    let hash = blake3::hash(bytes).to_hex().to_string();
    let path = state.config.attachments_dir().join(&hash);
    std::fs::create_dir_all(state.config.attachments_dir()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let id = Uuid::new_v4();
    state
        .store
        .save_attachment(t3_core::Attachment {
            id,
            thread_id: None,
            filename: "報告\r\n\"/\\file.txt".into(),
            mime_type: "text/plain".into(),
            size_bytes: bytes.len() as u64,
            blake3_hash: hash,
            storage_path: path,
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let app = router(state);
    let response = request(
        &app,
        Request::get(format!("/api/attachments/{id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"_______file.txt\"; filename*=UTF-8''%E5%A0%B1%E5%91%8A_____file.txt"
    );
}
