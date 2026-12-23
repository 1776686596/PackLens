mod detail;
mod list;
mod size_view;

use adw::prelude::*;
use gtk::glib;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Once;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};

use list::IndexedPackage;

static PANORAMA_STYLE_ONCE: Once = Once::new();

const PANORAMA_PAGE_CSS: &str = r"
.size-entry-card {
  padding: 6px 8px;
  border-radius: 10px;
  background: alpha(@window_fg_color, 0.035);
}

.size-entry-meta {
  opacity: 0.72;
  font-size: 0.92em;
}

.size-entry-value {
  font-weight: 650;
}

.size-entry-bar {
  min-width: 180px;
}

.size-entry-bar trough,
.size-entry-bar progress {
  min-height: 9px;
  border-radius: 999px;
}

.size-entry-bar-high progress {
  background: #e95420;
}

.size-entry-bar-mid progress {
  background: #f6ad55;
}

.size-entry-bar-low progress {
  background: #4fd1c5;
}

.size-mode-row {
  margin: 2px 0;
}

.size-mode-box {
  border-radius: 10px;
  background: alpha(@window_fg_color, 0.03);
  padding: 4px 6px;
}

.size-mode-label {
  opacity: 0.78;
  font-size: 0.92em;
}

.size-mode-dropdown {
  min-width: 172px;
}

.pkg-list-row {
  padding: 8px 12px;
}

.pkg-list-title {
  font-weight: 500;
}
";

pub fn build(token: &CancellationToken, lang: Language) -> adw::NavigationPage {
    ensure_panorama_style();

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some(pick(lang, "搜索软件包...", "Search packages...")));
    search_entry.set_hexpand(true);

    let system_packages_toggle =
        gtk::ToggleButton::with_label(list::system_packages_toggle_label(lang, false));
    system_packages_toggle.set_halign(gtk::Align::Start);
    system_packages_toggle.set_active(false);

    let header_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    header_box.set_margin_top(8);
    header_box.set_margin_bottom(8);
    header_box.set_margin_start(12);
    header_box.set_margin_end(12);
    header_box.append(&search_entry);
    header_box.append(&system_packages_toggle);
    vbox.append(&header_box);

    let banner = adw::Banner::new("");
    banner.set_revealed(false);
    vbox.append(&banner);

    let stack = build_content_stack(lang);
    let list_view = list::build_package_list(token, lang, &stack, &banner);
    let detail_panel = detail::build_detail_panel(token, lang);

    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_shrink_start_child(true);
    paned.set_shrink_end_child(true);
    paned.set_start_child(Some(&list_view.scrolled));
    paned.set_end_child(Some(detail_panel.widget()));
    paned.set_position(500);

    stack.add_named(&paned, Some("list"));
    vbox.append(&stack);

    {
        let detail_panel = detail_panel.clone();
        list_view
            .selection
            .connect_selection_changed(move |sel, _, _| {
                if let Some(obj) = sel.selected_item().and_downcast::<glib::BoxedAnyObject>() {
                    let indexed: std::cell::Ref<IndexedPackage> = obj.borrow();
                    detail_panel.show_package(&indexed.pkg);
                } else {
                    detail_panel.clear_selection();
                }
            });
    }

    let search_seq = Rc::new(Cell::new(0_u64));
    search_entry.connect_search_changed({
        let query_state = list_view.query_state.clone();
        let filter = list_view.filter.clone();
        let search_seq = search_seq.clone();
        move |entry| {
            let text = entry.text().to_string().to_lowercase();
            let seq = search_seq.get().saturating_add(1);
            search_seq.set(seq);

            let query_state = query_state.clone();
            let filter = filter.clone();
            let search_seq = search_seq.clone();
            glib::timeout_add_local_once(Duration::from_millis(120), move || {
                if search_seq.get() != seq {
                    return;
                }
                *query_state.borrow_mut() = text;
                filter.changed(gtk::FilterChange::Different);
            });
        }
    });

    system_packages_toggle.connect_toggled({
        let show_system_state = list_view.show_system_state.clone();
        let filter = list_view.filter.clone();
        move |btn| {
            let expanded = btn.is_active();
            show_system_state.set(expanded);
            btn.set_label(list::system_packages_toggle_label(lang, expanded));
            filter.changed(gtk::FilterChange::Different);
        }
    });

    adw::NavigationPage::builder()
        .title(pick(lang, "软件全景", "Software Panorama"))
        .child(&vbox)
        .build()
}

fn build_content_stack(lang: Language) -> gtk::Stack {
    let spinner = gtk::Spinner::new();
    spinner.set_spinning(true);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.set_vexpand(true);

    let status_page = adw::StatusPage::builder()
        .title(pick(lang, "正在扫描软件包...", "Scanning packages..."))
        .child(&spinner)
        .build();

    let empty_page = adw::StatusPage::builder()
        .title(pick(lang, "未找到软件包", "No packages found"))
        .icon_name("package-x-generic-symbolic")
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&status_page, Some("loading"));
    stack.add_named(&empty_page, Some("empty"));
    stack
}

fn ensure_panorama_style() {
    PANORAMA_STYLE_ONCE.call_once(|| {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(PANORAMA_PAGE_CSS);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}
