mod dialogs;
mod tree;
mod treemap;

use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Once;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::runtime;
use crate::services::disk;
use crate::ui::common::clear_box;
use crate::util::{format_size, normalize_path, percent_f64};

use dialogs::{format_disk_progress, show_disk_entry_context_menu};
use tree::{
    breadcrumb_segments, choose_up_target, collect_children, compact_path_for_label,
    filter_children, sort_children, DiskDataset, EntryFilter, EntrySort,
};
use treemap::{point_in_tile, TreemapCache};

static SCAN_SEQ: AtomicU64 = AtomicU64::new(1);
static DISK_STYLE_ONCE: Once = Once::new();

const DISK_PAGE_CSS: &str = r"
.disk-toolbar {
  padding: 8px 10px;
  border-radius: 12px;
  background: alpha(@window_fg_color, 0.045);
}

.disk-badge {
  padding: 4px 8px;
  border-radius: 9999px;
  background: alpha(@accent_color, 0.10);
  font-size: 0.92em;
}

.disk-breadcrumbs {
  padding: 2px 0;
}

.disk-crumb-sep {
  opacity: 0.55;
}

.disk-treemap-frame {
  border-radius: 12px;
  background: alpha(@window_fg_color, 0.03);
  padding: 8px;
}

.disk-panel-title {
  font-weight: 700;
  font-size: 1.03em;
}

.disk-list-header {
  padding: 0 6px;
}

.disk-col-right {
  opacity: 0.7;
}

.disk-col-btn {
  padding: 2px 4px;
}

.disk-row-size {
  font-weight: 600;
}

.disk-filter-row {
  padding: 2px 0;
}

.disk-filter-btn {
  border-radius: 9999px;
  padding: 3px 10px;
}

.disk-filter-btn:checked {
  background: alpha(@accent_color, 0.22);
}

.disk-usage-bar {
  min-width: 126px;
}

.disk-usage-bar trough,
.disk-usage-bar progress {
  min-height: 6px;
  border-radius: 999px;
}

.disk-detail-row {
  padding: 6px 10px;
}

.disk-detail-title {
  font-weight: 500;
}
";

struct LeftPaneWidgets {
    container: gtk::Box,
    home_button: gtk::Button,
    up_button: gtk::Button,
    mode_toggle: gtk::ToggleButton,
    rescan_button: gtk::Button,
    cancel_button: gtk::Button,
    mode_badge: gtk::Label,
    summary_badge: gtk::Label,
    scan_badge: gtk::Label,
    breadcrumb_host: gtk::Box,
    status_label: gtk::Label,
    scan_progress: gtk::ProgressBar,
    treemap_area: gtk::DrawingArea,
}

struct RightPaneWidgets {
    container: gtk::Box,
    filter_all_btn: gtk::ToggleButton,
    filter_dir_btn: gtk::ToggleButton,
    filter_file_btn: gtk::ToggleButton,
    name_col_btn: gtk::Button,
    name_col_label: gtk::Label,
    size_col_btn: gtk::Button,
    size_col_label: gtk::Label,
    details_stack: gtk::Stack,
    details_empty_row: adw::ActionRow,
    details_store: gtk::gio::ListStore,
    details_scrolled: gtk::ScrolledWindow,
    details_footer: gtk::Label,
}

#[derive(Clone)]
struct DiskRowItem {
    rank: usize,
    entry: disk::FolderUsage,
    shown_size: u64,
    child_count: Option<usize>,
}

struct DiskRowWidgets {
    root: gtk::Box,
    icon: gtk::Image,
    title: gtk::Label,
    subtitle: gtk::Label,
    share_label: gtk::Label,
    size_label: gtk::Label,
    usage_bar: gtk::ProgressBar,
    chevron: gtk::Image,
    bound: Rc<RefCell<Option<DiskRowItem>>>,
}

struct DiskPage {
    stack: gtk::Stack,
    home_button: gtk::Button,
    up_button: gtk::Button,
    mode_toggle: gtk::ToggleButton,
    rescan_button: gtk::Button,
    cancel_button: gtk::Button,
    mode_badge: gtk::Label,
    summary_badge: gtk::Label,
    scan_badge: gtk::Label,
    breadcrumb_host: gtk::Box,
    status_label: gtk::Label,
    scan_progress: gtk::ProgressBar,
    treemap_area: gtk::DrawingArea,
    filter_all_btn: gtk::ToggleButton,
    filter_dir_btn: gtk::ToggleButton,
    filter_file_btn: gtk::ToggleButton,
    name_col_btn: gtk::Button,
    name_col_label: gtk::Label,
    size_col_btn: gtk::Button,
    size_col_label: gtk::Label,
    details_stack: gtk::Stack,
    details_empty_row: adw::ActionRow,
    details_store: gtk::gio::ListStore,
    details_scrolled: gtk::ScrolledWindow,
    details_footer: gtk::Label,
    treemap_cache: RefCell<TreemapCache>,
    treemap_version: Cell<u64>,
    visible_children: RefCell<Vec<disk::FolderUsage>>,
    hover_path: RefCell<Option<String>>,
    entry_filter: Cell<EntryFilter>,
    entry_sort: Cell<EntrySort>,
    current_root: RefCell<String>,
    cached_dir_files: RefCell<Option<(String, Vec<disk::FolderUsage>)>>,
    dataset: RefCell<Option<Rc<DiskDataset>>>,
    active_scan_id: Cell<u64>,
    scan_task_token: RefCell<Option<CancellationToken>>,
    page_token: CancellationToken,
    scan_tx: async_channel::Sender<disk::DiskEvent>,
    lang: Language,
}

pub fn build(token: &CancellationToken, lang: Language) -> adw::NavigationPage {
    ensure_disk_style();

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let stack = build_status_stack(lang);
    let left = build_left_pane(lang);
    let right = build_right_pane(lang);

    let main_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    main_paned.set_wide_handle(true);
    main_paned.set_position(700);
    main_paned.set_resize_start_child(true);
    main_paned.set_resize_end_child(false);
    main_paned.set_shrink_start_child(true);
    main_paned.set_shrink_end_child(true);
    main_paned.set_start_child(Some(&left.container));
    main_paned.set_end_child(Some(&right.container));
    install_paned_ratio_guard(&main_paned, &left.treemap_area);

    stack.add_named(&main_paned, Some("content"));
    root.append(&stack);

    let (tx, rx) = async_channel::bounded::<disk::DiskEvent>(32);

    let page = Rc::new(DiskPage {
        stack,
        home_button: left.home_button,
        up_button: left.up_button,
        mode_toggle: left.mode_toggle,
        rescan_button: left.rescan_button,
        cancel_button: left.cancel_button,
        mode_badge: left.mode_badge,
        summary_badge: left.summary_badge,
        scan_badge: left.scan_badge,
        breadcrumb_host: left.breadcrumb_host,
        status_label: left.status_label,
        scan_progress: left.scan_progress,
        treemap_area: left.treemap_area,
        filter_all_btn: right.filter_all_btn,
        filter_dir_btn: right.filter_dir_btn,
        filter_file_btn: right.filter_file_btn,
        name_col_btn: right.name_col_btn,
        name_col_label: right.name_col_label,
        size_col_btn: right.size_col_btn,
        size_col_label: right.size_col_label,
        details_stack: right.details_stack,
        details_empty_row: right.details_empty_row,
        details_store: right.details_store,
        details_scrolled: right.details_scrolled,
        details_footer: right.details_footer,
        treemap_cache: RefCell::new(TreemapCache::default()),
        treemap_version: Cell::new(0),
        visible_children: RefCell::new(Vec::new()),
        hover_path: RefCell::new(None),
        entry_filter: Cell::new(EntryFilter::All),
        entry_sort: Cell::new(EntrySort::SizeDesc),
        current_root: RefCell::new(String::from("/")),
        cached_dir_files: RefCell::new(None),
        dataset: RefCell::new(None),
        active_scan_id: Cell::new(0),
        scan_task_token: RefCell::new(None),
        page_token: token.clone(),
        scan_tx: tx,
        lang,
    });

    install_details_list_view(&page);
    wire_treemap_interactions(&page);
    wire_toolbar_and_filters(&page);
    page.start_scan(disk::ScanMode::Fast);

    // Keep the owning `Rc<DiskPage>` alive until the page token is cancelled,
    // while widget signal handlers and the event loop hold `Weak<DiskPage>` to prevent cycles.
    let page_owner = page.clone();
    let cancel_token = token.clone();
    glib::spawn_future_local(async move {
        cancel_token.cancelled().await;
        page_owner.cancel_active_task();
        drop(page_owner);
    });

    let weak = Rc::downgrade(&page);
    glib::spawn_future_local(async move {
        while let Ok(event) = rx.recv().await {
            let Some(page) = weak.upgrade() else {
                break;
            };
            match event {
                disk::DiskEvent::Progress(progress) => page.handle_progress(&progress),
                disk::DiskEvent::Snapshot(snapshot) => page.handle_snapshot(snapshot),
            }
        }
    });

    adw::NavigationPage::builder()
        .title(pick(lang, "磁盘分析", "Disk Analysis"))
        .child(&root)
        .build()
}

impl DiskPage {
    fn render(self: &Rc<Self>) {
        clear_box(&self.breadcrumb_host);

        let root_path = normalize_path(self.current_root.borrow().as_str());
        self.home_button.set_sensitive(root_path != "/");
        self.up_button.set_sensitive(root_path != "/");

        self.render_breadcrumbs(&root_path);

        let dataset = self.dataset.borrow().as_ref().map(Rc::clone);
        let Some(dataset) = dataset else {
            self.details_store.remove_all();
            self.details_stack.set_visible_child_name("empty");
            self.visible_children.borrow_mut().clear();
            self.status_label.set_label(pick(
                self.lang,
                "等待扫描结果...",
                "Waiting for scan results...",
            ));
            self.details_footer
                .set_label(pick(self.lang, "暂无数据", "No data yet"));
            self.summary_badge
                .set_label(pick(self.lang, "等待数据", "Waiting data"));
            self.treemap_area.queue_draw();
            return;
        };

        let direct_files = if root_path != "/" && dataset.find_node(&root_path).is_some() {
            let mut cache = self.cached_dir_files.borrow_mut();
            if let Some((cached_path, files)) = cache.as_ref() {
                if cached_path == &root_path {
                    files.clone()
                } else {
                    let loaded = disk::list_direct_files(&root_path);
                    *cache = Some((root_path.clone(), loaded.clone()));
                    loaded
                }
            } else {
                let loaded = disk::list_direct_files(&root_path);
                *cache = Some((root_path.clone(), loaded.clone()));
                loaded
            }
        } else {
            Vec::new()
        };

        let children = collect_children(&dataset, &root_path, &direct_files);
        let filter = self.entry_filter.get();
        let sort = self.entry_sort.get();
        update_sort_header_labels(&self.name_col_label, &self.size_col_label, sort, self.lang);

        let mut filtered_children = filter_children(&children, filter);
        sort_children(&mut filtered_children, sort);

        let total_size: u64 = children.iter().map(|item| item.size).sum();
        let shown_size: u64 = filtered_children.iter().map(|item| item.size).sum();
        self.update_status_summary(
            &filtered_children,
            children.len(),
            filter,
            sort,
            shown_size,
            total_size,
        );

        self.visible_children
            .borrow_mut()
            .clone_from(&filtered_children);
        self.treemap_version
            .set(self.treemap_version.get().saturating_add(1));
        self.treemap_area.queue_draw();

        self.render_details_rows(&dataset, &filtered_children, children.len(), shown_size);
    }

    fn render_breadcrumbs(self: &Rc<Self>, root_path: &str) {
        let crumbs = breadcrumb_segments(root_path, self.lang);
        for (idx, (label, target)) in crumbs.iter().enumerate() {
            let btn = gtk::Button::with_label(label);
            btn.add_css_class("flat");

            if target == root_path {
                btn.set_sensitive(false);
            } else {
                let target = target.clone();
                let weak = Rc::downgrade(self);
                btn.connect_clicked(move |_| {
                    if let Some(page) = weak.upgrade() {
                        page.navigate_to(&target);
                    }
                });
            }
            self.breadcrumb_host.append(&btn);

            if idx + 1 < crumbs.len() {
                let sep = gtk::Label::new(Some("›"));
                sep.add_css_class("disk-crumb-sep");
                sep.add_css_class("dim-label");
                self.breadcrumb_host.append(&sep);
            }
        }
    }

    fn update_status_summary(
        &self,
        filtered: &[disk::FolderUsage],
        total_count: usize,
        filter: EntryFilter,
        sort: EntrySort,
        shown_size: u64,
        total_size: u64,
    ) {
        let summary = match self.lang {
            Language::ZhCn => format!(
                "显示 {} / {total_count} 项 · 过滤：{} · 排序：{} · 占用 {} / {}",
                filtered.len(),
                filter.label(self.lang),
                sort.label(self.lang),
                format_size(shown_size),
                format_size(total_size)
            ),
            Language::En => format!(
                "Showing {} / {total_count} entries · Filter: {} · Sort: {} · {} / {}",
                filtered.len(),
                filter.label(self.lang),
                sort.label(self.lang),
                format_size(shown_size),
                format_size(total_size)
            ),
        };
        self.status_label.set_label(&summary);
        self.summary_badge.set_label(&format!(
            "{} · {} · {}/{total_count}",
            filter.label(self.lang),
            sort.label(self.lang),
            filtered.len(),
        ));
    }

    fn render_details_rows(
        &self,
        dataset: &DiskDataset,
        filtered_children: &[disk::FolderUsage],
        total_count: usize,
        shown_size: u64,
    ) {
        let lang = self.lang;
        if filtered_children.is_empty() {
            self.details_store.remove_all();
            self.details_empty_row
                .set_title(match self.entry_filter.get() {
                    EntryFilter::All => pick(
                        lang,
                        "该目录暂无可展示文件",
                        "No files to show in this folder",
                    ),
                    EntryFilter::Dirs => {
                        pick(lang, "当前目录下没有子目录", "No subfolders in this path")
                    }
                    EntryFilter::Files => pick(lang, "当前目录下没有文件", "No files in this path"),
                });
            self.details_stack.set_visible_child_name("empty");
            self.details_footer
                .set_label(pick(lang, "0 条结果", "0 results"));
            return;
        }

        let items: Vec<glib::BoxedAnyObject> = filtered_children
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let child_count = if item.is_dir {
                    dataset.child_count(&item.path)
                } else {
                    None
                };
                glib::BoxedAnyObject::new(DiskRowItem {
                    rank: idx + 1,
                    entry: item.clone(),
                    shown_size,
                    child_count,
                })
            })
            .collect();

        self.details_store
            .splice(0, self.details_store.n_items(), &items);
        self.details_scrolled.vadjustment().set_value(0.0);
        self.details_stack.set_visible_child_name("list");

        let dir_count = filtered_children.iter().filter(|item| item.is_dir).count();
        let file_count = filtered_children.len().saturating_sub(dir_count);
        let footer = match lang {
            Language::ZhCn => format!(
                "显示 {} / {total_count} 项（目录 {dir_count} · 文件 {file_count}）· 当前可见占用 {}",
                filtered_children.len(),
                format_size(shown_size)
            ),
            Language::En => format!(
                "Showing {} / {total_count} entries ({dir_count} dirs · {file_count} files) · Visible size {}",
                filtered_children.len(),
                format_size(shown_size)
            ),
        };
        self.details_footer.set_label(&footer);
    }

    fn navigate_to(self: &Rc<Self>, target: &str) {
        self.current_root.borrow_mut().clear();
        self.current_root.borrow_mut().push_str(target);
        self.render();
    }

    fn apply_filter(self: &Rc<Self>, filter: EntryFilter) {
        self.entry_filter.set(filter);
        self.filter_all_btn.set_active(filter == EntryFilter::All);
        self.filter_dir_btn.set_active(filter == EntryFilter::Dirs);
        self.filter_file_btn
            .set_active(filter == EntryFilter::Files);
        self.render();
    }

    fn cancel_active_task(&self) {
        if let Some(prev) = self.scan_task_token.borrow_mut().take() {
            prev.cancel();
        }
    }

    fn start_scan(&self, mode: disk::ScanMode) {
        self.cancel_active_task();

        let scan_token = self.page_token.child_token();
        *self.scan_task_token.borrow_mut() = Some(scan_token.clone());

        let scan_id = SCAN_SEQ.fetch_add(1, Ordering::Relaxed);
        self.active_scan_id.set(scan_id);

        self.cancel_button.set_sensitive(true);
        self.scan_progress.set_fraction(0.0);
        self.scan_progress
            .set_text(Some(pick(self.lang, "准备中", "Preparing")));
        self.scan_progress.set_visible(true);

        self.scan_badge.set_label(match mode {
            disk::ScanMode::Fast => pick(self.lang, "扫描中（快速）", "Scanning (Fast)"),
            disk::ScanMode::Full => pick(self.lang, "扫描中（完整）", "Scanning (Full)"),
        });

        if self.dataset.borrow().is_none() {
            self.stack.set_visible_child_name("loading");
        }

        let tx = self.scan_tx.clone();
        runtime::spawn(async move {
            disk::scan_all(tx, scan_token, mode, scan_id).await;
        });
    }

    fn cancel_scan(&self) {
        self.cancel_active_task();
        self.active_scan_id.set(0);

        self.cancel_button.set_sensitive(false);
        self.scan_progress.set_visible(false);
        self.scan_badge
            .set_label(pick(self.lang, "已取消", "Cancelled"));

        if self.dataset.borrow().is_none() {
            self.stack.set_visible_child_name("cancelled");
        }
    }

    fn handle_progress(&self, progress: &disk::DiskProgress) {
        if progress.scan_id != self.active_scan_id.get() {
            return;
        }

        self.scan_progress
            .set_text(Some(&format_disk_progress(progress, self.lang)));
        self.scan_progress.set_visible(true);

        let fraction = if progress.total == 0 || progress.total == u32::MAX {
            0.0
        } else if progress.stage == disk::DiskStage::Finished {
            1.0
        } else {
            (f64::from(progress.done) / f64::from(progress.total)).clamp(0.0, 1.0)
        };
        self.scan_progress.set_fraction(fraction);

        if progress.stage == disk::DiskStage::Finished {
            self.cancel_button.set_sensitive(false);
            self.scan_progress.set_visible(false);
        }
    }

    fn handle_snapshot(self: &Rc<Self>, snapshot: disk::DiskSnapshot) {
        if snapshot.scan_id != self.active_scan_id.get() {
            return;
        }

        let is_final = snapshot.is_final;
        let Some(new_dataset) = DiskDataset::from_snapshot(snapshot, self.lang) else {
            *self.dataset.borrow_mut() = None;
            self.summary_badge
                .set_label(pick(self.lang, "无数据", "No data"));
            self.scan_badge
                .set_label(pick(self.lang, "扫描完成", "Scan finished"));
            self.cancel_button.set_sensitive(false);
            self.scan_progress.set_visible(false);
            self.stack.set_visible_child_name("empty");
            return;
        };

        let requested_root = normalize_path(self.current_root.borrow().as_str());
        let next_root = if new_dataset.contains_path(&requested_root) {
            requested_root
        } else {
            "/".to_string()
        };

        *self.cached_dir_files.borrow_mut() = None;
        *self.dataset.borrow_mut() = Some(Rc::new(new_dataset));
        disk::trim_heap_memory();
        *self.current_root.borrow_mut() = next_root;

        if is_final {
            self.scan_badge
                .set_label(pick(self.lang, "扫描完成", "Scan finished"));
            self.cancel_button.set_sensitive(false);
            self.scan_progress.set_visible(false);
        } else {
            self.scan_badge.set_label(pick(
                self.lang,
                "快速结果已就绪，继续扫描 / ...",
                "Fast result ready, scanning / ...",
            ));
            self.cancel_button.set_sensitive(true);
            self.scan_progress.set_visible(true);
        }

        self.render();
        self.stack.set_visible_child_name("content");
    }
}

fn install_details_list_view(page: &Rc<DiskPage>) {
    let selection = gtk::NoSelection::new(Some(page.details_store.clone()));
    let factory = gtk::SignalListItemFactory::new();

    {
        let weak = Rc::downgrade(page);
        let lang = page.lang;
        factory.connect_setup(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let widgets = build_recycled_detail_row(&weak, lang);
            item.set_child(Some(&widgets.root));
            unsafe {
                item.set_data("disk-row-widgets", widgets);
            }
        });
    }

    {
        let lang = page.lang;
        factory.connect_bind(move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let row_data: std::cell::Ref<DiskRowItem> = obj.borrow();
            let widgets = unsafe { item.data::<DiskRowWidgets>("disk-row-widgets") };
            let Some(widgets_ptr) = widgets else {
                return;
            };
            let widgets = unsafe { widgets_ptr.as_ref() };
            bind_detail_row(widgets, &row_data, lang);
        });
    }

    factory.connect_unbind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let widgets = unsafe { item.data::<DiskRowWidgets>("disk-row-widgets") };
        if let Some(widgets_ptr) = widgets {
            let widgets = unsafe { widgets_ptr.as_ref() };
            *widgets.bound.borrow_mut() = None;
        }
    });

    let list_view = gtk::ListView::new(Some(selection), Some(factory));
    list_view.add_css_class("boxed-list");
    page.details_scrolled.set_child(Some(&list_view));
}

fn build_recycled_detail_row(weak_page: &Weak<DiskPage>, lang: Language) -> DiskRowWidgets {
    let root = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    root.add_css_class("disk-detail-row");

    let icon = gtk::Image::from_icon_name("folder-symbolic");
    icon.set_valign(gtk::Align::Center);

    let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_box.set_hexpand(true);
    text_box.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(None);
    title.set_halign(gtk::Align::Start);
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.add_css_class("disk-detail-title");

    let subtitle = gtk::Label::new(None);
    subtitle.set_halign(gtk::Align::Start);
    subtitle.set_xalign(0.0);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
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
    let size_label = gtk::Label::new(None);
    size_label.add_css_class("disk-row-size");
    size_label.add_css_class("monospace");
    top_line.append(&share_label);
    top_line.append(&size_label);

    let usage_bar = gtk::ProgressBar::new();
    usage_bar.add_css_class("disk-usage-bar");
    usage_bar.set_show_text(false);

    suffix_box.append(&top_line);
    suffix_box.append(&usage_bar);

    let chevron = gtk::Image::from_icon_name("go-next-symbolic");
    chevron.set_valign(gtk::Align::Center);

    root.append(&icon);
    root.append(&text_box);
    root.append(&suffix_box);
    root.append(&chevron);

    let bound: Rc<RefCell<Option<DiskRowItem>>> = Rc::new(RefCell::new(None));

    let left_click = gtk::GestureClick::new();
    left_click.set_button(1);
    {
        let bound = bound.clone();
        let weak = weak_page.clone();
        left_click.connect_released(move |_, _, _, _| {
            let target = bound
                .borrow()
                .as_ref()
                .filter(|item| item.entry.is_dir)
                .map(|item| item.entry.path.clone());
            if let (Some(path), Some(page)) = (target, weak.upgrade()) {
                page.navigate_to(&path);
            }
        });
    }
    root.add_controller(left_click);

    let right_click = gtk::GestureClick::new();
    right_click.set_button(3);
    {
        let bound = bound.clone();
        let root_ref = root.clone();
        right_click.connect_pressed(move |_, _, x, y| {
            let Some(item) = bound.borrow().clone() else {
                return;
            };
            show_disk_entry_context_menu(
                &root_ref,
                x,
                y,
                item.entry,
                item.shown_size,
                item.child_count,
                lang,
            );
        });
    }
    root.add_controller(right_click);

    DiskRowWidgets {
        root,
        icon,
        title,
        subtitle,
        share_label,
        size_label,
        usage_bar,
        chevron,
        bound,
    }
}

fn bind_detail_row(widgets: &DiskRowWidgets, item: &DiskRowItem, lang: Language) {
    let entry = &item.entry;
    let kind = if entry.is_dir {
        pick(lang, "目录", "Directory")
    } else {
        pick(lang, "文件", "File")
    };
    let icon_name = if entry.is_dir {
        "folder-symbolic"
    } else {
        "text-x-generic-symbolic"
    };
    let share = percent_f64(entry.size, item.shown_size);

    widgets.icon.set_icon_name(Some(icon_name));
    widgets
        .title
        .set_text(&format!("{}. {}", item.rank, entry.name));
    widgets.subtitle.set_text(&format!(
        "{kind} · {}",
        compact_path_for_label(&entry.path, 72)
    ));
    widgets.root.set_tooltip_text(Some(&entry.path));
    widgets.share_label.set_text(&format!("{share:.1}%"));
    widgets.size_label.set_text(&format_size(entry.size));
    widgets
        .usage_bar
        .set_fraction((share / 100.0).clamp(0.0, 1.0));
    widgets.chevron.set_visible(entry.is_dir);

    *widgets.bound.borrow_mut() = Some(item.clone());
}

fn wire_treemap_interactions(page: &Rc<DiskPage>) {
    {
        let weak = Rc::downgrade(page);
        page.treemap_area
            .set_draw_func(move |_, cr, width, height| {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                let items = page.visible_children.borrow();
                let hovered = page.hover_path.borrow();
                let version = page.treemap_version.get();
                page.treemap_cache.borrow_mut().draw(
                    cr,
                    width,
                    height,
                    version,
                    &items,
                    hovered.as_deref(),
                );
            });
    }

    page.treemap_area.set_has_tooltip(true);
    let motion = gtk::EventControllerMotion::new();
    {
        let weak = Rc::downgrade(page);
        motion.connect_motion(move |_, x, y| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            handle_treemap_motion(&page, x, y);
        });
    }
    {
        let weak = Rc::downgrade(page);
        motion.connect_leave(move |_| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            if page.hover_path.borrow_mut().take().is_some() {
                page.treemap_area.queue_draw();
            }
            page.treemap_area.set_tooltip_text(None);
        });
    }
    page.treemap_area.add_controller(motion);

    let click = gtk::GestureClick::new();
    click.set_button(1);
    {
        let weak = Rc::downgrade(page);
        click.connect_pressed(move |_, _, x, y| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            let next_path = page
                .treemap_cache
                .borrow()
                .tiles
                .iter()
                .find(|tile| tile.is_dir && point_in_tile(tile, x, y))
                .map(|tile| tile.path.clone());
            if let Some(path) = next_path {
                page.navigate_to(&path);
            }
        });
    }
    page.treemap_area.add_controller(click);

    let right_click = gtk::GestureClick::new();
    right_click.set_button(3);
    {
        let weak = Rc::downgrade(page);
        right_click.connect_pressed(move |_, _, x, y| {
            let Some(page) = weak.upgrade() else {
                return;
            };
            handle_treemap_right_click(&page, x, y);
        });
    }
    page.treemap_area.add_controller(right_click);
}

fn handle_treemap_motion(page: &DiskPage, x: f64, y: f64) {
    let hit = page
        .treemap_cache
        .borrow()
        .tiles
        .iter()
        .find(|tile| point_in_tile(tile, x, y))
        .cloned();

    let next_hover = hit.as_ref().map(|tile| tile.path.clone());
    let mut changed = false;
    {
        let mut hover = page.hover_path.borrow_mut();
        if *hover != next_hover {
            *hover = next_hover;
            changed = true;
        }
    }
    if !changed {
        return;
    }

    page.treemap_area.queue_draw();

    match hit {
        Some(tile) => {
            let kind = if tile.is_dir {
                pick(page.lang, "目录", "Directory")
            } else {
                pick(page.lang, "文件", "File")
            };
            page.treemap_area.set_tooltip_text(Some(&format!(
                "{} · {kind} · {}",
                format_size(tile.size),
                tile.path,
            )));
        }
        None => page.treemap_area.set_tooltip_text(None),
    }
}

fn handle_treemap_right_click(page: &DiskPage, x: f64, y: f64) {
    let hit = page
        .treemap_cache
        .borrow()
        .tiles
        .iter()
        .find(|tile| point_in_tile(tile, x, y))
        .cloned();

    let Some(tile) = hit else {
        return;
    };

    let shown_size: u64 = page
        .visible_children
        .borrow()
        .iter()
        .map(|item| item.size)
        .sum();
    let child_count = if tile.is_dir {
        page.dataset
            .borrow()
            .as_ref()
            .and_then(|dataset| dataset.child_count(&tile.path))
    } else {
        None
    };

    let entry = disk::FolderUsage {
        name: tile.name,
        path: tile.path,
        size: tile.size,
        is_dir: tile.is_dir,
    };
    show_disk_entry_context_menu(
        &page.treemap_area,
        x,
        y,
        entry,
        shown_size,
        child_count,
        page.lang,
    );
}

fn wire_toolbar_and_filters(page: &Rc<DiskPage>) {
    connect_weak_click(&page.home_button, page, |p| p.navigate_to("/"));
    connect_weak_click(&page.up_button, page, |p| {
        let current = p.current_root.borrow().clone();
        if current == "/" {
            return;
        }
        let dataset = p.dataset.borrow().as_ref().map(Rc::clone);
        let parent = choose_up_target(&current, dataset.as_deref());
        p.navigate_to(&parent);
    });

    connect_weak_click(&page.filter_all_btn, page, |p| {
        p.apply_filter(EntryFilter::All);
    });
    connect_weak_click(&page.filter_dir_btn, page, |p| {
        p.apply_filter(EntryFilter::Dirs);
    });
    connect_weak_click(&page.filter_file_btn, page, |p| {
        p.apply_filter(EntryFilter::Files);
    });

    connect_weak_click(&page.name_col_btn, page, |p| {
        p.entry_sort.set(p.entry_sort.get().toggle_name());
        p.render();
    });
    connect_weak_click(&page.size_col_btn, page, |p| {
        p.entry_sort.set(p.entry_sort.get().toggle_size());
        p.render();
    });

    connect_weak_click(&page.cancel_button, page, |p| p.cancel_scan());
    connect_weak_click(&page.rescan_button, page, |p| {
        let mode = if p.mode_toggle.is_active() {
            disk::ScanMode::Full
        } else {
            disk::ScanMode::Fast
        };
        p.start_scan(mode);
    });

    let weak = Rc::downgrade(page);
    page.mode_toggle.connect_toggled(move |btn| {
        let Some(p) = weak.upgrade() else {
            return;
        };
        let mode = if btn.is_active() {
            p.mode_badge
                .set_label(pick(p.lang, "完整模式", "Full Mode"));
            disk::ScanMode::Full
        } else {
            p.mode_badge
                .set_label(pick(p.lang, "快速模式", "Fast Mode"));
            disk::ScanMode::Fast
        };
        p.start_scan(mode);
    });
}

fn connect_weak_click<B: IsA<gtk::Button>>(
    button: &B,
    page: &Rc<DiskPage>,
    handler: impl Fn(&Rc<DiskPage>) + 'static,
) {
    let weak: Weak<DiskPage> = Rc::downgrade(page);
    button.connect_clicked(move |_| {
        if let Some(p) = weak.upgrade() {
            handler(&p);
        }
    });
}

fn build_status_stack(lang: Language) -> gtk::Stack {
    let spinner = gtk::Spinner::new();
    spinner.set_spinning(true);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.set_vexpand(true);

    let loading_page = adw::StatusPage::builder()
        .title(pick(lang, "正在分析磁盘占用...", "Analyzing disk usage..."))
        .description(pick(
            lang,
            "首次扫描会稍慢，结果会持续更新",
            "First scan may take a while; results update continuously",
        ))
        .child(&spinner)
        .build();

    let empty_page = adw::StatusPage::builder()
        .title(pick(
            lang,
            "未发现可分析目录",
            "No analyzable folders found",
        ))
        .description(pick(
            lang,
            "请切换完整扫描后重试",
            "Try enabling full scan and rescan",
        ))
        .icon_name("drive-harddisk-symbolic")
        .build();

    let cancelled_page = adw::StatusPage::builder()
        .title(pick(lang, "已取消", "Cancelled"))
        .description(pick(
            lang,
            "扫描已取消，可点击“重新扫描”再试",
            "Scan cancelled; click “Rescan” to try again",
        ))
        .icon_name("process-stop-symbolic")
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&loading_page, Some("loading"));
    stack.add_named(&empty_page, Some("empty"));
    stack.add_named(&cancelled_page, Some("cancelled"));
    stack
}

fn build_left_pane(lang: Language) -> LeftPaneWidgets {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 8);
    container.set_margin_top(12);
    container.set_margin_bottom(12);
    container.set_margin_start(12);
    container.set_margin_end(12);

    let (toolbar_row, toolbar_controls) = build_toolbar_row(lang);

    let breadcrumb_host = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    breadcrumb_host.add_css_class("disk-breadcrumbs");

    let breadcrumb_scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .child(&breadcrumb_host)
        .build();

    let status_label = gtk::Label::new(None);
    status_label.set_halign(gtk::Align::Start);
    status_label.add_css_class("caption");

    let scan_progress = gtk::ProgressBar::new();
    scan_progress.set_hexpand(true);
    scan_progress.set_show_text(true);
    scan_progress.add_css_class("disk-usage-bar");
    scan_progress.set_fraction(0.0);
    scan_progress.set_text(Some(pick(lang, "准备中", "Preparing")));
    scan_progress.set_visible(false);

    let treemap_area = gtk::DrawingArea::new();
    treemap_area.set_hexpand(true);
    treemap_area.set_vexpand(true);
    treemap_area.set_content_width(640);
    treemap_area.set_content_height(360);

    let treemap_scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&treemap_area)
        .build();

    let treemap_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    treemap_frame.add_css_class("disk-treemap-frame");
    treemap_frame.set_vexpand(true);
    treemap_frame.append(&treemap_scrolled);

    container.append(&toolbar_row);
    container.append(&breadcrumb_scrolled);
    container.append(&scan_progress);
    container.append(&status_label);
    container.append(&treemap_frame);

    LeftPaneWidgets {
        container,
        home_button: toolbar_controls.0,
        up_button: toolbar_controls.1,
        mode_toggle: toolbar_controls.2,
        rescan_button: toolbar_controls.3,
        cancel_button: toolbar_controls.4,
        mode_badge: toolbar_controls.5,
        summary_badge: toolbar_controls.6,
        scan_badge: toolbar_controls.7,
        breadcrumb_host,
        status_label,
        scan_progress,
        treemap_area,
    }
}

type ToolbarControls = (
    gtk::Button,
    gtk::Button,
    gtk::ToggleButton,
    gtk::Button,
    gtk::Button,
    gtk::Label,
    gtk::Label,
    gtk::Label,
);

fn build_toolbar_row(lang: Language) -> (gtk::Box, ToolbarControls) {
    let toolbar_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar_row.add_css_class("disk-toolbar");

    let home_content = adw::ButtonContent::builder()
        .icon_name("go-home-symbolic")
        .label(pick(lang, "主目录", "Home"))
        .build();
    let home_button = gtk::Button::new();
    home_button.set_child(Some(&home_content));
    home_button.add_css_class("flat");

    let up_content = adw::ButtonContent::builder()
        .icon_name("go-up-symbolic")
        .label(pick(lang, "上一级", "Up"))
        .build();
    let up_button = gtk::Button::new();
    up_button.set_child(Some(&up_content));
    up_button.add_css_class("flat");

    let mode_toggle = gtk::ToggleButton::with_label(pick(lang, "完整扫描", "Full Scan"));
    mode_toggle.set_tooltip_text(Some(pick(
        lang,
        "关闭=快速（缓存+主目录），开启=完整（含 / 全盘，较慢）",
        "Off=Fast (cache+home), On=Full (includes /, slower)",
    )));

    let rescan_button = gtk::Button::with_label(pick(lang, "重新扫描", "Rescan"));
    rescan_button.add_css_class("suggested-action");

    let cancel_button = gtk::Button::with_label(pick(lang, "取消", "Cancel"));
    cancel_button.add_css_class("flat");
    cancel_button.set_sensitive(false);

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);

    let mode_badge = gtk::Label::new(Some(pick(lang, "快速模式", "Fast Mode")));
    mode_badge.add_css_class("disk-badge");

    let summary_badge = gtk::Label::new(Some(pick(lang, "等待数据", "Waiting data")));
    summary_badge.add_css_class("disk-badge");

    let scan_badge = gtk::Label::new(Some(pick(lang, "准备中", "Preparing")));
    scan_badge.add_css_class("disk-badge");
    scan_badge.add_css_class("dim-label");

    toolbar_row.append(&home_button);
    toolbar_row.append(&up_button);
    toolbar_row.append(&mode_toggle);
    toolbar_row.append(&rescan_button);
    toolbar_row.append(&cancel_button);
    toolbar_row.append(&spacer);
    toolbar_row.append(&mode_badge);
    toolbar_row.append(&summary_badge);
    toolbar_row.append(&scan_badge);

    (
        toolbar_row,
        (
            home_button,
            up_button,
            mode_toggle,
            rescan_button,
            cancel_button,
            mode_badge,
            summary_badge,
            scan_badge,
        ),
    )
}

fn build_right_pane(lang: Language) -> RightPaneWidgets {
    let right_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    right_box.set_hexpand(true);
    right_box.set_vexpand(true);
    right_box.set_margin_top(12);
    right_box.set_margin_bottom(12);
    right_box.set_margin_start(12);
    right_box.set_margin_end(12);

    let details_title = gtk::Label::new(Some(pick(lang, "目录明细", "Folder Details")));
    details_title.set_halign(gtk::Align::Start);
    details_title.add_css_class("disk-panel-title");

    let details_hint = gtk::Label::new(Some(pick(
        lang,
        "展示当前目录下所有文件与子目录占用（左键下钻，右键更多操作）",
        "Shows all files and subfolders in current path (left-click drill down, right-click actions)",
    )));
    details_hint.set_halign(gtk::Align::Start);
    details_hint.set_wrap(true);
    details_hint.add_css_class("dim-label");

    let filter_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    filter_row.add_css_class("disk-filter-row");

    let filter_all_btn = gtk::ToggleButton::with_label(pick(lang, "全部", "All"));
    filter_all_btn.add_css_class("disk-filter-btn");
    filter_all_btn.set_active(true);

    let filter_dir_btn = gtk::ToggleButton::with_label(pick(lang, "仅目录", "Dirs"));
    filter_dir_btn.add_css_class("disk-filter-btn");

    let filter_file_btn = gtk::ToggleButton::with_label(pick(lang, "仅文件", "Files"));
    filter_file_btn.add_css_class("disk-filter-btn");

    filter_row.append(&filter_all_btn);
    filter_row.append(&filter_dir_btn);
    filter_row.append(&filter_file_btn);

    let list_header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    list_header.add_css_class("disk-list-header");

    let name_col_label = gtk::Label::new(None);
    name_col_label.set_xalign(0.0);
    name_col_label.add_css_class("caption");

    let name_col_btn = gtk::Button::new();
    name_col_btn.add_css_class("flat");
    name_col_btn.add_css_class("disk-col-btn");
    name_col_btn.set_hexpand(true);
    name_col_btn.set_halign(gtk::Align::Fill);
    name_col_btn.set_child(Some(&name_col_label));

    let size_col_label = gtk::Label::new(None);
    size_col_label.set_xalign(1.0);
    size_col_label.add_css_class("caption");
    size_col_label.add_css_class("disk-col-right");

    let size_col_btn = gtk::Button::new();
    size_col_btn.add_css_class("flat");
    size_col_btn.add_css_class("disk-col-btn");
    size_col_btn.set_halign(gtk::Align::End);
    size_col_btn.set_child(Some(&size_col_label));

    list_header.append(&name_col_btn);
    list_header.append(&size_col_btn);

    let details_store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    let details_scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();

    let details_empty_list = gtk::ListBox::new();
    details_empty_list.add_css_class("boxed-list");
    details_empty_list.set_selection_mode(gtk::SelectionMode::None);
    details_empty_list.set_valign(gtk::Align::Start);
    let details_empty_row = adw::ActionRow::builder()
        .title(pick(lang, "暂无数据", "No data yet"))
        .subtitle(pick(
            lang,
            "可切换过滤器查看全部",
            "Switch filter to see all entries",
        ))
        .build();
    details_empty_list.append(&details_empty_row);

    let details_stack = gtk::Stack::new();
    details_stack.set_vexpand(true);
    details_stack.add_named(&details_scrolled, Some("list"));
    details_stack.add_named(&details_empty_list, Some("empty"));
    details_stack.set_visible_child_name("empty");

    let details_footer = gtk::Label::new(None);
    details_footer.set_halign(gtk::Align::Start);
    details_footer.add_css_class("caption");

    right_box.append(&details_title);
    right_box.append(&details_hint);
    right_box.append(&filter_row);
    right_box.append(&list_header);
    right_box.append(&details_stack);
    right_box.append(&details_footer);

    RightPaneWidgets {
        container: right_box,
        filter_all_btn,
        filter_dir_btn,
        filter_file_btn,
        name_col_btn,
        name_col_label,
        size_col_btn,
        size_col_label,
        details_stack,
        details_empty_row,
        details_store,
        details_scrolled,
        details_footer,
    }
}

fn install_paned_ratio_guard(main_paned: &gtk::Paned, treemap_area: &gtk::DrawingArea) {
    let initial_split_applied = Rc::new(Cell::new(false));
    let clamp_guard = Rc::new(Cell::new(false));
    let enforce_min_middle_ratio: Rc<dyn Fn(&gtk::Paned)> = Rc::new({
        let clamp_guard = clamp_guard.clone();
        move |paned: &gtk::Paned| {
            if clamp_guard.get() {
                return;
            }

            let disk_width = paned.width();
            if disk_width <= 0 {
                return;
            }

            // 中间主视图（磁盘分析主区域）宽度至少占总宽度的 2/3。
            let total_width = paned
                .ancestor(gtk::Paned::static_type())
                .and_then(|widget| widget.downcast::<gtk::Paned>().ok())
                .map_or(disk_width, |outer| outer.width());
            if total_width <= 0 {
                return;
            }

            let mut min_pos =
                i32::try_from((i64::from(total_width) * 2 + 2) / 3).unwrap_or(i32::MAX);
            let max_pos = disk_width.saturating_sub(1);
            min_pos = min_pos.clamp(0, max_pos);
            if paned.position() >= min_pos {
                return;
            }

            clamp_guard.set(true);
            paned.set_position(min_pos);
            clamp_guard.set(false);
        }
    });

    main_paned.connect_notify_local(Some("position"), {
        let initial_split_applied = initial_split_applied.clone();
        let enforce_min_middle_ratio = enforce_min_middle_ratio.clone();
        move |paned, _| {
            if initial_split_applied.get() {
                enforce_min_middle_ratio(paned);
            }
        }
    });

    // Only keep a one-shot tick callback for the initial layout width, then Break
    // so the GTK frame clock can go idle (no 60fps spin-loop).
    {
        let initial_split_applied = initial_split_applied.clone();
        let enforce_min_middle_ratio = enforce_min_middle_ratio.clone();
        main_paned.add_tick_callback(move |paned, _| {
            let disk_width = paned.width();
            if disk_width <= 0 {
                return glib::ControlFlow::Continue;
            }

            let default_pos = disk_width.saturating_mul(7) / 10;
            paned.set_position(default_pos);
            initial_split_applied.set(true);
            enforce_min_middle_ratio(paned);
            glib::ControlFlow::Break
        });
    }

    // Re-enforce ratio only when the canvas actually resizes.
    let paned_weak = main_paned.downgrade();
    treemap_area.connect_resize(move |_, _, _| {
        if !initial_split_applied.get() {
            return;
        }
        if let Some(paned) = paned_weak.upgrade() {
            enforce_min_middle_ratio(&paned);
        }
    });
}

fn update_sort_header_labels(
    name_col_label: &gtk::Label,
    size_col_label: &gtk::Label,
    sort: EntrySort,
    lang: Language,
) {
    let name_base = pick(lang, "名称", "Name");
    let size_base = pick(lang, "占用 / 比例", "Size / Share");

    let name_text = match sort {
        EntrySort::NameAsc => format!("{name_base} ↑"),
        EntrySort::NameDesc => format!("{name_base} ↓"),
        _ => name_base.to_string(),
    };

    let size_text = match sort {
        EntrySort::SizeDesc => format!("{size_base} ↓"),
        EntrySort::SizeAsc => format!("{size_base} ↑"),
        _ => size_base.to_string(),
    };

    name_col_label.set_label(&name_text);
    size_col_label.set_label(&size_text);
}

fn ensure_disk_style() {
    DISK_STYLE_ONCE.call_once(|| {
        let provider = gtk::CssProvider::new();
        provider.load_from_string(DISK_PAGE_CSS);

        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}
