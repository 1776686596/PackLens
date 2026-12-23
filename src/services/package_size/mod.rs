mod candidates;

use std::collections::{BTreeSet, HashMap, HashSet};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use crate::models::{parse_canonical_id, Package};
use crate::subprocess::run_command;
use crate::util::{elapsed_ms, normalize_path};

use candidates::{collect_candidate_paths, resolve_dpkg_owner_from_path};

#[derive(Clone, Debug)]
pub struct PackageTarget {
    pub canonical_id: String,
    pub source: String,
    pub install_method: String,
    pub install_path: Option<String>,
    pub desktop_file: Option<String>,
    pub uninstall_command: Option<String>,
}

impl From<&Package> for PackageTarget {
    fn from(pkg: &Package) -> Self {
        Self {
            canonical_id: pkg.canonical_id.clone(),
            source: pkg.source.clone(),
            install_method: pkg.install_method.clone(),
            install_path: pkg.install_path.clone(),
            desktop_file: pkg.desktop_file.clone(),
            uninstall_command: pkg.uninstall_command.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SizePathCandidate {
    pub path: String,
    pub recursive: bool,
}

#[derive(Clone, Copy)]
struct FileRecord {
    dev: u64,
    ino: u64,
    size: u64,
}

#[derive(Clone, Debug)]
pub struct SizeEntry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
}

pub struct SizeScanResult {
    pub total_size: u64,
    pub entries: Vec<SizeEntry>,
    pub targets: Vec<SizePathCandidate>,
    pub truncated: bool,
    pub permission_denied: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SizeScanPhase {
    PreparingTargets,
    ScanningTargets,
}

#[derive(Clone, Debug)]
pub struct SizeScanProgress {
    pub phase: SizeScanPhase,
    pub current_path: Option<String>,
    pub targets_done: usize,
    pub targets_total: usize,
    pub scanned_files: usize,
    pub elapsed_ms: u64,
    pub eta_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SizeScanError {
    Cancelled,
    Failed(String),
}

pub enum SizeScanEvent {
    Progress {
        request_id: u64,
        progress: SizeScanProgress,
    },
    Finished {
        request_id: u64,
        result: Result<SizeScanResult, SizeScanError>,
    },
}

struct TargetFiles {
    files: HashMap<String, FileRecord>,
    truncated: bool,
    permission_denied: bool,
}

pub async fn calculate_package_size_details(
    pkg: &PackageTarget,
    token: CancellationToken,
    progress_tx: async_channel::Sender<SizeScanEvent>,
    request_id: u64,
) -> Result<SizeScanResult, SizeScanError> {
    let started = Instant::now();

    send_progress(
        &progress_tx,
        request_id,
        SizeScanProgress {
            phase: SizeScanPhase::PreparingTargets,
            current_path: None,
            targets_done: 0,
            targets_total: 0,
            scanned_files: 0,
            elapsed_ms: 0,
            eta_ms: None,
        },
    );

    let targets = token
        .run_until_cancelled(collect_candidate_paths(pkg))
        .await
        .ok_or(SizeScanError::Cancelled)?;

    let effective_targets = dedup_targets(targets);
    if effective_targets.is_empty() {
        return Ok(SizeScanResult {
            total_size: 0,
            entries: Vec::new(),
            targets: Vec::new(),
            truncated: false,
            permission_denied: false,
        });
    }

    scan_effective_targets(effective_targets, &token, &progress_tx, request_id, started).await
}

async fn scan_effective_targets(
    effective_targets: Vec<SizePathCandidate>,
    token: &CancellationToken,
    progress_tx: &async_channel::Sender<SizeScanEvent>,
    request_id: u64,
    started: Instant,
) -> Result<SizeScanResult, SizeScanError> {
    let targets_total = effective_targets.len();
    let mut all_files: HashMap<String, FileRecord> = HashMap::new();
    let mut dir_seen_files: HashMap<String, HashSet<String>> = HashMap::new();
    let mut truncated = false;
    let mut permission_denied = false;
    let mut completed_target_ms_total = 0_u64;
    let mut completed_target_count = 0_u32;

    for (idx, target) in effective_targets.iter().cloned().enumerate() {
        if token.is_cancelled() {
            return Err(SizeScanError::Cancelled);
        }

        let avg_ms = average_ms(completed_target_ms_total, completed_target_count);
        send_progress(
            progress_tx,
            request_id,
            SizeScanProgress {
                phase: SizeScanPhase::ScanningTargets,
                current_path: Some(target.path.clone()),
                targets_done: idx,
                targets_total,
                scanned_files: 0,
                elapsed_ms: elapsed_ms(&started),
                eta_ms: estimate_remaining_ms(avg_ms, targets_total.saturating_sub(idx)),
            },
        );

        let scan_started = Instant::now();
        let scanned = scan_single_target(
            target,
            token.clone(),
            progress_tx.clone(),
            request_id,
            started,
            idx,
            targets_total,
            avg_ms,
        )
        .await?;

        truncated = truncated || scanned.truncated;
        permission_denied = permission_denied || scanned.permission_denied;
        merge_target_files(scanned.files, &mut all_files, &mut dir_seen_files);

        completed_target_ms_total =
            completed_target_ms_total.saturating_add(elapsed_ms(&scan_started));
        completed_target_count = completed_target_count.saturating_add(1);

        let next_avg = average_ms(completed_target_ms_total, completed_target_count);
        let remaining = targets_total.saturating_sub(idx.saturating_add(1));
        send_progress(
            progress_tx,
            request_id,
            SizeScanProgress {
                phase: SizeScanPhase::ScanningTargets,
                current_path: None,
                targets_done: idx.saturating_add(1),
                targets_total,
                scanned_files: 0,
                elapsed_ms: elapsed_ms(&started),
                eta_ms: estimate_remaining_ms(next_avg, remaining),
            },
        );
    }

    let (entries, total_size) = build_size_entries(&all_files, &dir_seen_files);
    Ok(SizeScanResult {
        total_size,
        entries,
        targets: effective_targets,
        truncated,
        permission_denied,
    })
}

#[allow(clippy::too_many_arguments)]
async fn scan_single_target(
    target: SizePathCandidate,
    token: CancellationToken,
    tx: async_channel::Sender<SizeScanEvent>,
    request_id: u64,
    started: Instant,
    idx: usize,
    targets_total: usize,
    avg_ms: Option<u64>,
) -> Result<TargetFiles, SizeScanError> {
    let path = target.path;
    let recursive = target.recursive;
    tokio::task::spawn_blocking(move || {
        collect_target_files(&path, recursive, &token, |file_count| {
            send_progress(
                &tx,
                request_id,
                SizeScanProgress {
                    phase: SizeScanPhase::ScanningTargets,
                    current_path: Some(path.clone()),
                    targets_done: idx,
                    targets_total,
                    scanned_files: file_count,
                    elapsed_ms: elapsed_ms(&started),
                    eta_ms: estimate_remaining_ms(avg_ms, targets_total.saturating_sub(idx)),
                },
            );
        })
    })
    .await
    .map_err(|e| SizeScanError::Failed(format!("scan worker failed: {e}")))?
}

fn send_progress(
    tx: &async_channel::Sender<SizeScanEvent>,
    request_id: u64,
    progress: SizeScanProgress,
) {
    let _ = tx.try_send(SizeScanEvent::Progress {
        request_id,
        progress,
    });
}

fn average_ms(total_ms: u64, count: u32) -> Option<u64> {
    if count == 0 {
        None
    } else {
        Some(total_ms / u64::from(count))
    }
}

fn estimate_remaining_ms(avg_ms: Option<u64>, remaining: usize) -> Option<u64> {
    avg_ms.map(|avg| avg.saturating_mul(u64::try_from(remaining).unwrap_or(u64::MAX)))
}

fn dedup_targets(targets: Vec<SizePathCandidate>) -> Vec<SizePathCandidate> {
    let mut visited = BTreeSet::<String>::new();
    let mut out = Vec::new();
    for target in targets {
        let key = normalize_path(&target.path);
        if visited.insert(key) {
            out.push(target);
        }
    }
    out
}

fn merge_target_files(
    scanned: HashMap<String, FileRecord>,
    all_files: &mut HashMap<String, FileRecord>,
    dir_seen_files: &mut HashMap<String, HashSet<String>>,
) {
    for (file_path, record) in scanned {
        all_files
            .entry(file_path.clone())
            .and_modify(|existing| {
                if record.size > existing.size {
                    *existing = record;
                }
            })
            .or_insert(record);

        let parent = parent_dir_of(&file_path).unwrap_or_else(|| "/".to_string());
        dir_seen_files.entry(parent).or_default().insert(file_path);
    }
}

fn build_size_entries(
    all_files: &HashMap<String, FileRecord>,
    dir_seen_files: &HashMap<String, HashSet<String>>,
) -> (Vec<SizeEntry>, u64) {
    let mut entries = Vec::<SizeEntry>::new();

    for (dir, files) in dir_seen_files {
        let size = files
            .iter()
            .filter_map(|file| all_files.get(file))
            .fold(0_u64, |acc, record| acc.saturating_add(record.size));

        if size > 0 {
            entries.push(SizeEntry {
                path: dir.clone(),
                size,
                is_dir: true,
            });
        }
    }

    for (path, record) in all_files {
        entries.push(SizeEntry {
            path: path.clone(),
            size: record.size,
            is_dir: false,
        });
    }

    entries.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));

    let mut unique_inodes = HashSet::<(u64, u64)>::new();
    let mut unique_paths = HashSet::<String>::new();
    let mut total_size = 0_u64;
    for (path, record) in all_files {
        if record.dev != 0 && record.ino != 0 {
            if unique_inodes.insert((record.dev, record.ino)) {
                total_size = total_size.saturating_add(record.size);
            }
            continue;
        }
        if unique_paths.insert(path.clone()) {
            total_size = total_size.saturating_add(record.size);
        }
    }

    (entries, total_size)
}

fn collect_target_files(
    path: &str,
    recursive: bool,
    token: &CancellationToken,
    mut on_progress: impl FnMut(usize),
) -> Result<TargetFiles, SizeScanError> {
    const MAX_FILES_PER_TARGET: usize = 200_000;

    if token.is_cancelled() {
        return Err(SizeScanError::Cancelled);
    }

    let mut files = HashMap::new();
    let mut truncated = false;
    let mut permission_denied = false;
    let mut last_emit = Instant::now();
    on_progress(0);
    let p = Path::new(path);
    let meta = match std::fs::metadata(p) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                permission_denied = true;
            }
            on_progress(0);
            return Ok(TargetFiles {
                files,
                truncated,
                permission_denied,
            });
        }
    };

    if meta.is_file() {
        files.insert(path.to_string(), metadata_to_record(&meta));
        on_progress(files.len());
        return Ok(TargetFiles {
            files,
            truncated,
            permission_denied,
        });
    }

    if !meta.is_dir() || !recursive {
        on_progress(files.len());
        return Ok(TargetFiles {
            files,
            truncated,
            permission_denied,
        });
    }

    for entry in walkdir::WalkDir::new(p).follow_links(false) {
        if token.is_cancelled() {
            return Err(SizeScanError::Cancelled);
        }

        let entry = match entry {
            Ok(v) => v,
            Err(err) => {
                if err
                    .io_error()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
                {
                    permission_denied = true;
                }
                continue;
            }
        };

        if files.len() >= MAX_FILES_PER_TARGET {
            truncated = true;
            break;
        }

        let file_meta = match entry.metadata() {
            Ok(m) => m,
            Err(err) => {
                if err
                    .io_error()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
                {
                    permission_denied = true;
                }
                continue;
            }
        };
        if !file_meta.is_file() {
            continue;
        }

        let file_path = entry.path().to_string_lossy().into_owned();
        let record = metadata_to_record(&file_meta);
        files
            .entry(file_path)
            .and_modify(|existing| {
                if record.size > existing.size {
                    *existing = record;
                }
            })
            .or_insert(record);

        if last_emit.elapsed() >= Duration::from_millis(450) {
            on_progress(files.len());
            last_emit = Instant::now();
        }
    }

    on_progress(files.len());
    Ok(TargetFiles {
        files,
        truncated,
        permission_denied,
    })
}

fn metadata_to_record(meta: &std::fs::Metadata) -> FileRecord {
    #[cfg(unix)]
    {
        let allocated = meta.blocks().saturating_mul(512);
        let size = if allocated > 0 { allocated } else { meta.len() };
        FileRecord {
            dev: meta.dev(),
            ino: meta.ino(),
            size,
        }
    }

    #[cfg(not(unix))]
    {
        FileRecord {
            dev: 0,
            ino: 0,
            size: meta.len(),
        }
    }
}

fn parent_dir_of(path: &str) -> Option<String> {
    Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
}

fn parse_dpkg_version_output(stdout: &str) -> Option<String> {
    let version = stdout.lines().next()?.trim();
    if version.is_empty() || version == "(none)" {
        None
    } else {
        Some(version.to_string())
    }
}

pub async fn resolve_display_version(pkg: &PackageTarget) -> Option<String> {
    if pkg.source == "apt" {
        let (_, name) = parse_canonical_id(&pkg.canonical_id);
        return run_command("dpkg-query", &["-W", "-f=${Version}", name], 8)
            .await
            .ok()
            .and_then(|output| parse_dpkg_version_output(&output.stdout));
    }

    if let Some(path) = pkg.install_path.as_deref() {
        if let Some(owner) = resolve_dpkg_owner_from_path(path).await {
            let detected = run_command("dpkg-query", &["-W", "-f=${Version}", &owner], 8)
                .await
                .ok()
                .and_then(|output| parse_dpkg_version_output(&output.stdout));
            if let Some(v) = detected {
                return Some(v);
            }
        }
    }

    None
}

pub fn resolve_install_path_directory(path: Option<&str>) -> Option<String> {
    let raw = path?.trim();
    if raw.is_empty() || raw == "-" {
        return None;
    }

    let input = Path::new(raw);
    if input.is_dir() {
        return Some(raw.to_string());
    }
    if input.is_file() {
        return input.parent().map(|p| p.to_string_lossy().into_owned());
    }

    let mut current = Some(input);
    while let Some(node) = current {
        if node.is_dir() {
            return Some(node.to_string_lossy().into_owned());
        }
        current = node.parent();
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_targets_normalizes_trailing_slashes() {
        let targets = vec![
            SizePathCandidate {
                path: "/opt/foo/".into(),
                recursive: true,
            },
            SizePathCandidate {
                path: "/opt/foo".into(),
                recursive: false,
            },
            SizePathCandidate {
                path: "/opt/bar".into(),
                recursive: true,
            },
        ];
        let deduped = dedup_targets(targets);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].path, "/opt/foo/");
        assert_eq!(deduped[1].path, "/opt/bar");
    }

    #[test]
    fn build_size_entries_deduplicates_hardlinked_inodes_in_total() {
        let mut all_files = HashMap::new();
        let mut dir_seen = HashMap::new();
        all_files.insert(
            "/app/a".into(),
            FileRecord {
                dev: 1,
                ino: 100,
                size: 4096,
            },
        );
        all_files.insert(
            "/app/b".into(),
            FileRecord {
                dev: 1,
                ino: 100,
                size: 4096,
            },
        );
        all_files.insert(
            "/app/c".into(),
            FileRecord {
                dev: 1,
                ino: 200,
                size: 2048,
            },
        );
        dir_seen.insert(
            "/app".into(),
            HashSet::from(["/app/a".into(), "/app/b".into(), "/app/c".into()]),
        );

        let (entries, total) = build_size_entries(&all_files, &dir_seen);
        assert_eq!(total, 6144);
        assert!(entries.iter().any(|e| e.is_dir && e.path == "/app"));
    }

    #[test]
    fn parse_dpkg_version_skips_none() {
        assert_eq!(parse_dpkg_version_output("(none)\n"), None);
        assert_eq!(parse_dpkg_version_output(""), None);
        assert_eq!(
            parse_dpkg_version_output("1.2.3-1ubuntu1\n"),
            Some("1.2.3-1ubuntu1".into())
        );
    }
}
