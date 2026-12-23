use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::models::Package;
use crate::runtime;
use crate::services::package_size::{
    resolve_display_version, resolve_install_path_directory, PackageTarget,
};
use crate::ui::common::{copy_text_to_clipboard, open_path_in_file_manager};

use super::size_view::{build_size_view, SizeView};

pub(super) struct DetailPanel {
    stack: gtk::Stack,
    name_row: adw::ActionRow,
    version_row: adw::ActionRow,
    source_row: adw::ActionRow,
    install_method_row: adw::ActionRow,
    size_row: adw::ActionRow,
    path_row: adw::ActionRow,
    uninstall_row: adw::ActionRow,
    uninstall_copy_btn: gtk::Button,
    desc_row: adw::ActionRow,
    id_row: adw::ActionRow,
    size_view: Rc<SizeView>,
    selected_pkg: RefCell<Option<PackageTarget>>,
    uninstall_command_target: RefCell<Option<String>>,
    open_path_target: RefCell<Option<String>>,
    version_request_id: Cell<u64>,
    lang: Language,
}

pub(super) fn build_detail_panel(token: &CancellationToken, lang: Language) -> Rc<DetailPanel> {
    let group = adw::PreferencesGroup::new();
    group.set_title(pick(lang, "软件包详情", "Package Details"));

    let name_row = make_detail_row(pick(lang, "名称", "Name"));
    let version_row = make_detail_row(pick(lang, "版本", "Version"));
    let source_row = make_detail_row(pick(lang, "来源", "Source"));
    let install_method_row = make_detail_row(pick(lang, "安装方式", "Install Method"));

    let size_row = adw::ActionRow::builder()
        .title(pick(lang, "大小", "Size"))
        .subtitle(pick(
            lang,
            "点击计算（后台统计）",
            "Click to calculate (background)",
        ))
        .build();
    size_row.set_activatable(true);

    let path_row = make_detail_row(pick(lang, "安装路径", "Install Path"));
    path_row.set_tooltip_text(Some(pick(
        lang,
        "双击打开所在文件夹",
        "Double-click to open containing folder",
    )));

    let uninstall_row = make_detail_row(pick(lang, "卸载命令", "Uninstall Command"));
    uninstall_row.set_activatable(true);
    uninstall_row.set_tooltip_text(Some(pick(
        lang,
        "点击复制到剪贴板",
        "Click to copy to clipboard",
    )));
    uninstall_row.set_sensitive(false);

    let uninstall_copy_btn = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text(pick(lang, "复制命令", "Copy command"))
        .valign(gtk::Align::Center)
        .sensitive(false)
        .build();
    uninstall_copy_btn.add_css_class("flat");
    uninstall_row.add_suffix(&uninstall_copy_btn);

    let desc_row = make_detail_row(pick(lang, "描述", "Description"));
    let id_row = make_detail_row(pick(lang, "唯一标识", "Canonical ID"));

    for row in [
        &name_row,
        &version_row,
        &source_row,
        &install_method_row,
        &size_row,
        &path_row,
        &uninstall_row,
        &desc_row,
        &id_row,
    ] {
        group.add(row);
    }

    let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    detail_box.set_margin_top(12);
    detail_box.set_margin_bottom(12);
    detail_box.set_margin_start(12);
    detail_box.set_margin_end(12);
    detail_box.append(&group);

    let detail_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&detail_box)
        .build();

    let detail_empty = adw::StatusPage::builder()
        .title(pick(lang, "请选择软件包", "Select a package"))
        .icon_name("package-x-generic-symbolic")
        .build();

    let stack = gtk::Stack::new();
    stack.add_named(&detail_empty, Some("empty"));
    stack.add_named(&detail_scroll, Some("detail"));

    let size_view = build_size_view(token, &stack, &size_row, lang);
    stack.add_named(size_view.widget(), Some("size-detail"));
    stack.set_visible_child_name("empty");

    let panel = Rc::new(DetailPanel {
        stack,
        name_row,
        version_row,
        source_row,
        install_method_row,
        size_row,
        path_row,
        uninstall_row,
        uninstall_copy_btn,
        desc_row,
        id_row,
        size_view,
        selected_pkg: RefCell::new(None),
        uninstall_command_target: RefCell::new(None),
        open_path_target: RefCell::new(None),
        version_request_id: Cell::new(0),
        lang,
    });

    wire_panel_actions(&panel);
    panel
}

impl DetailPanel {
    pub(super) fn widget(&self) -> &gtk::Stack {
        &self.stack
    }

    pub(super) fn show_package(self: &Rc<Self>, pkg: &Package) {
        self.size_view.cancel_active_scan();

        let target = PackageTarget::from(pkg);
        *self.selected_pkg.borrow_mut() = Some(target.clone());
        self.size_view.reset_for_selection(true);

        self.name_row
            .set_subtitle(&glib::markup_escape_text(&pkg.name));
        self.update_version(pkg, target);

        self.source_row
            .set_subtitle(&glib::markup_escape_text(&pkg.source));
        self.install_method_row
            .set_subtitle(&glib::markup_escape_text(
                if pkg.install_method.is_empty() {
                    "-"
                } else {
                    &pkg.install_method
                },
            ));
        self.size_row.set_subtitle(pick(
            self.lang,
            "点击进入大小明细",
            "Click for size details",
        ));
        self.size_row.set_sensitive(true);

        self.path_row.set_subtitle(&glib::markup_escape_text(
            pkg.install_path.as_deref().unwrap_or("-"),
        ));
        *self.open_path_target.borrow_mut() =
            resolve_install_path_directory(pkg.install_path.as_deref());

        if let Some(command) = pkg.uninstall_command.as_deref() {
            self.uninstall_row
                .set_subtitle(&glib::markup_escape_text(command));
            self.uninstall_row.set_sensitive(true);
            self.uninstall_copy_btn.set_sensitive(true);
            *self.uninstall_command_target.borrow_mut() = Some(command.to_string());
        } else {
            self.uninstall_row.set_subtitle("-");
            self.uninstall_row.set_sensitive(false);
            self.uninstall_copy_btn.set_sensitive(false);
            *self.uninstall_command_target.borrow_mut() = None;
        }

        self.desc_row
            .set_subtitle(&glib::markup_escape_text(if pkg.description.is_empty() {
                "-"
            } else {
                &pkg.description
            }));
        self.id_row
            .set_subtitle(&glib::markup_escape_text(&pkg.canonical_id));
        self.stack.set_visible_child_name("detail");
    }

    pub(super) fn clear_selection(&self) {
        self.size_view.cancel_active_scan();
        *self.selected_pkg.borrow_mut() = None;
        self.version_request_id
            .set(self.version_request_id.get().saturating_add(1));

        self.version_row.set_subtitle("-");
        self.size_row.set_subtitle("-");
        self.size_row.set_sensitive(false);
        self.size_view.reset_for_selection(false);
        *self.open_path_target.borrow_mut() = None;
        self.uninstall_row.set_subtitle("-");
        self.uninstall_row.set_sensitive(false);
        self.uninstall_copy_btn.set_sensitive(false);
        *self.uninstall_command_target.borrow_mut() = None;
        self.stack.set_visible_child_name("empty");
    }

    fn start_size_scan(&self) {
        let Some(pkg) = self.selected_pkg.borrow().clone() else {
            self.size_row.set_subtitle("-");
            return;
        };
        self.size_view.start_scan(pkg);
    }

    fn copy_uninstall_command(&self) {
        if let Some(command) = self.uninstall_command_target.borrow().as_deref() {
            let _ = copy_text_to_clipboard(command);
        }
    }

    fn update_version(self: &Rc<Self>, pkg: &Package, target: PackageTarget) {
        let req_id = self.version_request_id.get().saturating_add(1);
        self.version_request_id.set(req_id);

        if !pkg.version.is_empty() {
            self.version_row
                .set_subtitle(&glib::markup_escape_text(&pkg.version));
            return;
        }

        self.version_row
            .set_subtitle(pick(self.lang, "检测中...", "Resolving..."));

        let (tx, rx) = async_channel::bounded::<(u64, Option<String>)>(1);
        runtime::spawn(async move {
            let detected = resolve_display_version(&target).await;
            let _ = tx.send((req_id, detected)).await;
        });

        let panel = self.clone();
        glib::spawn_future_local(async move {
            if let Ok((done_id, version)) = rx.recv().await {
                if done_id != panel.version_request_id.get() {
                    return;
                }
                panel
                    .version_row
                    .set_subtitle(&glib::markup_escape_text(version.as_deref().unwrap_or("-")));
            }
        });
    }
}

fn wire_panel_actions(panel: &Rc<DetailPanel>) {
    {
        let panel_ref = panel.clone();
        panel
            .size_row
            .connect_activated(move |_| panel_ref.start_size_scan());
    }

    {
        let panel_ref = panel.clone();
        panel
            .size_view
            .connect_rescan(move || panel_ref.start_size_scan());
    }

    {
        let panel_ref = panel.clone();
        panel
            .uninstall_row
            .connect_activated(move |_| panel_ref.copy_uninstall_command());
    }

    {
        let panel_ref = panel.clone();
        panel
            .uninstall_copy_btn
            .connect_clicked(move |_| panel_ref.copy_uninstall_command());
    }

    let path_click = gtk::GestureClick::new();
    {
        let panel_ref = panel.clone();
        path_click.connect_pressed(move |_, n_press, _, _| {
            if n_press != 2 {
                return;
            }
            let Some(path) = panel_ref.open_path_target.borrow().clone() else {
                return;
            };
            if let Err(e) = open_path_in_file_manager(&path) {
                tracing::warn!("failed to open install path '{path}': {e}");
            }
        });
    }
    panel.path_row.add_controller(path_click);
}

fn make_detail_row(title: &str) -> adw::ActionRow {
    adw::ActionRow::builder().title(title).subtitle("-").build()
}
