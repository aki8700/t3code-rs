//! File-based brief and result exchange with Gemini for Mac.

use super::*;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

const DIR_PREFIX: &str = ".t3-gemini-exchange-";
const BRIEF_FILE: &str = "brief.md";
const RESULT_FILE: &str = "result.md";
const RESULT_TMP_FILE: &str = "result.md.tmp";
const MAX_RESULT_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(super) struct Exchange {
    dir: PathBuf,
    brief_path: PathBuf,
    result_path: PathBuf,
    temp_result_path: PathBuf,
    done_marker: String,
}

impl Exchange {
    pub(super) fn create(folder: &Path, brief: &str) -> CoreResult<Self> {
        let folder_meta = fs::symlink_metadata(folder)
            .map_err(|error| failure(&format!("作業フォルダを確認できません: {error}")))?;
        if folder_meta.file_type().is_symlink() {
            return Err(failure("作業フォルダがシンボリックリンクです"));
        }
        if !folder_meta.is_dir() {
            return Err(failure("作業フォルダがディレクトリではありません"));
        }

        let base = fs::canonicalize(folder).map_err(|error| {
            failure(&format!("作業フォルダの絶対パスを解決できません: {error}"))
        })?;
        let dir = base.join(format!("{DIR_PREFIX}{}", Uuid::new_v4().simple()));

        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder
            .create(&dir)
            .map_err(|error| failure(&format!("交換ディレクトリを作成できません: {error}")))?;
        #[cfg(unix)]
        if let Err(error) = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)) {
            remove_if_exists(&dir, true);
            return Err(failure(&format!(
                "交換ディレクトリの権限を設定できません: {error}"
            )));
        }

        // Keep a concurrent git add from capturing the brief or its answer.
        if let Err(error) = write_new_private_file(&dir.join(".gitignore"), b"*\n") {
            remove_if_exists(&dir, true);
            return Err(failure(&error.to_string()));
        }
        let brief_path = dir.join(BRIEF_FILE);
        if let Err(error) = write_new_private_file(&brief_path, brief.as_bytes()) {
            remove_if_exists(&brief_path, false);
            remove_if_exists(&dir.join(".gitignore"), false);
            remove_if_exists(&dir, true);
            return Err(failure(&format!("依頼ファイルを書き込めません: {error}")));
        }

        Ok(Self {
            result_path: dir.join(RESULT_FILE),
            temp_result_path: dir.join(RESULT_TMP_FILE),
            done_marker: format!("<!-- T3_GEMINI_DONE:{} -->", Uuid::new_v4().simple()),
            dir,
            brief_path,
        })
    }

    pub(super) fn prompt(&self) -> String {
        format!(
            "次の手順で実行してください。\n\
             1. 依頼ファイル `{brief}`（絶対パス）を全文読み込み、記載された指示を実行する。\n\
             2. 最後に結果の全文をUTF-8で一時ファイル `{tmp}` へ書き出し、末尾に改行と一意な完了印 `{marker}` を付ける。\n\
             3. 一時ファイル `{tmp}` を `{result}` へ atomic rename（`mv`）する。\n\
             4. 同じ回答をこのチャットにも出力する。",
            brief = self.brief_path.display(),
            tmp = self.temp_result_path.display(),
            result = self.result_path.display(),
            marker = self.done_marker,
        )
    }

    pub(super) fn answer(&self) -> CoreResult<Option<String>> {
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(failure("交換ディレクトリがシンボリックリンクです"));
                }
                if !meta.is_dir() {
                    return Err(failure("交換ディレクトリがディレクトリではありません"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(failure(&format!(
                    "交換ディレクトリを確認できません: {error}"
                )));
            }
        }

        let meta = match fs::symlink_metadata(&self.result_path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(failure(&format!("結果ファイルを確認できません: {error}")));
            }
        };
        if meta.file_type().is_symlink() {
            return Err(failure("結果ファイルがシンボリックリンクです"));
        }
        if !meta.is_file() {
            return Err(failure("結果ファイルが通常ファイルではありません"));
        }
        if meta.len() > MAX_RESULT_BYTES {
            return Err(failure(&format!(
                "結果ファイルがサイズ上限（{MAX_RESULT_BYTES} バイト）を超えています"
            )));
        }

        let file = match open_result_nofollow(&self.result_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            #[cfg(unix)]
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                return Err(failure("結果ファイルがシンボリックリンクです"));
            }
            Err(error) => {
                return Err(failure(&format!("結果ファイルを開けません: {error}")));
            }
        };

        let file_meta = file
            .metadata()
            .map_err(|error| failure(&format!("結果ファイルの属性を取得できません: {error}")))?;
        if !file_meta.is_file() {
            return Err(failure("結果ファイルが通常ファイルではありません"));
        }
        if file_meta.len() > MAX_RESULT_BYTES {
            return Err(failure(&format!(
                "結果ファイルがサイズ上限（{MAX_RESULT_BYTES} バイト）を超えています"
            )));
        }

        let mut bytes = Vec::new();
        file.take(MAX_RESULT_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| failure(&format!("結果ファイルを読み込めません: {error}")))?;
        if bytes.len() as u64 > MAX_RESULT_BYTES {
            return Err(failure(&format!(
                "結果ファイルがサイズ上限（{MAX_RESULT_BYTES} バイト）を超えています"
            )));
        }

        let content = String::from_utf8(bytes).map_err(|error| {
            failure(&format!("結果ファイルが有効なUTF-8ではありません: {error}"))
        })?;
        let Some(body) = content.trim_end().strip_suffix(&self.done_marker) else {
            return Ok(None);
        };

        if !body.ends_with('\n') || body.trim().is_empty() {
            return Ok(None);
        }
        let answer = body.trim_end().to_owned();
        self.cleanup();
        Ok(Some(answer))
    }

    fn cleanup(&self) {
        remove_if_exists(&self.brief_path, false);
        remove_if_exists(&self.result_path, false);
        remove_if_exists(&self.temp_result_path, false);
        remove_if_exists(&self.dir.join(".gitignore"), false);
        remove_if_exists(&self.dir, true);
    }
}

fn write_new_private_file(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let mut file = options.open(path)?;
    file.write_all(content)?;
    file.flush()
}

fn open_result_nofollow(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    options.open(path)
}

fn remove_if_exists(path: &Path, is_dir: bool) {
    let result = if is_dir {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "交換ファイルの削除に失敗しました");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_writes_brief_reads_marked_result_and_cleans_up() {
        let root = tempfile::tempdir().unwrap();
        let exchange = Exchange::create(root.path(), "依頼本文").unwrap();

        assert!(
            exchange
                .dir
                .starts_with(root.path().canonicalize().unwrap())
        );
        assert!(
            exchange
                .dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('.'))
        );
        #[cfg(unix)]
        {
            let mode = fs::symlink_metadata(&exchange.dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        assert_eq!(
            fs::read_to_string(&exchange.brief_path).unwrap(),
            "依頼本文"
        );

        let prompt = exchange.prompt();
        assert!(prompt.contains(&exchange.brief_path.display().to_string()));
        assert!(prompt.contains(&exchange.temp_result_path.display().to_string()));
        assert!(prompt.contains(&exchange.result_path.display().to_string()));
        assert!(prompt.contains(&exchange.done_marker));
        assert!(prompt.contains("atomic rename"));
        assert!(prompt.contains("チャット"));

        assert_eq!(exchange.answer().unwrap(), None);
        assert!(exchange.dir.exists());

        let payload = format!("結果の全文\n{}\n", exchange.done_marker);
        fs::write(&exchange.temp_result_path, payload).unwrap();
        fs::rename(&exchange.temp_result_path, &exchange.result_path).unwrap();

        assert_eq!(exchange.answer().unwrap().as_deref(), Some("結果の全文"));
        assert!(!exchange.dir.exists());
    }

    #[test]
    fn incomplete_result_without_marker_returns_none_without_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let exchange = Exchange::create(root.path(), "依頼本文").unwrap();

        fs::write(&exchange.result_path, "途中の出力").unwrap();

        assert_eq!(exchange.answer().unwrap(), None);
        assert!(exchange.brief_path.exists());
        assert!(exchange.result_path.exists());
    }

    #[test]
    fn rejects_result_exceeding_size_limit_without_cleanup() {
        let root = tempfile::tempdir().unwrap();
        let exchange = Exchange::create(root.path(), "依頼本文").unwrap();

        let oversized = vec![b'a'; (MAX_RESULT_BYTES as usize) + 1];
        fs::write(&exchange.result_path, oversized).unwrap();

        assert!(exchange.answer().is_err());
        assert!(exchange.brief_path.exists());
        assert!(exchange.result_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_folder_and_symlink_result() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let real_dir = root.path().join("real");
        let link_dir = root.path().join("link");
        fs::create_dir(&real_dir).unwrap();
        symlink(&real_dir, &link_dir).unwrap();

        assert!(Exchange::create(&link_dir, "依頼本文").is_err());

        let exchange = Exchange::create(&real_dir, "依頼本文").unwrap();
        let secret = root.path().join("secret.txt");
        fs::write(&secret, format!("秘密\n{}\n", exchange.done_marker)).unwrap();
        symlink(&secret, &exchange.result_path).unwrap();

        assert!(exchange.answer().is_err());
        assert!(exchange.brief_path.exists());
        assert!(secret.exists());
    }

    #[test]
    fn two_exchanges_use_distinct_directories_and_markers() {
        let root = tempfile::tempdir().unwrap();
        let first = Exchange::create(root.path(), "A").unwrap();
        let second = Exchange::create(root.path(), "B").unwrap();

        assert_ne!(first.dir, second.dir);
        assert_ne!(first.done_marker, second.done_marker);
    }
}
