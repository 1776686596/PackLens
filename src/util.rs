use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub fn elapsed_ms(started: &Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn f64_to_u64_saturating(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value.min(18_446_744_073_709_551_615.0) as u64
    }
}

#[allow(clippy::cast_precision_loss)]
pub fn ratio_f64(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

pub fn percent_f64(numerator: u64, denominator: u64) -> f64 {
    ratio_f64(numerator, denominator) * 100.0
}

#[allow(clippy::cast_precision_loss)]
pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.0} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

pub fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty())
        .map_or_else(|| path.to_string(), ToString::to_string)
}

pub fn dir_size(path: &str) -> u64 {
    walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|e| e.metadata().ok())
        .filter(fs::Metadata::is_file)
        .map(|m| m.len())
        .sum()
}

pub async fn dir_size_async(path: String) -> u64 {
    tokio::task::spawn_blocking(move || dir_size(&path))
        .await
        .unwrap_or(0)
}

pub fn resolve_in_path(binary: &str) -> Option<PathBuf> {
    if binary.is_empty()
        || binary.starts_with('-')
        || binary.contains('/')
        || !binary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn extract_exec_path(exec: &str) -> Option<String> {
    let mut tokens = exec.split_whitespace();
    let mut candidate = tokens.next()?;
    if candidate == "env" || candidate.contains('=') {
        candidate = tokens.find(|t| !t.contains('=') && !t.starts_with('%'))?;
    }
    let cleaned = candidate.trim_matches('"').trim_matches('\'');
    if cleaned.is_empty() || cleaned.starts_with('%') {
        return None;
    }
    Some(cleaned.to_string())
}

pub fn extract_env_assignment(exec_raw: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    exec_raw
        .split_whitespace()
        .map(|token| token.trim_matches('"').trim_matches('\''))
        .find_map(|token| token.strip_prefix(&prefix))
        .map(|v| v.trim_matches('"').trim_matches('\'').to_string())
}

pub fn parse_dpkg_owner(stdout: &str) -> Option<String> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("dpkg-query:") && line.contains(": "))?;
    let (owners, _) = line.split_once(": ")?;
    let owner = owners.split(',').next()?.trim();
    if owner.is_empty() {
        None
    } else {
        Some(owner.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_size_scales_units() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2048), "2 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0 GB");
    }

    #[test]
    fn format_duration_handles_minutes_and_hours() {
        assert_eq!(format_duration_ms(5_000), "0:05");
        assert_eq!(format_duration_ms(65_000), "1:05");
        assert_eq!(format_duration_ms(3_661_000), "1:01:01");
    }

    #[test]
    fn normalize_and_display_name() {
        assert_eq!(normalize_path("/"), "/");
        assert_eq!(normalize_path("/usr/local/"), "/usr/local");
        assert_eq!(display_name("/usr/local"), "local");
        assert_eq!(display_name("/"), "/");
    }
}
