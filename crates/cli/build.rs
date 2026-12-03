use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    let revision = env::current_dir()
        .ok()
        .and_then(|dir| revision(&dir.join("../..")));
    println!(
        "cargo:rustc-env=T3_BUILD_REVISION={}",
        revision.as_deref().unwrap_or("unknown")
    );
}

fn revision(root: &Path) -> Option<String> {
    // A source export may be unpacked inside an unrelated Git repository.
    if !git(root, &["rev-parse", "--show-prefix"])?
        .trim()
        .is_empty()
    {
        return None;
    }

    let head = git(root, &["rev-parse", "--verify", "HEAD"])?;
    // In a linked worktree HEAD and index are private, while branch refs are shared.
    for name in ["HEAD", "index", "packed-refs"] {
        if let Some(path) = git_path(root, name)
            && (name != "packed-refs" || path.exists())
        {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    if let Some(reference) = git(root, &["symbolic-ref", "-q", "HEAD"])
        && let Some(path) = git_path(root, reference.trim())
    {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for file in git(root, &["ls-files", "-z"])?.split_terminator('\0') {
        println!("cargo:rerun-if-changed={}", root.join(file).display());
    }

    let dirty = git(root, &["status", "--porcelain", "--untracked-files=no"])?;
    let suffix = if dirty.is_empty() { "" } else { "-dirty" };
    Some(format!("{}{suffix}", head.trim()))
}

fn git_path(root: &Path, name: &str) -> Option<PathBuf> {
    let path = git(root, &["rev-parse", "--git-path", name])?;
    Some(root.join(path.trim_end()))
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}
