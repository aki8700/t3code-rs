use super::http::{create_parent, json_req, mcp_tool, status};
use axum::{
    Router,
    http::{Method, StatusCode},
};
use serde_json::Value;
use std::{
    net::IpAddr,
    path::{Path, PathBuf},
};
use t3_core::{AuthConfig, ProviderId, ServerConfig, WsServerMessage};
use t3_server::{ServerState, router};
use tokio::sync::broadcast;
use uuid::Uuid;

pub struct TempDir(pub PathBuf);

impl Default for TempDir {
    fn default() -> Self {
        Self::new()
    }
}

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("t3-server-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub fn state(&self, auth: AuthConfig) -> ServerState {
        ServerState::new(
            ServerConfig {
                data_dir: self.0.join("server"),
                enabled_providers: vec![ProviderId::Mock],
                auth,
                ..Default::default()
            },
            "http://127.0.0.1:3774".into(),
        )
        .unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct TestApp {
    pub dir: TempDir,
    pub state: ServerState,
    pub app: Router,
    pub events: broadcast::Receiver<WsServerMessage>,
}

impl Default for TestApp {
    fn default() -> Self {
        Self::new()
    }
}

impl TestApp {
    pub fn new() -> Self {
        Self::with_auth(AuthConfig::LocalOnly)
    }

    pub fn with_auth(auth: AuthConfig) -> Self {
        Self::with_config(|config, _| {
            config.auth = auth;
        })
    }

    pub fn with_config(configure: impl FnOnce(&mut ServerConfig, &Path)) -> Self {
        let dir = TempDir::new();
        let mut config = ServerConfig {
            data_dir: dir.0.join("server"),
            enabled_providers: vec![ProviderId::Mock],
            auth: AuthConfig::LocalOnly,
            ..Default::default()
        };
        configure(&mut config, &dir.0);
        let state = ServerState::new(config, "http://127.0.0.1:3774".into()).unwrap();
        let events = state.coordinator.subscribe();
        let app = router(state.clone());
        Self {
            dir,
            state,
            app,
            events,
        }
    }

    #[cfg(unix)]
    pub async fn with_claude_script(script: &str) -> (Self, Uuid) {
        use std::os::unix::fs::PermissionsExt;
        let test_app = Self::with_config(|config, workspace| {
            let driver = workspace.join("fixture-claude");
            std::fs::write(&driver, script).unwrap();
            std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
            config.enabled_providers = vec![ProviderId::Mock, ProviderId::Claude];
            config.providers.claude_bin = driver;
        });
        let parent_id = test_app.create_parent().await;
        (test_app, parent_id)
    }

    pub async fn json(&self, method: Method, uri: &str, body: Option<Value>) -> Value {
        json_req(&self.app, method, uri, body).await
    }

    pub async fn status(&self, uri: &str, peer: IpAddr, headers: &[(&str, &str)]) -> StatusCode {
        status(&self.app, uri, peer, headers).await
    }

    pub async fn create_parent(&self) -> Uuid {
        create_parent(&self.app, &self.dir.0).await
    }

    pub async fn mcp_tool(&self, name: &str, args: Value) -> Value {
        mcp_tool(&self.app, name, args).await
    }
}

pub fn git(path: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
