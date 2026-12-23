use std::fmt::Write as _;

use crate::i18n::{pick, Language};
use crate::models::{CleanupSuggestion, RiskLevel};
use crate::services::cleanup::CleanupRunPlan;
use crate::util::format_size;

pub(super) fn format_confirm_info(plan: &CleanupRunPlan, lang: Language) -> String {
    let total_bytes: u64 = plan.targets.iter().map(|s| s.estimated_bytes).sum();
    let count = plan.targets.len();

    let mut info = match lang {
        Language::ZhCn => format!(
            "将执行 {count} 项清理（预计释放 {}）",
            format_size(total_bytes)
        ),
        Language::En => format!(
            "Run {count} cleanup(s) (est. free {})",
            format_size(total_bytes)
        ),
    };
    if plan.moderate > 0 {
        match lang {
            Language::ZhCn => {
                let _ = write!(info, " · 中等风险 {}", plan.moderate);
            }
            Language::En => {
                let _ = write!(info, " · moderate {}", plan.moderate);
            }
        }
    }
    if plan.skipped_sudo > 0 {
        match lang {
            Language::ZhCn => {
                let _ = write!(info, " · 需 sudo 将跳过 {}", plan.skipped_sudo);
            }
            Language::En => {
                let _ = write!(info, " · skipped sudo {}", plan.skipped_sudo);
            }
        }
    }
    info
}

pub(super) fn suggestion_subtitle(s: &CleanupSuggestion, lang: Language) -> String {
    let risk = match (lang, s.risk_level) {
        (Language::ZhCn, RiskLevel::Safe) => "风险：安全",
        (Language::ZhCn, RiskLevel::Moderate) => "风险：中等",
        (Language::En, RiskLevel::Safe) => "Risk: safe",
        (Language::En, RiskLevel::Moderate) => "Risk: moderate",
    };
    let sudo = if s.requires_sudo {
        pick(lang, "需要 sudo", "Requires sudo")
    } else {
        pick(lang, "无需 sudo", "No sudo")
    };
    let mut subtitle = match lang {
        Language::ZhCn => format!(
            "预计释放 {} · {risk} · {sudo}",
            format_size(s.estimated_bytes)
        ),
        Language::En => format!(
            "Est. free {} · {risk} · {sudo}",
            format_size(s.estimated_bytes)
        ),
    };

    let cmd_text = if s.requires_sudo {
        format!("sudo {}", s.command)
    } else {
        s.command.clone()
    };
    match lang {
        Language::ZhCn => {
            let _ = write!(subtitle, " · 命令：{cmd_text}");
        }
        Language::En => {
            let _ = write!(subtitle, " · Cmd: {cmd_text}");
        }
    }

    if !s.targets.is_empty() {
        let target_text = s
            .targets
            .iter()
            .map(|t| display_path(t))
            .collect::<Vec<_>>()
            .join(", ");
        match lang {
            Language::ZhCn => {
                let _ = write!(subtitle, " · 清理：{target_text}");
            }
            Language::En => {
                let _ = write!(subtitle, " · Target: {target_text}");
            }
        }
    }

    if lang == Language::ZhCn && s.command == "pip3 cache purge" {
        if let Some(first) = s.targets.first() {
            let p = display_path(first);
            if !p.is_empty() {
                let _ = write!(subtitle, " · 等效：rm -r {p}");
            }
        }
    }

    subtitle
}

pub(super) fn suggestion_title(s: &CleanupSuggestion, lang: Language) -> String {
    match lang {
        Language::ZhCn => suggestion_title_zh(s),
        Language::En => s.description.clone(),
    }
}

fn suggestion_title_zh(s: &CleanupSuggestion) -> String {
    match s.command.as_str() {
        "apt clean" => "清理 apt 缓存".into(),
        "apt autoremove --purge" => "清理无用 apt 包（autoremove）".into(),
        "pip3 cache purge" => "清理 pip 缓存".into(),
        "npm cache clean --force" => "清理 npm 缓存".into(),
        "conda clean --all -y" => "清理 conda 缓存".into(),
        "cargo cache --autoclean" => "清理 cargo registry 缓存".into(),
        "docker system prune -f" => "清理 Docker 未使用数据".into(),
        "docker system prune -a --volumes" => "深度清理 Docker（含 volumes）".into(),
        "journalctl --vacuum-time=7d" => "清理 journal 日志（保留 7 天）".into(),
        "journalctl --vacuum-size=200M" => "清理 journal 日志（限制 200MB）".into(),
        _ => {
            if s.command.starts_with("truncate -s 0 /var/log/") {
                if let Some(p) = s.targets.first() {
                    return format!("清空日志文件：{}", display_path(p));
                }
                return "清空日志文件".into();
            }
            if s.command.starts_with("snap remove ") {
                let parts: Vec<&str> = s.command.split_whitespace().collect();
                if parts.len() == 5 && parts[3] == "--revision" {
                    return format!("删除已禁用的 snap 旧版本：{}（rev {}）", parts[2], parts[4]);
                }
                return "清理 snap 旧版本".into();
            }
            s.description.clone()
        }
    }
}

pub(super) fn suggestion_tooltip(s: &CleanupSuggestion, lang: Language) -> String {
    let mut lines = Vec::new();
    lines.push(suggestion_title(s, lang));

    let cmd = if s.requires_sudo {
        format!("sudo {}", s.command)
    } else {
        s.command.clone()
    };
    lines.push(match lang {
        Language::ZhCn => format!("命令：{cmd}"),
        Language::En => format!("Cmd: {cmd}"),
    });

    if !s.targets.is_empty() {
        let target_text = s
            .targets
            .iter()
            .map(|t| display_path(t))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(match lang {
            Language::ZhCn => format!("清理：{target_text}"),
            Language::En => format!("Target: {target_text}"),
        });
    }

    lines.join("\n")
}

fn display_path(path: &str) -> String {
    let p = path.trim();
    if p.is_empty() {
        return String::new();
    }

    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() && p.starts_with(&home) {
        let rest = p.trim_start_matches(&home);
        if rest.is_empty() {
            return "~".into();
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    p.to_string()
}
