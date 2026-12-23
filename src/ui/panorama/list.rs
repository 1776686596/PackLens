use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

use crate::i18n::Language;
use crate::models::Package;
use crate::runtime;
use crate::services::discovery;

pub(super) struct PackageListView {
    pub(super) scrolled: gtk::ScrolledWindow,
    pub(super) selection: gtk::SingleSelection,
    pub(super) filter: gtk::CustomFilter,
    pub(super) query_state: Rc<RefCell<String>>,
    pub(super) show_system_state: Rc<Cell<bool>>,
}

pub(super) fn build_package_list(
    token: &CancellationToken,
    lang: Language,
    stack: &gtk::Stack,
    banner: &adw::Banner,
) -> PackageListView {
    let list_store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    let query_state = Rc::new(RefCell::new(String::new()));
    let show_system_state = Rc::new(Cell::new(false));

    let filter = build_package_filter(&query_state, &show_system_state);
    let filter_model = gtk::FilterListModel::new(Some(list_store.clone()), Some(filter.clone()));
    let selection = gtk::SingleSelection::new(Some(filter_model));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);

    let list_view = gtk::ListView::new(Some(selection.clone()), Some(build_row_factory()));
    list_view.add_css_class("boxed-list");

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list_view)
        .build();

    start_discovery(token, lang, list_store, stack.clone(), banner.clone());

    PackageListView {
        scrolled,
        selection,
        filter,
        query_state,
        show_system_state,
    }
}

pub(super) fn system_packages_toggle_label(lang: Language, expanded: bool) -> &'static str {
    match (lang, expanded) {
        (Language::ZhCn, false) => "展开系统自带软件",
        (Language::ZhCn, true) => "折叠系统自带软件",
        (Language::En, false) => "Expand system packages",
        (Language::En, true) => "Collapse system packages",
    }
}

fn is_system_package(pkg: &Package) -> bool {
    pkg.install_method == "apt" && pkg.desktop_file.is_none()
}

fn build_package_filter(
    query_state: &Rc<RefCell<String>>,
    show_system_state: &Rc<Cell<bool>>,
) -> gtk::CustomFilter {
    let query_state = query_state.clone();
    let show_system_state = show_system_state.clone();
    gtk::CustomFilter::new(move |obj| {
        let Some(boxed) = obj.downcast_ref::<glib::BoxedAnyObject>() else {
            return false;
        };
        let pkg: std::cell::Ref<Package> = boxed.borrow();

        if !show_system_state.get() && is_system_package(&pkg) {
            return false;
        }

        let query = query_state.borrow();
        if query.is_empty() {
            return true;
        }

        pkg.name.to_lowercase().contains(query.as_str())
            || pkg.description.to_lowercase().contains(query.as_str())
            || pkg.source.to_lowercase().contains(query.as_str())
    })
}

fn build_row_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = adw::ActionRow::new();
        // ActionRow 是 GtkListBoxRow，嵌在 GtkListView 中会触发 grab_focus 相关警告；
        // 这里禁用自身可聚焦，交由 ListView 处理焦点与选择。
        row.set_focusable(false);
        item.set_child(Some(&row));
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(row) = item.child().and_downcast::<adw::ActionRow>() else {
            return;
        };
        let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let pkg: std::cell::Ref<Package> = obj.borrow();
        row.set_title(&glib::markup_escape_text(&pkg.name));
        let subtitle = if pkg.version.is_empty() {
            pkg.source.clone()
        } else {
            format!("{} · {}", pkg.source, pkg.version)
        };
        row.set_subtitle(&glib::markup_escape_text(&subtitle));
        #[allow(deprecated)]
        row.set_icon_name(pkg.icon_name.as_deref());
    });
    factory
}

fn start_discovery(
    token: &CancellationToken,
    lang: Language,
    list_store: gtk::gio::ListStore,
    stack: gtk::Stack,
    banner: adw::Banner,
) {
    let (tx, rx) = async_channel::bounded::<discovery::DiscoveryEvent>(32);

    let token_clone = token.clone();
    runtime::spawn(async move {
        discovery::discover_all(tx, token_clone).await;
    });

    glib::spawn_future_local(async move {
        let mut total = 0u32;
        let mut all_warnings = Vec::new();
        let queue = Rc::new(RefCell::new(VecDeque::<Package>::new()));
        let idle_running = Rc::new(Cell::new(false));

        while let Ok(event) = rx.recv().await {
            {
                let mut q = queue.borrow_mut();
                for pkg in event.packages {
                    q.push_back(pkg);
                    total += 1;
                }
            }
            all_warnings.extend(event.warnings);

            if total > 0 {
                stack.set_visible_child_name("list");
            }

            if !idle_running.get() {
                schedule_chunk_append(&list_store, &stack, &queue, &idle_running);
            }
        }

        if total == 0 {
            stack.set_visible_child_name("empty");
        }

        if !all_warnings.is_empty() {
            let title = match lang {
                Language::ZhCn => format!("扫描过程中出现 {} 条告警", all_warnings.len()),
                Language::En => format!("{} warning(s) during scan", all_warnings.len()),
            };
            banner.set_title(&title);
            banner.set_revealed(true);
        }
    });
}

fn schedule_chunk_append(
    store: &gtk::gio::ListStore,
    stack: &gtk::Stack,
    queue: &Rc<RefCell<VecDeque<Package>>>,
    idle_running: &Rc<Cell<bool>>,
) {
    idle_running.set(true);

    let store = store.clone();
    let stack = stack.clone();
    let queue = queue.clone();
    let idle_running = idle_running.clone();

    glib::idle_add_local(move || {
        const CHUNK_SIZE: usize = 200;

        let mut q = queue.borrow_mut();
        let mut appended = 0usize;
        for _ in 0..CHUNK_SIZE {
            let Some(pkg) = q.pop_front() else {
                break;
            };
            store.append(&glib::BoxedAnyObject::new(pkg));
            appended += 1;
        }

        let done = q.is_empty();
        drop(q);

        if appended > 0 {
            stack.set_visible_child_name("list");
        }

        if done {
            idle_running.set(false);
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}
