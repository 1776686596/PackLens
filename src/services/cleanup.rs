use std::collections::HashSet;

use crate::adapters::cache::apt_cache::AptCacheAdapter;
use crate::adapters::cache::cargo_cache::CargoCacheAdapter;
use crate::adapters::cache::conda_cache::CondaCacheAdapter;
use crate::adapters::cache::docker_cache::DockerCacheAdapter;
use crate::adapters::cache::journal_cache::JournalCacheAdapter;
use crate::adapters::cache::log_cache::LogCacheAdapter;
use crate::adapters::cache::npm_cache::NpmCacheAdapter;
use crate::adapters::cache::pip_cache::PipCacheAdapter;
use crate::adapters::cache::snap_cache::SnapCacheAdapter;
use crate::adapters::BoxedCacheAdapter;
use crate::models::{CleanupSuggestion, RiskLevel};
use crate::subprocess::run_trusted_command;
use tokio::task::JoinSet;

pub struct CleanupEvent {
    pub scan_id: u64,
    pub total_sources: usize,
    pub source: String,
    pub suggestions: Vec<CleanupSuggestion>,
}

#[derive(Clone, Default)]
pub struct CleanupRunPlan {
    pub targets: Vec<CleanupSuggestion>,
    pub skipped_sudo: usize,
    pub moderate: usize,
}

pub enum CleanupRunEvent {
    Progress {
        current: usize,
        total: usize,
        cmd: String,
    },
    Failed {
        error: String,
    },
    Finished {
        ok: usize,
        failed: usize,
        skipped_sudo: usize,
    },
}

fn default_adapters() -> Vec<Box<dyn BoxedCacheAdapter>> {
    vec![
        Box::new(AptCacheAdapter),
        Box::new(PipCacheAdapter),
        Box::new(NpmCacheAdapter),
        Box::new(CondaCacheAdapter),
        Box::new(CargoCacheAdapter),
        Box::new(DockerCacheAdapter),
        Box::new(JournalCacheAdapter),
        Box::new(LogCacheAdapter),
        Box::new(SnapCacheAdapter),
    ]
}

pub async fn scan_all(
    tx: async_channel::Sender<CleanupEvent>,
    token: tokio_util::sync::CancellationToken,
    scan_id: u64,
) {
    let adapters = default_adapters();
    let total_sources = adapters.len();

    let mut tasks = JoinSet::new();

    for adapter in adapters {
        if token.is_cancelled() {
            tasks.abort_all();
            return;
        }

        let name = adapter.name().to_string();
        tasks.spawn(async move {
            tracing::info!("scanning cleanup suggestions: {name}");
            let suggestions = adapter.suggest_cleanups_boxed().await;
            (name, suggestions)
        });
    }

    while let Some(joined) = tasks.join_next().await {
        if token.is_cancelled() {
            tasks.abort_all();
            return;
        }

        let (source, suggestions) = match joined {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("cleanup scan join failed: {e}");
                continue;
            }
        };

        if token.is_cancelled() {
            tasks.abort_all();
            return;
        }

        let event = CleanupEvent {
            scan_id,
            total_sources,
            source,
            suggestions,
        };

        if tx.send(event).await.is_err() {
            return;
        }
    }
}

pub fn plan_cleanup_run(selected: &[CleanupSuggestion]) -> CleanupRunPlan {
    let mut targets = Vec::new();
    let mut skipped_sudo = 0usize;
    let mut moderate = 0usize;
    for s in selected {
        if matches!(s.risk_level, RiskLevel::Moderate) {
            moderate += 1;
        }
        if s.requires_sudo {
            skipped_sudo += 1;
            continue;
        }
        targets.push(s.clone());
    }
    CleanupRunPlan {
        targets,
        skipped_sudo,
        moderate,
    }
}

pub fn build_copy_text(suggestions: &[CleanupSuggestion], selected: &HashSet<String>) -> String {
    let mut lines: Vec<String> = suggestions
        .iter()
        .filter(|s| selected.contains(&s.command))
        .map(|s| {
            if s.requires_sudo {
                format!("sudo {}", s.command)
            } else {
                s.command.clone()
            }
        })
        .collect();
    lines.sort();
    lines.dedup();
    lines.join("\n")
}

pub async fn run_selected_cleanups(
    tx: async_channel::Sender<CleanupRunEvent>,
    plan: CleanupRunPlan,
) {
    let total = plan.targets.len();

    if total == 0 {
        let _ = tx
            .send(CleanupRunEvent::Finished {
                ok: 0,
                failed: 0,
                skipped_sudo: plan.skipped_sudo,
            })
            .await;
        return;
    }

    let mut ok = 0usize;
    let mut failed = 0usize;

    for (idx, s) in plan.targets.iter().enumerate() {
        let current = idx + 1;
        let cmd = s.command.clone();
        let _ = tx
            .send(CleanupRunEvent::Progress {
                current,
                total,
                cmd: cmd.clone(),
            })
            .await;

        let parts: Vec<&str> = cmd.split_whitespace().collect();
        if parts.is_empty() {
            failed += 1;
            continue;
        }
        let cmd_bin = parts[0];
        let args = &parts[1..];

        match run_trusted_command(cmd_bin, args, 600).await {
            Ok(_) => ok += 1,
            Err(e) => {
                failed += 1;
                let _ = tx
                    .send(CleanupRunEvent::Failed {
                        error: e.to_string(),
                    })
                    .await;
            }
        }
    }

    let _ = tx
        .send(CleanupRunEvent::Finished {
            ok,
            failed,
            skipped_sudo: plan.skipped_sudo,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_cleanup_run_skips_sudo_and_counts_risk() {
        let items = vec![
            CleanupSuggestion {
                description: "safe".into(),
                targets: Vec::new(),
                estimated_bytes: 2,
                command: "pip3 cache purge".into(),
                requires_sudo: false,
                risk_level: RiskLevel::Safe,
            },
            CleanupSuggestion {
                description: "sudo".into(),
                targets: Vec::new(),
                estimated_bytes: 4,
                command: "apt clean".into(),
                requires_sudo: true,
                risk_level: RiskLevel::Moderate,
            },
        ];

        let plan = plan_cleanup_run(&items);
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(plan.targets[0].command, "pip3 cache purge");
        assert_eq!(plan.skipped_sudo, 1);
        assert_eq!(plan.moderate, 1);
    }

    #[test]
    fn build_copy_text_adds_sudo_prefix() {
        let suggestions = vec![CleanupSuggestion {
            description: "a".into(),
            targets: Vec::new(),
            estimated_bytes: 1,
            command: "apt clean".into(),
            requires_sudo: true,
            risk_level: RiskLevel::Safe,
        }];
        let selected = HashSet::from(["apt clean".to_string()]);
        assert_eq!(build_copy_text(&suggestions, &selected), "sudo apt clean");
    }
}
