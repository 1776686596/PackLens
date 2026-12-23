use std::collections::{HashMap, HashSet};

use crate::i18n::{pick, Language};
use crate::services::disk;
use crate::util::{display_name, normalize_path};

#[derive(Clone)]
pub(super) struct DiskDataset {
    pub(super) children_map: HashMap<String, Vec<disk::FolderUsage>>,
    pub(super) roots: Vec<String>,
    pub(super) root_labels: HashMap<String, String>,
}

impl DiskDataset {
    pub(super) fn from_snapshot(snapshot: disk::DiskSnapshot, lang: Language) -> Option<Self> {
        if snapshot.folder_usage.is_empty() || snapshot.folder_usage.values().all(Vec::is_empty) {
            return None;
        }

        let mut roots = snapshot.roots;
        roots.sort();
        roots.dedup();

        let mut root_labels: HashMap<String, String> = snapshot
            .caches
            .iter()
            .map(|cache| (normalize_path(&cache.path), cache.name.clone()))
            .collect();

        root_labels
            .entry("/".to_string())
            .or_insert_with(|| pick(lang, "完整文件系统", "Full Filesystem").to_string());
        if let Ok(home) = std::env::var("HOME") {
            let home_key = normalize_path(&home);
            root_labels
                .entry(home_key)
                .or_insert_with(|| pick(lang, "用户主目录", "Home Directory").to_string());
        }

        Some(Self {
            children_map: snapshot.folder_usage,
            roots,
            root_labels,
        })
    }

    pub(super) fn child_count(&self, path: &str) -> Option<usize> {
        self.children_map.get(&normalize_path(path)).map(Vec::len)
    }

    pub(super) fn contains_path(&self, path: &str) -> bool {
        path == "/"
            || self.children_map.contains_key(path)
            || self.roots.iter().any(|root| root == path)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EntryFilter {
    All,
    Dirs,
    Files,
}

impl EntryFilter {
    pub(super) fn label(self, lang: Language) -> &'static str {
        match self {
            Self::All => pick(lang, "全部", "All"),
            Self::Dirs => pick(lang, "仅目录", "Dirs"),
            Self::Files => pick(lang, "仅文件", "Files"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EntrySort {
    SizeDesc,
    SizeAsc,
    NameAsc,
    NameDesc,
}

impl EntrySort {
    pub(super) fn label(self, lang: Language) -> &'static str {
        match self {
            Self::SizeDesc => pick(lang, "占用↓", "Size ↓"),
            Self::SizeAsc => pick(lang, "占用↑", "Size ↑"),
            Self::NameAsc => pick(lang, "名称A→Z", "Name A→Z"),
            Self::NameDesc => pick(lang, "名称Z→A", "Name Z→A"),
        }
    }

    pub(super) fn toggle_name(self) -> Self {
        match self {
            Self::NameAsc => Self::NameDesc,
            _ => Self::NameAsc,
        }
    }

    pub(super) fn toggle_size(self) -> Self {
        match self {
            Self::SizeDesc => Self::SizeAsc,
            _ => Self::SizeDesc,
        }
    }
}

pub(super) fn collect_children(dataset: &DiskDataset, root: &str) -> Vec<disk::FolderUsage> {
    let normalized_root = normalize_path(root);

    if normalized_root == "/" {
        return dataset
            .roots
            .iter()
            .map(|root_path| {
                let size = dataset
                    .children_map
                    .get(root_path)
                    .map_or(0, |children| children.iter().map(|item| item.size).sum());

                let name = dataset
                    .root_labels
                    .get(root_path)
                    .cloned()
                    .unwrap_or_else(|| display_name(root_path));

                disk::FolderUsage {
                    name,
                    path: root_path.clone(),
                    size,
                    is_dir: true,
                }
            })
            .collect();
    }

    if let Some(children) = dataset.children_map.get(&normalized_root) {
        return children.clone();
    }

    // 兜底：当用户通过面包屑跳到“未扫描的中间目录”（例如 /home、/var）时，
    // children_map 里可能不存在该 key。这里根据扫描 roots 补齐一层“虚拟子目录”，
    // 让用户能继续下钻到已扫描的根目录，避免界面看起来空白。
    collect_virtual_children(&dataset.children_map, &dataset.roots, &normalized_root)
}

fn collect_virtual_children(
    children_map: &HashMap<String, Vec<disk::FolderUsage>>,
    roots: &[String],
    root: &str,
) -> Vec<disk::FolderUsage> {
    if root == "/" {
        return Vec::new();
    }

    let prefix = format!("{root}/");
    let mut child_paths: HashSet<String> = HashSet::new();

    for scan_root in roots {
        if scan_root == root || !scan_root.starts_with(&prefix) {
            continue;
        }

        let rest = &scan_root[prefix.len()..];
        let Some(segment) = rest.split('/').next().filter(|s| !s.is_empty()) else {
            continue;
        };

        child_paths.insert(format!("{root}/{segment}"));
    }

    let mut out: Vec<disk::FolderUsage> = child_paths
        .into_iter()
        .map(|child_path| {
            let size = children_map.get(&child_path).map_or_else(
                || infer_virtual_size(children_map, roots, &child_path),
                |children| children.iter().map(|item| item.size).sum(),
            );

            disk::FolderUsage {
                name: display_name(&child_path),
                path: child_path,
                size,
                is_dir: true,
            }
        })
        .collect();

    // 确保稳定顺序，避免 UI 频繁抖动（后续仍会按用户选择的排序方式重排）。
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn infer_virtual_size(
    children_map: &HashMap<String, Vec<disk::FolderUsage>>,
    roots: &[String],
    path: &str,
) -> u64 {
    let prefix = format!("{path}/");
    let mut candidates: Vec<&String> = roots
        .iter()
        .filter(|root| root.as_str() == path || root.starts_with(&prefix))
        .collect();
    candidates.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));

    // 去掉“被更短 root 覆盖”的子 root，避免大小推断时重复计数。
    let mut selected: Vec<&String> = Vec::new();
    for candidate in candidates {
        let candidate_path = candidate.as_str();
        if selected.iter().any(|picked| {
            let picked = picked.as_str();
            candidate_path == picked || candidate_path.starts_with(&format!("{picked}/"))
        }) {
            continue;
        }
        selected.push(candidate);
    }

    selected
        .iter()
        .filter_map(|root| children_map.get(*root))
        .map(|children| children.iter().map(|item| item.size).sum::<u64>())
        .sum()
}

pub(super) fn choose_up_target(current_path: &str, dataset: Option<&DiskDataset>) -> String {
    let current = normalize_path(current_path);
    if current == "/" {
        return "/".to_string();
    }

    let Some(dataset) = dataset else {
        return parent_path(&current);
    };

    if dataset.roots.iter().any(|root| root == &current) {
        return "/".to_string();
    }

    let mut candidate = parent_path(&current);
    while candidate != "/" {
        if dataset.children_map.contains_key(&candidate)
            || dataset.roots.iter().any(|root| root == &candidate)
        {
            return candidate;
        }
        candidate = parent_path(&candidate);
    }

    "/".to_string()
}

pub(super) fn parent_path(path: &str) -> String {
    std::path::Path::new(path)
        .parent()
        .and_then(|v| v.to_str())
        .map_or_else(|| "/".to_string(), normalize_path)
}

pub(super) fn breadcrumb_segments(path: &str, lang: Language) -> Vec<(String, String)> {
    let normalized = normalize_path(path);
    let mut out = vec![(pick(lang, "根目录", "Root").to_string(), "/".to_string())];
    if normalized == "/" {
        return out;
    }

    let mut cursor = String::new();
    for segment in normalized.trim_start_matches('/').split('/') {
        if segment.is_empty() {
            continue;
        }
        cursor.push('/');
        cursor.push_str(segment);
        out.push((segment.to_string(), cursor.clone()));
    }

    out
}

pub(super) fn filter_children(
    items: &[disk::FolderUsage],
    filter: EntryFilter,
) -> Vec<disk::FolderUsage> {
    items
        .iter()
        .filter(|item| match filter {
            EntryFilter::All => true,
            EntryFilter::Dirs => item.is_dir,
            EntryFilter::Files => !item.is_dir,
        })
        .cloned()
        .collect()
}

pub(super) fn sort_children(items: &mut [disk::FolderUsage], sort: EntrySort) {
    match sort {
        EntrySort::SizeDesc => {
            items.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
        }
        EntrySort::SizeAsc => {
            items.sort_by(|a, b| a.size.cmp(&b.size).then_with(|| a.name.cmp(&b.name)));
        }
        EntrySort::NameAsc => {
            items.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| b.size.cmp(&a.size))
            });
        }
        EntrySort::NameDesc => {
            items.sort_by(|a, b| {
                b.name
                    .to_lowercase()
                    .cmp(&a.name.to_lowercase())
                    .then_with(|| b.size.cmp(&a.size))
            });
        }
    }
}

pub(super) fn compact_path_for_label(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars || max_chars < 10 {
        return path.to_string();
    }

    let keep_head = max_chars / 2 - 2;
    let keep_tail = max_chars.saturating_sub(keep_head + 1);
    let head: String = chars.iter().take(keep_head).collect();
    let tail: String = chars
        .iter()
        .rev()
        .take(keep_tail)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

pub(super) fn open_target_path(path: &str, is_dir: bool) -> String {
    if is_dir {
        normalize_path(path)
    } else {
        parent_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, path: &str, size: u64, is_dir: bool) -> disk::FolderUsage {
        disk::FolderUsage {
            name: name.into(),
            path: path.into(),
            size,
            is_dir,
        }
    }

    #[test]
    fn breadcrumb_segments_splits_nested_path() {
        let segs = breadcrumb_segments("/home/u/.cache", Language::En);
        assert_eq!(
            segs,
            vec![
                ("Root".into(), "/".into()),
                ("home".into(), "/home".into()),
                ("u".into(), "/home/u".into()),
                (".cache".into(), "/home/u/.cache".into()),
            ]
        );
    }

    #[test]
    fn infer_virtual_size_avoids_double_counting_nested_roots() {
        let mut children_map = HashMap::new();
        children_map.insert(
            "/home/u".into(),
            vec![entry(".cache", "/home/u/.cache", 100, true)],
        );
        children_map.insert(
            "/home/u/.cache".into(),
            vec![entry("pip", "/home/u/.cache/pip", 100, true)],
        );
        let roots = vec!["/home/u".into(), "/home/u/.cache".into()];

        let virtual_children = collect_virtual_children(&children_map, &roots, "/home");
        assert_eq!(virtual_children.len(), 1);
        assert_eq!(virtual_children[0].path, "/home/u");
        assert_eq!(virtual_children[0].size, 100);
    }

    #[test]
    fn choose_up_target_jumps_root_from_scan_root() {
        let dataset = DiskDataset {
            children_map: HashMap::new(),
            roots: vec!["/home/u".into()],
            root_labels: HashMap::new(),
        };
        assert_eq!(choose_up_target("/home/u", Some(&dataset)), "/");
    }
}
