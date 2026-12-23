use adw::prelude::*;
use std::sync::Once;

use crate::i18n::{pick, Language};
use crate::services::process_manager::{MemorySnapshot, ProcessIdentity, TerminateSignal};
use crate::util::{format_size, ratio_f64};

static PROCESS_STYLE_ONCE: Once = Once::new();

const PROCESS_PAGE_CSS: &str = r"
.pm-hero {
  padding: 12px 12px;
  border-radius: 16px;
  background: alpha(@accent_color, 0.095);
  border: 1px solid alpha(@accent_color, 0.18);
  box-shadow: 0 1px 2px alpha(@window_fg_color, 0.08);
}

.pm-hero-title {
  font-weight: 800;
  font-size: 1.18em;
}

.pm-hero-subtitle {
  opacity: 0.78;
  font-size: 0.95em;
}

.pm-card {
  padding: 10px 12px;
  border-radius: 14px;
  background: alpha(@window_fg_color, 0.035);
  border: 1px solid alpha(@window_fg_color, 0.08);
  box-shadow: 0 1px 2px alpha(@window_fg_color, 0.06);
}

.pm-card-title {
  opacity: 0.80;
  font-size: 0.92em;
}

.pm-card-value {
  font-weight: 760;
  font-size: 1.20em;
}

.pm-card-sub {
  opacity: 0.74;
  font-size: 0.92em;
}

.pm-chip {
  border-radius: 9999px;
  padding: 3px 10px;
  background: alpha(@window_fg_color, 0.030);
  border: 1px solid alpha(@window_fg_color, 0.10);
}

.pm-chip:checked {
  background: alpha(@accent_color, 0.22);
  border-color: alpha(@accent_color, 0.35);
}

.pm-badge {
  padding: 4px 10px;
  border-radius: 9999px;
  background: alpha(@accent_color, 0.11);
  border: 1px solid alpha(@accent_color, 0.18);
  font-size: 0.92em;
}

.pm-confirm {
  padding: 8px 10px;
  border-radius: 12px;
  background: alpha(@window_fg_color, 0.035);
  border: 1px solid alpha(@window_fg_color, 0.08);
}

.pm-footer {
  padding: 8px 10px;
  border-radius: 12px;
  background: alpha(@window_fg_color, 0.030);
  border: 1px solid alpha(@window_fg_color, 0.08);
}

.pm-usage-bar {
  min-width: 160px;
}

.pm-usage-bar trough,
.pm-usage-bar progress {
  min-height: 7px;
  border-radius: 999px;
}

.pm-usage-bar-high progress {
  background: #e95420;
}

.pm-usage-bar-mid progress {
  background: #f6ad55;
}

.pm-usage-bar-low progress {
  background: #4fd1c5;
}

.pm-row-rss {
  font-weight: 650;
}

.pm-process-row {
  padding: 6px 10px;
}

.pm-process-title {
  font-weight: 500;
}
";

pub(super) struct MetricCard {
    pub(super) container: gtk::Box,
    pub(super) badge: gtk::Label,
    pub(super) value: gtk::Label,
    pub(super) sub: gtk::Label,
    pub(super) bar: gtk::ProgressBar,
}

pub(super) fn ensure_process_style() {
    PROCESS_STYLE_ONCE.call_once(|| {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(PROCESS_PAGE_CSS);

        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

pub(super) fn build_metric_card(title: &str) -> MetricCard {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 6);
    container.add_css_class("pm-card");

    let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title_label = gtk::Label::new(Some(title));
    title_label.set_halign(gtk::Align::Start);
    title_label.add_css_class("pm-card-title");

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);

    let badge = gtk::Label::new(Some("-"));
    badge.add_css_class("pm-badge");

    head.append(&title_label);
    head.append(&spacer);
    head.append(&badge);

    let value = gtk::Label::new(Some("-"));
    value.set_halign(gtk::Align::Start);
    value.add_css_class("pm-card-value");

    let sub = gtk::Label::new(Some("-"));
    sub.set_halign(gtk::Align::Start);
    sub.add_css_class("pm-card-sub");

    let bar = gtk::ProgressBar::new();
    bar.add_css_class("pm-usage-bar");

    container.append(&head);
    container.append(&value);
    container.append(&sub);
    container.append(&bar);

    MetricCard {
        container,
        badge,
        value,
        sub,
        bar,
    }
}

pub(super) fn update_overview_cards(
    mem: &MetricCard,
    swap: &MetricCard,
    m: &MemorySnapshot,
    lang: Language,
) {
    if let (Some(total), Some(avail)) = (m.mem_total, m.mem_available) {
        if total > 0 {
            let used = total.saturating_sub(avail);
            let fraction = ratio_f64(used, total);
            mem.value.set_label(&format!("{:.0}%", fraction * 100.0));
            mem.sub.set_label(&format_memory_overview(m, lang));
            mem.badge
                .set_label(usage_level_label(lang, fraction, 0.85, 0.70));
            set_pm_usage_bar(&mem.bar, fraction, 0.85, 0.70);
        } else {
            reset_metric_card(mem, 0.85, 0.70);
        }
    } else {
        reset_metric_card(mem, 0.85, 0.70);
    }

    match m.swap_total {
        Some(total) if total > 0 => {
            let used = m.swap_used().unwrap_or(0);
            let fraction = ratio_f64(used, total);
            swap.value.set_label(&format!("{:.0}%", fraction * 100.0));
            swap.sub.set_label(&format_swap_overview(m));
            swap.badge
                .set_label(usage_level_label(lang, fraction, 0.50, 0.25));
            set_pm_usage_bar(&swap.bar, fraction, 0.50, 0.25);
        }
        Some(_) => {
            swap.value.set_label(pick(lang, "未启用", "Disabled"));
            swap.sub
                .set_label(pick(lang, "系统未配置交换分区", "No swap configured"));
            swap.badge.set_label(pick(lang, "关闭", "Off"));
            set_pm_usage_bar(&swap.bar, 0.0, 0.50, 0.25);
        }
        None => reset_metric_card(swap, 0.50, 0.25),
    }
}

fn reset_metric_card(card: &MetricCard, high: f64, mid: f64) {
    card.value.set_label("-");
    card.sub.set_label("-");
    card.badge.set_label("-");
    set_pm_usage_bar(&card.bar, 0.0, high, mid);
}

pub(super) fn set_pm_usage_bar(
    bar: &gtk::ProgressBar,
    fraction: f64,
    high_threshold: f64,
    mid_threshold: f64,
) {
    let fraction = fraction.clamp(0.0, 1.0);
    bar.set_show_text(false);
    bar.set_fraction(fraction);

    bar.remove_css_class("pm-usage-bar-high");
    bar.remove_css_class("pm-usage-bar-mid");
    bar.remove_css_class("pm-usage-bar-low");

    if fraction >= high_threshold {
        bar.add_css_class("pm-usage-bar-high");
    } else if fraction >= mid_threshold {
        bar.add_css_class("pm-usage-bar-mid");
    } else {
        bar.add_css_class("pm-usage-bar-low");
    }
}

pub(super) fn boost_button_sensitive(
    scan_in_progress: bool,
    terminate_in_progress: bool,
    process_count: usize,
) -> bool {
    !scan_in_progress && !terminate_in_progress && process_count > 0
}

pub(super) fn confirm_text(
    targets: &[ProcessIdentity],
    signal: TerminateSignal,
    lang: Language,
) -> String {
    let count = targets.len();
    let sig = match signal {
        TerminateSignal::Term => "SIGTERM",
        TerminateSignal::Kill => "SIGKILL",
    };
    match lang {
        Language::ZhCn => {
            format!("将对 {count} 个进程发送 {sig}。\n可能导致未保存数据丢失，确定继续吗？")
        }
        Language::En => {
            format!("Send {sig} to {count} process(es).\nUnsaved data may be lost. Continue?")
        }
    }
}

pub(super) fn scope_toggle_label(lang: Language, show_all: bool) -> &'static str {
    match (lang, show_all) {
        (Language::ZhCn, false) => "显示全部",
        (Language::ZhCn, true) => "仅可结束",
        (Language::En, false) => "Show all",
        (Language::En, true) => "Terminatable only",
    }
}

fn usage_level_label(
    lang: Language,
    fraction: f64,
    high_threshold: f64,
    mid_threshold: f64,
) -> &'static str {
    if fraction >= high_threshold {
        pick(lang, "压力高", "High")
    } else if fraction >= mid_threshold {
        pick(lang, "压力中", "Medium")
    } else {
        pick(lang, "压力低", "Low")
    }
}

fn format_memory_overview(m: &MemorySnapshot, lang: Language) -> String {
    let used = m.mem_used().map_or_else(|| "-".into(), format_size);
    let total = m.mem_total.map_or_else(|| "-".into(), format_size);
    let avail = m.mem_available.map_or_else(|| "-".into(), format_size);

    match lang {
        Language::ZhCn => format!("{used} / {total} · 可用 {avail}"),
        Language::En => format!("{used} / {total} · avail {avail}"),
    }
}

fn format_swap_overview(m: &MemorySnapshot) -> String {
    let used = m.swap_used().map_or_else(|| "-".into(), format_size);
    let total = m.swap_total.map_or_else(|| "-".into(), format_size);
    format!("{used} / {total}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_button_stays_disabled_while_refresh_scan_is_running() {
        assert!(!boost_button_sensitive(true, false, 1));
        assert!(!boost_button_sensitive(false, true, 1));
        assert!(boost_button_sensitive(false, false, 1));
        assert!(!boost_button_sensitive(false, false, 0));
    }
}
