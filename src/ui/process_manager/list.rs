use adw::prelude::*;
use gtk::glib;
use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::{Rc, Weak};

use crate::i18n::{pick, Language};
use crate::services::process_manager::{self, ProcessInfo};
use crate::util::{format_size, percent_f64, ratio_f64};

use super::overview::set_pm_usage_bar;
use super::ProcessPage;

struct ProcessRowItem {
    info: ProcessInfo,
    allowed: bool,
    mem_total: Option<u64>,
    max_rss: u64,
}

struct ProcessRowWidgets {
    root: gtk::Box,
    check: gtk::CheckButton,
    icon: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
    share_label: gtk::Label,
    rss_label: gtk::Label,
    usage_bar: gtk::ProgressBar,
    bound_pid: Rc<Cell<Option<u32>>>,
    binding_guard: Rc<Cell<bool>>,
}

pub(super) fn install_process_list_view(page: &Rc<ProcessPage>) {
    let selection = gtk::NoSelection::new(Some(page.list_store.clone()));
    let factory = gtk::SignalListItemFactory::new();

    {
        let weak = Rc::downgrade(page);
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let widgets = build_recycled_process_row(&weak);
            item.set_child(Some(&widgets.root));
            unsafe {
                item.set_data("pm-row-widgets", widgets);
            }
        });
    }

    {
        let weak = Rc::downgrade(page);
        let lang = page.lang;
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let Some(page) = weak.upgrade() else {
                return;
            };
            let row_data: std::cell::Ref<ProcessRowItem> = obj.borrow();
            let widgets = unsafe { item.data::<ProcessRowWidgets>("pm-row-widgets") };
            let Some(widgets_ptr) = widgets else {
                return;
            };
            let widgets = unsafe { widgets_ptr.as_ref() };
            let selected = page.selection.borrow().contains(&row_data.info.pid);
            bind_process_row(widgets, &row_data, selected, lang);
        });
    }

    factory.connect_unbind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let widgets = unsafe { item.data::<ProcessRowWidgets>("pm-row-widgets") };
        if let Some(widgets_ptr) = widgets {
            let widgets = unsafe { widgets_ptr.as_ref() };
            widgets.bound_pid.set(None);
        }
    });

    let list_view = gtk::ListView::new(Some(selection), Some(factory));
    list_view.add_css_class("boxed-list");
    page.scrolled.set_child(Some(&list_view));
}

pub(super) fn render_process_list(page: &Rc<ProcessPage>) {
    let raw_query = page.query.borrow();
    let query = raw_query.trim().to_lowercase();
    drop(raw_query);

    let show_all = page.show_all.get();
    let current_uid = page.current_uid;
    let self_pid = page.self_pid;
    let mem_total = page.memory.borrow().mem_total;

    let mut filtered: Vec<ProcessInfo> = page
        .processes
        .borrow()
        .iter()
        .filter(|p| matches_normalized_query(p, &query))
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

    let items: Vec<glib::BoxedAnyObject> = filtered
        .into_iter()
        .map(|info| {
            let allowed = process_manager::can_terminate(current_uid, self_pid, &info);
            glib::BoxedAnyObject::new(ProcessRowItem {
                info,
                allowed,
                mem_total,
                max_rss,
            })
        })
        .collect();

    page.list_store.splice(0, page.list_store.n_items(), &items);
    page.update_summary();
}

fn build_recycled_process_row(weak_page: &Weak<ProcessPage>) -> ProcessRowWidgets {
    let root = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    root.add_css_class("pm-process-row");

    let check = gtk::CheckButton::new();
    check.set_valign(gtk::Align::Center);

    let icon = gtk::Image::from_icon_name("application-x-executable-symbolic");
    icon.set_pixel_size(20);
    icon.set_valign(gtk::Align::Center);

    let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_box.set_hexpand(true);
    text_box.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(None);
    title.set_halign(gtk::Align::Start);
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.add_css_class("pm-process-title");

    let subtitle = gtk::Label::new(None);
    subtitle.set_halign(gtk::Align::Start);
    subtitle.set_xalign(0.0);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    subtitle.add_css_class("caption");
    subtitle.add_css_class("dim-label");

    text_box.append(&title);
    text_box.append(&subtitle);

    let suffix_box = gtk::Box::new(gtk::Orientation::Vertical, 3);
    suffix_box.set_halign(gtk::Align::End);
    suffix_box.set_valign(gtk::Align::Center);

    let top_line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top_line.set_halign(gtk::Align::End);

    let share_label = gtk::Label::new(None);
    share_label.add_css_class("caption");
    share_label.add_css_class("dim-label");

    let rss_label = gtk::Label::new(None);
    rss_label.add_css_class("pm-row-rss");
    rss_label.add_css_class("monospace");
    rss_label.set_xalign(1.0);

    top_line.append(&share_label);
    top_line.append(&rss_label);

    let usage_bar = gtk::ProgressBar::new();
    usage_bar.add_css_class("pm-usage-bar");

    suffix_box.append(&top_line);
    suffix_box.append(&usage_bar);

    root.append(&check);
    root.append(&icon);
    root.append(&text_box);
    root.append(&suffix_box);

    let bound_pid: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));
    let binding_guard: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    {
        let bound_pid = bound_pid.clone();
        let binding_guard = binding_guard.clone();
        let weak = weak_page.clone();
        check.connect_toggled(move |btn| {
            if binding_guard.get() {
                return;
            }
            let Some(pid) = bound_pid.get() else {
                return;
            };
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
    }

    let row_click = gtk::GestureClick::new();
    row_click.set_button(1);
    {
        let check_ref = check.clone();
        row_click.connect_released(move |_, _, _, _| {
            if check_ref.is_sensitive() {
                check_ref.set_active(!check_ref.is_active());
            }
        });
    }
    text_box.add_controller(row_click);

    ProcessRowWidgets {
        root,
        check,
        icon,
        title,
        subtitle,
        share_label,
        rss_label,
        usage_bar,
        bound_pid,
        binding_guard,
    }
}

fn bind_process_row(
    widgets: &ProcessRowWidgets,
    row_data: &ProcessRowItem,
    selected: bool,
    lang: Language,
) {
    let p = &row_data.info;
    let allowed = row_data.allowed;

    widgets.binding_guard.set(true);
    widgets.bound_pid.set(Some(p.pid));
    widgets.check.set_sensitive(allowed);
    widgets.check.set_active(selected);
    widgets.binding_guard.set(false);

    let icon_name = p
        .icon_name
        .as_deref()
        .unwrap_or("application-x-executable-symbolic");
    widgets.icon.set_icon_name(Some(icon_name));
    widgets
        .title
        .set_text(&format!("{} (PID {})", p.name, p.pid));
    widgets
        .subtitle
        .set_text(&process_subtitle(p, allowed, lang));
    widgets.root.set_tooltip_text(p.cmdline.as_deref());

    if allowed {
        widgets.root.remove_css_class("dim-label");
    } else {
        widgets.root.add_css_class("dim-label");
    }

    let share_text = match (row_data.mem_total, p.rss_bytes) {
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
    widgets.share_label.set_text(&share_text);
    widgets
        .rss_label
        .set_text(&p.rss_bytes.map_or_else(|| "-".into(), format_size));

    let fraction = match (p.rss_bytes, row_data.max_rss) {
        (Some(rss), max) if max > 0 => ratio_f64(rss, max).clamp(0.0, 1.0),
        _ => 0.0,
    };
    set_pm_usage_bar(&widgets.usage_bar, fraction, 0.66, 0.33);
}

#[cfg(test)]
fn matches_query(p: &ProcessInfo, query: &str) -> bool {
    matches_normalized_query(p, &query.trim().to_lowercase())
}

fn matches_normalized_query(p: &ProcessInfo, normalized_query: &str) -> bool {
    if normalized_query.is_empty() {
        return true;
    }
    if p.name.to_lowercase().contains(normalized_query) {
        return true;
    }
    p.cmdline
        .as_deref()
        .unwrap_or("")
        .to_lowercase()
        .contains(normalized_query)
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
