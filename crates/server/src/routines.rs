use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, RwLock},
};
use t3_core::{
    CoreError, CoreResult, Project, ServerConfig, Thread, ThreadStatus, create_private_dir,
};
use tracing::warn;
use uuid::Uuid;

const REFLECT_DUE_THREADS: usize = 3;
const VERIFY_STALE_DAYS: i64 = 14;
const MAX_SKILL_READ_BYTES: usize = 4096;

const FORMAL_KEYWORDS: &[&str] = &[
    "formal verification",
    "model checker",
    "tla+",
    "kani",
    "alloy",
    "lean 4",
    "coq",
    "isabelle",
    "z3",
    "cbmc",
    "stateright",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RoutineState {
    #[serde(default)]
    reflect_last_at: Option<DateTime<Utc>>,
    #[serde(default)]
    correct_last_at: Option<DateTime<Utc>>,
    #[serde(default)]
    correct_last_report: Option<String>,
    #[serde(default)]
    verify: BTreeMap<String, SkillMark>,
    #[serde(default)]
    formal: BTreeMap<String, SkillMark>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SkillMark {
    last_at: DateTime<Utc>,
    #[serde(default)]
    commit: Option<String>,
}

#[derive(Clone)]
pub(crate) struct RoutineStore {
    inner: Arc<RwLock<RoutineState>>,
    persist_path: PathBuf,
}

impl RoutineStore {
    pub(crate) fn load_or_init(cfg: &ServerConfig) -> Self {
        let persist_path = cfg.data_dir.join("routines.json");
        let state = read_persisted_state(&persist_path).unwrap_or_default();
        Self {
            inner: Arc::new(RwLock::new(state)),
            persist_path,
        }
    }

    fn snapshot(&self) -> RoutineState {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn update<F>(&self, mutate: F) -> CoreResult<RoutineState>
    where
        F: FnOnce(&mut RoutineState),
    {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = guard.clone();
        mutate(&mut next);
        write_persisted_state(&self.persist_path, &next)?;
        *guard = next.clone();
        Ok(next)
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RoutinesReport {
    pub generated_at: DateTime<Utc>,
    pub due_count: usize,
    pub items: Vec<RoutineItem>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RoutineItem {
    pub id: String,
    pub kind: String,
    pub command: String,
    pub label: String,
    pub status: String,
    pub due: bool,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct MarkRoutineRequest {
    pub kind: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub report: Option<String>,
}

#[derive(Debug, Clone)]
struct DiscoveredSkill {
    key: String,
    legacy_key: String,
    repo_name: String,
    repo_path: PathBuf,
    project_id: Option<Uuid>,
    skill_name: String,
    skill_rel: String,
}

fn repo_path_id(repo_path: &Path) -> String {
    let hex = blake3::hash(repo_path.to_string_lossy().as_bytes()).to_hex();
    hex[..8].to_owned()
}

pub(crate) async fn evaluate_routines(
    routine_store: RoutineStore,
    projects: Vec<Project>,
    threads: Vec<Thread>,
    home: Option<PathBuf>,
) -> RoutinesReport {
    let state = routine_store.snapshot();
    tokio::task::spawn_blocking(move || evaluate_sync(&state, &projects, &threads, home.as_deref()))
        .await
        .unwrap_or_else(|_| RoutinesReport {
            generated_at: Utc::now(),
            due_count: 0,
            items: Vec::new(),
        })
}

pub(crate) async fn mark_routine(
    routine_store: RoutineStore,
    req: MarkRoutineRequest,
    projects: Vec<Project>,
    threads: Vec<Thread>,
    home: Option<PathBuf>,
) -> CoreResult<RoutinesReport> {
    let kind = req.kind.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "reflect" | "correct" | "verify" | "formal") {
        return Err(CoreError::InvalidArgument(format!(
            "invalid routine kind '{}': expected reflect, correct, verify, or formal",
            req.kind
        )));
    }

    let now = Utc::now();
    let kind_for_worker = kind.clone();
    let home_clone = home.clone();
    let projects_clone = projects.clone();
    let (resolved_report, resolved_targets) = tokio::task::spawn_blocking(move || {
        let report_id = if kind_for_worker == "correct" {
            req.report
                .filter(|s| !s.trim().is_empty())
                .or_else(|| find_latest_weekly_report(home_clone.as_deref()).map(|(id, _)| id))
        } else {
            None
        };
        let mut marks: Vec<(String, Option<String>)> = Vec::new();
        if kind_for_worker == "verify" || kind_for_worker == "formal" {
            let (verify_skills, formal_skills) = discover_project_skills(&projects_clone);
            let skills = if kind_for_worker == "verify" {
                verify_skills
            } else {
                formal_skills
            };
            let target_filter = req
                .target
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            for skill in skills {
                let matched = match target_filter {
                    None => true,
                    Some(t) => skill.key == t || skill.legacy_key == t || skill.repo_name == t,
                };
                if matched {
                    let head = git_out(&skill.repo_path, &["rev-parse", "HEAD"]);
                    marks.push((skill.key, head));
                }
            }
        }
        (report_id, marks)
    })
    .await
    .map_err(|e| CoreError::Internal(format!("routine mark worker failed: {e}")))?;

    let state = routine_store.update(|st| match kind.as_str() {
        "reflect" => {
            st.reflect_last_at = Some(now);
        }
        "correct" => {
            st.correct_last_at = Some(now);
            if let Some(id) = resolved_report {
                st.correct_last_report = Some(id);
            }
        }
        "verify" => {
            for (key, commit) in resolved_targets {
                st.verify.insert(
                    key,
                    SkillMark {
                        last_at: now,
                        commit,
                    },
                );
            }
        }
        "formal" => {
            for (key, commit) in resolved_targets {
                st.formal.insert(
                    key,
                    SkillMark {
                        last_at: now,
                        commit,
                    },
                );
            }
        }
        _ => {}
    })?;

    Ok(tokio::task::spawn_blocking(move || {
        evaluate_sync(&state, &projects, &threads, home.as_deref())
    })
    .await
    .unwrap_or_else(|_| RoutinesReport {
        generated_at: now,
        due_count: 0,
        items: Vec::new(),
    }))
}

fn evaluate_sync(
    state: &RoutineState,
    projects: &[Project],
    threads: &[Thread],
    home: Option<&Path>,
) -> RoutinesReport {
    let now = Utc::now();
    let mut items = Vec::new();

    items.push(eval_correct(state, home));
    items.push(eval_reflect(state, threads, now));

    let (verify_skills, formal_skills) = discover_project_skills(projects);
    if verify_skills.is_empty() {
        items.push(RoutineItem {
            id: "verify:none".into(),
            kind: "verify".into(),
            command: "/maintain-verification-skill".into(),
            label: "ランタイム検証同期".into(),
            status: "none".into(),
            due: false,
            summary: "登録プロジェクトに verify-* スキルがありません".into(),
            target: None,
            project_id: None,
            repo_name: None,
            skill_name: None,
            report_id: None,
            report_path: None,
            last_at: None,
        });
    } else {
        for skill in verify_skills {
            items.push(eval_skill_drift("verify", &skill, &state.verify, now));
        }
    }

    if formal_skills.is_empty() {
        items.push(RoutineItem {
            id: "formal:none".into(),
            kind: "formal".into(),
            command: "/maintain-formal-verification-skill".into(),
            label: "形式検証同期".into(),
            status: "none".into(),
            due: false,
            summary: "登録プロジェクトに形式検証スキルがありません".into(),
            target: None,
            project_id: None,
            repo_name: None,
            skill_name: None,
            report_id: None,
            report_path: None,
            last_at: None,
        });
    } else {
        for skill in formal_skills {
            items.push(eval_skill_drift("formal", &skill, &state.formal, now));
        }
    }

    let due_count = items.iter().filter(|item| item.due).count();
    RoutinesReport {
        generated_at: now,
        due_count,
        items,
    }
}

fn eval_correct(state: &RoutineState, home: Option<&Path>) -> RoutineItem {
    let latest = find_latest_weekly_report(home);
    let Some((report_id, report_path)) = latest else {
        return RoutineItem {
            id: "correct".into(),
            kind: "correct".into(),
            command: "/correct".into(),
            label: "再発ミスの仕組み化".into(),
            status: "ok".into(),
            due: false,
            summary: "週次レビュー未生成（~/.claude/dream/reports/）".into(),
            target: None,
            project_id: None,
            repo_name: None,
            skill_name: None,
            report_id: None,
            report_path: None,
            last_at: state.correct_last_at,
        };
    };

    let due = state.correct_last_report.as_deref() != Some(report_id.as_str());
    let mut extras = Vec::new();
    if let Ok(text) = fs::read_to_string(&report_path) {
        let hook_cands = text.matches("hook 化候補").count();
        if hook_cands > 0 {
            extras.push(format!("hook化候補 {hook_cands}件"));
        }
        if let Some(corr) = extract_correction_summary(&text) {
            extras.push(corr);
        }
    }
    let extra_str = if extras.is_empty() {
        String::new()
    } else {
        format!("（{}）", extras.join(" / "))
    };
    let summary = if due {
        format!("未処理の週次レポート {report_id}.md あり{extra_str}")
    } else {
        format!("最新 {report_id}.md 処理済み")
    };

    RoutineItem {
        id: "correct".into(),
        kind: "correct".into(),
        command: "/correct".into(),
        label: "再発ミスの仕組み化".into(),
        status: if due { "due" } else { "ok" }.into(),
        due,
        summary,
        target: None,
        project_id: None,
        repo_name: None,
        skill_name: None,
        report_id: Some(report_id),
        report_path: Some(report_path.to_string_lossy().into_owned()),
        last_at: state.correct_last_at,
    }
}

fn eval_reflect(state: &RoutineState, threads: &[Thread], now: DateTime<Utc>) -> RoutineItem {
    let cutoff = state
        .reflect_last_at
        .unwrap_or_else(|| now - Duration::days(7));
    let pending_count = threads
        .iter()
        .filter(|t| {
            t.parent_thread_id.is_none()
                && !t.archived
                && !matches!(
                    t.status,
                    ThreadStatus::Running | ThreadStatus::WaitingForChildren
                )
                && t.updated_at > cutoff
        })
        .count();
    let due = pending_count >= REFLECT_DUE_THREADS;
    let summary = if due {
        format!("未振り返りのスレッドが {pending_count} 件蓄積（セッション区切りで /reflect）")
    } else {
        format!("未振り返り {pending_count} 件（閾値 {REFLECT_DUE_THREADS} 件）")
    };

    RoutineItem {
        id: "reflect".into(),
        kind: "reflect".into(),
        command: "/reflect".into(),
        label: "既存 Skill 振り返り".into(),
        status: if due { "due" } else { "ok" }.into(),
        due,
        summary,
        target: None,
        project_id: None,
        repo_name: None,
        skill_name: None,
        report_id: None,
        report_path: None,
        last_at: state.reflect_last_at,
    }
}

fn eval_skill_drift(
    kind: &str,
    skill: &DiscoveredSkill,
    marks: &BTreeMap<String, SkillMark>,
    now: DateTime<Utc>,
) -> RoutineItem {
    let head = git_out(&skill.repo_path, &["rev-parse", "HEAD"]);
    let head_short =
        git_out(&skill.repo_path, &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "?".into());
    let saved = marks
        .get(&skill.key)
        .or_else(|| marks.get(&skill.legacy_key));

    let mut base = saved.and_then(|m| m.commit.clone()).filter(|c| {
        git_out(
            &skill.repo_path,
            &["cat-file", "-e", &format!("{c}^{{commit}}")],
        )
        .is_some()
    });
    let base_source = if base.is_some() {
        "最終同期"
    } else {
        base = git_out(
            &skill.repo_path,
            &["log", "-n", "1", "--format=%H", "--", &skill.skill_rel],
        );
        "スキル最終コミット"
    };

    let commits_ahead = match (head.as_deref(), base.as_deref()) {
        (Some(h), Some(b)) if h != b => {
            let range = format!("{b}..HEAD");
            let exclude = format!(":(exclude){}", skill.skill_rel);
            git_out(
                &skill.repo_path,
                &["rev-list", "--count", &range, "--", ".", &exclude],
            )
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0)
        }
        _ => 0,
    };

    let days_since = saved.map(|m| (now - m.last_at).num_days());
    let mut reasons = Vec::new();
    if commits_ahead > 0 {
        reasons.push(format!(
            "{base_source}からコード変更 {commits_ahead} commits"
        ));
    }
    if let Some(days) = days_since
        && days >= VERIFY_STALE_DAYS
    {
        reasons.push(format!("最終確認から {days} 日経過"));
    }

    let due = !reasons.is_empty();
    let summary = if due {
        format!(
            "{} ({}): {}",
            skill.repo_name,
            skill.skill_name,
            reasons.join("・")
        )
    } else {
        format!(
            "{} ({}): 差分なし (HEAD {head_short})",
            skill.repo_name, skill.skill_name
        )
    };
    let (command, label) = if kind == "verify" {
        ("/maintain-verification-skill", "ランタイム検証同期")
    } else {
        ("/maintain-formal-verification-skill", "形式検証同期")
    };

    RoutineItem {
        id: format!("{kind}:{}", skill.key),
        kind: kind.into(),
        command: command.into(),
        label: label.into(),
        status: if due { "due" } else { "ok" }.into(),
        due,
        summary,
        target: Some(skill.key.clone()),
        project_id: skill.project_id,
        repo_name: Some(skill.repo_name.clone()),
        skill_name: Some(skill.skill_name.clone()),
        report_id: None,
        report_path: None,
        last_at: saved.map(|m| m.last_at),
    }
}

fn discover_project_skills(projects: &[Project]) -> (Vec<DiscoveredSkill>, Vec<DiscoveredSkill>) {
    let mut exact_project_ids: HashMap<PathBuf, Uuid> = HashMap::new();
    for p in projects {
        let canon =
            fs::canonicalize(&p.workspace_root).unwrap_or_else(|_| p.workspace_root.clone());
        exact_project_ids.insert(canon, p.id);
    }

    let mut candidate_repos: Vec<(PathBuf, Option<Uuid>)> = Vec::new();
    let mut seen_repos: HashSet<PathBuf> = HashSet::new();

    for p in projects {
        let root = fs::canonicalize(&p.workspace_root).unwrap_or_else(|_| p.workspace_root.clone());
        if root.join(".git").is_dir() && seen_repos.insert(root.clone()) {
            candidate_repos.push((root.clone(), Some(p.id)));
        }
        // 親ワークスペースが登録されている場合、直下のメイン git リポジトリも走査（worktree は .git がファイルなので除外）
        if let Ok(entries) = fs::read_dir(&root) {
            let mut subdirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|path| path.is_dir() && path.join(".git").is_dir())
                .collect();
            subdirs.sort();
            for sub in subdirs {
                let canon = fs::canonicalize(&sub).unwrap_or(sub);
                if seen_repos.insert(canon.clone()) {
                    let pid = exact_project_ids.get(&canon).copied().or(Some(p.id));
                    candidate_repos.push((canon, pid));
                }
            }
        }
    }

    let mut verify = Vec::new();
    let mut formal = Vec::new();
    for (repo_path, project_id) in candidate_repos {
        let repo_name = repo_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_owned();
        for root_name in [".agents", ".claude", ".codex"] {
            let skills_root = repo_path.join(root_name).join("skills");
            let Ok(entries) = fs::read_dir(&skills_root) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            dirs.sort();
            for skill_dir in dirs {
                let skill_md = skill_dir.join("SKILL.md");
                if !skill_md.is_file() {
                    continue;
                }
                let Some(skill_name) = skill_dir.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let lower_name = skill_name.to_ascii_lowercase();
                let body_lower = read_prefix_lower(&skill_md, MAX_SKILL_READ_BYTES);
                let is_formal = lower_name.contains("formal")
                    || (lower_name.contains("verify")
                        && FORMAL_KEYWORDS.iter().any(|kw| body_lower.contains(kw)));
                let is_verify = !is_formal && lower_name.starts_with("verify-");
                if !is_formal && !is_verify {
                    continue;
                }
                let skill_rel = skill_dir
                    .strip_prefix(&repo_path)
                    .unwrap_or(&skill_dir)
                    .to_string_lossy()
                    .into_owned();
                let repo_id = repo_path_id(&repo_path);
                let entry = DiscoveredSkill {
                    key: format!("{repo_name}@{repo_id}/{root_name}/{skill_name}"),
                    legacy_key: format!("{repo_name}/{skill_name}"),
                    repo_name: repo_name.clone(),
                    repo_path: repo_path.clone(),
                    project_id,
                    skill_name: skill_name.to_owned(),
                    skill_rel,
                };
                if is_formal {
                    formal.push(entry);
                } else {
                    verify.push(entry);
                }
            }
        }
    }
    (verify, formal)
}

fn find_latest_weekly_report(home: Option<&Path>) -> Option<(String, PathBuf)> {
    let dir = home?.join(".claude/dream/reports");
    let entries = fs::read_dir(dir).ok()?;
    let mut reports: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?;
            let id = parse_weekly_report_id(name)?;
            Some((id.to_owned(), path))
        })
        .collect();
    reports.sort_by(|a, b| a.0.cmp(&b.0));
    reports.pop()
}

fn parse_weekly_report_id(filename: &str) -> Option<&str> {
    let stem = filename.strip_suffix(".md")?;
    let bytes = stem.as_bytes();
    // YYYY-Www (8 bytes)
    if bytes.len() == 8
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5] == b'W'
        && bytes[6..8].iter().all(u8::is_ascii_digit)
    {
        Some(stem)
    } else {
        None
    }
}

fn extract_correction_summary(text: &str) -> Option<String> {
    for line in text.lines() {
        if line.starts_with("該当 ") && line.contains("発話 ") {
            let head = line.split('。').next()?.trim();
            if !head.is_empty() {
                return Some(head.to_owned());
            }
        }
    }
    None
}

fn read_prefix_lower(path: &Path, max_bytes: usize) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let slice = &bytes[..bytes.len().min(max_bytes)];
    String::from_utf8_lossy(slice).to_ascii_lowercase()
}

fn git_out(repo: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn read_persisted_state(path: &Path) -> Option<RoutineState> {
    let raw = fs::read_to_string(path).ok()?;
    match serde_json::from_str::<RoutineState>(&raw) {
        Ok(state) => Some(state),
        Err(err) => {
            warn!(path = %path.display(), error = %err, "ignoring invalid persisted routines.json");
            None
        }
    }
}

fn write_persisted_state(path: &Path, state: &RoutineState) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent).map_err(|e| CoreError::Storage(e.to_string()))?;
    }
    let body = serde_json::to_vec_pretty(state)
        .map_err(|e| CoreError::Internal(format!("serialize routines state: {e}")))?;
    let tmp = path.with_extension(format!("json.tmp.{}", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| CoreError::Storage(e.to_string()))?;
    file.write_all(&body)
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.sync_all())
        .map_err(|e| CoreError::Storage(e.to_string()))?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        CoreError::Storage(e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        assert!(
            Command::new("git")
                .args(["init"])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.email", "test@example.com"])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.name", "Tester"])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
    }

    fn git_commit_all(dir: &Path, msg: &str) {
        assert!(
            Command::new("git")
                .args(["add", "."])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", msg])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn detects_verify_drift_and_weekly_report_then_clears_on_mark() {
        let base = std::env::temp_dir().join(format!("t3-routines-{}", Uuid::new_v4()));
        let home = base.join("home");
        let reports = home.join(".claude/dream/reports");
        fs::create_dir_all(&reports).unwrap();
        fs::write(
            reports.join("2026-W48.md"),
            "# Weekly\n- hook 化候補\n該当 2 件 / 発話 10 件 = 20.0%。\n",
        )
        .unwrap();

        let repo = base.join("sample-app");
        init_git_repo(&repo);
        fs::create_dir_all(repo.join(".agents/skills/verify-sample")).unwrap();
        fs::write(
            repo.join(".agents/skills/verify-sample/SKILL.md"),
            "---\nname: verify-sample\ndescription: sample\n---\n# verify\n",
        )
        .unwrap();
        fs::write(repo.join("app.txt"), "v1\n").unwrap();
        git_commit_all(&repo, "init with skill");

        // Code commit after skill commit => should be due
        fs::write(repo.join("app.txt"), "v2\n").unwrap();
        git_commit_all(&repo, "update app");

        let project = Project {
            id: Uuid::new_v4(),
            title: "sample-app".into(),
            workspace_root: repo.clone(),
            default_model: None,
            instructions: None,
            verify_command: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let mut state = RoutineState::default();
        let report = evaluate_sync(&state, std::slice::from_ref(&project), &[], Some(&home));
        assert_eq!(report.due_count, 2);
        assert!(report.items.iter().any(|i| i.kind == "correct" && i.due));
        assert!(
            report
                .items
                .iter()
                .any(|i| i.kind == "verify" && i.due && i.summary.contains("1 commits"))
        );

        // Simulate marking both as done
        let head = git_out(&repo, &["rev-parse", "HEAD"]);
        state.correct_last_report = Some("2026-W48".into());
        state.correct_last_at = Some(Utc::now());
        state.verify.insert(
            "sample-app/verify-sample".into(),
            SkillMark {
                last_at: Utc::now(),
                commit: head,
            },
        );
        let after = evaluate_sync(&state, &[project], &[], Some(&home));
        assert_eq!(after.due_count, 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn persists_state_across_reload() {
        let dir = std::env::temp_dir().join(format!("t3-routines-persist-{}", Uuid::new_v4()));
        let path = dir.join("routines.json");
        let store = RoutineStore {
            inner: Arc::new(RwLock::new(RoutineState::default())),
            persist_path: path.clone(),
        };
        store
            .update(|st| {
                st.correct_last_report = Some("2026-W48".into());
                st.reflect_last_at = Some(Utc::now());
            })
            .unwrap();
        let reloaded = read_persisted_state(&path).unwrap();
        assert_eq!(reloaded.correct_last_report.as_deref(), Some("2026-W48"));
        assert!(reloaded.reflect_last_at.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn http_routines_get_and_mark_persist_across_restart() {
        use axum::body::Body;
        use http::{Method, Request, StatusCode};
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!("t3-routines-http-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = ServerConfig {
            data_dir: dir.clone(),
            ..ServerConfig::default()
        };
        let state = crate::ServerState::new(cfg.clone(), "http://127.0.0.1:0".into()).unwrap();
        let app = crate::router(state);

        // 1. GET /api/routines returns 200 with 4 routine items
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/routines")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(json["items"].as_array().unwrap().len() >= 4);

        // 2. POST /api/routines/mark with invalid kind returns 400
        let bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/routines/mark")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"kind":"unknown"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

        // 3. POST /api/routines/mark with reflect returns 200 and records last_at
        let ok = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/routines/mark")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"kind":"reflect"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        let ok_body = axum::body::to_bytes(ok.into_body(), usize::MAX)
            .await
            .unwrap();
        let ok_json: serde_json::Value = serde_json::from_slice(&ok_body).unwrap();
        let reflect = ok_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "reflect")
            .unwrap();
        assert!(reflect["last_at"].is_string());

        // 4. Reload RoutineStore from same data_dir and verify persistence
        let reloaded = RoutineStore::load_or_init(&cfg);
        assert!(reloaded.snapshot().reflect_last_at.is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn same_named_repos_and_skill_roots_do_not_collide_on_mark() {
        let base = std::env::temp_dir().join(format!("t3-routines-collide-{}", Uuid::new_v4()));
        let repo_a = base.join("org-a").join("app");
        let repo_b = base.join("org-b").join("app");

        for repo in [&repo_a, &repo_b] {
            init_git_repo(repo);
            fs::create_dir_all(repo.join(".agents/skills/verify-app")).unwrap();
            fs::write(
                repo.join(".agents/skills/verify-app/SKILL.md"),
                "---\nname: verify-app\n---\n# verify\n",
            )
            .unwrap();
        }
        fs::create_dir_all(repo_a.join(".claude/skills/verify-app")).unwrap();
        fs::write(
            repo_a.join(".claude/skills/verify-app/SKILL.md"),
            "---\nname: verify-app\n---\n# verify claude\n",
        )
        .unwrap();

        for repo in [&repo_a, &repo_b] {
            fs::write(repo.join("src.txt"), "v1\n").unwrap();
            git_commit_all(repo, "init with skill");
            fs::write(repo.join("src.txt"), "v2\n").unwrap();
            git_commit_all(repo, "update code");
        }

        let projects = vec![
            Project {
                id: Uuid::new_v4(),
                title: "app-a".into(),
                workspace_root: repo_a.clone(),
                default_model: None,
                instructions: None,
                verify_command: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
            Project {
                id: Uuid::new_v4(),
                title: "app-b".into(),
                workspace_root: repo_b.clone(),
                default_model: None,
                instructions: None,
                verify_command: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            },
        ];

        let cfg = ServerConfig {
            data_dir: base.join("data"),
            ..ServerConfig::default()
        };
        let store = RoutineStore::load_or_init(&cfg);
        let initial = evaluate_routines(store.clone(), projects.clone(), vec![], None).await;
        let verify_items: Vec<_> = initial
            .items
            .iter()
            .filter(|item| item.kind == "verify")
            .collect();
        assert_eq!(verify_items.len(), 3);
        let targets: HashSet<_> = verify_items
            .iter()
            .filter_map(|item| item.target.clone())
            .collect();
        assert_eq!(targets.len(), 3);
        assert!(verify_items.iter().all(|item| item.due));

        let after = mark_routine(
            store,
            MarkRoutineRequest {
                kind: "verify".into(),
                target: None,
                report: None,
            },
            projects,
            vec![],
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            after
                .items
                .iter()
                .filter(|item| item.kind == "verify" && item.due)
                .count(),
            0
        );

        let _ = fs::remove_dir_all(&base);
    }
}
