use crate::adapters::util::command_exists;
use crate::adapters::CacheAdapter;
use crate::models::{CacheInfo, CleanupSuggestion, RiskLevel};
use crate::util::dir_size_async;

pub struct CargoCacheAdapter;

impl CacheAdapter for CargoCacheAdapter {
    fn name(&self) -> &'static str {
        "cargo"
    }

    async fn list_caches(&self) -> Vec<CacheInfo> {
        let home = std::env::var("HOME").unwrap_or_default();
        let registry = format!("{home}/.cargo/registry");
        if !std::path::Path::new(&registry).exists() {
            return Vec::new();
        }
        vec![CacheInfo {
            name: "cargo registry cache".into(),
            path: registry,
        }]
    }

    async fn suggest_cleanups(&self) -> Vec<CleanupSuggestion> {
        if !cargo_cache_run_supported() {
            return Vec::new();
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let registry = format!("{home}/.cargo/registry");
        if !std::path::Path::new(&registry).exists() {
            return Vec::new();
        }
        let size = dir_size_async(registry.clone()).await;
        if size == 0 {
            return Vec::new();
        }
        let mut suggestions = Vec::new();
        if let Some(mut s) = CleanupSuggestion::new(
            "Auto-clean cargo registry cache".into(),
            size,
            "cargo cache --autoclean".into(),
            false,
            RiskLevel::Safe,
        ) {
            s.targets.push(registry);
            suggestions.push(s);
        }
        suggestions
    }
}

fn cargo_cache_run_supported() -> bool {
    cargo_cache_run_supported_with(command_exists("cargo"), command_exists("cargo-cache"))
}

fn cargo_cache_run_supported_with(has_cargo: bool, has_cargo_cache: bool) -> bool {
    has_cargo && has_cargo_cache
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_cache_command_requires_both_binaries() {
        assert!(!cargo_cache_run_supported_with(false, false));
        assert!(!cargo_cache_run_supported_with(true, false));
        assert!(!cargo_cache_run_supported_with(false, true));
        assert!(cargo_cache_run_supported_with(true, true));
    }
}
