use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::runtime;
use crate::services::package_size::{
    calculate_package_size_details, PackageTarget, SizeEntry, SizeScanError, SizeScanEvent,
    SizeScanPhase, SizeScanProgress, SizeScanResult,
};
use crate::util::{format_duration_ms, format_size, percent_f64};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PercentageMode {
    RelativeMax,
    RelativeTotal,
}

impl PercentageMode {
    fn from_index(index: u32) -> Self {
        match index {
            1 => Self::RelativeTotal,
            _ => Self::RelativeMax,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EntryViewMode {
    Folders,
    Files,
}

impl EntryViewMode {
    fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Files,
            _ => Self::Folders,
        }
    }
}

struct SizeRowItem {
    entry: SizeEntry,
    pct: f64,
}

struct SizeRowWidgets {
    path_label: gtk::Label,
    value_label: gtk::Label,
    bar: gtk::ProgressBar,
    meta_label: gtk::Label,
}

pub(super) struct SizeView {
    container: gtk::Box,
    detail_stack: gtk::Stack,
    detail_size_row: adw::ActionRow,
    summary_row: adw::ActionRow,
    targets_row: adw::ActionRow,
    list_stack: gtk::Stack,
    list_empty_label: gtk::Label,
    list_scrolled: gtk::ScrolledWindow,
    list_store: gtk::gio::ListStore,
    refresh_btn: gtk::Button,
    cancel_btn: gtk::Button,
    percent_mode_dropdown: gtk::DropDown,
    entry_view_dropdown: gtk::DropDown,
    percent_mode: Cell<PercentageMode>,
    entry_view: Cell<EntryViewMode>,
    entries: RefCell<Vec<SizeEntry>>,
    total_size: Cell<u64>,
    request_id: Cell<u64>,
    scan_token: RefCell<Option<CancellationToken>>,
    page_token: CancellationToken,
    lang: Language,
}

pub(super) fn build_size_view(
    token: &CancellationToken,
    detail_stack: &gtk::Stack,
    detail_size_row: &adw::ActionRow,
    lang: Language,
) -> Rc<SizeView> {
    let group = adw::PreferencesGroup::new();
    group.set_title(pick(lang, "大小明细", "Size Details"));

    let summary_row = adw::ActionRow::builder()
        .title(pick(lang, "总大小", "Total Size"))
        .subtitle("-")
        .build();
    group.add(&summary_row);

    let targets_row = adw::ActionRow::builder()
        .title(pick(lang, "统计目标", "Targets"))
        .subtitle("-")
        .build();
    group.add(&targets_row);

    let (mode_row, percent_mode_dropdown, entry_view_dropdown) = build_mode_controls(lang);
    group.add(&mode_row);

    let list_store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    let selection = gtk::NoSelection::new(Some(list_store.clone()));
    let list_view = gtk::ListView::new(Some(selection), Some(build_size_row_factory(lang)));
    list_view.add_css_class("boxed-list");

    let list_scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list_view)
        .build();

    let list_empty_label = gtk::Label::new(None);
    list_empty_label.set_halign(gtk::Align::Start);
    list_empty_label.set_valign(gtk::Align::Start);
    list_empty_label.add_css_class("dim-label");
    list_empty_label.set_margin_top(8);

    let list_stack = gtk::Stack::new();
    list_stack.set_vexpand(true);
    list_stack.add_named(&list_scrolled, Some("list"));
    list_stack.add_named(&list_empty_label, Some("empty"));
    list_stack.set_visible_child_name("empty");

    let back_btn = gtk::Button::with_label(pick(lang, "返回详情", "Back to details"));
    back_btn.set_halign(gtk::Align::Start);
    let refresh_btn = gtk::Button::with_label(pick(lang, "重新统计", "Rescan"));
    refresh_btn.set_halign(gtk::Align::Start);
    let cancel_btn = gtk::Button::with_label(pick(lang, "取消统计", "Cancel scan"));
    cancel_btn.set_halign(gtk::Align::Start);
    cancel_btn.set_sensitive(false);

    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_margin_top(4);
    btn_box.set_margin_bottom(4);
    btn_box.append(&back_btn);
    btn_box.append(&refresh_btn);
    btn_box.append(&cancel_btn);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 8);
    container.set_vexpand(true);
    container.set_margin_top(12);
    container.set_margin_bottom(12);
    container.set_margin_start(12);
    container.set_margin_end(12);
    container.append(&btn_box);
    container.append(&group);
    container.append(&list_stack);

    let view = Rc::new(SizeView {
        container,
        detail_stack: detail_stack.clone(),
        detail_size_row: detail_size_row.clone(),
        summary_row,
        targets_row,
        list_stack,
        list_empty_label,
        list_scrolled,
        list_store,
        refresh_btn,
        cancel_btn,
        percent_mode_dropdown,
        entry_view_dropdown,
        percent_mode: Cell::new(PercentageMode::RelativeMax),
        entry_view: Cell::new(EntryViewMode::Folders),
        entries: RefCell::new(Vec::new()),
        total_size: Cell::new(0),
        request_id: Cell::new(0),
        scan_token: RefCell::new(None),
        page_token: token.clone(),
        lang,
    });

    wire_size_view_controls(&view, &back_btn);
    view
}

impl SizeView {
    pub(super) fn widget(&self) -> &gtk::Box {
        &self.container
    }

    pub(super) fn connect_rescan(&self, callback: impl Fn() + 'static) {
        self.refresh_btn.connect_clicked(move |_| callback());
    }

    pub(super) fn cancel_active_scan(&self) {
        if let Some(token) = self.scan_token.borrow_mut().take() {
            token.cancel();
        }
    }

    pub(super) fn reset_for_selection(&self, has_package: bool) {
        self.request_id.set(self.request_id.get().saturating_add(1));
        self.refresh_btn.set_sensitive(has_package);
        self.cancel_btn.set_sensitive(false);
        self.percent_mode_dropdown.set_selected(0);
        self.percent_mode.set(PercentageMode::RelativeMax);
        self.entry_view_dropdown.set_selected(0);
        self.entry_view.set(EntryViewMode::Folders);
        self.total_size.set(0);
        self.entries.borrow_mut().clear();
        self.summary_row.set_subtitle("-");
        self.targets_row.set_subtitle("-");
        self.targets_row.set_tooltip_text(None);
        self.list_store.remove_all();
        self.list_empty_label.set_text("");
        self.list_stack.set_visible_child_name("empty");
    }

    pub(super) fn start_scan(self: &Rc<Self>, pkg: PackageTarget) {
        self.cancel_active_scan();

        let scan_token = self.page_token.child_token();
        *self.scan_token.borrow_mut() = Some(scan_token.clone());

        self.list_store.remove_all();
        self.list_empty_label.set_text("");
        self.list_stack.set_visible_child_name("empty");
        self.summary_row
            .set_subtitle(pick(self.lang, "计算中...", "Calculating..."));
        self.targets_row
            .set_subtitle(pick(self.lang, "准备统计目标...", "Preparing targets..."));
        self.targets_row.set_tooltip_text(None);
        self.detail_size_row
            .set_subtitle(pick(self.lang, "计算中，请稍候...", "Calculating..."));
        self.detail_size_row.set_sensitive(false);
        self.refresh_btn.set_sensitive(false);
        self.cancel_btn.set_sensitive(true);
        self.detail_stack.set_visible_child_name("size-detail");

        let request_id = self.request_id.get().saturating_add(1);
        self.request_id.set(request_id);

        let (tx, rx) = async_channel::bounded::<SizeScanEvent>(64);
        runtime::spawn(async move {
            let result =
                calculate_package_size_details(&pkg, scan_token, tx.clone(), request_id).await;
            let _ = tx
                .send(SizeScanEvent::Finished { request_id, result })
                .await;
        });

        let view = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                match event {
                    SizeScanEvent::Progress {
                        request_id: done_id,
                        progress,
                    } => {
                        if done_id != view.request_id.get() {
                            continue;
                        }
                        let text = format_size_scan_progress(&progress, view.lang);
                        let safe = glib::markup_escape_text(&text);
                        view.summary_row.set_subtitle(&safe);
                        view.detail_size_row.set_subtitle(&safe);
                    }
                    SizeScanEvent::Finished {
                        request_id: done_id,
                        result,
                    } => {
                        if done_id != view.request_id.get() {
                            return;
                        }
                        view.handle_scan_finished(result);
                        break;
                    }
                }
            }
        });
    }

    fn handle_scan_finished(&self, result: Result<SizeScanResult, SizeScanError>) {
        let _ = self.scan_token.borrow_mut().take();

        match result {
            Ok(scan) => self.apply_scan_result(scan),
            Err(SizeScanError::Cancelled) => {
                self.summary_row
                    .set_subtitle(pick(self.lang, "已取消", "Cancelled"));
                self.detail_size_row
                    .set_subtitle(pick(self.lang, "统计已取消", "Scan cancelled"));
                self.targets_row.set_subtitle("-");
                self.targets_row.set_tooltip_text(None);
            }
            Err(SizeScanError::Failed(_)) => {
                self.summary_row
                    .set_subtitle(pick(self.lang, "统计失败", "Failed"));
                self.detail_size_row.set_subtitle(pick(
                    self.lang,
                    "统计失败（可重试）",
                    "Failed (retry)",
                ));
                self.targets_row.set_subtitle("-");
                self.targets_row.set_tooltip_text(None);
            }
        }

        self.detail_size_row.set_sensitive(true);
        self.refresh_btn.set_sensitive(true);
        self.cancel_btn.set_sensitive(false);
        self.detail_stack.set_visible_child_name("size-detail");
    }

    fn apply_scan_result(&self, scan: SizeScanResult) {
        if scan.targets.is_empty() {
            self.targets_row.set_subtitle("-");
            self.targets_row.set_tooltip_text(None);
        } else {
            let subtitle = match self.lang {
                Language::ZhCn => format!("{} 个路径（悬停查看）", scan.targets.len()),
                Language::En => format!("{} path(s) (hover to view)", scan.targets.len()),
            };
            self.targets_row
                .set_subtitle(&glib::markup_escape_text(&subtitle));
            let tip = scan
                .targets
                .iter()
                .map(|t| {
                    if t.recursive {
                        format!("[R] {}", t.path)
                    } else {
                        format!("[F] {}", t.path)
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            self.targets_row.set_tooltip_text(Some(&tip));
        }

        if scan.entries.is_empty() {
            if scan.permission_denied {
                self.summary_row.set_subtitle(pick(
                    self.lang,
                    "无权限读取统计目标",
                    "Permission denied",
                ));
                self.detail_size_row.set_subtitle(pick(
                    self.lang,
                    "无权限读取统计目标（可调整权限后重试）",
                    "Permission denied (adjust permissions and retry)",
                ));
            } else {
                self.summary_row.set_subtitle(pick(
                    self.lang,
                    "未找到可统计文件",
                    "No measurable files",
                ));
                self.detail_size_row.set_subtitle(pick(
                    self.lang,
                    "未找到可统计文件（可重试）",
                    "No measurable files",
                ));
            }
            return;
        }

        let summary_text = format_scan_summary(&scan, self.lang);
        self.summary_row.set_subtitle(&summary_text);
        self.detail_size_row.set_subtitle(&summary_text);

        self.total_size.set(scan.total_size);
        *self.entries.borrow_mut() = scan.entries;
        self.rerender_entries();
    }

    fn rerender_entries(&self) {
        let entries = self.entries.borrow();
        if entries.is_empty() {
            self.list_store.remove_all();
            self.list_stack.set_visible_child_name("empty");
            return;
        }

        let mode = self.percent_mode.get();
        let view_mode = self.entry_view.get();
        let total_size = self.total_size.get();

        let filtered: Vec<&SizeEntry> = entries
            .iter()
            .filter(|entry| match view_mode {
                EntryViewMode::Folders => entry.is_dir,
                EntryViewMode::Files => !entry.is_dir,
            })
            .collect();

        if filtered.is_empty() {
            self.list_store.remove_all();
            self.list_empty_label
                .set_text(match (self.lang, view_mode) {
                    (Language::ZhCn, EntryViewMode::Folders) => "当前结果没有可展示的文件夹项",
                    (Language::ZhCn, EntryViewMode::Files) => "当前结果没有可展示的文件项",
                    (Language::En, EntryViewMode::Folders) => {
                        "No folder entries for current result"
                    }
                    (Language::En, EntryViewMode::Files) => "No file entries for current result",
                });
            self.list_stack.set_visible_child_name("empty");
            return;
        }

        let max_size = filtered.first().map_or(0_u64, |entry| entry.size);
        let items: Vec<glib::BoxedAnyObject> = filtered
            .into_iter()
            .map(|entry| {
                let pct = match mode {
                    PercentageMode::RelativeMax => {
                        percent_f64(entry.size, max_size).clamp(0.0, 100.0)
                    }
                    PercentageMode::RelativeTotal => {
                        percent_f64(entry.size, total_size).clamp(0.0, 100.0)
                    }
                };
                glib::BoxedAnyObject::new(SizeRowItem {
                    entry: entry.clone(),
                    pct,
                })
            })
            .collect();

        self.list_store.splice(0, self.list_store.n_items(), &items);
        self.list_scrolled.vadjustment().set_value(0.0);
        self.list_stack.set_visible_child_name("list");
    }
}

fn wire_size_view_controls(view: &Rc<SizeView>, back_btn: &gtk::Button) {
    {
        let stack = view.detail_stack.clone();
        back_btn.connect_clicked(move |_| stack.set_visible_child_name("detail"));
    }

    {
        let view_ref = view.clone();
        view.percent_mode_dropdown
            .connect_selected_notify(move |dropdown| {
                view_ref
                    .percent_mode
                    .set(PercentageMode::from_index(dropdown.selected()));
                view_ref.rerender_entries();
            });
    }

    {
        let view_ref = view.clone();
        view.entry_view_dropdown
            .connect_selected_notify(move |dropdown| {
                view_ref
                    .entry_view
                    .set(EntryViewMode::from_index(dropdown.selected()));
                view_ref.rerender_entries();
            });
    }

    {
        let view_ref = view.clone();
        view.cancel_btn.connect_clicked(move |_| {
            view_ref.cancel_active_scan();
            view_ref
                .request_id
                .set(view_ref.request_id.get().saturating_add(1));
            view_ref
                .summary_row
                .set_subtitle(pick(view_ref.lang, "已取消", "Cancelled"));
            view_ref.detail_size_row.set_subtitle(pick(
                view_ref.lang,
                "统计已取消",
                "Scan cancelled",
            ));
            view_ref.targets_row.set_subtitle("-");
            view_ref.targets_row.set_tooltip_text(None);
            view_ref.detail_size_row.set_sensitive(true);
            view_ref.cancel_btn.set_sensitive(false);
            view_ref.refresh_btn.set_sensitive(true);
        });
    }
}

fn build_size_row_factory(lang: Language) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
        row.add_css_class("size-entry-card");
        row.set_margin_top(3);
        row.set_margin_bottom(3);
        row.set_margin_start(6);
        row.set_margin_end(6);

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);

        let path_label = gtk::Label::new(None);
        path_label.set_halign(gtk::Align::Start);
        path_label.set_hexpand(true);
        path_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        path_label.set_xalign(0.0);

        let value_label = gtk::Label::new(None);
        value_label.set_halign(gtk::Align::End);
        value_label.add_css_class("size-entry-value");
        value_label.add_css_class("monospace");

        top.append(&path_label);
        top.append(&value_label);

        let bar = gtk::ProgressBar::new();
        bar.add_css_class("size-entry-bar");
        bar.set_show_text(false);

        let meta_label = gtk::Label::new(None);
        meta_label.add_css_class("size-entry-meta");
        meta_label.set_xalign(0.0);
        meta_label.set_halign(gtk::Align::Start);

        row.append(&top);
        row.append(&bar);
        row.append(&meta_label);

        item.set_child(Some(&row));
        unsafe {
            item.set_data(
                "size-row-widgets",
                SizeRowWidgets {
                    path_label,
                    value_label,
                    bar,
                    meta_label,
                },
            );
        }
    });

    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let widgets = unsafe { item.data::<SizeRowWidgets>("size-row-widgets") };
        let Some(widgets_ptr) = widgets else {
            return;
        };
        let widgets = unsafe { widgets_ptr.as_ref() };

        let data: std::cell::Ref<SizeRowItem> = obj.borrow();
        let entry = &data.entry;
        let pct = data.pct;

        let path_text = if entry.is_dir {
            format!("{} {}", pick(lang, "目录", "Dir"), entry.path)
        } else {
            format!("{} {}", pick(lang, "文件", "File"), entry.path)
        };
        widgets.path_label.set_text(&path_text);
        widgets.path_label.set_tooltip_text(Some(&entry.path));
        widgets
            .value_label
            .set_text(&format!("{} · {pct:.1}%", format_size(entry.size)));

        widgets.bar.remove_css_class("size-entry-bar-high");
        widgets.bar.remove_css_class("size-entry-bar-mid");
        widgets.bar.remove_css_class("size-entry-bar-low");
        if pct >= 66.0 {
            widgets.bar.add_css_class("size-entry-bar-high");
        } else if pct >= 33.0 {
            widgets.bar.add_css_class("size-entry-bar-mid");
        } else {
            widgets.bar.add_css_class("size-entry-bar-low");
        }
        widgets.bar.set_fraction((pct / 100.0).clamp(0.0, 1.0));

        widgets.meta_label.set_text(if entry.is_dir {
            pick(
                lang,
                "目录聚合项（含子文件）",
                "Directory aggregate (includes children)",
            )
        } else {
            pick(lang, "文件明细项", "File detail")
        });
    });

    factory
}

fn build_mode_controls(lang: Language) -> (gtk::Box, gtk::DropDown, gtk::DropDown) {
    let mode_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    mode_row.set_margin_start(6);
    mode_row.set_margin_end(6);
    mode_row.set_homogeneous(true);
    mode_row.add_css_class("size-mode-row");

    let percent_mode_dropdown = gtk::DropDown::from_strings(&[
        pick(lang, "相对最大项", "Relative to max"),
        pick(lang, "相对总大小", "Relative to total"),
    ]);
    let percent_box =
        wrap_mode_dropdown(pick(lang, "占比口径", "Ratio mode"), &percent_mode_dropdown);

    let entry_view_dropdown = gtk::DropDown::from_strings(&[
        pick(lang, "按文件夹", "Folders"),
        pick(lang, "按文件", "Files"),
    ]);
    let entry_box = wrap_mode_dropdown(pick(lang, "显示方式", "View mode"), &entry_view_dropdown);

    mode_row.append(&percent_box);
    mode_row.append(&entry_box);
    (mode_row, percent_mode_dropdown, entry_view_dropdown)
}

fn wrap_mode_dropdown(label_text: &str, dropdown: &gtk::DropDown) -> gtk::Box {
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    container.set_hexpand(true);
    container.add_css_class("size-mode-box");

    let label = gtk::Label::new(Some(label_text));
    label.set_halign(gtk::Align::Start);
    label.set_hexpand(true);
    label.add_css_class("size-mode-label");

    dropdown.set_selected(0);
    dropdown.add_css_class("size-mode-dropdown");
    dropdown.set_size_request(172, -1);

    container.append(&label);
    container.append(dropdown);
    container
}

fn format_scan_summary(scan: &SizeScanResult, lang: Language) -> String {
    let summary = format_size(scan.total_size);
    if !scan.truncated && !scan.permission_denied {
        return summary;
    }

    match lang {
        Language::ZhCn => {
            let mut reasons = Vec::new();
            if scan.truncated {
                reasons.push("文件过多");
            }
            if scan.permission_denied {
                reasons.push("权限不足");
            }
            format!("{summary}（可能不完整：{}）", reasons.join("、"))
        }
        Language::En => {
            let mut reasons = Vec::new();
            if scan.truncated {
                reasons.push("too many files");
            }
            if scan.permission_denied {
                reasons.push("permission denied");
            }
            format!("{summary} (may be incomplete: {})", reasons.join(", "))
        }
    }
}

fn format_size_scan_progress(progress: &SizeScanProgress, lang: Language) -> String {
    let elapsed = format_duration_ms(progress.elapsed_ms);
    let eta = progress.eta_ms.filter(|v| *v > 0).map(format_duration_ms);

    match progress.phase {
        SizeScanPhase::PreparingTargets => match lang {
            Language::ZhCn => format!("准备统计目标... · 已耗时 {elapsed}"),
            Language::En => format!("Preparing targets... · Elapsed {elapsed}"),
        },
        SizeScanPhase::ScanningTargets => {
            let count = if progress.targets_total > 0 {
                format!("{}/{}", progress.targets_done, progress.targets_total)
            } else {
                "-".to_string()
            };

            let current_part = progress
                .current_path
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|v| match lang {
                    Language::ZhCn => format!(" · 当前 {v}"),
                    Language::En => format!(" · Current {v}"),
                })
                .unwrap_or_default();

            let files_part = if progress.scanned_files > 0 {
                match lang {
                    Language::ZhCn => format!(" · 已扫描 {} 文件", progress.scanned_files),
                    Language::En => format!(" · {} files", progress.scanned_files),
                }
            } else {
                String::new()
            };

            let eta_part = eta
                .as_deref()
                .map(|v| match lang {
                    Language::ZhCn => format!(" · 预计剩余 {v}"),
                    Language::En => format!(" · ETA {v}"),
                })
                .unwrap_or_default();

            match lang {
                Language::ZhCn => {
                    format!("已完成 {count}{current_part}{files_part} · 已耗时 {elapsed}{eta_part}")
                }
                Language::En => {
                    format!("Done {count}{current_part}{files_part} · Elapsed {elapsed}{eta_part}")
                }
            }
        }
    }
}
