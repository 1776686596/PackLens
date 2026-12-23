use crate::adapters::util::command_exists;
use crate::adapters::CacheAdapter;
use crate::models::{CacheInfo, CleanupSuggestion, RiskLevel};
use crate::subprocess::run_command;
use crate::util::dir_size_async;

pub struct NpmCacheAdapter;

impl CacheAdapter for NpmCacheAdapter {
    fn name(&self) -> &'static str {
        "npm"
    }

    async fn list_caches(&self) -> Vec<CacheInfo> {
        if !command_exists("npm") {
            return Vec::new();
        }
        let Some(path) = npm_cache_dir().await else {
            return Vec::new();
        };
        if !std::path::Path::new(&path).exists() {
            return Vec::new();
        }
        vec![CacheInfo {
            name: "npm cache".into(),
            path,
        }]
    }

    async fn suggest_cleanups(&self) -> Vec<CleanupSuggestion> {
        if !command_exists("npm") {
            return Vec::new();
        }
        let Some(path) = npm_cache_dir().await else {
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
            "Clean npm cache".into(),
            size,
            "npm cache clean --force".into(),
            false,
            RiskLevel::Moderate,
        ) {
            s.targets.push(path);
            suggestions.push(s);
        }
        suggestions
    }
}

async fn npm_cache_dir() -> Option<String> {
    run_command("npm", &["config", "get", "cache"], 5)
        .await
        .ok()
        .map(|o| o.stdout.trim().to_string())
        .filter(|p| !p.is_empty())
}
