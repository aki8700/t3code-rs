use regex::Regex;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::sync::LazyLock;

static TOKEN_PATTERN: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(concat!(
        "sk-[A-Za-z0-9_-]{20,}|ghp_[A-Za-z0-9]{20,}|",
        "github_pat_[A-Za-z0-9_]{20,}|AIza[0-9A-Za-z_-]{30,}|Bearer [A-Za-z0-9._-]{24,}"
    ))
});

static PLACEHOLDER_PATTERN: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"§§secret\(([A-Za-z_][A-Za-z0-9_]*)\)"));

#[derive(Default)]
pub struct SecretMasker {
    entries: Vec<(String, String)>,
}

impl SecretMasker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an environment variable name and a value of at least six characters.
    pub fn register(&mut self, name: impl Into<String>, value: impl Into<String>) -> bool {
        let name = name.into();
        let value = value.into();
        if !valid_name(&name) || value.chars().take(6).count() < 6 {
            return false;
        }
        self.entries.retain(|(existing, _)| existing != &name);
        self.entries.push((name, value));
        self.entries
            .sort_by_key(|(_, value)| std::cmp::Reverse(value.len()));
        true
    }

    /// Loads an explicitly selected KEY=VALUE file. Quotes around values are optional.
    pub fn from_env_file(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let before = fs::symlink_metadata(path)?;
        if !before.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "expected a regular env file",
            ));
        }
        let canonical = path.canonicalize()?;
        for name in [path.file_name(), canonical.file_name()]
            .into_iter()
            .flatten()
        {
            if name == ".claude.json" || name == "auth.json" {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "credential stores are excluded",
                ));
            }
        }
        #[cfg(unix)]
        validate_private_file(&before)?;
        let mut file = File::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let opened = file.metadata()?;
            validate_private_file(&opened)?;
            if opened.dev() != before.dev() || opened.ino() != before.ino() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "expected a private env file",
                ));
            }
        }
        let mut contents = String::new();
        file.read_to_string(&mut contents)?;
        let mut masker = Self::new();
        for line in contents.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((name, value)) = line.split_once('=') else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected KEY=VALUE",
                ));
            };
            let name = name.trim();
            if !valid_name(name) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid variable name",
                ));
            }
            let value = value.trim();
            let unquoted = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(value);
            masker.register(name, unquoted);
        }
        Ok(masker)
    }

    pub fn mask(&self, input: &str) -> String {
        let Ok(pattern) = &*TOKEN_PATTERN else {
            return "[REDACTED]".to_owned();
        };
        let mut masks = BTreeMap::new();
        for (name, value) in &self.entries {
            let mut offset = 0;
            while let Some(relative) = input[offset..].find(value) {
                let start = offset + relative;
                let end = start + value.len();
                if let Some((_, &(previous_end, _))) = masks.range(..end).next_back()
                    && previous_end > start
                {
                    offset = previous_end;
                } else {
                    masks.insert(start, (end, Some(name.as_str())));
                    offset = end;
                }
            }
        }

        for token in pattern.find_iter(input) {
            let mut overlaps = masks
                .range(..token.end())
                .rev()
                .take_while(|(_, (end, _))| *end > token.start());
            let first = overlaps.next();
            if first.is_some_and(|(&start, &(end, _))| start <= token.start() && end >= token.end())
            {
                continue;
            }
            let end = first.map_or(token.end(), |(_, (end, _))| (*end).max(token.end()));
            let start = overlaps
                .last()
                .or(first)
                .map_or(token.start(), |(start, _)| (*start).min(token.start()));
            while let Some((&overlap, _)) = masks.range(start..end).next() {
                masks.remove(&overlap);
            }
            masks.insert(start, (end, None));
        }

        let mut output = String::with_capacity(input.len());
        let mut offset = 0;
        for (start, (end, name)) in masks {
            output.push_str(&input[offset..start]);
            if let Some(name) = name {
                output.push_str("§§secret(");
                output.push_str(name);
                output.push(')');
            } else {
                output.push_str("[REDACTED]");
            }
            offset = end;
        }
        output.push_str(&input[offset..]);
        output
    }

    /// Restores registered values at the execution boundary.
    pub fn unmask(&self, input: &str) -> String {
        let Ok(pattern) = &*PLACEHOLDER_PATTERN else {
            return input.to_owned();
        };
        pattern
            .replace_all(input, |matched: &regex::Captures<'_>| {
                self.entries
                    .iter()
                    .find(|(name, _)| name == &matched[1])
                    .map_or_else(|| matched[0].to_owned(), |(_, value)| value.clone())
            })
            .into_owned()
    }
}

#[cfg(unix)]
fn validate_private_file(metadata: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if metadata.mode() & 0o7177 != 0 || metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected a private env file",
        ));
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnTaint {
    pub tainted: bool,
    pub sources: Vec<String>,
}

impl TurnTaint {
    pub fn mark_tainted(&mut self, source: impl Into<String>) {
        self.tainted = true;
        let source = source.into();
        if !self.sources.contains(&source) {
            self.sources.push(source);
        }
    }

    pub fn is_tainted(&self) -> bool {
        self.tainted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_longest_value_and_round_trips_without_remasking_replacements() {
        let mut masker = SecretMasker::new();
        assert!(masker.register("SHORT", "secret"));
        assert!(masker.register("LONG", "secret longer"));
        assert!(!masker.register("TINY", "abcde"));
        let input = "secret longer, secret, abcde";
        let masked = masker.mask(input);
        assert_eq!(masked, "§§secret(LONG), §§secret(SHORT), abcde");
        assert_eq!(masker.unmask(&masked), input);
        assert_eq!(masker.unmask("§§secret(UNKNOWN)"), "§§secret(UNKNOWN)");
    }

    #[test]
    fn masks_the_longer_value_when_it_starts_inside_a_shorter_value() {
        let mut masker = SecretMasker::new();
        masker.register("SHORT", "abcdef");
        masker.register("LONG", "bcdefghi");
        assert_eq!(masker.mask("abcdefghi"), "a§§secret(LONG)");
    }

    #[test]
    fn redacts_common_token_formats_and_partial_overlaps() {
        let mut masker = SecretMasker::new();
        let tokens = [
            format!("sk-{}", "x".repeat(20)),
            format!("ghp_{}", "x".repeat(20)),
            format!("github_pat_{}", "x".repeat(20)),
            format!("AIza{}", "x".repeat(30)),
            format!("Bearer {}", "x".repeat(24)),
        ];
        for token in &tokens {
            assert_eq!(
                masker.mask(&format!("before {token} after")),
                "before [REDACTED] after"
            );
        }
        assert!(masker.register("PARTIAL", "prefixsk-"));
        assert_eq!(masker.mask(&format!("prefix{}", tokens[0])), "[REDACTED]");
        assert!(masker.register("FULL", &tokens[0]));
        assert_eq!(masker.mask(&tokens[0]), "§§secret(FULL)");
    }

    #[test]
    fn marks_a_turn_and_tracks_distinct_sources() {
        let mut taint = TurnTaint::default();
        assert!(!taint.is_tainted());
        taint.mark_tainted("user");
        taint.mark_tainted("tool");
        taint.mark_tainted("user");
        assert!(taint.is_tainted());
        assert_eq!(taint.sources, ["user", "tool"]);
    }

    #[cfg(unix)]
    #[test]
    fn accepts_private_env_files_and_rejects_wider_modes_and_symlinks() -> io::Result<()> {
        use std::fs::{OpenOptions, Permissions};
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};

        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!("secret-masker-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        let dir = TempDir(path);
        let env = dir.0.join("explicit.env");
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&env)?
            .write_all(b"# test data\nexport TEST_KEY='example value'\n")?;
        let masker = SecretMasker::from_env_file(&env)?;
        assert_eq!(masker.mask("example value"), "§§secret(TEST_KEY)");

        let link = dir.0.join("linked.env");
        symlink(&env, &link)?;
        assert!(
            matches!(SecretMasker::from_env_file(link), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );

        fs::set_permissions(&env, Permissions::from_mode(0o640))?;
        assert!(
            matches!(SecretMasker::from_env_file(env), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
        );
        Ok(())
    }
}
