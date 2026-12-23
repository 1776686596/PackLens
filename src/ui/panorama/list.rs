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

pub(super) struct IndexedPackage {
    pub(super) pkg: Package,
    subtitle: String,
    search_key: String,
    is_system: bool,
}

impl IndexedPackage {
    fn from_package(pkg: Package) -> Self {
        let is_system = pkg.install_method == "apt" && pkg.desktop_file.is_none();
        let subtitle = if pkg.version.is_empty() {
            pkg.source.clone()
        } else {
            format!("{} · {}", pkg.source, pkg.version)
        };
        let search_key = format!(
            "{}\n{}\n{}",
            pkg.name.to_lowercase(),
            pkg.description.to_lowercase(),
            pkg.source.to_lowercase()
        );
        Self {
            pkg,
            subtitle,
            search_key,
            is_system,
        }
    }
}

struct PkgRowWidgets {
    root: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
}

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
    filter_model.set_incremental(true);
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
        let item: std::cell::Ref<IndexedPackage> = boxed.borrow();

        if !show_system_state.get() && item.is_system {
            return false;
        }

        let query = query_state.borrow();
        if query.is_empty() {
            return true;
        }

        item.search_key.contains(query.as_str())
    })
}

fn build_row_factory() -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        root.add_css_class("pkg-list-row");

        let icon = gtk::Image::new();
        icon.set_pixel_size(24);
        icon.set_valign(gtk::Align::Center);
        icon.set_visible(false);

        let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text_box.set_hexpand(true);
        text_box.set_valign(gtk::Align::Center);

        let title = gtk::Label::new(None);
        title.set_halign(gtk::Align::Start);
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.add_css_class("pkg-list-title");

        let subtitle = gtk::Label::new(None);
        subtitle.set_halign(gtk::Align::Start);
        subtitle.set_xalign(0.0);
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        subtitle.add_css_class("caption");
        subtitle.add_css_class("dim-label");

        text_box.append(&title);
        text_box.append(&subtitle);
        root.append(&icon);
        root.append(&text_box);

        item.set_child(Some(&root));
        unsafe {
            item.set_data(
                "pkg-row-widgets",
                PkgRowWidgets {
                    root,
                    icon,
                    title,
                    subtitle,
                },
            );
        }
    });
    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let widgets = unsafe { item.data::<PkgRowWidgets>("pkg-row-widgets") };
        let Some(widgets_ptr) = widgets else {
            return;
        };
        let widgets = unsafe { widgets_ptr.as_ref() };

        let indexed: std::cell::Ref<IndexedPackage> = obj.borrow();
        let pkg = &indexed.pkg;
        widgets.title.set_text(&pkg.name);
        widgets.subtitle.set_text(&indexed.subtitle);
        if let Some(icon_name) = pkg.icon_name.as_deref().filter(|s| !s.is_empty()) {
            widgets.icon.set_icon_name(Some(icon_name));
            widgets.icon.set_visible(true);
        } else {
            widgets.icon.set_visible(false);
        }
        let _ = &widgets.root;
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
        let queue = Rc::new(RefCell::new(VecDeque::<IndexedPackage>::new()));
        let idle_running = Rc::new(Cell::new(false));

        while let Ok(event) = rx.recv().await {
            {
                let mut q = queue.borrow_mut();
                for pkg in event.packages {
                    q.push_back(IndexedPackage::from_package(pkg));
                    total += 1;
                }
            }
            all_warnings.extend(event.warnings);

            if total > 0 {
                stack.set_visible_child_name("list");
            }

            if !idle_running.get() {
                schedule_chunk_splice(&list_store, &stack, &queue, &idle_running);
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

fn schedule_chunk_splice(
    store: &gtk::gio::ListStore,
    stack: &gtk::Stack,
    queue: &Rc<RefCell<VecDeque<IndexedPackage>>>,
    idle_running: &Rc<Cell<bool>>,
) {
    idle_running.set(true);

    let store = store.clone();
    let stack = stack.clone();
    let queue = queue.clone();
    let idle_running = idle_running.clone();

    glib::idle_add_local(move || {
        const CHUNK_SIZE: usize = 300;

        let mut q = queue.borrow_mut();
        let mut batch = Vec::with_capacity(CHUNK_SIZE.min(q.len()));
        for _ in 0..CHUNK_SIZE {
            let Some(item) = q.pop_front() else {
                break;
            };
            batch.push(glib::BoxedAnyObject::new(item));
        }

        let done = q.is_empty();
        drop(q);

        if !batch.is_empty() {
            // Single splice emits one `items-changed` signal instead of CHUNK_SIZE signals.
            store.splice(store.n_items(), 0, &batch);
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
