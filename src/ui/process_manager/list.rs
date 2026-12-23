use adw::prelude::*;
use gtk::glib;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::i18n::{pick, Language};
use crate::services::process_manager::{self, ProcessInfo};
use crate::util::{format_size, percent_f64, ratio_f64};

use super::overview::set_pm_usage_bar;
use super::ProcessPage;

pub(super) fn create_process_list_box() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list
}

pub(super) fn render_process_list(page: &Rc<ProcessPage>, expected_seq: u64) {
    let query = page.query.borrow().clone();
    let show_all = page.show_all.get();
    let current_uid = page.current_uid;
    let self_pid = page.self_pid;
    let mem_total = page.memory.borrow().mem_total;

    let mut filtered: Vec<ProcessInfo> = page
        .processes
        .borrow()
        .iter()
        .filter(|p| matches_query(p, &query))
        .filter(|p| show_all || process_manager::can_terminate(current_uid, self_pid, p))
        .cloned()
        .collect();

    filtered.sort_by(|a, b| match (a.rss_bytes, b.rss_bytes) {
        (Some(a_s), Some(b_s)) => b_s.cmp(&a_s),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.pid.cmp(&b.pid),
    });

    let max_rss = filtered
        .iter()
        .filter_map(|p| p.rss_bytes)
        .max()
        .unwrap_or(0);
    let queue = Rc::new(RefCell::new(VecDeque::from(filtered)));
    let next_list = create_process_list_box();

    // 不立即清空旧列表，避免刷新时出现短暂白屏。等新列表渲染完成后再原子替换。
    let weak = Rc::downgrade(page);
    glib::idle_add_local(move || {
        const CHUNK_SIZE: usize = 120;

        let Some(page) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if page.render_seq.get() != expected_seq {
            return glib::ControlFlow::Break;
        }

        let mut q = queue.borrow_mut();
        for _ in 0..CHUNK_SIZE {
            let Some(p) = q.pop_front() else {
                drop(q);
                page.scrolled.set_child(Some(&next_list));
                *page.list_holder.borrow_mut() = next_list.clone();
                page.update_summary();
                return glib::ControlFlow::Break;
            };

            let row = build_process_row(&page, &p, mem_total, max_rss);
            next_list.append(&row);
        }

        glib::ControlFlow::Continue
    });
}

fn build_process_row(
    page: &Rc<ProcessPage>,
    p: &ProcessInfo,
    mem_total: Option<u64>,
    max_rss: u64,
) -> adw::ActionRow {
    let allowed = process_manager::can_terminate(page.current_uid, page.self_pid, p);

    let title_text = glib::markup_escape_text(&format!("{} (PID {})", p.name, p.pid));
    let subtitle_text = glib::markup_escape_text(&process_subtitle(p, allowed, page.lang));
    let row = adw::ActionRow::builder()
        .title(title_text)
        .subtitle(subtitle_text)
        .build();
    row.set_tooltip_text(p.cmdline.as_deref());

    let check = gtk::CheckButton::new();
    check.set_valign(gtk::Align::Center);
    check.set_sensitive(allowed);
    check.set_active(page.selection.borrow().contains(&p.pid));
    row.add_prefix(&check);

    let icon_name = p
        .icon_name
        .as_deref()
        .unwrap_or("application-x-executable-symbolic");
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(20);
    icon.set_valign(gtk::Align::Center);
    row.add_prefix(&icon);

    let suffix_box = build_rss_suffix(p.rss_bytes, mem_total, max_rss);
    row.add_suffix(&suffix_box);

    if !allowed {
        row.add_css_class("dim-label");
    }

    let pid = p.pid;
    let weak = Rc::downgrade(page);
    check.connect_toggled(move |btn| {
        let Some(page) = weak.upgrade() else {
            return;
        };
        if btn.is_active() {
            page.selection.borrow_mut().insert(pid);
        } else {
            page.selection.borrow_mut().remove(&pid);
        }
        page.update_summary();
    });

    if allowed {
        row.set_activatable(true);
        let check = check.clone();
        row.connect_activated(move |_| {
            check.set_active(!check.is_active());
        });
    }

    row
}

fn build_rss_suffix(rss_bytes: Option<u64>, mem_total: Option<u64>, max_rss: u64) -> gtk::Box {
    let suffix_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
    suffix_box.set_halign(gtk::Align::End);

    let top_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top_line.set_halign(gtk::Align::End);

    let share_text = match (mem_total, rss_bytes) {
        (Some(total), Some(rss)) if total > 0 => {
            let pct = percent_f64(rss, total);
            if pct < 0.1 {
                "<0.1%".to_string()
            } else {
                format!("{pct:.1}%")
            }
        }
        _ => "-".to_string(),
    };
    let share_label = gtk::Label::new(Some(&share_text));
    share_label.add_css_class("caption");
    share_label.add_css_class("dim-label");

    let rss_label = gtk::Label::new(Some(&rss_bytes.map_or_else(|| "-".into(), format_size)));
    rss_label.add_css_class("pm-row-rss");
    rss_label.add_css_class("monospace");
    rss_label.set_xalign(1.0);

    top_line.append(&share_label);
    top_line.append(&rss_label);

    let usage_bar = gtk::ProgressBar::new();
    usage_bar.add_css_class("pm-usage-bar");
    let fraction = match (rss_bytes, max_rss) {
        (Some(rss), max) if max > 0 => ratio_f64(rss, max).clamp(0.0, 1.0),
        _ => 0.0,
    };
    set_pm_usage_bar(&usage_bar, fraction, 0.66, 0.33);

    suffix_box.append(&top_line);
    suffix_box.append(&usage_bar);
    suffix_box
}

fn matches_query(p: &ProcessInfo, query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return true;
    }
    let q = q.to_lowercase();
    if p.name.to_lowercase().contains(&q) {
        return true;
    }
    p.cmdline
        .as_deref()
        .unwrap_or("")
        .to_lowercase()
        .contains(&q)
}

fn process_subtitle(p: &ProcessInfo, allowed: bool, lang: Language) -> String {
    let hint = if allowed {
        String::new()
    } else if p.pid == process_manager::self_pid() {
        pick(lang, "不可结束自身进程", "Cannot terminate self").to_string()
    } else {
        pick(lang, "需要管理员权限", "Requires admin privilege").to_string()
    };

    let cmd = p
        .cmdline
        .as_deref()
        .map_or_else(|| "-".into(), |v| compact_text(v, 96));

    if hint.is_empty() {
        cmd
    } else {
        format!("{hint} · {cmd}")
    }
}

fn compact_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars.saturating_sub(1) {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_text_adds_ellipsis() {
        let s = "abcdefghijklmnopqrstuvwxyz";
        let out = compact_text(s, 10);
        assert!(out.ends_with('…'));
        assert!(out.len() <= 12);
    }

    #[test]
    fn matches_query_checks_name_and_cmdline_case_insensitive() {
        let p = ProcessInfo {
            pid: 1,
            name: "Chrome".into(),
            uid: 1000,
            start_time_ticks: Some(42),
            rss_bytes: Some(123),
            cmdline: Some("/usr/bin/google-chrome --type=renderer".into()),
            icon_name: None,
        };
        assert!(matches_query(&p, "chrome"));
        assert!(matches_query(&p, "RENDERER"));
        assert!(!matches_query(&p, "firefox"));
    }
}
