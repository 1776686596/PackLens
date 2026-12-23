#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("command failed: {cmd} (exit={code})")]
    CommandFailed { cmd: String, code: i32 },
    #[error("command timed out: {cmd} ({timeout_secs}s)")]
    Timeout { cmd: String, timeout_secs: u64 },
    #[error("command rejected: {cmd}: {reason}")]
    CommandRejected { cmd: String, reason: String },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
