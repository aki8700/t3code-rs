use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct WorkspaceGuard {
    root: PathBuf,
    original_root: PathBuf,
}

impl WorkspaceGuard {
    pub fn new(root: impl AsRef<Path>) -> Result<Self, String> {
        let original_root = std::path::absolute(root).map_err(|error| error.to_string())?;
        let root = original_root
            .canonicalize()
            .map_err(|error| error.to_string())?;
        if !root.is_dir() {
            return Err("workspace root must be a directory".into());
        }
        Ok(Self {
            root,
            original_root,
        })
    }

    pub fn resolve_confined(&self, path: impl AsRef<Path>) -> Result<PathBuf, String> {
        let path = path.as_ref();
        let outside = || format!("path escapes workspace: {}", path.display());
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.root)
                .or_else(|_| path.strip_prefix(&self.original_root))
                .map_err(|_| outside())?
        } else {
            path
        };
        let mut resolved = self.root.clone();
        let mut missing = false;
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir if !missing && resolved != self.root => {
                    resolved.pop();
                }
                Component::Normal(name) => {
                    resolved.push(name);
                    if missing {
                        continue;
                    }
                    match fs::symlink_metadata(&resolved) {
                        Ok(_) => {
                            resolved =
                                resolved.canonicalize().map_err(|error| error.to_string())?;
                            if !resolved.starts_with(&self.root) {
                                return Err(outside());
                            }
                        }
                        Err(error) if error.kind() == ErrorKind::NotFound => missing = true,
                        Err(error) => return Err(error.to_string()),
                    }
                }
                _ => return Err(outside()),
            }
        }
        Ok(resolved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confines_existing_and_new_paths_to_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        fs::write(root.path().join("nested/file"), "local").unwrap();
        let guard = WorkspaceGuard::new(root.path()).unwrap();
        let canonical = root.path().canonicalize().unwrap();
        assert_eq!(
            guard.resolve_confined("nested/file").unwrap(),
            canonical.join("nested/file")
        );
        assert_eq!(
            guard
                .resolve_confined(root.path().join("nested/new/file"))
                .unwrap(),
            canonical.join("nested/new/file")
        );
        assert!(guard.resolve_confined("../outside").is_err());
        assert!(guard.resolve_confined("nested/new/../file").is_err());
        assert!(guard.resolve_confined(outside.path().join("new")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_outside_even_with_missing_descendants() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("existing"), "external").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("missing"), root.path().join("dangling"))
            .unwrap();
        let guard = WorkspaceGuard::new(root.path()).unwrap();
        for path in ["escape", "escape/new/file", "escape/existing", "dangling"] {
            assert!(guard.resolve_confined(path).is_err(), "{path}");
        }
    }
}
