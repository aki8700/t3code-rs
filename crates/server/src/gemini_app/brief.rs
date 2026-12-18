//! Turns an ACP client's prompt into the text a Gemini Task should receive.
use std::path::{Path, PathBuf};

const FOLDER_LABEL: &str = "作業フォルダ";

/// Standing instructions sent with every task, so Gemini need not open the file.
#[derive(Debug, Clone)]
pub(crate) struct Instructions {
    pub path: PathBuf,
    pub text: String,
}

/// T3 wraps the request in notes about tools that Gemini does not have. They are
/// longer than most requests and can push the prompt past the size limit.
pub(super) fn user_request(prompt: &str) -> &str {
    prompt
        .split_once("<user_request>")
        .and_then(|(_, rest)| rest.rsplit_once("</user_request>"))
        .map_or(prompt, |(request, _)| request)
        .trim()
}

fn repository_of(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

fn absolute_paths(text: &str) -> impl Iterator<Item = PathBuf> + '_ {
    text.split(|c: char| c.is_whitespace() || "`\"'()（）「」『』、。,;:<>|*".contains(c))
        .filter(|word| word.starts_with('/') && word.len() > 1)
        .map(PathBuf::from)
}

/// The one project a request is about: an explicit `作業フォルダ: /path` line, the
/// session folder when it is a repository, or the first repository named in the
/// request. A folder that merely holds many projects is the last resort, because
/// Gemini stops to ask when a connected folder is too large to back up.
pub(super) fn project_folder(request: &str, cwd: &Path) -> PathBuf {
    let labelled = request
        .lines()
        .filter(|line| line.contains(FOLDER_LABEL))
        .flat_map(absolute_paths)
        .find(|path| path.is_dir());
    labelled
        .or_else(|| repository_of(cwd))
        .or_else(|| absolute_paths(request).find_map(|path| repository_of(&path)))
        .unwrap_or_else(|| cwd.to_path_buf())
}

pub(super) fn compose(prompt: &str, cwd: &Path, instructions: Option<&Instructions>) -> String {
    let request = user_request(prompt);
    let folder = project_folder(request, cwd);
    let mut text = format!(
        "{FOLDER_LABEL}: {}\nこのフォルダを接続する。その親フォルダは接続しない。\n\n{request}",
        folder.display()
    );
    if let Some(Instructions { path, text: body }) = instructions {
        text.push_str(&format!(
            "\n\n---\n次は {} の全文。ファイルは開かずに、この内容に従う。\n\n{}",
            path.display(),
            body.trim()
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Projects(PathBuf);

    impl Projects {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("gemini-brief-{}", uuid::Uuid::new_v4()));
            for repo in ["game", "site"] {
                std::fs::create_dir_all(root.join(repo).join(".git")).unwrap();
                std::fs::create_dir_all(root.join(repo).join("src")).unwrap();
            }
            std::fs::create_dir_all(root.join("notes")).unwrap();
            std::fs::write(root.join("WORKER.md"), "手順").unwrap();
            Self(root)
        }
    }

    impl Drop for Projects {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn request_is_taken_out_of_the_client_notes() {
        let prompt = "<t3_code_instructions>/a</t3_code_instructions>\n\
                      <user_request>\n直して\n</user_request>\n<workspace_folders>/b</workspace_folders>";
        assert_eq!(user_request(prompt), "直して");
        assert_eq!(user_request(" 直して "), "直して");
    }

    #[test]
    fn folder_is_the_project_and_not_the_folder_of_projects() {
        let projects = Projects::new();
        let root = &projects.0;
        let r = root.display();

        let named =
            format!("{r}/WORKER.md を読む。\n## 対象\n`{r}/game/src/new.rs`、{r}/site も参照");
        assert_eq!(project_folder(&named, root), root.join("game"));

        let labelled = format!("{r}/game を参考に。\n作業フォルダ: {r}/notes");
        assert_eq!(project_folder(&labelled, root), root.join("notes"));

        let in_repo = format!("{r}/site を参考に");
        assert_eq!(
            project_folder(&in_repo, &root.join("game/src")),
            root.join("game")
        );
        assert_eq!(project_folder("質問だけ", root), *root);
    }

    #[test]
    fn instructions_are_sent_as_text() {
        let projects = Projects::new();
        let instructions = Instructions {
            path: projects.0.join("WORKER.md"),
            text: "手順\n".into(),
        };
        let text = compose("直して", &projects.0.join("game"), Some(&instructions));
        assert!(text.starts_with(&format!(
            "作業フォルダ: {}\n",
            projects.0.join("game").display()
        )));
        assert!(text.ends_with("従う。\n\n手順"), "{text}");
    }
}
