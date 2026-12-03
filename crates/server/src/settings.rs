use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use t3_core::{
    CoreError, CoreResult, ProviderId, RuntimeSettings, RuntimeSettingsPatch, ServerConfig,
    create_private_dir,
};
use uuid::Uuid;

/// Thread-safe store for live-mutable runtime settings with optional atomic JSON persistence
/// (`data_dir/runtime_settings.json`, mode 0600 on Unix) so UI updates survive restarts without
/// overwriting or stripping comments from the user's `config.toml`.
#[derive(Clone)]
pub(crate) struct SettingsStore {
    inner: Arc<RwLock<SettingsState>>,
    persist_path: Option<PathBuf>,
}

struct SettingsState {
    snapshot: RuntimeSettings,
    explicit_overrides: RuntimeSettingsPatch,
}

impl SettingsStore {
    /// Initializes from `cfg` and overlays any persisted `runtime_settings.json` in `cfg.data_dir`.
    ///
    /// Policy B: corrupt JSON, unknown fields, unknown providers, symlinks, or invalid values
    /// fail startup with an explicit error naming the settings file path, leaving the file
    /// completely untouched.
    pub(crate) fn load_or_init(cfg: &ServerConfig) -> CoreResult<Self> {
        let persist_path = cfg.runtime_settings_path();
        let mut settings = cfg.runtime_settings();
        let mut explicit_overrides = RuntimeSettingsPatch::default();
        if let Some(patch) = read_persisted_patch(&persist_path)? {
            let mut candidate = settings.clone();
            candidate.apply_patch(patch.clone()).map_err(|err| {
                CoreError::InvalidArgument(format!(
                    "invalid runtime settings at {}: {err}",
                    persist_path.display()
                ))
            })?;
            validate_settings_providers(&candidate, &cfg.enabled_providers).map_err(|err| {
                CoreError::InvalidArgument(format!(
                    "invalid runtime settings at {}: {err}",
                    persist_path.display()
                ))
            })?;
            settings = candidate;
            explicit_overrides = patch;
        }
        Ok(Self {
            inner: Arc::new(RwLock::new(SettingsState {
                snapshot: settings,
                explicit_overrides,
            })),
            persist_path: Some(persist_path),
        })
    }

    /// Creates a non-persisted store (primarily for tests).
    #[allow(dead_code)]
    pub(crate) fn in_memory(initial: RuntimeSettings) -> Self {
        Self {
            inner: Arc::new(RwLock::new(SettingsState {
                snapshot: initial,
                explicit_overrides: RuntimeSettingsPatch::default(),
            })),
            persist_path: None,
        }
    }

    pub(crate) fn get(&self) -> RuntimeSettings {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot
            .clone()
    }

    /// Validates `patch` (including checking that any referenced providers are in
    /// `enabled_providers`), atomically persists the updated settings if a persist path is
    /// configured, and publishes the new snapshot in memory.
    pub(crate) fn patch(
        &self,
        patch: RuntimeSettingsPatch,
        enabled_providers: &[ProviderId],
    ) -> CoreResult<RuntimeSettings> {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        validate_patch_providers(&patch, enabled_providers)?;
        let mut next = guard.snapshot.clone();
        next.apply_patch(patch.clone())
            .map_err(|err| CoreError::InvalidArgument(err.to_string()))?;
        let mut next_overrides = guard.explicit_overrides.clone();
        merge_patch(&mut next_overrides, patch);
        if let Some(path) = &self.persist_path {
            persist_atomic(path, &next_overrides)?;
        }
        guard.snapshot = next.clone();
        guard.explicit_overrides = next_overrides;
        Ok(next)
    }
}

fn merge_patch(target: &mut RuntimeSettingsPatch, update: RuntimeSettingsPatch) {
    if update.default_model.is_some() {
        target.default_model = update.default_model;
    }
    if update.follow_up_behavior.is_some() {
        target.follow_up_behavior = update.follow_up_behavior;
    }
    if update.auto_resume_limited_threads.is_some() {
        target.auto_resume_limited_threads = update.auto_resume_limited_threads;
    }
    if update.rate_limit_max_retries.is_some() {
        target.rate_limit_max_retries = update.rate_limit_max_retries;
    }
    if update.fallback_models.is_some() {
        target.fallback_models = update.fallback_models;
    }
    if update.verify_max_auto_fixes.is_some() {
        target.verify_max_auto_fixes = update.verify_max_auto_fixes;
    }
    if update.auto_compact_enabled.is_some() {
        target.auto_compact_enabled = update.auto_compact_enabled;
    }
    if update.harness_policy.is_some() {
        target.harness_policy = update.harness_policy;
    }
    if update.antigravity_mcp_enabled.is_some() {
        target.antigravity_mcp_enabled = update.antigravity_mcp_enabled;
    }
}

fn validate_patch_providers(
    patch: &RuntimeSettingsPatch,
    enabled_providers: &[ProviderId],
) -> CoreResult<()> {
    if let Some(sel) = &patch.default_model
        && !enabled_providers.contains(&sel.provider)
    {
        return Err(CoreError::InvalidArgument(format!(
            "provider '{}' is not enabled",
            sel.provider.as_str()
        )));
    }
    if let Some(fallbacks) = &patch.fallback_models {
        for sel in fallbacks {
            if !enabled_providers.contains(&sel.provider) {
                return Err(CoreError::InvalidArgument(format!(
                    "fallback provider '{}' is not enabled",
                    sel.provider.as_str()
                )));
            }
        }
    }
    Ok(())
}

fn validate_settings_providers(
    settings: &RuntimeSettings,
    enabled_providers: &[ProviderId],
) -> CoreResult<()> {
    if !enabled_providers.contains(&settings.default_model.provider) {
        return Err(CoreError::InvalidArgument(format!(
            "provider '{}' is not enabled",
            settings.default_model.provider.as_str()
        )));
    }
    for sel in &settings.fallback_models {
        if !enabled_providers.contains(&sel.provider) {
            return Err(CoreError::InvalidArgument(format!(
                "fallback provider '{}' is not enabled",
                sel.provider.as_str()
            )));
        }
    }
    Ok(())
}

fn read_persisted_patch(path: &Path) -> CoreResult<Option<RuntimeSettingsPatch>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(CoreError::Storage(format!(
                "failed to stat runtime settings at {}: {err}",
                path.display()
            )));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CoreError::Storage(format!(
            "refusing to read non-regular or symlink runtime settings at {}",
            path.display()
        )));
    }
    let raw = fs::read_to_string(path).map_err(|err| {
        CoreError::Storage(format!(
            "failed to read runtime settings at {}: {err}",
            path.display()
        ))
    })?;
    let patch = serde_json::from_str::<RuntimeSettingsPatch>(&raw).map_err(|err| {
        CoreError::InvalidArgument(format!(
            "failed to parse runtime settings at {}: {err}",
            path.display()
        ))
    })?;
    Ok(Some(patch))
}

fn persist_atomic(path: &Path, overrides: &RuntimeSettingsPatch) -> CoreResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::Storage("runtime_settings path has no parent".into()))?;
    create_private_dir(parent).map_err(|err| CoreError::Storage(err.to_string()))?;

    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(CoreError::Storage(format!(
            "refusing to overwrite non-regular or symlink runtime settings at {}",
            path.display()
        )));
    }

    let mut payload =
        serde_json::to_vec_pretty(overrides).map_err(|err| CoreError::Internal(err.to_string()))?;
    payload.push(b'\n');

    let tmp_name = format!(".runtime_settings.{}.tmp", Uuid::new_v4());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Storage(err.to_string()));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Storage(err.to_string()));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3_core::{FollowUpBehavior, HarnessPolicy, ModelSelection};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("t3-settings-test-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_config(data_dir: PathBuf) -> ServerConfig {
        ServerConfig {
            data_dir,
            ..Default::default()
        }
    }

    #[test]
    fn load_or_init_uses_config_defaults_when_file_missing() {
        let dir = TempDir::new("missing");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.runtime.verify_max_auto_fixes = 4;

        let store = SettingsStore::load_or_init(&cfg).unwrap();
        let current = store.get();
        assert_eq!(current, cfg.runtime_settings());
        assert_eq!(current.verify_max_auto_fixes, 4);
        assert!(!cfg.runtime_settings_path().exists());
    }

    #[test]
    fn patch_does_not_persist_unrelated_config_defaults() {
        let dir = TempDir::new("unrelated-default");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg).unwrap();
        store
            .patch(
                RuntimeSettingsPatch {
                    verify_max_auto_fixes: Some(4),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();

        let mut edited_cfg = cfg.clone();
        edited_cfg.runtime.rate_limit_max_retries = 2;
        let reloaded = SettingsStore::load_or_init(&edited_cfg).unwrap();

        assert_eq!(reloaded.get().verify_max_auto_fixes, 4);
        assert_eq!(reloaded.get().rate_limit_max_retries, 2);
    }

    #[test]
    fn explicit_default_values_and_empty_lists_survive_config_changes() {
        let dir = TempDir::new("explicit-defaults");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg).unwrap();
        store
            .patch(
                RuntimeSettingsPatch {
                    fallback_models: Some(Vec::new()),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();

        let mut edited_cfg = cfg.clone();
        edited_cfg.runtime.fallback_models = vec![ModelSelection {
            provider: ProviderId::Mock,
            model: "new-config-fallback".into(),
            effort: None,
            agent: None,
        }];
        let reloaded = SettingsStore::load_or_init(&edited_cfg).unwrap();

        assert!(reloaded.get().fallback_models.is_empty());
    }

    #[test]
    fn parallel_patches_keep_snapshot_and_persisted_overrides_in_sync() {
        let dir = TempDir::new("parallel-patches");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg).unwrap();

        let first = store.clone();
        let first_providers = cfg.enabled_providers.clone();
        let a = std::thread::spawn(move || {
            first
                .patch(
                    RuntimeSettingsPatch {
                        verify_max_auto_fixes: Some(4),
                        ..Default::default()
                    },
                    &first_providers,
                )
                .unwrap();
        });
        let second = store.clone();
        let second_providers = cfg.enabled_providers.clone();
        let b = std::thread::spawn(move || {
            second
                .patch(
                    RuntimeSettingsPatch {
                        rate_limit_max_retries: Some(2),
                        ..Default::default()
                    },
                    &second_providers,
                )
                .unwrap();
        });
        a.join().unwrap();
        b.join().unwrap();

        let current = store.get();
        assert_eq!(current.verify_max_auto_fixes, 4);
        assert_eq!(current.rate_limit_max_retries, 2);
        let reloaded = SettingsStore::load_or_init(&cfg).unwrap().get();
        assert_eq!(reloaded.verify_max_auto_fixes, 4);
        assert_eq!(reloaded.rate_limit_max_retries, 2);
    }

    #[test]
    fn patch_persists_with_0600_mode_and_survives_restart() {
        let dir = TempDir::new("persist");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg).unwrap();

        let updated = store
            .patch(
                RuntimeSettingsPatch {
                    default_model: Some(ModelSelection {
                        provider: ProviderId::Codex,
                        model: "gpt-6.2-sol".into(),
                        effort: Some("medium".into()),
                        agent: None,
                    }),
                    follow_up_behavior: Some(FollowUpBehavior::Queue),
                    auto_resume_limited_threads: Some(false),
                    rate_limit_max_retries: Some(2),
                    fallback_models: Some(vec![ModelSelection {
                        provider: ProviderId::Claude,
                        model: "claude-opus".into(),
                        effort: None,
                        agent: None,
                    }]),
                    verify_max_auto_fixes: Some(7),
                    auto_compact_enabled: Some(true),
                    harness_policy: Some(HarnessPolicy::Freehand),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();

        assert_eq!(store.get(), updated);
        let path = cfg.runtime_settings_path();
        assert!(path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let reloaded = SettingsStore::load_or_init(&cfg).unwrap();
        assert_eq!(reloaded.get(), updated);

        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["runtime_settings.json"]);
    }

    #[test]
    fn patch_rejects_disabled_provider_without_mutating_or_persisting() {
        let dir = TempDir::new("disabled-provider");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.enabled_providers = vec![ProviderId::Claude];
        let store = SettingsStore::load_or_init(&cfg).unwrap();
        let before = store.get();

        let err = store
            .patch(
                RuntimeSettingsPatch {
                    default_model: Some(ModelSelection {
                        provider: ProviderId::Codex,
                        model: "gpt-6.2-sol".into(),
                        effort: None,
                        agent: None,
                    }),
                    verify_max_auto_fixes: Some(6),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidArgument(_)));
        assert_eq!(store.get(), before);
        assert!(!cfg.runtime_settings_path().exists());

        let err = store
            .patch(
                RuntimeSettingsPatch {
                    fallback_models: Some(vec![ModelSelection {
                        provider: ProviderId::OpenCode,
                        model: "local/qwen".into(),
                        effort: None,
                        agent: None,
                    }]),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidArgument(_)));
        assert_eq!(store.get(), before);
    }

    #[test]
    fn load_or_init_rejects_corrupt_unknown_and_invalid_settings_with_path() {
        let dir = TempDir::new("policy-b-strict");
        let cfg = test_config(dir.path().to_path_buf());
        let path = cfg.runtime_settings_path();
        let path_str = path.display().to_string();

        for (label, raw) in [
            ("corrupt json", "{not valid json"),
            ("unknown field", r#"{"antigravity_quota_probe": true}"#),
            (
                "unknown provider",
                r#"{"default_model": {"provider": "future-provider", "model": "legacy"}}"#,
            ),
            (
                "legacy open-code alias",
                r#"{"default_model": {"provider": "open-code", "model": "local/qwen"}}"#,
            ),
            ("out of range", r#"{"verify_max_auto_fixes": 99}"#),
        ] {
            fs::write(&path, raw).unwrap();
            let err = SettingsStore::load_or_init(&cfg)
                .err()
                .unwrap_or_else(|| panic!("expected error for {label}"));
            let msg = err.to_string();
            assert!(
                matches!(err, CoreError::InvalidArgument(_)),
                "expected InvalidArgument for {label}, got {err:?}"
            );
            assert!(
                msg.contains(&path_str),
                "error for {label} must contain file path {path_str}: {msg}"
            );
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                raw,
                "existing settings file must remain untouched for {label}"
            );
        }
    }

    #[test]
    fn load_or_init_overlays_partial_persisted_json_on_config() {
        let dir = TempDir::new("partial");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.runtime.rate_limit_max_retries = 2;
        fs::write(
            cfg.runtime_settings_path(),
            r#"{"verify_max_auto_fixes": 4}"#,
        )
        .unwrap();

        let store = SettingsStore::load_or_init(&cfg).unwrap();
        let current = store.get();
        assert_eq!(current.verify_max_auto_fixes, 4);
        assert_eq!(current.rate_limit_max_retries, 2);
    }

    #[test]
    fn in_memory_store_patches_without_disk_io() {
        let store = SettingsStore::in_memory(RuntimeSettings::default());
        let updated = store
            .patch(
                RuntimeSettingsPatch {
                    rate_limit_max_retries: Some(2),
                    ..Default::default()
                },
                &[ProviderId::Claude],
            )
            .unwrap();
        assert_eq!(updated.rate_limit_max_retries, 2);
        assert_eq!(store.get(), updated);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_runtime_settings_file() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("symlink");
        let cfg = test_config(dir.path().to_path_buf());
        let target = dir.path().join("outside.json");
        fs::write(&target, r#"{"verify_max_auto_fixes": 3}"#).unwrap();
        symlink(&target, cfg.runtime_settings_path()).unwrap();

        let err = SettingsStore::load_or_init(&cfg)
            .err()
            .expect("symlink runtime_settings.json must fail load");
        assert!(matches!(err, CoreError::Storage(_)));
        assert!(
            err.to_string()
                .contains(&cfg.runtime_settings_path().display().to_string())
        );
    }
}
