use crate::adapters::util::command_exists;
use crate::adapters::CacheAdapter;
use crate::models::{CacheInfo, CleanupSuggestion, RiskLevel};
use crate::subprocess::run_command;
use crate::util::dir_size_async;

pub struct PipCacheAdapter;

impl CacheAdapter for PipCacheAdapter {
    fn name(&self) -> &'static str {
        "pip"
    }

    async fn list_caches(&self) -> Vec<CacheInfo> {
        if !command_exists("pip3") {
            return Vec::new();
        }
        let Some(path) = pip_cache_dir().await else {
            return Vec::new();
        };
        if !std::path::Path::new(&path).exists() {
            return Vec::new();
        }
        vec![CacheInfo {
            name: "pip cache".into(),
            path,
        }]
    }

    async fn suggest_cleanups(&self) -> Vec<CleanupSuggestion> {
        if !command_exists("pip3") {
            return Vec::new();
        }
        let Some(path) = pip_cache_dir().await else {
            return Vec::new();
        };
        if !std::path::Path::new(&path).exists() {
            return Vec::new();
        }
        let size = dir_size_async(path.clone()).await;
        if size == 0 {
            return Vec::new();
        }
        let mut suggestions = Vec::new();
        if let Some(mut s) = CleanupSuggestion::new(
            "Purge pip download cache".into(),
            size,
            "pip3 cache purge".into(),
            false,
            RiskLevel::Safe,
        ) {
            s.targets.push(path);
            suggestions.push(s);
        }
        suggestions
    }
}

async fn pip_cache_dir() -> Option<String> {
    run_command("pip3", &["cache", "dir"], 5)
        .await
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|p| !p.is_empty())
}
