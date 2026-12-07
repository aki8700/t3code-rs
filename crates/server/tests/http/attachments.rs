use crate::common::*;
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use t3_core::Store;
use uuid::Uuid;

#[tokio::test]
async fn attachment_download_sanitizes_and_encodes_stored_filename() {
    let test_app = TestApp::new();
    let bytes = b"legacy attachment";
    let hash = blake3::hash(bytes).to_hex().to_string();
    let path = test_app.state.config.attachments_dir().join(&hash);
    std::fs::create_dir_all(test_app.state.config.attachments_dir()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let id = Uuid::new_v4();
    test_app
        .state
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
    assert_eq!(
        test_app
            .status(&format!("/api/attachments/{id}"), LOCAL, &[])
            .await,
        StatusCode::OK
    );
    let response = request(
        &test_app.app,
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
