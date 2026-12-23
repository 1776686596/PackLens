mod list;
mod overview;

use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::runtime;
use crate::services::process_manager::{
    self, is_boost_protected_process, terminate_selected, MemorySnapshot, ProcessIdentity,
    ProcessInfo, ProcessScanEvent, TerminateEvent, TerminateSignal,
};
use crate::util::format_size;

use list::{install_process_list_view, render_process_list};
use overview::{
    boost_button_sensitive, build_metric_card, confirm_text, ensure_process_style,
    scope_toggle_label, update_overview_cards, MetricCard,
};

static SCAN_SEQ: AtomicU64 = AtomicU64::new(1);

struct HeroWidgets {
    container: gtk::Box,
    boost_btn: gtk::Button,
    mem_card: MetricCard,
    swap_card: MetricCard,
    search_entry: gtk::SearchEntry,
    scope_toggle: gtk::ToggleButton,
    rescan_btn: gtk::Button,
    progress_badge: gtk::Label,
}

struct ContentWidgets {
    stack: gtk::Stack,
    scrolled: gtk::ScrolledWindow,
    list_store: gtk::gio::ListStore,
    summary_label: gtk::Label,
    term_btn: gtk::Button,
    kill_btn: gtk::Button,
}

pub(super) struct ProcessPage {
    vbox: gtk::Box,
    banner: adw::Banner,
    confirm_revealer: gtk::Revealer,
    confirm_label: gtk::Label,
    boost_btn: gtk::Button,
    mem_card: MetricCard,
    swap_card: MetricCard,
    search_entry: gtk::SearchEntry,
    scope_toggle: gtk::ToggleButton,
    rescan_btn: gtk::Button,
    progress_badge: gtk::Label,
    stack: gtk::Stack,
    pub(super) scrolled: gtk::ScrolledWindow,
    pub(super) list_store: gtk::gio::ListStore,
    summary_label: gtk::Label,
    term_btn: gtk::Button,
    kill_btn: gtk::Button,
    pub(super) current_uid: u32,
    pub(super) self_pid: u32,
    active_scan_id: Cell<u64>,
    pub(super) processes: RefCell<Vec<ProcessInfo>>,
    pub(super) memory: RefCell<MemorySnapshot>,
    pub(super) selection: RefCell<HashSet<u32>>,
    pub(super) query: RefCell<String>,
    pub(super) show_all: Cell<bool>,
    pending_signal: Cell<TerminateSignal>,
    pending_targets: RefCell<Vec<ProcessIdentity>>,
    scan_in_progress: Cell<bool>,
    terminate_in_progress: Cell<bool>,
    scan_tx: async_channel::Sender<ProcessScanEvent>,
    page_token: CancellationToken,
    pub(super) lang: Language,
}

pub fn build(token: &CancellationToken, lang: Language) -> adw::NavigationPage {
    ensure_process_style();

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let banner = adw::Banner::new("");
    banner.set_revealed(false);
    vbox.append(&banner);

    let hero = build_hero_section(lang);
    vbox.append(&hero.container);

    let (confirm_revealer, confirm_label, confirm_cancel_btn, confirm_ok_btn) =
        build_confirm_bar(lang);
    vbox.append(&confirm_revealer);

    let content = build_content_stack(lang);
    vbox.append(&content.stack);

    let (tx, rx) = async_channel::bounded::<ProcessScanEvent>(8);

    let page = Rc::new(ProcessPage {
        vbox: vbox.clone(),
        banner,
        confirm_revealer,
        confirm_label,
        boost_btn: hero.boost_btn,
        mem_card: hero.mem_card,
        swap_card: hero.swap_card,
        search_entry: hero.search_entry,
        scope_toggle: hero.scope_toggle,
        rescan_btn: hero.rescan_btn,
        progress_badge: hero.progress_badge,
        stack: content.stack,
        scrolled: content.scrolled,
        list_store: content.list_store,
        summary_label: content.summary_label,
        term_btn: content.term_btn,
        kill_btn: content.kill_btn,
        current_uid: process_manager::current_uid(),
        self_pid: process_manager::self_pid(),
        active_scan_id: Cell::new(0),
        processes: RefCell::new(Vec::new()),
        memory: RefCell::new(MemorySnapshot::default()),
        selection: RefCell::new(HashSet::new()),
        query: RefCell::new(String::new()),
        show_all: Cell::new(false),
        pending_signal: Cell::new(TerminateSignal::Term),
        pending_targets: RefCell::new(Vec::new()),
        scan_in_progress: Cell::new(false),
        terminate_in_progress: Cell::new(false),
        scan_tx: tx,
        page_token: token.clone(),
        lang,
    });

    install_process_list_view(&page);
    wire_actions(&page, &confirm_cancel_btn, &confirm_ok_btn);
    start_periodic_timers(&page, token);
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
        .title(pick(lang, "进程管理", "Process Manager"))
        .child(&vbox)
        .build()
}

impl ProcessPage {
    fn update_overview(&self) {
        let m = self.memory.borrow().clone();
        update_overview_cards(&self.mem_card, &self.swap_card, &m, self.lang);
    }

    pub(super) fn update_summary(&self) {
        let selected = self.selection.borrow();
        let mut count = 0usize;
        let mut total_rss: u64 = 0;

        for p in self.processes.borrow().iter() {
            if !selected.contains(&p.pid) {
                continue;
            }
            count += 1;
            if let Some(rss) = p.rss_bytes {
                total_rss = total_rss.saturating_add(rss);
            }
        }

        let label = match self.lang {
            Language::ZhCn => {
                format!("已选择 {count} 项 · RSS 合计 {}", format_size(total_rss))
            }
            Language::En => format!("Selected {count} · total RSS {}", format_size(total_rss)),
        };
        self.summary_label.set_label(&label);
        let has_any = count > 0;
        self.term_btn.set_sensitive(has_any);
        self.kill_btn.set_sensitive(has_any);
    }

    fn rebuild_list(self: &Rc<Self>) {
        render_process_list(self);
    }

    fn start_scan(self: &Rc<Self>) {
        self.banner.set_revealed(false);
        self.confirm_revealer.set_reveal_child(false);
        self.pending_targets.borrow_mut().clear();
        self.selection.borrow_mut().clear();
        self.processes.borrow_mut().clear();
        *self.memory.borrow_mut() = MemorySnapshot::default();
        self.update_overview();
        self.update_summary();

        let scan_id = SCAN_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        self.active_scan_id.set(scan_id);
        self.scan_in_progress.set(true);

        self.progress_badge
            .set_label(pick(self.lang, "扫描中...", "Scanning..."));
        self.boost_btn.set_sensitive(false);
        self.stack.set_visible_child_name("loading");

        let tx = self.scan_tx.clone();
        let token = self.page_token.clone();
        runtime::spawn(async move {
            process_manager::scan_all(tx, token, scan_id).await;
        });

        self.rebuild_list();
    }

    fn refresh_scan(&self) {
        if self.scan_in_progress.get()
            || self.terminate_in_progress.get()
            || self.page_token.is_cancelled()
        {
            return;
        }

        let scan_id = SCAN_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        self.active_scan_id.set(scan_id);
        self.scan_in_progress.set(true);

        self.progress_badge
            .set_label(pick(self.lang, "更新中...", "Updating..."));
        self.boost_btn.set_sensitive(false);

        let tx = self.scan_tx.clone();
        let token = self.page_token.clone();
        runtime::spawn(async move {
            process_manager::scan_all(tx, token, scan_id).await;
        });
    }

    fn handle_scan_event(self: &Rc<Self>, event: ProcessScanEvent) {
        if event.scan_id != self.active_scan_id.get() {
            return;
        }
        self.scan_in_progress.set(false);

        *self.memory.borrow_mut() = event.memory;
        *self.processes.borrow_mut() = event.processes;
        // 剔除已不存在的选择项，避免对新 PID 误操作。
        let existing: HashSet<u32> = self.processes.borrow().iter().map(|p| p.pid).collect();
        self.selection
            .borrow_mut()
            .retain(|pid| existing.contains(pid));

        self.update_overview();
        self.rebuild_list();
        self.update_summary();

        self.progress_badge
            .set_label(pick(self.lang, "已更新", "Updated"));
        self.sync_boost_sensitivity();
        if self.processes.borrow().is_empty() {
            self.stack.set_visible_child_name("empty");
        } else {
            self.stack.set_visible_child_name("content");
        }
    }

    fn prepare_boost(self: &Rc<Self>) {
        // 切回“仅可结束”，减少噪音，便于用户确认即将结束的目标。
        self.scope_toggle.set_active(false);

        let mut candidates: Vec<(ProcessIdentity, u64)> = self
            .processes
            .borrow()
            .iter()
            .filter_map(|p| {
                if !process_manager::can_terminate(self.current_uid, self.self_pid, p) {
                    return None;
                }
                let rss = p.rss_bytes?;
                if rss < 50 * 1024 * 1024 || is_boost_protected_process(p) {
                    return None;
                }
                Some((ProcessIdentity::from(p), rss))
            })
            .collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1));

        let targets: Vec<ProcessIdentity> = candidates
            .into_iter()
            .take(6)
            .map(|(target, _)| target)
            .collect();

        if targets.is_empty() {
            self.show_banner(pick(
                self.lang,
                "没有可推荐的一键加速目标（已避开桌面/音频等关键进程）",
                "No recommended boost targets (critical processes are excluded)",
            ));
            return;
        }

        {
            let mut selected = self.selection.borrow_mut();
            selected.clear();
            for target in &targets {
                selected.insert(target.pid);
            }
        }

        self.pending_signal.set(TerminateSignal::Term);
        self.pending_targets.borrow_mut().clone_from(&targets);

        self.rebuild_list();
        self.update_summary();

        self.confirm_label
            .set_label(&confirm_text(&targets, TerminateSignal::Term, self.lang));
        self.confirm_revealer.set_reveal_child(true);
    }

    fn request_terminate(&self, signal: TerminateSignal) {
        let targets = self.selected_targets();
        if targets.is_empty() {
            self.show_banner(pick(self.lang, "未选择任何进程", "Nothing selected"));
            return;
        }
        self.pending_signal.set(signal);
        self.pending_targets.borrow_mut().clone_from(&targets);
        self.confirm_label
            .set_label(&confirm_text(&targets, signal, self.lang));
        self.confirm_revealer.set_reveal_child(true);
    }

    fn execute_pending_terminate(self: &Rc<Self>) {
        self.confirm_revealer.set_reveal_child(false);
        let signal = self.pending_signal.get();
        let targets = self.pending_targets.borrow().clone();
        if targets.is_empty() || self.terminate_in_progress.get() {
            return;
        }
        self.terminate_in_progress.set(true);
        self.set_controls_sensitive(false);
        self.progress_badge
            .set_label(pick(self.lang, "执行中...", "Running..."));

        let (run_tx, run_rx) = async_channel::bounded::<TerminateEvent>(32);
        let current_uid = self.current_uid;
        let self_pid = self.self_pid;
        runtime::spawn(async move {
            terminate_selected(run_tx, targets, signal, current_uid, self_pid).await;
        });

        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = run_rx.recv().await {
                let Some(page) = weak.upgrade() else {
                    break;
                };
                if page.handle_terminate_event(event) {
                    break;
                }
            }

            if let Some(page) = weak.upgrade() {
                page.terminate_in_progress.set(false);
                page.set_controls_sensitive(true);
                page.sync_boost_sensitivity();
                page.update_summary();
            }
        });
    }

    fn handle_terminate_event(self: &Rc<Self>, event: TerminateEvent) -> bool {
        match event {
            TerminateEvent::Progress {
                current,
                total,
                pid,
            } => {
                self.progress_badge.set_label(&match self.lang {
                    Language::ZhCn => format!("执行中（{current}/{total}）"),
                    Language::En => format!("Running ({current}/{total})"),
                });
                let msg = match self.lang {
                    Language::ZhCn => format!("正在结束 PID={pid}"),
                    Language::En => format!("Terminating PID={pid}"),
                };
                self.show_banner(&msg);
                false
            }
            TerminateEvent::Failed { pid, error } => {
                let msg = match self.lang {
                    Language::ZhCn => format!("PID={pid} 失败：{error}"),
                    Language::En => format!("PID={pid} failed: {error}"),
                };
                self.show_banner(&msg);
                false
            }
            TerminateEvent::Finished {
                terminated,
                still_running,
                failed,
                not_found,
                removed_pids,
            } => {
                let title = match self.lang {
                    Language::ZhCn => format!(
                        "执行完成：已结束 {terminated} · 仍在运行 {still_running} · 失败 {failed} · 已退出 {not_found}"
                    ),
                    Language::En => format!(
                        "Done: terminated {terminated}, still running {still_running}, failed {failed}, not found {not_found}"
                    ),
                };
                self.show_banner(&title);
                self.terminate_in_progress.set(false);
                self.set_controls_sensitive(true);
                self.progress_badge
                    .set_label(pick(self.lang, "执行完成", "Done"));

                if removed_pids.is_empty() {
                    self.update_summary();
                } else {
                    let removed: HashSet<u32> = removed_pids.into_iter().collect();
                    self.processes
                        .borrow_mut()
                        .retain(|p| !removed.contains(&p.pid));
                    self.selection
                        .borrow_mut()
                        .retain(|pid| !removed.contains(pid));
                    self.rebuild_list();
                    self.update_summary();
                }

                self.refresh_scan();
                true
            }
        }
    }

    fn selected_targets(&self) -> Vec<ProcessIdentity> {
        let selected = self.selection.borrow();
        let mut targets: Vec<ProcessIdentity> = self
            .processes
            .borrow()
            .iter()
            .filter(|p| selected.contains(&p.pid))
            .map(ProcessIdentity::from)
            .collect();
        targets.sort_by_key(|target| target.pid);
        targets
    }

    fn set_controls_sensitive(&self, sensitive: bool) {
        self.rescan_btn.set_sensitive(sensitive);
        self.search_entry.set_sensitive(sensitive);
        self.scope_toggle.set_sensitive(sensitive);
        if !sensitive {
            self.boost_btn.set_sensitive(false);
            self.term_btn.set_sensitive(false);
            self.kill_btn.set_sensitive(false);
        }
    }

    fn sync_boost_sensitivity(&self) {
        self.boost_btn.set_sensitive(boost_button_sensitive(
            self.scan_in_progress.get(),
            self.terminate_in_progress.get(),
            self.processes.borrow().len(),
        ));
    }

    fn show_banner(&self, title: &str) {
        self.banner.set_title(title);
        self.banner.set_revealed(true);
    }
}

fn wire_actions(
    page: &Rc<ProcessPage>,
    confirm_cancel_btn: &gtk::Button,
    confirm_ok_btn: &gtk::Button,
) {
    {
        let weak = Rc::downgrade(page);
        let search_seq = Rc::new(Cell::new(0_u64));
        page.search_entry.connect_search_changed(move |entry| {
            let text = entry.text().to_string().to_lowercase();
            let seq = search_seq.get().saturating_add(1);
            search_seq.set(seq);

            let weak = weak.clone();
            let search_seq = search_seq.clone();
            glib::timeout_add_local_once(Duration::from_millis(120), move || {
                if search_seq.get() != seq {
                    return;
                }
                if let Some(p) = weak.upgrade() {
                    *p.query.borrow_mut() = text;
                    p.rebuild_list();
                }
            });
        });
    }
    {
        let weak = Rc::downgrade(page);
        page.scope_toggle.connect_toggled(move |btn| {
            if let Some(p) = weak.upgrade() {
                let active = btn.is_active();
                p.show_all.set(active);
                btn.set_label(scope_toggle_label(p.lang, active));
                p.rebuild_list();
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        page.rescan_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.start_scan();
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        page.boost_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.prepare_boost();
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
        page.term_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.request_terminate(TerminateSignal::Term);
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        page.kill_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.request_terminate(TerminateSignal::Kill);
            }
        });
    }
    {
        let weak = Rc::downgrade(page);
        confirm_ok_btn.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.execute_pending_terminate();
            }
        });
    }
}

fn start_periodic_timers(page: &Rc<ProcessPage>, token: &CancellationToken) {
    {
        let token = token.clone();
        let weak = Rc::downgrade(page);
        glib::timeout_add_local(Duration::from_secs(2), move || {
            if token.is_cancelled() {
                return glib::ControlFlow::Break;
            }
            let Some(p) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // Use `is_mapped()` (not `is_visible()`), because `gtk::Stack` leaves
            // inactive pages `visible = true` while unmapping them.
            if !p.vbox.is_mapped() {
                return glib::ControlFlow::Continue;
            }
            *p.memory.borrow_mut() = process_manager::read_memory_snapshot();
            p.update_overview();
            glib::ControlFlow::Continue
        });
    }

    {
        let token = token.clone();
        let weak = Rc::downgrade(page);
        glib::timeout_add_local(Duration::from_secs(6), move || {
            if token.is_cancelled() {
                return glib::ControlFlow::Break;
            }
            let Some(p) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !p.vbox.is_mapped()
                || p.search_entry.has_focus()
                || p.scrolled.vadjustment().value() > 1.0
            {
                return glib::ControlFlow::Continue;
            }
            p.refresh_scan();
            glib::ControlFlow::Continue
        });
    }
}

fn build_hero_section(lang: Language) -> HeroWidgets {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 10);
    container.set_margin_top(10);
    container.set_margin_bottom(6);
    container.set_margin_start(12);
    container.set_margin_end(12);
    container.add_css_class("pm-hero");

    let hero_header = gtk::Box::new(gtk::Orientation::Horizontal, 12);

    let hero_icon = gtk::Image::from_icon_name("speedometer-symbolic");
    hero_icon.set_pixel_size(34);
    hero_icon.set_valign(gtk::Align::Start);

    let hero_text = gtk::Box::new(gtk::Orientation::Vertical, 4);
    hero_text.set_hexpand(true);

    let hero_title = gtk::Label::new(Some(pick(lang, "内存加速", "Memory Boost")));
    hero_title.set_halign(gtk::Align::Start);
    hero_title.add_css_class("pm-hero-title");

    let hero_subtitle = gtk::Label::new(Some(pick(
        lang,
        "扫描后台进程，选择后结束以释放内存，让系统更流畅",
        "Scan background processes and terminate selected ones to free memory",
    )));
    hero_subtitle.set_halign(gtk::Align::Start);
    hero_subtitle.set_wrap(true);
    hero_subtitle.add_css_class("pm-hero-subtitle");

    hero_text.append(&hero_title);
    hero_text.append(&hero_subtitle);

    let boost_content = adw::ButtonContent::builder()
        .icon_name("media-playback-start-symbolic")
        .label(pick(lang, "一键加速", "Boost"))
        .build();
    let boost_btn = gtk::Button::new();
    boost_btn.set_child(Some(&boost_content));
    boost_btn.add_css_class("suggested-action");
    boost_btn.set_sensitive(false);

    hero_header.append(&hero_icon);
    hero_header.append(&hero_text);
    hero_header.append(&boost_btn);
    container.append(&hero_header);

    let metrics = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    metrics.set_homogeneous(true);
    let mem_card = build_metric_card(pick(lang, "内存", "Memory"));
    let swap_card = build_metric_card(pick(lang, "交换分区", "Swap"));
    metrics.append(&mem_card.container);
    metrics.append(&swap_card.container);
    container.append(&metrics);

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some(pick(lang, "搜索进程...", "Search processes...")));
    search_entry.set_hexpand(true);

    let scope_toggle = gtk::ToggleButton::with_label(scope_toggle_label(lang, false));
    scope_toggle.add_css_class("pm-chip");
    scope_toggle.set_active(false);
    scope_toggle.set_tooltip_text(Some(pick(
        lang,
        "切换显示范围：仅可结束 ↔ 全部（不可结束的会置灰）",
        "Toggle scope: terminatable ↔ all (non-terminatable will be dimmed)",
    )));

    let rescan_content = adw::ButtonContent::builder()
        .icon_name("view-refresh-symbolic")
        .label(pick(lang, "重新扫描", "Rescan"))
        .build();
    let rescan_btn = gtk::Button::new();
    rescan_btn.set_child(Some(&rescan_content));
    rescan_btn.add_css_class("flat");

    let progress_badge = gtk::Label::new(Some(pick(lang, "准备中", "Preparing")));
    progress_badge.add_css_class("pm-badge");
    progress_badge.add_css_class("dim-label");

    controls.append(&search_entry);
    controls.append(&scope_toggle);
    controls.append(&rescan_btn);
    controls.append(&progress_badge);
    container.append(&controls);

    HeroWidgets {
        container,
        boost_btn,
        mem_card,
        swap_card,
        search_entry,
        scope_toggle,
        rescan_btn,
        progress_badge,
    }
}

fn build_confirm_bar(lang: Language) -> (gtk::Revealer, gtk::Label, gtk::Button, gtk::Button) {
    let revealer = gtk::Revealer::new();
    revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
    revealer.set_reveal_child(false);

    let confirm_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    confirm_box.set_margin_top(6);
    confirm_box.set_margin_bottom(6);
    confirm_box.set_margin_start(12);
    confirm_box.set_margin_end(12);
    confirm_box.add_css_class("pm-confirm");

    let label = gtk::Label::new(None);
    label.set_halign(gtk::Align::Start);
    label.set_hexpand(true);

    let cancel_btn = gtk::Button::with_label(pick(lang, "取消", "Cancel"));
    cancel_btn.add_css_class("flat");
    let ok_btn = gtk::Button::with_label(pick(lang, "确认结束", "Terminate"));
    ok_btn.add_css_class("destructive-action");

    confirm_box.append(&label);
    confirm_box.append(&cancel_btn);
    confirm_box.append(&ok_btn);
    revealer.set_child(Some(&confirm_box));
    (revealer, label, cancel_btn, ok_btn)
}

fn build_content_stack(lang: Language) -> ContentWidgets {
    let spinner = gtk::Spinner::new();
    spinner.set_spinning(true);
    spinner.set_halign(gtk::Align::Center);
    spinner.set_valign(gtk::Align::Center);
    spinner.set_vexpand(true);

    let loading_page = adw::StatusPage::builder()
        .title(pick(lang, "正在扫描进程...", "Scanning processes..."))
        .child(&spinner)
        .build();

    let empty_page = adw::StatusPage::builder()
        .title(pick(lang, "未发现进程", "No processes found"))
        .description(pick(lang, "请尝试重新扫描", "Try rescan"))
        .icon_name("utilities-terminal-symbolic")
        .build();

    let content_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content_box.set_margin_top(6);
    content_box.set_margin_bottom(12);
    content_box.set_margin_start(12);
    content_box.set_margin_end(12);

    let list_title = gtk::Label::new(Some(pick(lang, "后台进程", "Background processes")));
    list_title.set_halign(gtk::Align::Start);
    list_title.add_css_class("caption");
    content_box.append(&list_title);

    let list_store = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    content_box.append(&scrolled);

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let summary_label = gtk::Label::new(Some(pick(lang, "等待数据", "Waiting data")));
    summary_label.set_halign(gtk::Align::Start);
    summary_label.set_hexpand(true);
    summary_label.add_css_class("caption");

    let term_btn = gtk::Button::with_label(pick(lang, "结束选中", "Terminate selected"));
    term_btn.add_css_class("destructive-action");
    term_btn.set_sensitive(false);

    let kill_btn = gtk::Button::with_label(pick(lang, "强制结束", "Force kill"));
    kill_btn.add_css_class("destructive-action");
    kill_btn.set_sensitive(false);

    footer.add_css_class("pm-footer");
    footer.append(&summary_label);
    footer.append(&term_btn);
    footer.append(&kill_btn);
    content_box.append(&footer);

    let stack = gtk::Stack::new();
    stack.add_named(&loading_page, Some("loading"));
    stack.add_named(&empty_page, Some("empty"));
    stack.add_named(&content_box, Some("content"));

    ContentWidgets {
        stack,
        scrolled,
        list_store,
        summary_label,
        term_btn,
        kill_btn,
    }
}
