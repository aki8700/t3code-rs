use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use t3_core::{
    CoreError, CoreResult, ModelSelection, ProviderId, RuntimeSettings, RuntimeSettingsPatch,
    ServerConfig, create_private_dir,
};
use tracing::warn;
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
    /// Initializes from `cfg` and overlays any valid persisted `runtime_settings.json` in
    /// `cfg.data_dir`. Corrupt, unreadable, or invalid persisted files are logged and ignored so
    /// startup is never blocked.
    pub(crate) fn load_or_init(cfg: &ServerConfig) -> Self {
        let persist_path = cfg.runtime_settings_path();
        let mut settings = cfg.runtime_settings();
        let mut explicit_overrides = RuntimeSettingsPatch::default();
        if let Some(patch) = read_persisted_patch(&persist_path) {
            let mut candidate = settings.clone();
            if let Err(err) = candidate.apply_patch(patch.clone()) {
                warn!(
                    path = %persist_path.display(),
                    error = %err,
                    "ignoring invalid persisted runtime_settings.json"
                );
            } else if let Err(err) = validate_settings_providers(&candidate, &cfg.enabled_providers)
            {
                warn!(
                    path = %persist_path.display(),
                    error = %err,
                    "ignoring persisted runtime_settings.json with disabled provider"
                );
            } else {
                settings = candidate;
                explicit_overrides = patch;
            }
        }
        Self {
            inner: Arc::new(RwLock::new(SettingsState {
                snapshot: settings,
                explicit_overrides,
            })),
            persist_path: Some(persist_path),
        }
    }

    /// Creates a non-persisted store (primarily for tests and in-memory coordinator helpers).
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
        validate_patch_providers(&patch, &guard.snapshot, enabled_providers)?;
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
    current: &RuntimeSettings,
    enabled_providers: &[ProviderId],
) -> CoreResult<()> {
    if let Some(sel) = &patch.default_model {
        match &sel.provider {
            ProviderId::Unknown(value) => {
                if current.default_model != *sel {
                    return Err(CoreError::InvalidArgument(format!(
                        "unknown provider '{value}'"
                    )));
                }
            }
            ProviderId::Antigravity
                if current.default_model == *sel && !enabled_providers.contains(&sel.provider) =>
            {
                // Keep a saved selection from before Antigravity was disabled in config.
            }
            provider if !enabled_providers.contains(provider) => {
                return Err(CoreError::InvalidArgument(format!(
                    "provider '{}' is not enabled",
                    provider.as_str()
                )));
            }
            _ => {}
        }
    }
    if let Some(fallbacks) = &patch.fallback_models {
        let mut remaining_legacy: Vec<&ModelSelection> = current
            .fallback_models
            .iter()
            .filter(|sel| {
                matches!(sel.provider, ProviderId::Unknown(_))
                    || (sel.provider == ProviderId::Antigravity
                        && !enabled_providers.contains(&sel.provider))
            })
            .collect();
        for sel in fallbacks {
            if matches!(sel.provider, ProviderId::Unknown(_))
                || (sel.provider == ProviderId::Antigravity
                    && !enabled_providers.contains(&sel.provider))
            {
                if let Some(pos) = remaining_legacy
                    .iter()
                    .position(|existing| *existing == sel)
                {
                    remaining_legacy.swap_remove(pos);
                } else if let ProviderId::Unknown(value) = &sel.provider {
                    return Err(CoreError::InvalidArgument(format!(
                        "unknown provider '{value}'"
                    )));
                } else {
                    return Err(CoreError::InvalidArgument(format!(
                        "fallback provider '{}' is not enabled",
                        sel.provider.as_str()
                    )));
                }
            } else if !enabled_providers.contains(&sel.provider) {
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
    if !matches!(
        settings.default_model.provider,
        ProviderId::Unknown(_) | ProviderId::Antigravity
    ) && !enabled_providers.contains(&settings.default_model.provider)
    {
        return Err(CoreError::InvalidArgument(format!(
            "provider '{}' is not enabled",
            settings.default_model.provider.as_str()
        )));
    }
    for sel in &settings.fallback_models {
        if !matches!(
            sel.provider,
            ProviderId::Unknown(_) | ProviderId::Antigravity
        ) && !enabled_providers.contains(&sel.provider)
        {
            return Err(CoreError::InvalidArgument(format!(
                "fallback provider '{}' is not enabled",
                sel.provider.as_str()
            )));
        }
    }
    Ok(())
}

fn read_persisted_patch(path: &Path) -> Option<RuntimeSettingsPatch> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            warn!(path = %path.display(), error = %err, "failed to stat runtime_settings.json");
            return None;
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        warn!(
            path = %path.display(),
            "refusing to read non-regular or symlink runtime_settings.json"
        );
        return None;
    }
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) => {
            warn!(path = %path.display(), error = %err, "failed to read runtime_settings.json");
            return None;
        }
    };
    match serde_json::from_str::<RuntimeSettingsPatch>(&raw) {
        Ok(patch) => Some(patch),
        Err(err) => {
            warn!(path = %path.display(), error = %err, "failed to parse runtime_settings.json");
            None
        }
    }
}

fn persist_atomic(path: &Path, overrides: &RuntimeSettingsPatch) -> CoreResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::Storage("runtime_settings path has no parent".into()))?;
    create_private_dir(parent).map_err(|err| CoreError::Storage(err.to_string()))?;

    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.file_type().is_file())
    {
        return Err(CoreError::Storage(
            "refusing to overwrite non-regular or symlink runtime_settings.json".into(),
        ));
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
    use t3_core::{FollowUpBehavior, HarnessPolicy};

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
        cfg.verify_max_auto_fixes = 4;

        let store = SettingsStore::load_or_init(&cfg);
        let current = store.get();
        assert_eq!(current, cfg.runtime_settings());
        assert_eq!(current.verify_max_auto_fixes, 4);
        assert!(!cfg.runtime_settings_path().exists());
    }

    #[test]
    fn patch_does_not_persist_unrelated_config_defaults() {
        let dir = TempDir::new("unrelated-default");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg);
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
        edited_cfg.rate_limit_max_retries = 2;
        let reloaded = SettingsStore::load_or_init(&edited_cfg);

        assert_eq!(reloaded.get().verify_max_auto_fixes, 4);
        assert_eq!(reloaded.get().rate_limit_max_retries, 2);
    }

    #[test]
    fn antigravity_mcp_opt_in_persists_across_restart_and_can_be_disabled() {
        let dir = TempDir::new("antigravity-mcp");
        let cfg = test_config(dir.path().to_path_buf());
        let initial = SettingsStore::load_or_init(&cfg);
        assert!(!initial.get().antigravity_mcp_enabled);
        initial
            .patch(
                RuntimeSettingsPatch {
                    antigravity_mcp_enabled: Some(true),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();
        assert!(
            SettingsStore::load_or_init(&cfg)
                .get()
                .antigravity_mcp_enabled
        );

        initial
            .patch(
                RuntimeSettingsPatch {
                    antigravity_mcp_enabled: Some(false),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();
        assert!(
            !SettingsStore::load_or_init(&cfg)
                .get()
                .antigravity_mcp_enabled
        );
    }

    #[test]
    fn explicit_default_values_and_empty_lists_survive_config_changes() {
        let dir = TempDir::new("explicit-defaults");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg);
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
        edited_cfg.fallback_models = vec![ModelSelection {
            provider: ProviderId::Mock,
            model: "new-config-fallback".into(),
            effort: None,
            agent: None,
        }];
        let reloaded = SettingsStore::load_or_init(&edited_cfg);

        assert!(reloaded.get().fallback_models.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn failed_persist_does_not_leak_overrides_into_later_patch() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("failed-persist-overlay");
        let cfg = test_config(dir.path().to_path_buf());
        let target = dir.path().join("outside.json");
        fs::write(&target, "{}").unwrap();
        symlink(&target, cfg.runtime_settings_path()).unwrap();
        let store = SettingsStore::load_or_init(&cfg);

        let err = store
            .patch(
                RuntimeSettingsPatch {
                    verify_max_auto_fixes: Some(3),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::Storage(_)));
        assert_eq!(store.get().verify_max_auto_fixes, 2);

        fs::remove_file(cfg.runtime_settings_path()).unwrap();
        store
            .patch(
                RuntimeSettingsPatch {
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();

        let mut edited_cfg = cfg.clone();
        edited_cfg.verify_max_auto_fixes = 6;
        let reloaded = SettingsStore::load_or_init(&edited_cfg);
        assert_eq!(reloaded.get().verify_max_auto_fixes, 6);
    }

    #[test]
    fn parallel_patches_keep_snapshot_and_persisted_overrides_in_sync() {
        let dir = TempDir::new("parallel-patches");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg);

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
        let reloaded = SettingsStore::load_or_init(&cfg).get();
        assert_eq!(reloaded.verify_max_auto_fixes, 4);
        assert_eq!(reloaded.rate_limit_max_retries, 2);
    }

    #[test]
    fn patch_persists_with_0600_mode_and_survives_restart() {
        let dir = TempDir::new("persist");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg);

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

        // Reloading from disk recovers the persisted settings.
        let reloaded = SettingsStore::load_or_init(&cfg);
        assert_eq!(reloaded.get(), updated);

        // No temporary files remain in data_dir.
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["runtime_settings.json"]);
    }

    #[test]
    fn patch_preserves_unknown_provider_string_on_disk() {
        let dir = TempDir::new("unknown-provider-persist");
        let mut cfg = test_config(dir.path().to_path_buf());
        let legacy = ModelSelection {
            provider: ProviderId::Unknown("future-provider".into()),
            model: "legacy-model".into(),
            effort: None,
            agent: None,
        };
        cfg.default_model = legacy.clone();
        let store = SettingsStore::load_or_init(&cfg);
        store
            .patch(
                RuntimeSettingsPatch {
                    default_model: Some(legacy),
                    ..RuntimeSettingsPatch::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();

        let raw = fs::read_to_string(cfg.runtime_settings_path()).unwrap();
        assert!(raw.contains(r#""provider": "future-provider""#), "{raw}");
        assert_eq!(
            SettingsStore::load_or_init(&cfg)
                .get()
                .default_model
                .provider
                .as_str(),
            "future-provider"
        );
    }

    #[test]
    fn patch_preserves_saved_antigravity_selection_when_provider_is_disabled() {
        let dir = TempDir::new("antigravity-selection-preserve");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.enabled_providers = vec![ProviderId::Claude];
        let saved = ModelSelection {
            provider: ProviderId::Antigravity,
            model: "gemini-4-hydrogen".into(),
            effort: None,
            agent: None,
        };
        fs::write(
            cfg.runtime_settings_path(),
            serde_json::to_vec_pretty(&RuntimeSettingsPatch {
                default_model: Some(saved.clone()),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        let store = SettingsStore::load_or_init(&cfg);
        assert_eq!(store.get().default_model, saved);
        store
            .patch(
                RuntimeSettingsPatch {
                    follow_up_behavior: Some(FollowUpBehavior::Queue),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();

        let persisted = fs::read_to_string(cfg.runtime_settings_path()).unwrap();
        assert!(
            persisted.contains(r#""provider": "antigravity""#),
            "{persisted}"
        );
        assert_eq!(SettingsStore::load_or_init(&cfg).get().default_model, saved);
    }

    #[test]
    fn patch_preserves_existing_unknown_fallback_models_and_rejects_new_ones() {
        let dir = TempDir::new("unknown-fallback-preserve");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.enabled_providers = vec![ProviderId::Mock, ProviderId::Claude];
        let legacy = ModelSelection {
            provider: ProviderId::Unknown("future-provider".into()),
            model: "legacy-model".into(),
            effort: None,
            agent: None,
        };
        let mock_entry = ModelSelection {
            provider: ProviderId::Mock,
            model: "mock-a".into(),
            effort: None,
            agent: None,
        };
        let claude_entry = ModelSelection {
            provider: ProviderId::Claude,
            model: "claude-sonnet-5-5".into(),
            effort: None,
            agent: None,
        };
        fs::write(
            cfg.runtime_settings_path(),
            serde_json::to_vec_pretty(&RuntimeSettingsPatch {
                fallback_models: Some(vec![legacy.clone(), mock_entry.clone()]),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        let store = SettingsStore::load_or_init(&cfg);
        // Reorder
        let reordered = store
            .patch(
                RuntimeSettingsPatch {
                    fallback_models: Some(vec![mock_entry.clone(), legacy.clone()]),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();
        assert_eq!(
            reordered.fallback_models,
            vec![mock_entry.clone(), legacy.clone()]
        );

        // Add another enabled provider entry
        let added = store
            .patch(
                RuntimeSettingsPatch {
                    fallback_models: Some(vec![mock_entry, legacy.clone(), claude_entry.clone()]),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();
        assert_eq!(added.fallback_models.len(), 3);
        assert_eq!(added.fallback_models[1], legacy);

        // Delete a different entry while keeping legacy
        let deleted = store
            .patch(
                RuntimeSettingsPatch {
                    fallback_models: Some(vec![legacy.clone(), claude_entry.clone()]),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap();
        assert_eq!(
            deleted.fallback_models,
            vec![legacy.clone(), claude_entry.clone()]
        );
        let raw = fs::read_to_string(cfg.runtime_settings_path()).unwrap();
        assert!(raw.contains(r#""provider": "future-provider""#), "{raw}");

        // Adding a new unknown provider, a different unknown model, or duplicating the existing
        // unknown entry must all be rejected without mutating state.
        for invalid in [
            vec![
                legacy.clone(),
                ModelSelection {
                    provider: ProviderId::Unknown("future-provider".into()),
                    model: "future-model".into(),
                    effort: None,
                    agent: None,
                },
            ],
            vec![
                legacy.clone(),
                ModelSelection {
                    provider: ProviderId::Unknown("future-provider".into()),
                    model: "other-model".into(),
                    effort: None,
                    agent: None,
                },
            ],
            vec![legacy.clone(), legacy.clone()],
        ] {
            let err = store
                .patch(
                    RuntimeSettingsPatch {
                        fallback_models: Some(invalid),
                        ..Default::default()
                    },
                    &cfg.enabled_providers,
                )
                .unwrap_err();
            assert!(matches!(err, CoreError::InvalidArgument(_)), "{err:?}");
            assert!(err.to_string().contains("unknown provider"), "{err}");
            assert_eq!(
                store.get().fallback_models,
                vec![legacy.clone(), claude_entry.clone()]
            );
        }
    }

    #[test]
    fn patch_rejects_disabled_provider_without_mutating_or_persisting() {
        let dir = TempDir::new("disabled-provider");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.enabled_providers = vec![ProviderId::Claude];
        let store = SettingsStore::load_or_init(&cfg);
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

        // Fallback provider must also be enabled.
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
    fn patch_rejects_invalid_bounds_and_empty_model_atomically() {
        let dir = TempDir::new("invalid-bounds");
        let cfg = test_config(dir.path().to_path_buf());
        let store = SettingsStore::load_or_init(&cfg);
        let before = store.get();

        let err = store
            .patch(
                RuntimeSettingsPatch {
                    verify_max_auto_fixes: Some(11),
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
                    default_model: Some(ModelSelection {
                        provider: ProviderId::Claude,
                        model: "   ".into(),
                        effort: None,
                        agent: None,
                    }),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidArgument(_)));
        assert_eq!(store.get(), before);
    }

    #[test]
    fn load_or_init_ignores_corrupt_or_invalid_persisted_file() {
        let dir = TempDir::new("corrupt");
        let cfg = test_config(dir.path().to_path_buf());

        fs::write(cfg.runtime_settings_path(), "{not valid json").unwrap();
        let store = SettingsStore::load_or_init(&cfg);
        assert_eq!(store.get(), cfg.runtime_settings());

        // Valid JSON but out-of-range field is also ignored.
        fs::write(
            cfg.runtime_settings_path(),
            r#"{"verify_max_auto_fixes": 99}"#,
        )
        .unwrap();
        let store = SettingsStore::load_or_init(&cfg);
        assert_eq!(store.get(), cfg.runtime_settings());
    }

    #[test]
    fn load_or_init_overlays_partial_persisted_json_on_config() {
        let dir = TempDir::new("partial");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.rate_limit_max_retries = 2;
        fs::write(
            cfg.runtime_settings_path(),
            r#"{"verify_max_auto_fixes": 4}"#,
        )
        .unwrap();

        let store = SettingsStore::load_or_init(&cfg);
        let current = store.get();
        assert_eq!(current.verify_max_auto_fixes, 4);
        assert_eq!(current.rate_limit_max_retries, 2);
    }

    #[test]
    fn load_or_init_preserves_legacy_full_persisted_json_meaning() {
        let dir = TempDir::new("legacy-full");
        let mut cfg = test_config(dir.path().to_path_buf());
        cfg.rate_limit_max_retries = 2;
        cfg.fallback_models = vec![ModelSelection {
            provider: ProviderId::Mock,
            model: "config-fallback".into(),
            effort: None,
            agent: None,
        }];
        let legacy_full = RuntimeSettings {
            rate_limit_max_retries: 2,
            fallback_models: Vec::new(),
            ..cfg.runtime_settings()
        };
        fs::write(
            cfg.runtime_settings_path(),
            serde_json::to_vec_pretty(&legacy_full).unwrap(),
        )
        .unwrap();

        let current = SettingsStore::load_or_init(&cfg).get();
        assert_eq!(current.rate_limit_max_retries, 2);
        assert!(current.fallback_models.is_empty());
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
        fs::write(&target, r#"{"unknown_legacy_setting": true}"#).unwrap();
        symlink(&target, cfg.runtime_settings_path()).unwrap();

        // Load ignores symlink.
        let store = SettingsStore::load_or_init(&cfg);
        assert_eq!(store.get(), cfg.runtime_settings());

        // Patch refuses to overwrite symlink.
        let err = store
            .patch(
                RuntimeSettingsPatch {
                    verify_max_auto_fixes: Some(3),
                    ..Default::default()
                },
                &cfg.enabled_providers,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::Storage(_)));
        assert_eq!(store.get().verify_max_auto_fixes, 2);
    }
}
