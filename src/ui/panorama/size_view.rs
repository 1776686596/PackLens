use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::runtime;
use crate::services::package_size::{
    calculate_package_size_details, PackageTarget, SizeEntry, SizeScanError, SizeScanEvent,
    SizeScanPhase, SizeScanProgress, SizeScanResult,
};
use crate::ui::common::clear_box;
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

pub(super) struct SizeView {
    scroll: gtk::ScrolledWindow,
    detail_stack: gtk::Stack,
    detail_size_row: adw::ActionRow,
    summary_row: adw::ActionRow,
    targets_row: adw::ActionRow,
    detail_list: gtk::Box,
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

    let detail_list = gtk::Box::new(gtk::Orientation::Vertical, 4);
    detail_list.set_hexpand(true);
    detail_list.add_css_class("boxed-list");
    group.add(&detail_list);

    let back_btn = gtk::Button::with_label(pick(lang, "返回详情", "Back to details"));
    back_btn.set_halign(gtk::Align::Start);
    let refresh_btn = gtk::Button::with_label(pick(lang, "重新统计", "Rescan"));
    refresh_btn.set_halign(gtk::Align::Start);
    let cancel_btn = gtk::Button::with_label(pick(lang, "取消统计", "Cancel scan"));
    cancel_btn.set_halign(gtk::Align::Start);
    cancel_btn.set_sensitive(false);

    let btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_box.set_margin_top(8);
    btn_box.set_margin_bottom(8);
    btn_box.set_margin_start(12);
    btn_box.set_margin_end(12);
    btn_box.append(&back_btn);
    btn_box.append(&refresh_btn);
    btn_box.append(&cancel_btn);

    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    container.set_margin_top(12);
    container.set_margin_bottom(12);
    container.set_margin_start(12);
    container.set_margin_end(12);
    container.append(&btn_box);
    container.append(&group);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&container)
        .build();

    let view = Rc::new(SizeView {
        scroll,
        detail_stack: detail_stack.clone(),
        detail_size_row: detail_size_row.clone(),
        summary_row,
        targets_row,
        detail_list,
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
    pub(super) fn widget(&self) -> &gtk::ScrolledWindow {
        &self.scroll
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
        clear_box(&self.detail_list);
    }

    pub(super) fn start_scan(self: &Rc<Self>, pkg: PackageTarget) {
        self.cancel_active_scan();

        let scan_token = self.page_token.child_token();
        *self.scan_token.borrow_mut() = Some(scan_token.clone());

        clear_box(&self.detail_list);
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
        self.entries.borrow_mut().clone_from(&scan.entries);

        render_size_entries_incremental(
            &self.detail_list,
            scan.entries,
            scan.total_size,
            self.percent_mode.get(),
            self.entry_view.get(),
            self.lang,
        );
    }

    fn rerender_entries(&self) {
        let entries = self.entries.borrow().clone();
        if entries.is_empty() {
            return;
        }
        clear_box(&self.detail_list);
        render_size_entries_incremental(
            &self.detail_list,
            entries,
            self.total_size.get(),
            self.percent_mode.get(),
            self.entry_view.get(),
            self.lang,
        );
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

fn render_size_entries_incremental(
    list: &gtk::Box,
    entries: Vec<SizeEntry>,
    total_size: u64,
    mode: PercentageMode,
    view_mode: EntryViewMode,
    lang: Language,
) {
    const MAX_RENDER_ENTRIES: usize = 1500;
    const CHUNK_SIZE: usize = 120;

    let filtered_entries: Vec<SizeEntry> = entries
        .into_iter()
        .filter(|entry| match view_mode {
            EntryViewMode::Folders => entry.is_dir,
            EntryViewMode::Files => !entry.is_dir,
        })
        .collect();

    if filtered_entries.is_empty() {
        let empty = gtk::Label::new(Some(match (lang, view_mode) {
            (Language::ZhCn, EntryViewMode::Folders) => "当前结果没有可展示的文件夹项",
            (Language::ZhCn, EntryViewMode::Files) => "当前结果没有可展示的文件项",
            (Language::En, EntryViewMode::Folders) => "No folder entries for current result",
            (Language::En, EntryViewMode::Files) => "No file entries for current result",
        }));
        empty.set_halign(gtk::Align::Start);
        empty.add_css_class("dim-label");
        empty.set_margin_top(8);
        list.append(&empty);
        return;
    }

    let max_size = filtered_entries.first().map_or(0_u64, |entry| entry.size);
    let omitted = filtered_entries.len().saturating_sub(MAX_RENDER_ENTRIES);
    let queue = Rc::new(RefCell::new(
        filtered_entries
            .into_iter()
            .take(MAX_RENDER_ENTRIES)
            .collect::<VecDeque<_>>(),
    ));

    let list_for_tick = list.clone();
    glib::idle_add_local(move || {
        let mut q = queue.borrow_mut();
        for _ in 0..CHUNK_SIZE {
            let Some(entry) = q.pop_front() else {
                drop(q);
                if omitted > 0 {
                    let note = gtk::Label::new(Some(&match lang {
                        Language::ZhCn => format!("为保证界面流畅，已省略 {omitted} 条明细"),
                        Language::En => {
                            format!("Omitted {omitted} entries for UI responsiveness")
                        }
                    }));
                    note.set_halign(gtk::Align::Start);
                    note.add_css_class("dim-label");
                    note.set_margin_top(6);
                    list_for_tick.append(&note);
                }
                return glib::ControlFlow::Break;
            };
            append_size_entry_row(&list_for_tick, &entry, max_size, total_size, mode, lang);
        }
        glib::ControlFlow::Continue
    });
}

fn append_size_entry_row(
    list: &gtk::Box,
    entry: &SizeEntry,
    max_size: u64,
    total_size: u64,
    mode: PercentageMode,
    lang: Language,
) {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
    row.add_css_class("size-entry-card");
    row.set_margin_top(3);
    row.set_margin_bottom(3);
    row.set_margin_start(6);
    row.set_margin_end(6);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);

    let path_label = gtk::Label::new(Some(&if entry.is_dir {
        format!("{} {}", pick(lang, "目录", "Dir"), entry.path)
    } else {
        format!("{} {}", pick(lang, "文件", "File"), entry.path)
    }));
    path_label.set_halign(gtk::Align::Start);
    path_label.set_hexpand(true);
    path_label.set_wrap(true);
    path_label.set_xalign(0.0);

    let pct = match mode {
        PercentageMode::RelativeMax => percent_f64(entry.size, max_size).clamp(0.0, 100.0),
        PercentageMode::RelativeTotal => percent_f64(entry.size, total_size).clamp(0.0, 100.0),
    };
    let size_text = format!("{} · {pct:.1}%", format_size(entry.size));
    let value_label = gtk::Label::new(Some(&size_text));
    value_label.set_halign(gtk::Align::End);
    value_label.add_css_class("size-entry-value");
    value_label.add_css_class("monospace");

    top.append(&path_label);
    top.append(&value_label);

    let bar = gtk::ProgressBar::new();
    bar.add_css_class("size-entry-bar");
    if pct >= 66.0 {
        bar.add_css_class("size-entry-bar-high");
    } else if pct >= 33.0 {
        bar.add_css_class("size-entry-bar-mid");
    } else {
        bar.add_css_class("size-entry-bar-low");
    }
    bar.set_fraction((pct / 100.0).clamp(0.0, 1.0));
    bar.set_show_text(false);

    let meta = gtk::Label::new(Some(if entry.is_dir {
        pick(
            lang,
            "目录聚合项（含子文件）",
            "Directory aggregate (includes children)",
        )
    } else {
        pick(lang, "文件明细项", "File detail")
    }));
    meta.add_css_class("size-entry-meta");
    meta.set_xalign(0.0);
    meta.set_halign(gtk::Align::Start);

    row.append(&top);
    row.append(&bar);
    row.append(&meta);
    list.append(&row);
}
