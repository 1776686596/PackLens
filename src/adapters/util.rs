use crate::models::AdapterResult;
use crate::util::{f64_to_u64_saturating, resolve_in_path};
use std::fs;
use std::time::Instant;

pub use crate::util::elapsed_ms;

pub fn command_exists(name: &str) -> bool {
    resolve_in_path(name).is_some()
}

pub fn empty_result<T>(started: Instant, warning: String) -> AdapterResult<T> {
    AdapterResult {
        items: Vec::new(),
        warnings: vec![warning],
        duration_ms: elapsed_ms(&started),
    }
}

pub async fn resolve_path(binary: &str) -> Option<String> {
    resolve_in_path(binary).map(|p| p.to_string_lossy().into_owned())
}

pub fn first_non_empty_line<'a>(stdout: &'a str, stderr: &'a str) -> &'a str {
    stdout
        .lines()
        .chain(stderr.lines())
        .find(|l| !l.trim().is_empty())
        .map_or("", str::trim)
}

pub fn parse_human_size_to_bytes(input: &str) -> Option<u64> {
    let normalized = input
        .trim()
        .replace('\u{a0}', " ")
        .replace("bytes", "B")
        .replace("byte", "B");
    if normalized.is_empty() || normalized == "-" || normalized == "?" {
        return None;
    }

    let compact: String = normalized
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    if compact.is_empty() {
        return None;
    }

    let number_end = compact
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == ','))
        .unwrap_or(compact.len());
    let number = compact[..number_end].replace(',', "");
    if number.is_empty() {
        return None;
    }

    let value = number.parse::<f64>().ok()?;
    let unit = compact[number_end..].to_ascii_lowercase();
    let multiplier = match unit.as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };

    Some(f64_to_u64_saturating(value * multiplier))
}

pub fn file_size_if_regular(path: &str) -> Option<u64> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.is_file() {
        Some(metadata.len())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_human_size_plain_bytes() {
        assert_eq!(parse_human_size_to_bytes("1024"), Some(1024));
        assert_eq!(parse_human_size_to_bytes("2048B"), Some(2048));
    }

    #[test]
    fn parse_human_size_with_units() {
        assert_eq!(parse_human_size_to_bytes("1.5 MB"), Some(1_572_864));
        assert_eq!(parse_human_size_to_bytes("2 GiB"), Some(2_147_483_648));
        assert_eq!(parse_human_size_to_bytes("1,024 kB"), Some(1_048_576));
    }

    #[test]
    fn parse_human_size_invalid() {
        assert_eq!(parse_human_size_to_bytes("-"), None);
        assert_eq!(parse_human_size_to_bytes("unknown"), None);
    }
}
