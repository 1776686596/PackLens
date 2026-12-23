use crate::adapters::cache::apt_cache::AptCacheAdapter;
use crate::adapters::cache::cargo_cache::CargoCacheAdapter;
use crate::adapters::cache::conda_cache::CondaCacheAdapter;
use crate::adapters::cache::docker_cache::DockerCacheAdapter;
use crate::adapters::cache::npm_cache::NpmCacheAdapter;
use crate::adapters::cache::pip_cache::PipCacheAdapter;
use crate::adapters::BoxedCacheAdapter;
use crate::models::CacheInfo;
use crate::util::{display_name, elapsed_ms, normalize_path};
use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct FolderUsage {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
}

pub struct DiskSnapshot {
    pub scan_id: u64,
    pub is_final: bool,
    pub caches: Vec<CacheInfo>,
    pub roots: Vec<String>,
    pub folder_usage: HashMap<String, Vec<FolderUsage>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiskStage {
    ScanningCaches,
    AnalyzingRoots,
    Finished,
}

#[derive(Clone, Debug)]
pub struct DiskProgress {
    pub scan_id: u64,
    pub stage: DiskStage,
    pub current: Option<String>,
    pub done: u32,
    pub total: u32,
    pub scanned_files: u64,
    pub elapsed_ms: u64,
    pub eta_ms: Option<u64>,
}

pub enum DiskEvent {
    Progress(DiskProgress),
    Snapshot(DiskSnapshot),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanMode {
    Fast,
    Full,
}

pub async fn scan_all(
    tx: async_channel::Sender<DiskEvent>,
    token: CancellationToken,
    mode: ScanMode,
    scan_id: u64,
) {
    let started = Instant::now();
    let Some(all_caches) = scan_caches_concurrent(&tx, &token, scan_id, started).await else {
        return;
    };

    let mut roots: Vec<String> = all_caches
        .iter()
        .map(|cache| normalize_path(&cache.path))
        .collect();
    roots.extend(system_scan_roots(mode));
    roots.sort();
    roots.dedup();

    let raw_fast_roots: Vec<String> = roots
        .iter()
        .filter(|root| root.as_str() != "/")
        .cloned()
        .collect();
    // Skip redundant sub-roots already covered by a shorter ancestor root (e.g. ~/.cache/pip under ~),
    // and scan smaller non-HOME roots first so progressive results appear faster.
    let mut fast_roots = prune_nested_roots(&raw_fast_roots);
    fast_roots.sort_by(|a, b| {
        b.matches('/')
            .count()
            .cmp(&a.matches('/').count())
            .then_with(|| a.cmp(b))
    });

    let include_root_fs = mode == ScanMode::Full && roots.iter().any(|root| root == "/");
    let total_roots =
        u32::try_from(fast_roots.len() + usize::from(include_root_fs)).unwrap_or(u32::MAX);

    let mut state = RootScanState {
        scan_id,
        started,
        total_roots,
        roots_done: 0,
        completed_ms_total: 0,
        completed_count: 0,
        folder_usage: HashMap::new(),
    };

    for (idx, root) in fast_roots.iter().enumerate() {
        if !analyze_root_into(root, &tx, &token, &mut state).await {
            return;
        }
        let is_last_fast = idx + 1 == fast_roots.len();
        let is_final = is_last_fast && !include_root_fs;
        let folder_usage = if is_final {
            std::mem::take(&mut state.folder_usage)
        } else {
            state.folder_usage.clone()
        };
        let event = DiskSnapshot {
            scan_id,
            is_final,
            caches: all_caches.clone(),
            roots: roots.clone(),
            folder_usage,
        };
        if tx.send(DiskEvent::Snapshot(event)).await.is_err() {
            return;
        }
    }

    if fast_roots.is_empty() && !include_root_fs {
        let event = DiskSnapshot {
            scan_id,
            is_final: true,
            caches: all_caches.clone(),
            roots: roots.clone(),
            folder_usage: HashMap::new(),
        };
        if tx.send(DiskEvent::Snapshot(event)).await.is_err() {
            return;
        }
    }

    if include_root_fs {
        if !analyze_root_into("/", &tx, &token, &mut state).await {
            return;
        }

        let final_event = DiskSnapshot {
            scan_id,
            is_final: true,
            caches: all_caches,
            roots,
            folder_usage: state.folder_usage,
        };
        let _ = tx.send(DiskEvent::Snapshot(final_event)).await;
    }

    let _ = tx.try_send(DiskEvent::Progress(DiskProgress {
        scan_id,
        stage: DiskStage::Finished,
        current: None,
        done: total_roots,
        total: total_roots,
        scanned_files: 0,
        elapsed_ms: elapsed_ms(&started),
        eta_ms: Some(0),
    }));
}

struct RootScanState {
    scan_id: u64,
    started: Instant,
    total_roots: u32,
    roots_done: u32,
    completed_ms_total: u64,
    completed_count: u32,
    folder_usage: HashMap<String, Vec<FolderUsage>>,
}

async fn scan_caches_concurrent(
    tx: &async_channel::Sender<DiskEvent>,
    token: &CancellationToken,
    scan_id: u64,
    started: Instant,
) -> Option<Vec<CacheInfo>> {
    let adapters: Vec<Box<dyn BoxedCacheAdapter>> = vec![
        Box::new(AptCacheAdapter),
        Box::new(PipCacheAdapter),
        Box::new(NpmCacheAdapter),
        Box::new(CondaCacheAdapter),
        Box::new(CargoCacheAdapter),
        Box::new(DockerCacheAdapter),
    ];

    let total = u32::try_from(adapters.len()).unwrap_or(u32::MAX);
    let mut tasks = JoinSet::new();

    for adapter in adapters {
        if token.is_cancelled() {
            tasks.abort_all();
            return None;
        }
        let name = adapter.name().to_string();
        tasks.spawn(async move {
            tracing::info!("scanning cache: {name}");
            let caches = adapter.list_caches_boxed().await;
            (name, caches)
        });
    }

    let mut all_caches = Vec::new();
    let mut done = 0_u32;

    while let Some(joined) = tasks.join_next().await {
        if token.is_cancelled() {
            tasks.abort_all();
            return None;
        }
        let Ok((name, caches)) = joined else {
            continue;
        };
        done = done.saturating_add(1);
        all_caches.extend(caches);
        let _ = tx.try_send(DiskEvent::Progress(DiskProgress {
            scan_id,
            stage: DiskStage::ScanningCaches,
            current: Some(name),
            done,
            total,
            scanned_files: 0,
            elapsed_ms: elapsed_ms(&started),
            eta_ms: None,
        }));
    }

    Some(all_caches)
}

async fn analyze_root_into(
    root: &str,
    tx: &async_channel::Sender<DiskEvent>,
    token: &CancellationToken,
    state: &mut RootScanState,
) -> bool {
    if token.is_cancelled() {
        return false;
    }

    tracing::info!("analyzing filesystem root: {root}");
    let avg_root_ms = average_ms_per_root(state.completed_ms_total, state.completed_count);
    let remaining_roots = state.total_roots.saturating_sub(state.roots_done);
    let _ = tx.try_send(DiskEvent::Progress(DiskProgress {
        scan_id: state.scan_id,
        stage: DiskStage::AnalyzingRoots,
        current: Some(root.to_string()),
        done: state.roots_done,
        total: state.total_roots,
        scanned_files: 0,
        elapsed_ms: elapsed_ms(&state.started),
        eta_ms: avg_root_ms.map(|avg| avg.saturating_mul(u64::from(remaining_roots))),
    }));

    let root_started = Instant::now();
    let root_for_worker = root.to_string();
    let token_for_worker = token.clone();
    let tx_for_progress = tx.clone();
    let scan_id = state.scan_id;
    let started = state.started;
    let roots_done = state.roots_done;
    let total_roots = state.total_roots;

    let analyzed = tokio::task::spawn_blocking(move || {
        analyze_tree_entries(&root_for_worker, &token_for_worker, |p| {
            let eta_ms = avg_root_ms
                .map(|avg| avg.saturating_mul(u64::from(total_roots.saturating_sub(roots_done))));
            let _ = tx_for_progress.try_send(DiskEvent::Progress(DiskProgress {
                scan_id,
                stage: DiskStage::AnalyzingRoots,
                current: Some(root_for_worker.clone()),
                done: roots_done,
                total: total_roots,
                scanned_files: p.scanned_files,
                elapsed_ms: elapsed_ms(&started),
                eta_ms,
            }));
        })
    })
    .await
    .unwrap_or_else(|e| {
        tracing::warn!("disk analyzer worker failed: {e}");
        HashMap::new()
    });

    if token.is_cancelled() {
        return false;
    }

    for (parent, mut children) in analyzed {
        let entry = state.folder_usage.entry(parent).or_default();
        if entry.is_empty() {
            sort_and_dedup_vec(&mut children);
            *entry = children;
        } else {
            entry.append(&mut children);
            sort_and_dedup_vec(entry);
        }
    }

    state.completed_ms_total = state
        .completed_ms_total
        .saturating_add(elapsed_ms(&root_started));
    state.completed_count = state.completed_count.saturating_add(1);
    state.roots_done = state.roots_done.saturating_add(1);

    let _ = tx.try_send(DiskEvent::Progress(DiskProgress {
        scan_id: state.scan_id,
        stage: DiskStage::AnalyzingRoots,
        current: Some(root.to_string()),
        done: state.roots_done,
        total: state.total_roots,
        scanned_files: 0,
        elapsed_ms: elapsed_ms(&state.started),
        eta_ms: estimate_eta_ms(
            state.completed_ms_total,
            state.completed_count,
            state.total_roots,
            state.roots_done,
        ),
    }));

    true
}

pub struct AnalyzeProgress {
    pub scanned_files: u64,
}

struct WorkQueue {
    pending: VecDeque<PathBuf>,
    active_workers: usize,
    finished: bool,
}

struct DirScanChunk {
    dir_path: PathBuf,
    direct_bytes: u64,
    files: Vec<FolderUsage>,
}

pub fn analyze_tree_entries(
    root: &str,
    token: &CancellationToken,
    mut on_progress: impl FnMut(AnalyzeProgress),
) -> HashMap<String, Vec<FolderUsage>> {
    if token.is_cancelled() {
        return HashMap::new();
    }

    let root = normalize_path(root);
    let root_path = PathBuf::from(&root);
    if !root_path.is_dir() {
        return HashMap::new();
    }

    let worker_count = std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .clamp(2, 8);

    let queue = Mutex::new(WorkQueue {
        pending: VecDeque::from([root_path.clone()]),
        active_workers: 0,
        finished: false,
    });
    let cvar = Condvar::new();
    let scanned_files = AtomicU64::new(0);
    let idle_workers = AtomicUsize::new(0);

    let worker_results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let root_ref = root.as_str();
            let queue_ref = &queue;
            let cvar_ref = &cvar;
            let scanned_ref = &scanned_files;
            let idle_ref = &idle_workers;
            handles.push(scope.spawn(move || {
                scan_worker_loop(root_ref, token, queue_ref, cvar_ref, scanned_ref, idle_ref)
            }));
        }

        // Report progress from the calling thread so `on_progress` needs no `Send`
        // and workers never contend on a progress mutex.
        let mut last_emit = Instant::now();
        loop {
            let guard = queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.finished || token.is_cancelled() {
                break;
            }
            let (guard, _) = cvar
                .wait_timeout(guard, Duration::from_millis(200))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let is_finished = guard.finished;
            drop(guard);

            if last_emit.elapsed() >= Duration::from_millis(450) {
                on_progress(AnalyzeProgress {
                    scanned_files: scanned_files.load(Ordering::Relaxed),
                });
                last_emit = Instant::now();
            }
            if is_finished {
                break;
            }
        }

        let mut all_chunks = Vec::new();
        for handle in handles {
            if let Ok(chunks) = handle.join() {
                all_chunks.push(chunks);
            }
        }
        all_chunks
    });

    on_progress(AnalyzeProgress {
        scanned_files: scanned_files.load(Ordering::Relaxed),
    });

    if token.is_cancelled() {
        return HashMap::new();
    }

    let total_dirs: usize = worker_results.iter().map(Vec::len).sum();
    let mut direct_dir_sizes: HashMap<PathBuf, u64> = HashMap::with_capacity(total_dirs + 1);
    let mut files_by_parent: HashMap<PathBuf, Vec<FolderUsage>> =
        HashMap::with_capacity(total_dirs);
    direct_dir_sizes.insert(root_path.clone(), 0);

    for chunks in worker_results {
        for chunk in chunks {
            direct_dir_sizes.insert(chunk.dir_path.clone(), chunk.direct_bytes);
            if !chunk.files.is_empty() {
                files_by_parent.insert(chunk.dir_path, chunk.files);
            }
        }
    }

    let total_dir_sizes = rollup_directory_sizes(&root_path, direct_dir_sizes);
    assemble_children_map(&root, &root_path, total_dir_sizes, files_by_parent)
}

fn scan_worker_loop(
    scan_root: &str,
    token: &CancellationToken,
    queue: &Mutex<WorkQueue>,
    cvar: &Condvar,
    scanned_files: &AtomicU64,
    idle_workers: &AtomicUsize,
) -> Vec<DirScanChunk> {
    let mut local_stack: Vec<PathBuf> = Vec::new();
    let mut local_results: Vec<DirScanChunk> = Vec::new();
    let mut is_active = false;

    loop {
        if token.is_cancelled() {
            let mut q = queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if is_active {
                q.active_workers = q.active_workers.saturating_sub(1);
            }
            q.finished = true;
            cvar.notify_all();
            return local_results;
        }

        let dir_path = if let Some(next) = local_stack.pop() {
            next
        } else {
            let mut q = queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if is_active {
                q.active_workers = q.active_workers.saturating_sub(1);
            }
            loop {
                if token.is_cancelled() || q.finished {
                    q.finished = true;
                    cvar.notify_all();
                    return local_results;
                }
                if let Some(next) = q.pending.pop_front() {
                    q.active_workers += 1;
                    is_active = true;
                    break next;
                }
                if q.active_workers == 0 {
                    q.finished = true;
                    cvar.notify_all();
                    return local_results;
                }
                idle_workers.fetch_add(1, Ordering::Relaxed);
                q = cvar
                    .wait(q)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                idle_workers.fetch_sub(1, Ordering::Relaxed);
            }
        };

        let (direct_bytes, files, mut subdirs, file_count) =
            scan_single_directory(scan_root, &dir_path, token);

        if file_count > 0 {
            scanned_files.fetch_add(file_count, Ordering::Relaxed);
        }
        local_results.push(DirScanChunk {
            dir_path,
            direct_bytes,
            files,
        });

        if subdirs.is_empty() {
            continue;
        }

        if idle_workers.load(Ordering::Relaxed) > 0
            && (!local_stack.is_empty() || subdirs.len() > 1)
        {
            let keep_local = if local_stack.is_empty() {
                subdirs.pop()
            } else {
                None
            };
            {
                let mut q = queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.pending.extend(subdirs);
                cvar.notify_all();
            }
            if let Some(kept) = keep_local {
                local_stack.push(kept);
            }
        } else {
            local_stack.extend(subdirs);
        }
    }
}

fn scan_single_directory(
    scan_root: &str,
    dir_path: &Path,
    token: &CancellationToken,
) -> (u64, Vec<FolderUsage>, Vec<PathBuf>, u64) {
    let Ok(read_dir) = std::fs::read_dir(dir_path) else {
        return (0, Vec::new(), Vec::new(), 0);
    };

    let dir_prefix = normalize_path(dir_path.to_string_lossy().as_ref());
    let mut direct_bytes = 0_u64;
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let mut file_count = 0_u64;

    for entry in read_dir.filter_map(Result::ok) {
        if token.is_cancelled() {
            break;
        }

        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let child_path = entry.path();
            if !should_skip_path(scan_root, &child_path) {
                subdirs.push(child_path);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }

        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let size = file_disk_usage_bytes(&metadata);
        direct_bytes = direct_bytes.saturating_add(size);
        file_count = file_count.saturating_add(1);

        let name = entry.file_name().to_string_lossy().into_owned();
        let full_path = if dir_prefix == "/" {
            format!("/{name}")
        } else {
            format!("{dir_prefix}/{name}")
        };
        files.push(FolderUsage {
            name,
            path: full_path,
            size,
            is_dir: false,
        });
    }

    (direct_bytes, files, subdirs, file_count)
}

fn rollup_directory_sizes(
    root_path: &Path,
    mut sizes: HashMap<PathBuf, u64>,
) -> HashMap<PathBuf, u64> {
    // Ensure intermediate ancestors exist so bottom-up aggregation reaches root_path.
    let existing: Vec<PathBuf> = sizes.keys().cloned().collect();
    for dir in existing {
        let mut cursor = dir.parent();
        while let Some(parent) = cursor {
            if !parent.starts_with(root_path) || sizes.contains_key(parent) {
                break;
            }
            sizes.insert(parent.to_path_buf(), 0);
            if parent == root_path {
                break;
            }
            cursor = parent.parent();
        }
    }

    let mut dirs_by_depth: Vec<(usize, PathBuf)> = sizes
        .keys()
        .filter(|dir| dir.as_path() != root_path)
        .map(|dir| (dir.components().count(), dir.clone()))
        .collect();
    dirs_by_depth.sort_by(|a, b| b.0.cmp(&a.0));

    for (_, dir) in dirs_by_depth {
        let size = sizes.get(&dir).copied().unwrap_or(0);
        if size == 0 {
            continue;
        }
        if let Some(parent) = dir.parent() {
            if parent.starts_with(root_path) {
                let entry = sizes.entry(parent.to_path_buf()).or_insert(0);
                *entry = entry.saturating_add(size);
            }
        }
    }

    sizes
}

fn assemble_children_map(
    root: &str,
    root_path: &Path,
    dir_sizes: HashMap<PathBuf, u64>,
    files_by_parent: HashMap<PathBuf, Vec<FolderUsage>>,
) -> HashMap<String, Vec<FolderUsage>> {
    let mut children_by_parent: HashMap<String, Vec<FolderUsage>> = HashMap::new();

    for (dir_path, size) in dir_sizes {
        if dir_path == root_path || size == 0 {
            continue;
        }
        let Some(parent) = dir_path
            .parent()
            .and_then(|v| v.to_str())
            .map(normalize_path)
        else {
            continue;
        };
        let dir_str = normalize_path(dir_path.to_string_lossy().as_ref());
        children_by_parent
            .entry(parent)
            .or_default()
            .push(FolderUsage {
                name: display_name(&dir_str),
                path: dir_str,
                size,
                is_dir: true,
            });
    }

    for (parent_path, mut files) in files_by_parent {
        let parent_str = normalize_path(parent_path.to_string_lossy().as_ref());
        children_by_parent
            .entry(parent_str)
            .or_default()
            .append(&mut files);
    }

    children_by_parent.entry(root.to_string()).or_default();
    children_by_parent
}

fn prune_nested_roots(roots: &[String]) -> Vec<String> {
    let mut sorted: Vec<String> = roots.iter().map(|r| normalize_path(r)).collect();
    sorted.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    sorted.dedup();

    let mut kept: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for root in sorted {
        let covered = kept
            .iter()
            .any(|parent| root == *parent || root.starts_with(&format!("{parent}/")));
        if !covered && seen.insert(root.clone()) {
            kept.push(root);
        }
    }
    kept
}

fn average_ms_per_root(completed_ms_total: u64, completed_count: u32) -> Option<u64> {
    if completed_count == 0 {
        None
    } else {
        Some(completed_ms_total / u64::from(completed_count))
    }
}

fn estimate_eta_ms(
    completed_ms_total: u64,
    completed_count: u32,
    total_roots: u32,
    roots_done: u32,
) -> Option<u64> {
    let avg = average_ms_per_root(completed_ms_total, completed_count)?;
    Some(avg.saturating_mul(u64::from(total_roots.saturating_sub(roots_done))))
}

fn file_disk_usage_bytes(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        let allocated = meta.blocks().saturating_mul(512);
        if allocated > 0 {
            allocated
        } else {
            meta.len()
        }
    }

    #[cfg(not(unix))]
    {
        meta.len()
    }
}

fn system_scan_roots(mode: ScanMode) -> Vec<String> {
    let mut roots = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        roots.push(normalize_path(&home));
    }
    if mode == ScanMode::Full {
        roots.push("/".to_string());
    }
    roots
}

fn should_skip_path(scan_root: &str, path: &Path) -> bool {
    if scan_root != "/" {
        return false;
    }

    let raw = path.to_string_lossy();
    let blocked = ["/proc", "/sys", "/dev", "/run", "/tmp"];
    blocked
        .iter()
        .any(|prefix| raw == *prefix || raw.starts_with(&format!("{prefix}/")))
}

fn sort_and_dedup_vec(children: &mut Vec<FolderUsage>) {
    children.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| b.is_dir.cmp(&a.is_dir))
            .then_with(|| a.path.cmp(&b.path))
    });
    children.dedup_by(|a, b| a.path == b.path && a.is_dir == b.is_dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_nested_roots_drops_children_already_under_parent() {
        let roots = vec![
            "/home/u/.cache/pip".into(),
            "/home/u".into(),
            "/var/cache/apt/archives".into(),
            "/home/u/.cargo/registry".into(),
        ];
        let pruned = prune_nested_roots(&roots);
        assert_eq!(pruned, vec!["/home/u", "/var/cache/apt/archives"]);
    }

    #[test]
    fn rollup_directory_sizes_aggregates_bottom_up() {
        let root = Path::new("/home/u");
        let mut direct = HashMap::new();
        direct.insert(PathBuf::from("/home/u"), 10);
        direct.insert(PathBuf::from("/home/u/a/b"), 100);
        direct.insert(PathBuf::from("/home/u/a/c"), 50);

        let rolled = rollup_directory_sizes(root, direct);
        assert_eq!(rolled.get(Path::new("/home/u/a/b")), Some(&100));
        assert_eq!(rolled.get(Path::new("/home/u/a")), Some(&150));
        assert_eq!(rolled.get(Path::new("/home/u")), Some(&160));
    }

    #[test]
    fn analyze_tree_entries_parallel_aggregates_nested_dirs() {
        let tmp = std::env::temp_dir().join(format!("packlens-disk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("sub_a/deep")).expect("create dirs");
        std::fs::create_dir_all(tmp.join("sub_b")).expect("create dirs");
        std::fs::write(tmp.join("root.bin"), vec![1_u8; 4096]).expect("write root file");
        std::fs::write(tmp.join("sub_a/deep/leaf.bin"), vec![2_u8; 8192]).expect("write leaf");
        std::fs::write(tmp.join("sub_b/other.bin"), vec![3_u8; 2048]).expect("write other");

        let token = CancellationToken::new();
        let root_str = normalize_path(tmp.to_string_lossy().as_ref());
        let mut last_count = 0_u64;
        let map = analyze_tree_entries(&root_str, &token, |p| last_count = p.scanned_files);

        let _ = std::fs::remove_dir_all(&tmp);

        assert_eq!(last_count, 3);
        let root_children = map.get(&root_str).expect("root children");
        assert!(root_children
            .iter()
            .any(|c| !c.is_dir && c.name == "root.bin" && c.size > 0));
        assert!(root_children
            .iter()
            .any(|c| c.is_dir && c.name == "sub_a" && c.size > 0));
        assert!(root_children
            .iter()
            .any(|c| c.is_dir && c.name == "sub_b" && c.size > 0));
    }
}
