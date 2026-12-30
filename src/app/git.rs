use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::thread;

use crate::config::Config;
use crate::input::{GitCommitDraft, Mode};

use super::App;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GitExecution {
    Inspect,
    UserAction,
}

fn git_command(directory: &Path, args: &[&str], execution: GitExecution) -> Command {
    let mut command = Command::new("git");
    if execution == GitExecution::Inspect {
        // Command-line configuration has higher precedence than repository-local
        // configuration. Read-only UI actions must not run a configured fsmonitor.
        command.args(["-c", "core.fsmonitor=false"]);
    }
    command.args(args).current_dir(directory);
    command
}

fn git(directory: &Path, args: &[&str], execution: GitExecution) -> Result<Output, String> {
    let output = git_command(directory, args, execution)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(output);
    }

    for bytes in [&output.stderr, &output.stdout] {
        if let Some(line) = String::from_utf8_lossy(bytes)
            .lines()
            .find(|line| !line.is_empty())
        {
            return Err(line.to_owned());
        }
    }
    Err(output.status.to_string())
}

fn repository_for(directory: &Path) -> Result<PathBuf, String> {
    let output = git(
        directory,
        &["rev-parse", "--show-toplevel"],
        GitExecution::Inspect,
    )?;
    let root = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    #[cfg(unix)]
    let root = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(root))
    };
    #[cfg(not(unix))]
    let root =
        PathBuf::from(String::from_utf8_lossy(root.strip_suffix(b"\r").unwrap_or(root)).as_ref());

    if root.is_absolute() {
        Ok(root)
    } else {
        Err("Git did not return an absolute repository path".to_owned())
    }
}

fn status_lines(repository: &Path, all: bool) -> Result<Vec<String>, String> {
    let args = if all {
        &["status", "--porcelain", "--untracked-files=all"][..]
    } else {
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--cached",
            "--name-status",
        ][..]
    };
    let output = git(repository, args, GitExecution::Inspect)?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn commit(draft: &GitCommitDraft) -> Result<(), String> {
    if draft.all {
        git(
            &draft.repository,
            &["add", "-A"],
            GitExecution::UserAction,
        )
        .map_err(|error| format!("Stage files: {error}"))?;
    }
    git(
        &draft.repository,
        &["commit", "-m", &draft.message],
        GitExecution::UserAction,
    )
    .map_err(|error| format!("Commit: {error}"))?;
    Ok(())
}

impl App {
    pub fn open_git_status(&mut self) {
        match repository_for(&self.cwd).and_then(|repository| status_lines(&repository, true)) {
            Ok(lines) => self.mode = Mode::GitStatus { lines, scroll: 0 },
            Err(error) => {
                self.mode = Mode::Normal;
                self.set_status(format!("Git status: {error}"));
            }
        }
    }

    pub fn open_git_commit(&mut self, all: bool) {
        self.mode = Mode::Normal;
        match repository_for(&self.cwd).and_then(|repository| {
            let status = status_lines(&repository, all)?;
            Ok((repository, status))
        }) {
            Ok((repository, status)) if !status.is_empty() => {
                self.mode = Mode::GitCommit(GitCommitDraft {
                    repository,
                    message: String::new(),
                    all,
                    auto_push: Config::load().git_auto_push,
                    status,
                });
            }
            Ok(_) => self.set_status(if all {
                "No changes to commit"
            } else {
                "No staged changes to commit"
            }),
            Err(error) => self.set_status(format!("Git status: {error}")),
        }
    }

    pub fn git_pull(&mut self) -> io::Result<()> {
        if self.pending_git.is_some() {
            self.set_status("A Git operation is already running");
            return Ok(());
        }
        match repository_for(&self.cwd).and_then(|repository| {
            git(&repository, &["pull"], GitExecution::UserAction)
        }) {
            Ok(output)
                if String::from_utf8_lossy(&output.stdout).contains("Already up to date") =>
            {
                self.set_status("Already up to date");
            }
            Ok(_) => {
                self.refresh_current_dir()?;
                self.set_status("Pull successful");
            }
            Err(error) => self.set_status(format!("Pull failed: {error}")),
        }
        Ok(())
    }

    pub fn git_push(&mut self) {
        if self.pending_git.is_some() {
            self.set_status("A Git operation is already running");
            return;
        }
        let repository = match repository_for(&self.cwd) {
            Ok(repository) => repository,
            Err(error) => {
                self.set_status(format!("Push failed: {error}"));
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        self.set_status("Pushing...");
        self.pending_git = Some(rx);
        thread::spawn(move || {
            let message = match git(&repository, &["push"], GitExecution::UserAction) {
                Ok(_) => "Push successful".to_owned(),
                Err(error) => format!("Push failed: {error}"),
            };
            let _ = tx.send(message);
        });
    }

    pub fn git_commit(&mut self, draft: GitCommitDraft) {
        if self.pending_git.is_some() {
            self.set_status("A Git operation is already running");
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.set_status(if draft.auto_push {
            "Committing and pushing..."
        } else {
            "Committing..."
        });
        self.pending_git = Some(rx);
        thread::spawn(move || {
            let message = match commit(&draft) {
                Ok(()) if draft.auto_push => {
                    match git(&draft.repository, &["push"], GitExecution::UserAction) {
                        Ok(_) => "Commit and push successful".to_owned(),
                        Err(error) => format!("Committed, but push failed: {error}"),
                    }
                }
                Ok(()) => "Commit successful".to_owned(),
                Err(error) => error,
            };
            let _ = tx.send(message);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn command_args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn inspection_disables_repository_fsmonitor() {
        let command = git_command(
            Path::new("repository"),
            &["status", "--porcelain"],
            GitExecution::Inspect,
        );

        assert_eq!(
            command_args(&command),
            ["-c", "core.fsmonitor=false", "status", "--porcelain"].map(str::to_owned)
        );
    }

    #[test]
    fn user_action_keeps_repository_configuration() {
        let command = git_command(
            Path::new("repository"),
            &["commit", "-m", "message"],
            GitExecution::UserAction,
        );

        assert_eq!(
            command_args(&command),
            ["commit", "-m", "message"].map(str::to_owned)
        );
    }

    #[test]
    fn commit_uses_repository_resolved_for_preview() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let temp = tempdir().unwrap();
        let outer = temp.path().canonicalize().unwrap();
        let nested = outer.join("nested");
        fs::create_dir(&nested).unwrap();

        for (repository, name) in [(&outer, "outer.txt"), (&nested, "inner.txt")] {
            git(
                repository,
                &["init", "-q"],
                GitExecution::UserAction,
            )
            .unwrap();
            git(
                repository,
                &["config", "user.name", "Peak Test"],
                GitExecution::UserAction,
            )
            .unwrap();
            git(
                repository,
                &["config", "user.email", "peak@example.invalid"],
                GitExecution::UserAction,
            )
            .unwrap();
            git(
                repository,
                &["config", "commit.gpgsign", "false"],
                GitExecution::UserAction,
            )
            .unwrap();
            fs::create_dir(repository.join(".git/test-hooks")).unwrap();
            git(
                repository,
                &["config", "core.hooksPath", ".git/test-hooks"],
                GitExecution::UserAction,
            )
            .unwrap();
            fs::write(repository.join(name), name).unwrap();
            git(
                repository,
                &["add", "--", name],
                GitExecution::UserAction,
            )
            .unwrap();
        }

        let mut app = App::new(outer.clone(), false, false, None, None).unwrap();
        app.cwd = nested.canonicalize().unwrap();
        app.open_git_commit(false);
        let Mode::GitCommit(mut draft) = app.mode.clone() else {
            panic!("commit prompt did not open: {}", app.status);
        };
        assert_eq!(draft.repository.canonicalize().unwrap(), app.cwd);
        assert_eq!(draft.status, ["A\tinner.txt"]);
        draft.message = "Test commit".to_owned();
        draft.auto_push = false;
        app.cwd = outer.clone();

        let index_lock = nested.join(".git/index.lock");
        fs::write(&index_lock, "").unwrap();
        draft.all = true;
        assert!(commit(&draft).unwrap_err().starts_with("Stage files: "));
        fs::remove_file(index_lock).unwrap();
        draft.all = false;

        app.git_commit(draft);
        let result = app
            .pending_git
            .take()
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(result.unwrap(), "Commit successful");
        assert!(git(
            &nested,
            &["rev-parse", "--verify", "HEAD"],
            GitExecution::Inspect,
        )
        .is_ok());
        assert!(git(
            &outer,
            &["rev-parse", "--verify", "HEAD"],
            GitExecution::Inspect,
        )
        .is_err());
    }
}
