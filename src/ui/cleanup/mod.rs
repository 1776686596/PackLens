mod format;

use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::models::{CleanupSuggestion, RiskLevel};
use crate::runtime;
use crate::services::cleanup::{
    self, build_copy_text, plan_cleanup_run, run_selected_cleanups, CleanupEvent, CleanupRunEvent,
    CleanupRunPlan,
};
use crate::ui::common::{clear_list_box, copy_text_to_clipboard};
use crate::util::format_size;

use format::{format_confirm_info, suggestion_subtitle, suggestion_title, suggestion_tooltip};

static SCAN_SEQ: AtomicU64 = AtomicU64::new(1);

struct CleanupPage {
    banner: adw::Banner,
    confirm_revealer: gtk::Revealer,
    confirm_label: gtk::Label,
    progress_badge: gtk::Label,
    stack: gtk::Stack,
    list: gtk::ListBox,
    summary_label: gtk::Label,
    copy_btn: gtk::Button,
    run_btn: gtk::Button,
    active_scan_id: Cell<u64>,
    sources_seen: RefCell<HashSet<String>>,
    suggestions: RefCell<Vec<CleanupSuggestion>>,
    seen_commands: RefCell<HashSet<String>>,
    selection: RefCell<HashSet<String>>,
    pending_run: RefCell<CleanupRunPlan>,
    scan_tx: async_channel::Sender<CleanupEvent>,
    page_token: CancellationToken,
    lang: Language,
}

pub fn build(token: &CancellationToken, lang: Language) -> adw::NavigationPage {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let banner = adw::Banner::new("");
    banner.set_revealed(false);
    vbox.append(&banner);

    let (confirm_revealer, confirm_label, confirm_cancel_btn, confirm_ok_btn) =
        build_confirm_bar(lang);
    vbox.append(&confirm_revealer);

    let (toolbar, rescan_btn, progress_badge) = build_toolbar(lang);
    vbox.append(&toolbar);

    let (stack, list, summary_label, copy_btn, run_btn) = build_content_stack(lang);
    vbox.append(&stack);

    let (tx, rx) = async_channel::bounded::<CleanupEvent>(32);

    let page = Rc::new(CleanupPage {
        banner,
        confirm_revealer,
        confirm_label,
        progress_badge,
        stack,
        list,
        summary_label,
        copy_btn,
        run_btn,
        active_scan_id: Cell::new(0),
        sources_seen: RefCell::new(HashSet::new()),
        suggestions: RefCell::new(Vec::new()),
        seen_commands: RefCell::new(HashSet::new()),
        selection: RefCell::new(HashSet::new()),
        pending_run: RefCell::new(CleanupRunPlan::default()),
        scan_tx: tx,
        page_token: token.clone(),
        lang,
    });

    wire_actions(&page, &rescan_btn, &confirm_cancel_btn, &confirm_ok_btn);
    page.start_scan();

    let page_owner = page.clone();
    let cancel_token = token.clone();
    glib::spawn_future_local(async move {
        cancel_token.cancelled().await;
        drop(page_owner);
    });

    let weak = Rc::downgrade(&page);
    glib::spawn_future_local(async move {
        while let Ok(event) = rx.recv().await {
            let Some(page) = weak.upgrade() else {
                break;
            };
            page.handle_scan_event(event);
        }
    });

    adw::NavigationPage::builder()
        .title(pick(lang, "清理助手", "Cleanup Assistant"))
        .child(&vbox)
        .build()
}

impl CleanupPage {
    fn start_scan(&self) {
        self.banner.set_revealed(false);
        self.confirm_revealer.set_reveal_child(false);
        *self.pending_run.borrow_mut() = CleanupRunPlan::default();
        self.selection.borrow_mut().clear();
        self.seen_commands.borrow_mut().clear();
        self.suggestions.borrow_mut().clear();
        self.sources_seen.borrow_mut().clear();

        let scan_id = SCAN_SEQ.fetch_add(1, Ordering::Relaxed);
        self.active_scan_id.set(scan_id);

        self.progress_badge
            .set_label(pick(self.lang, "扫描中...", "Scanning..."));
        self.stack.set_visible_child_name("loading");

        let tx = self.scan_tx.clone();
        let token = self.page_token.clone();
        runtime::spawn(async move {
            cleanup::scan_all(tx, token, scan_id).await;
        });
    }

    fn handle_scan_event(self: &Rc<Self>, event: CleanupEvent) {
        if event.scan_id != self.active_scan_id.get() {
            return;
        }

        self.sources_seen.borrow_mut().insert(event.source);
        let added_any = !event.suggestions.is_empty();
        if added_any {
            let mut seen_cmds = self.seen_commands.borrow_mut();
            let mut selection = self.selection.borrow_mut();
            for s in &event.suggestions {
                if seen_cmds.insert(s.command.clone()) && matches!(s.risk_level, RiskLevel::Safe) {
                    selection.insert(s.command.clone());
                }
            }
            drop(seen_cmds);
            drop(selection);
            self.suggestions.borrow_mut().extend(event.suggestions);
        }

        let total = event.total_sources.max(1);
        let seen = self.sources_seen.borrow().len();
        if seen >= total {
            self.progress_badge
                .set_label(pick(self.lang, "扫描完成", "Scan finished"));
        } else {
            self.progress_badge.set_label(&match self.lang {
                Language::ZhCn => format!("扫描中（{seen}/{total}）"),
                Language::En => format!("Scanning ({seen}/{total})"),
            });
        }

        if added_any {
            self.rebuild_list();
            self.stack.set_visible_child_name("content");
        } else if seen >= total && self.suggestions.borrow().is_empty() {
            self.stack.set_visible_child_name("empty");
        }
    }

    fn rebuild_list(self: &Rc<Self>) {
        clear_list_box(&self.list);

        let mut suggestions = self.suggestions.borrow().clone();
        suggestions.sort_by(|a, b| b.estimated_bytes.cmp(&a.estimated_bytes));

        let current_selection = self.selection.borrow().clone();
        for s in &suggestions {
            let is_selected = current_selection.contains(&s.command);

            let title_text = glib::markup_escape_text(&suggestion_title(s, self.lang));
            let subtitle_text = glib::markup_escape_text(&suggestion_subtitle(s, self.lang));
            let row = adw::ActionRow::builder()
                .title(title_text)
                .subtitle(subtitle_text)
                .build();
            row.set_tooltip_text(Some(&suggestion_tooltip(s, self.lang)));

            let check = gtk::CheckButton::new();
            check.set_valign(gtk::Align::Center);
            check.set_active(is_selected);
            row.add_prefix(&check);

            let size_label = gtk::Label::new(Some(&format_size(s.estimated_bytes)));
            size_label.add_css_class("monospace");
            size_label.set_xalign(1.0);
            row.add_suffix(&size_label);

            let command_key = s.command.clone();
            let weak = Rc::downgrade(self);
            check.connect_toggled(move |btn| {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                if btn.is_active() {
                    page.selection.borrow_mut().insert(command_key.clone());
                } else {
                    page.selection.borrow_mut().remove(&command_key);
                }
                page.update_summary();
            });

            self.list.append(&row);
        }

        self.update_summary();
    }

    fn update_summary(&self) {
        let selected = self.selection.borrow();
        let mut count = 0usize;
        let mut bytes: u64 = 0;
        let mut sudo = 0usize;
        for s in self.suggestions.borrow().iter() {
            if !selected.contains(&s.command) {
                continue;
            }
            count += 1;
            bytes = bytes.saturating_add(s.estimated_bytes);
            if s.requires_sudo {
                sudo += 1;
            }
        }

        let label = match self.lang {
            Language::ZhCn => format!(
                "已选择 {count} 项（需 sudo {sudo}）· 预计释放 {}",
                format_size(bytes)
            ),
            Language::En => format!(
                "Selected {count} (sudo {sudo}) · est. free {}",
                format_size(bytes)
            ),
        };
        self.summary_label.set_label(&label);
        let has_any = count > 0;
        self.copy_btn.set_sensitive(has_any);
        self.run_btn.set_sensitive(has_any && count > sudo);
    }

    fn copy_selected(&self) {
        let text = build_copy_text(&self.suggestions.borrow(), &self.selection.borrow());
        if text.is_empty() {
            self.show_banner(pick(self.lang, "未选择任何清理项", "Nothing selected"));
            return;
        }
        if copy_text_to_clipboard(&text) {
            self.show_banner(pick(self.lang, "已复制到剪贴板", "Copied to clipboard"));
        } else {
            self.show_banner(pick(
                self.lang,
                "复制失败：无可用显示",
                "Copy failed: no display",
            ));
        }
    }

    fn request_run(&self) {
        let selected = self.selected_suggestions();
        if selected.is_empty() {
            self.show_banner(pick(self.lang, "未选择任何清理项", "Nothing selected"));
            return;
        }

        let plan = plan_cleanup_run(&selected);
        *self.pending_run.borrow_mut() = plan.clone();

        if plan.targets.is_empty() {
            self.show_banner(pick(
                self.lang,
                "所选项目需要 sudo，建议复制命令到终端执行",
                "Selected items require sudo; copy commands and run in terminal",
            ));
            return;
        }

        self.confirm_label
            .set_label(&format_confirm_info(&plan, self.lang));
        self.confirm_revealer.set_reveal_child(true);
    }

    fn execute_pending_run(self: &Rc<Self>) {
        self.confirm_revealer.set_reveal_child(false);
        let plan = self.pending_run.borrow().clone();
        if plan.targets.is_empty() {
            return;
        }

        self.progress_badge
            .set_label(pick(self.lang, "清理中...", "Cleaning..."));

        let (run_tx, run_rx) = async_channel::bounded::<CleanupRunEvent>(32);
        runtime::spawn(async move {
            run_selected_cleanups(run_tx, plan).await;
        });

        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = run_rx.recv().await {
                let Some(page) = weak.upgrade() else {
                    break;
                };
                page.handle_run_event(event);
            }
        });
    }

    fn handle_run_event(&self, event: CleanupRunEvent) {
        match event {
            CleanupRunEvent::Progress {
                current,
                total,
                cmd,
            } => {
                self.progress_badge.set_label(&match self.lang {
                    Language::ZhCn => format!("清理中（{current}/{total}）"),
                    Language::En => format!("Cleaning ({current}/{total})"),
                });
                let msg = match self.lang {
                    Language::ZhCn => format!("正在执行：{cmd}"),
                    Language::En => format!("Running: {cmd}"),
                };
                self.show_banner(&msg);
            }
            CleanupRunEvent::Failed { error } => {
                let msg = format!("{}: {error}", pick(self.lang, "失败", "Failed"));
                self.show_banner(&msg);
            }
            CleanupRunEvent::Finished {
                ok,
                failed,
                skipped_sudo,
            } => {
                let title = match self.lang {
                    Language::ZhCn => {
                        format!("清理完成：成功 {ok} · 失败 {failed} · 需 sudo 跳过 {skipped_sudo}")
                    }
                    Language::En => format!(
                        "Cleanup done: ok {ok}, failed {failed}, skipped sudo {skipped_sudo}"
                    ),
                };
                self.show_banner(&title);
                self.progress_badge
                    .set_label(pick(self.lang, "扫描中...", "Scanning..."));
                self.start_scan();
            }
        }
    }

    fn selected_suggestions(&self) -> Vec<CleanupSuggestion> {
        let selected = self.selection.borrow();
        self.suggestions
            .borrow()
            .iter()
            .filter(|s| selected.contains(&s.command))
            .cloned()
            .collect()
    }

    fn show_banner(&self, title: &str) {
        self.banner.set_title(title);
        self.banner.set_revealed(true);
    }
}

fn wire_actions(
    page: &Rc<CleanupPage>,
    rescan_btn: &gtk::Button,
    confirm_cancel_btn: &gtk::Button,
    confirm_ok_btn: &gtk::Button,
) {
    {
        let weak = Rc::downgrade(page);
        rescan_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.start_scan();
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        confirm_cancel_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.confirm_revealer.set_reveal_child(false);
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        confirm_ok_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.execute_pending_run();
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        page.copy_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.copy_selected();
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        page.run_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.request_run();
            }
        });
    }
}

fn build_confirm_bar(lang: Language) -> (gtk::Revealer, gtk::Label, gtk::Button, gtk::Button) {
    let revealer = gtk::Revealer::new();
    revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    revealer.set_reveal_child(false);

    let container = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    container.set_margin_top(6);
    container.set_margin_bottom(6);
    container.set_margin_start(12);
    container.set_margin_end(12);

    let label = gtk::Label::new(None);
    label.set_halign(gtk::Align::Start);
    label.set_hexpand(true);

    let cancel_btn = gtk::Button::with_label(pick(lang, "取消", "Cancel"));
    cancel_btn.add_css_class("flat");
    let ok_btn = gtk::Button::with_label(pick(lang, "确认执行", "Run"));
    ok_btn.add_css_class("suggested-action");

    container.append(&label);
    container.append(&cancel_btn);
    container.append(&ok_btn);
    revealer.set_child(Some(&container));
    (revealer, label, cancel_btn, ok_btn)
}

fn build_toolbar(lang: Language) -> (gtk::Box, gtk::Button, gtk::Label) {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_margin_top(8);
    toolbar.set_margin_bottom(8);
    toolbar.set_margin_start(12);
    toolbar.set_margin_end(12);

    let rescan_btn = gtk::Button::with_label(pick(lang, "重新扫描", "Rescan"));
    rescan_btn.add_css_class("suggested-action");

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);

    let progress_badge = gtk::Label::new(Some(pick(lang, "准备中", "Preparing")));
    progress_badge.add_css_class("disk-badge");
    progress_badge.add_css_class("dim-label");

    toolbar.append(&rescan_btn);
    toolbar.append(&spacer);
    toolbar.append(&progress_badge);
    (toolbar, rescan_btn, progress_badge)
}

fn build_content_stack(
    lang: Language,
) -> (
    gtk::Stack,
    gtk::ListBox,
    gtk::Label,
    gtk::Button,
    gtk::Button,
) {
    let spinner = gtk::Spinner::new();
    spinner.set_spinning(true);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.set_vexpand(true);

    let loading_page = adw::StatusPage::builder()
        .title(pick(lang, "正在扫描可清理项...", "Scanning cleanups..."))
        .child(&spinner)
        .build();

    let empty_page = adw::StatusPage::builder()
        .title(pick(lang, "未发现可清理项", "No cleanups found"))
        .description(pick(
            lang,
            "可能是相关工具未安装，或缓存占用为 0",
            "Tools missing or caches are already empty",
        ))
        .icon_name("edit-clear-all-symbolic")
        .build();

    let content_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content_box.set_margin_top(12);
    content_box.set_margin_bottom(12);
    content_box.set_margin_start(12);
    content_box.set_margin_end(12);

    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let summary_label = gtk::Label::new(Some(pick(lang, "等待数据", "Waiting data")));
    summary_label.set_halign(gtk::Align::Start);
    summary_label.set_hexpand(true);
    summary_label.add_css_class("caption");

    let copy_btn = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .label(pick(lang, "复制命令", "Copy commands"))
        .build();
    copy_btn.add_css_class("flat");
    copy_btn.set_sensitive(false);

    let run_btn = gtk::Button::with_label(pick(lang, "执行清理", "Run cleanup"));
    run_btn.add_css_class("suggested-action");
    run_btn.set_sensitive(false);

    footer.append(&summary_label);
    footer.append(&copy_btn);
    footer.append(&run_btn);

    content_box.append(&scrolled);
    content_box.append(&footer);

    let stack = gtk::Stack::new();
    stack.add_named(&loading_page, Some("loading"));
    stack.add_named(&empty_page, Some("empty"));
    stack.add_named(&content_box, Some("content"));
    (stack, list, summary_label, copy_btn, run_btn)
}
