use std::path::{Path, PathBuf};
use t3_core::{AuthConfig, ProviderId, ServerConfig};
use t3_server::ServerState;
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
