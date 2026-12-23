use crate::error::AdapterError;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const SYSTEM_TRUSTED_DIRS: &[&str] = &[
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
    "/snap/bin",
];

pub struct CommandOutput {
    pub stdout: String,
    pub stderr: String,
}

pub async fn run_command(
    cmd: &str,
    args: &[&str],
    timeout_secs: u64,
) -> Result<CommandOutput, AdapterError> {
    run_command_with_path(cmd, args, timeout_secs, None).await
}

pub async fn run_trusted_command(
    cmd: &str,
    args: &[&str],
    timeout_secs: u64,
) -> Result<CommandOutput, AdapterError> {
    let Some(cmd) = trusted_command_name(cmd) else {
        return Err(AdapterError::CommandRejected {
            cmd: cmd.to_string(),
            reason: "not a simple executable name".into(),
        });
    };
    let trusted_path = build_trusted_path();
    run_command_with_path(cmd, args, timeout_secs, Some(&trusted_path)).await
}

async fn run_command_with_path(
    cmd: &str,
    args: &[&str],
    timeout_secs: u64,
    path: Option<&OsString>,
) -> Result<CommandOutput, AdapterError> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .kill_on_drop(true);
    if let Some(path) = path {
        command.env("PATH", path);
    }

    let result = timeout(Duration::from_secs(timeout_secs), command.output()).await;

    let output = match result {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(AdapterError::Io(e)),
        Err(_) => {
            return Err(AdapterError::Timeout {
                cmd: cmd.to_string(),
                timeout_secs,
            });
        }
    };

    if !output.status.success() {
        return Err(AdapterError::CommandFailed {
            cmd: cmd.to_string(),
            code: output.status.code().unwrap_or(-1),
        });
    }

    Ok(CommandOutput {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn build_trusted_path() -> OsString {
    let mut dirs: Vec<PathBuf> = SYSTEM_TRUSTED_DIRS.iter().map(PathBuf::from).collect();

    if let (Some(home), Some(env_path)) = (std::env::var_os("HOME"), std::env::var_os("PATH")) {
        let home_path = PathBuf::from(home);
        if home_path.is_absolute() {
            for dir in std::env::split_paths(&env_path) {
                if is_safe_user_path_dir(&dir, &home_path) && !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
        }
    }

    std::env::join_paths(dirs).unwrap_or_else(|_| OsString::from(SYSTEM_TRUSTED_DIRS.join(":")))
}

fn is_safe_user_path_dir(dir: &Path, home: &Path) -> bool {
    if !dir.is_absolute() || !dir.starts_with(home) {
        return false;
    }
    if dir
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current_uid = unsafe { libc::geteuid() };
        if meta.uid() != current_uid {
            return false;
        }
        // Reject world-writable directories to prevent PATH hijacking.
        if meta.mode() & 0o002 != 0 {
            return false;
        }
    }
    true
}

fn trusted_command_name(cmd: &str) -> Option<&str> {
    if cmd.is_empty() || cmd.starts_with('-') {
        return None;
    }
    if cmd
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        Some(cmd)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_command_name_rejects_paths_and_shell_metacharacters() {
        assert!(trusted_command_name("npm").is_some());
        assert!(trusted_command_name("cargo-cache").is_some());
        assert!(trusted_command_name("/tmp/npm").is_none());
        assert!(trusted_command_name("npm;rm").is_none());
        assert!(trusted_command_name("").is_none());
    }

    #[test]
    fn safe_user_path_dir_rejects_relative_and_outside_home() {
        let home = Path::new("/home/example");
        assert!(!is_safe_user_path_dir(Path::new("."), home));
        assert!(!is_safe_user_path_dir(Path::new("/tmp"), home));
        assert!(!is_safe_user_path_dir(
            Path::new("/home/example/../tmp"),
            home
        ));
    }

    #[test]
    fn build_trusted_path_starts_with_system_dirs() {
        let trusted = build_trusted_path();
        let dirs: Vec<PathBuf> = std::env::split_paths(&trusted).collect();
        for (idx, expected) in SYSTEM_TRUSTED_DIRS.iter().enumerate() {
            assert_eq!(
                dirs.get(idx).map(PathBuf::as_path),
                Some(Path::new(expected))
            );
        }
    }
}
