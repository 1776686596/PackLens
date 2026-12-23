use adw::prelude::*;

use crate::i18n::{pick, Language};
use crate::services::disk;
use crate::ui::common::open_path_in_file_manager;
use crate::util::{format_duration_ms, format_size, percent_f64};

use super::tree::open_target_path;

pub(super) fn show_disk_entry_details_dialog(
    anchor: &impl IsA<gtk::Widget>,
    entry: &disk::FolderUsage,
    shown_size: u64,
    child_count: Option<usize>,
    lang: Language,
) {
    let kind = if entry.is_dir {
        pick(lang, "目录", "Directory")
    } else {
        pick(lang, "文件", "File")
    };
    let share = percent_f64(entry.size, shown_size);

    let mut body = match lang {
        Language::ZhCn => format!(
            "名称：{}\n类型：{}\n路径：{}\n大小：{}\n可见占比：{share:.1}%",
            entry.name,
            kind,
            entry.path,
            format_size(entry.size),
        ),
        Language::En => format!(
            "Name: {}\nType: {}\nPath: {}\nSize: {}\nVisible share: {share:.1}%",
            entry.name,
            kind,
            entry.path,
            format_size(entry.size),
        ),
    };

    if entry.is_dir {
        let line = match lang {
            Language::ZhCn => format!("\n直接子项数：{}", child_count.unwrap_or(0)),
            Language::En => format!("\nDirect children: {}", child_count.unwrap_or(0)),
        };
        body.push_str(&line);
    }

    let heading = gtk::Label::new(Some(if entry.is_dir {
        pick(lang, "文件夹详细信息", "Folder Details")
    } else {
        pick(lang, "文件详细信息", "File Details")
    }));
    heading.set_halign(gtk::Align::Start);
    heading.add_css_class("title-4");

    let body_label = gtk::Label::new(Some(&body));
    body_label.set_halign(gtk::Align::Start);
    body_label.set_wrap(true);
    body_label.set_selectable(true);
    body_label.set_xalign(0.0);
    body_label.set_yalign(0.0);
    body_label.add_css_class("monospace");

    let close_btn = gtk::Button::with_label(pick(lang, "关闭", "Close"));
    close_btn.set_halign(gtk::Align::End);
    close_btn.add_css_class("flat");

    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(10);
    content.set_margin_bottom(10);
    content.set_margin_start(10);
    content.set_margin_end(10);
    content.append(&heading);
    content.append(&body_label);
    content.append(&close_btn);

    let popover = gtk::Popover::builder()
        .has_arrow(true)
        .autohide(true)
        .position(gtk::PositionType::Bottom)
        .build();
    popover.set_parent(anchor);
    popover.set_child(Some(&content));
    popover.connect_closed(gtk::Popover::unparent);

    {
        let popover = popover.clone();
        close_btn.connect_clicked(move |_| {
            popover.popdown();
        });
    }

    popover.popup();
}

pub(super) fn show_disk_entry_context_menu(
    anchor: &impl IsA<gtk::Widget>,
    x: f64,
    y: f64,
    entry: disk::FolderUsage,
    shown_size: u64,
    child_count: Option<usize>,
    lang: Language,
) {
    let anchor_widget: gtk::Widget = anchor.as_ref().clone();

    let popover = gtk::Popover::builder()
        .has_arrow(true)
        .autohide(true)
        .build();
    popover.set_parent(&anchor_widget);
    popover.connect_closed(gtk::Popover::unparent);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    content.set_margin_start(6);
    content.set_margin_end(6);

    let open_btn = gtk::Button::with_label(if entry.is_dir {
        pick(lang, "打开文件夹", "Open folder")
    } else {
        pick(lang, "打开所在文件夹", "Open containing folder")
    });
    open_btn.add_css_class("flat");
    open_btn.set_halign(gtk::Align::Start);

    let detail_btn = gtk::Button::with_label(pick(lang, "显示详细信息", "Show details"));
    detail_btn.add_css_class("flat");
    detail_btn.set_halign(gtk::Align::Start);

    content.append(&open_btn);
    content.append(&detail_btn);
    popover.set_child(Some(&content));

    {
        let popover = popover.clone();
        let entry = entry.clone();
        open_btn.connect_clicked(move |_| {
            popover.popdown();
            let target = open_target_path(&entry.path, entry.is_dir);
            if let Err(e) = open_path_in_file_manager(&target) {
                tracing::warn!("failed to open path '{target}': {e}");
            }
        });
    }

    {
        let popover = popover.clone();
        let anchor_widget = anchor_widget.clone();
        detail_btn.connect_clicked(move |_| {
            popover.popdown();
            show_disk_entry_details_dialog(&anchor_widget, &entry, shown_size, child_count, lang);
        });
    }

    #[allow(clippy::cast_possible_truncation)]
    let rect = gtk::gdk::Rectangle::new(x.round() as i32, y.round() as i32, 1, 1);
    popover.set_pointing_to(Some(&rect));
    popover.popup();
}

pub(super) fn format_disk_progress(progress: &disk::DiskProgress, lang: Language) -> String {
    let elapsed = format_duration_ms(progress.elapsed_ms);
    let eta = progress.eta_ms.filter(|v| *v > 0).map(format_duration_ms);

    match progress.stage {
        disk::DiskStage::ScanningCaches => {
            let current = progress.current.as_deref().unwrap_or("-");
            match lang {
                Language::ZhCn => format!("扫描缓存：{current} · 已耗时 {elapsed}"),
                Language::En => format!("Scanning caches: {current} · Elapsed {elapsed}"),
            }
        }
        disk::DiskStage::AnalyzingRoots => {
            let count = if progress.total > 0 && progress.total != u32::MAX {
                format!("{}/{}", progress.done, progress.total)
            } else {
                "-".to_string()
            };

            let current_part = progress
                .current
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
        disk::DiskStage::Finished => match lang {
            Language::ZhCn => format!("完成 · 总耗时 {elapsed}"),
            Language::En => format!("Done · Elapsed {elapsed}"),
        },
    }
}
