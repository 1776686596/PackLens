use crate::adapters::util::command_exists;
use crate::adapters::CacheAdapter;
use crate::models::{CacheInfo, CleanupSuggestion, RiskLevel};
use crate::util::dir_size_async;

pub struct CondaCacheAdapter;

impl CacheAdapter for CondaCacheAdapter {
    fn name(&self) -> &'static str {
        "conda"
    }

    async fn list_caches(&self) -> Vec<CacheInfo> {
        if !command_exists("conda") {
            return Vec::new();
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let paths = [
            format!("{home}/anaconda3/pkgs"),
            format!("{home}/miniconda3/pkgs"),
        ];
        paths
            .into_iter()
            .filter_map(|path| {
                if !std::path::Path::new(&path).exists() {
                    return None;
                }
                Some(CacheInfo {
                    name: "conda package cache".into(),
                    path,
                })
            })
            .collect()
    }

    async fn suggest_cleanups(&self) -> Vec<CleanupSuggestion> {
        if !command_exists("conda") {
            return Vec::new();
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let mut total: u64 = 0;
        let mut targets: Vec<String> = Vec::new();
        for path in [
            format!("{home}/anaconda3/pkgs"),
            format!("{home}/miniconda3/pkgs"),
        ] {
            if std::path::Path::new(&path).exists() {
                total = total.saturating_add(dir_size_async(path.clone()).await);
                targets.push(path);
            }
        }
        if total == 0 {
            return Vec::new();
        }
        let mut suggestions = Vec::new();
        if let Some(mut s) = CleanupSuggestion::new(
            "Clean conda package cache and tarballs".into(),
            total,
            "conda clean --all -y".into(),
            false,
            RiskLevel::Safe,
        ) {
            s.targets = targets;
            suggestions.push(s);
        }
        suggestions
    }
}
