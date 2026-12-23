use std::collections::HashSet;

use crate::services::disk;
use crate::util::{format_size, percent_f64, ratio_f64};

const MAX_TREEMAP_ITEMS: usize = 200;

#[derive(Clone)]
pub(super) struct TreemapTile {
    pub(super) name: String,
    pub(super) path: String,
    pub(super) size: u64,
    pub(super) is_dir: bool,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

#[derive(Default)]
pub(super) struct TreemapCache {
    width: i32,
    height: i32,
    data_version: u64,
    total_size: u64,
    pub(super) tiles: Vec<TreemapTile>,
    priority_labels: HashSet<String>,
    base_surface: Option<gtk::cairo::ImageSurface>,
}

impl TreemapCache {
    pub(super) fn draw(
        &mut self,
        cr: &gtk::cairo::Context,
        width: i32,
        height: i32,
        data_version: u64,
        items: &[disk::FolderUsage],
        hovered: Option<&str>,
    ) {
        if self.width != width || self.height != height || self.data_version != data_version {
            self.width = width;
            self.height = height;
            self.data_version = data_version;
            self.total_size = items.iter().map(|item| item.size).sum();
            self.tiles = build_treemap_tiles(items, f64::from(width), f64::from(height));
            self.priority_labels = priority_label_paths(&self.tiles, 10);
            self.base_surface = render_base_surface(
                width,
                height,
                &self.tiles,
                self.total_size,
                &self.priority_labels,
            );
        }

        if let Some(surface) = &self.base_surface {
            if cr.set_source_surface(surface, 0.0, 0.0).is_ok() {
                let _ = cr.paint();
                if let Some(hovered_path) = hovered {
                    if let Some(tile) = self.tiles.iter().find(|t| t.path == hovered_path) {
                        draw_single_tile(cr, tile, self.total_size, &self.priority_labels, true);
                    }
                }
                return;
            }
        }

        draw_cached_tiles(
            cr,
            f64::from(width),
            f64::from(height),
            &self.tiles,
            self.total_size,
            &self.priority_labels,
            hovered,
        );
    }
}

fn render_base_surface(
    width: i32,
    height: i32,
    tiles: &[TreemapTile],
    total_size: u64,
    label_priority: &HashSet<String>,
) -> Option<gtk::cairo::ImageSurface> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let surface =
        gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, width, height).ok()?;
    let cr = gtk::cairo::Context::new(&surface).ok()?;
    draw_cached_tiles(
        &cr,
        f64::from(width),
        f64::from(height),
        tiles,
        total_size,
        label_priority,
        None,
    );
    drop(cr);
    Some(surface)
}

fn draw_cached_tiles(
    cr: &gtk::cairo::Context,
    width: f64,
    height: f64,
    tiles: &[TreemapTile],
    total_size: u64,
    label_priority: &HashSet<String>,
    hovered: Option<&str>,
) {
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.05);
    cr.rectangle(0.0, 0.0, width, height);
    let _ = cr.fill();

    for tile in tiles {
        let is_hovered = hovered == Some(tile.path.as_str());
        draw_single_tile(cr, tile, total_size, label_priority, is_hovered);
    }
}

fn draw_single_tile(
    cr: &gtk::cairo::Context,
    tile: &TreemapTile,
    total_size: u64,
    label_priority: &HashSet<String>,
    is_hovered: bool,
) {
    let (mut r, mut g, mut b) = tile_color(tile, total_size);
    if is_hovered {
        (r, g, b) = boost_color(r, g, b, 0.09);
    }

    let radius = tile.w.min(tile.h).mul_add(0.06, 3.0).clamp(2.0, 10.0);

    if tile.w >= 22.0 && tile.h >= 16.0 {
        rounded_rect(cr, tile.x + 0.8, tile.y + 0.8, tile.w, tile.h, radius);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.09);
        let _ = cr.fill();
    }

    rounded_rect(cr, tile.x, tile.y, tile.w, tile.h, radius);
    cr.set_source_rgb(r, g, b);
    let _ = cr.fill_preserve();

    if is_hovered {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
        cr.set_line_width(2.0);
    } else {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.30);
        cr.set_line_width(1.0);
    }
    let _ = cr.stroke();

    let force_compact_label = label_priority.contains(&tile.path);
    draw_tile_label(cr, tile, total_size, force_compact_label);
}

pub(super) fn point_in_tile(tile: &TreemapTile, x: f64, y: f64) -> bool {
    x >= tile.x && x <= tile.x + tile.w && y >= tile.y && y <= tile.y + tile.h
}

fn build_treemap_tiles(items: &[disk::FolderUsage], width: f64, height: f64) -> Vec<TreemapTile> {
    let mut sorted: Vec<disk::FolderUsage> = items.to_vec();
    sorted.sort_by(|a, b| b.size.cmp(&a.size));
    sorted.truncate(MAX_TREEMAP_ITEMS);

    let mut tiles = Vec::new();
    layout_treemap(
        &sorted,
        0.0,
        0.0,
        width.max(1.0),
        height.max(1.0),
        &mut tiles,
    );
    tiles
}

fn layout_treemap(
    items: &[disk::FolderUsage],
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    out: &mut Vec<TreemapTile>,
) {
    if items.is_empty() || w <= 1.0 || h <= 1.0 {
        return;
    }

    if items.len() == 1 || w <= 36.0 || h <= 24.0 {
        let item = &items[0];
        let gap = 2.0;
        let tile_w = (w - gap * 2.0).max(1.0);
        let tile_h = (h - gap * 2.0).max(1.0);
        out.push(TreemapTile {
            name: item.name.clone(),
            path: item.path.clone(),
            size: item.size,
            is_dir: item.is_dir,
            x: x + gap,
            y: y + gap,
            w: tile_w,
            h: tile_h,
        });
        return;
    }

    let total: u64 = items.iter().map(|item| item.size.max(1)).sum();
    if total == 0 {
        #[allow(clippy::cast_precision_loss)]
        let count_f64 = items.len() as f64;
        let each = if w >= h { w / count_f64 } else { h / count_f64 };

        for (idx, item) in items.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let offset = each * idx as f64;
            if w >= h {
                layout_treemap(std::slice::from_ref(item), x + offset, y, each, h, out);
            } else {
                layout_treemap(std::slice::from_ref(item), x, y + offset, w, each, out);
            }
        }
        return;
    }

    let mut acc = 0u64;
    let mut split_idx = 0usize;
    for (idx, item) in items.iter().enumerate() {
        acc = acc.saturating_add(item.size.max(1));
        if acc.saturating_mul(2) >= total {
            split_idx = idx + 1;
            break;
        }
    }

    if split_idx == 0 || split_idx >= items.len() {
        split_idx = items.len() / 2;
    }

    let (first, second) = items.split_at(split_idx);
    if second.is_empty() {
        layout_treemap(first, x, y, w, h, out);
        return;
    }

    let first_sum: u64 = first.iter().map(|item| item.size.max(1)).sum();
    let ratio = ratio_f64(first_sum, total);

    if w >= h {
        let w1 = (w * ratio).clamp(1.0, (w - 1.0).max(1.0));
        layout_treemap(first, x, y, w1, h, out);
        layout_treemap(second, x + w1, y, w - w1, h, out);
    } else {
        let h1 = (h * ratio).clamp(1.0, (h - 1.0).max(1.0));
        layout_treemap(first, x, y, w, h1, out);
        layout_treemap(second, x, y + h1, w, h - h1, out);
    }
}

fn priority_label_paths(tiles: &[TreemapTile], max_count: usize) -> HashSet<String> {
    let mut ranked: Vec<&TreemapTile> = tiles.iter().collect();
    ranked.sort_by(|a, b| b.size.cmp(&a.size));

    ranked
        .into_iter()
        .filter(|tile| tile.w >= 42.0 && tile.h >= 14.0)
        .take(max_count)
        .map(|tile| tile.path.clone())
        .collect()
}

fn draw_tile_label(
    cr: &gtk::cairo::Context,
    tile: &TreemapTile,
    total_size: u64,
    force_compact_label: bool,
) {
    if tile.w < 34.0 || tile.h < 12.0 {
        return;
    }

    let area = tile.w * tile.h;
    let pct = percent_f64(tile.size, total_size);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);

    if area >= 15_000.0 && tile.w >= 165.0 && tile.h >= 56.0 {
        draw_large_tile_label(cr, tile, pct);
    } else if area >= 3_600.0 && tile.w >= 90.0 && tile.h >= 24.0 {
        draw_medium_tile_label(cr, tile);
    } else if force_compact_label || (area >= 1_150.0 && tile.w >= 52.0 && tile.h >= 16.0) {
        draw_compact_tile_label(cr, tile, pct);
    }
}

fn draw_large_tile_label(cr: &gtk::cairo::Context, tile: &TreemapTile, pct: f64) {
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.22);
    rounded_rect(
        cr,
        tile.x + 1.3,
        tile.y + 1.3,
        tile.w - 2.6,
        20.0,
        (tile.w * 0.03).clamp(3.0, 8.0),
    );
    let _ = cr.fill();

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Bold,
    );
    cr.set_font_size(12.0);
    let heading = fit_label(&tile.name, tile.w - 12.0, 7.0);
    cr.move_to(tile.x + 6.0, tile.y + 15.0);
    let _ = cr.show_text(&heading);

    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Normal,
    );
    cr.set_font_size(10.0);
    let subtitle = fit_label(
        &format!("{} · {pct:.1}%", format_size(tile.size)),
        tile.w - 12.0,
        6.0,
    );
    cr.move_to(tile.x + 6.0, tile.y + 31.0);
    let _ = cr.show_text(&subtitle);

    let kind = if tile.is_dir { "DIR" } else { "FILE" };
    let tag = fit_label(kind, tile.w - 12.0, 7.0);
    cr.set_font_size(9.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.84);
    cr.move_to(tile.x + 6.0, tile.y + 44.0);
    let _ = cr.show_text(&tag);
}

fn draw_medium_tile_label(cr: &gtk::cairo::Context, tile: &TreemapTile) {
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.16);
    rounded_rect(
        cr,
        tile.x + 1.0,
        tile.y + 1.0,
        tile.w - 2.0,
        16.0,
        (tile.w * 0.03).clamp(2.0, 6.0),
    );
    let _ = cr.fill();

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Bold,
    );
    cr.set_font_size(10.2);
    let heading = fit_label(&tile.name, tile.w - 10.0, 6.5);
    cr.move_to(tile.x + 5.0, tile.y + 13.0);
    let _ = cr.show_text(&heading);

    if tile.h >= 36.0 {
        cr.select_font_face(
            "Sans",
            gtk::cairo::FontSlant::Normal,
            gtk::cairo::FontWeight::Normal,
        );
        cr.set_font_size(9.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.84);
        let sub = fit_label(&format_size(tile.size), tile.w - 10.0, 6.0);
        cr.move_to(tile.x + 5.0, tile.y + 27.0);
        let _ = cr.show_text(&sub);
    }
}

fn draw_compact_tile_label(cr: &gtk::cairo::Context, tile: &TreemapTile, pct: f64) {
    cr.select_font_face(
        "Sans",
        gtk::cairo::FontSlant::Normal,
        gtk::cairo::FontWeight::Normal,
    );
    cr.set_font_size(8.8);
    let compact = if tile.w >= 76.0 {
        fit_label(&format!("{} {pct:.0}%", tile.name), tile.w - 8.0, 5.6)
    } else {
        fit_label(&tile.name, tile.w - 8.0, 5.6)
    };
    if !compact.is_empty() {
        cr.move_to(tile.x + 4.0, tile.y + 11.0);
        let _ = cr.show_text(&compact);
    }
}

fn rounded_rect(cr: &gtk::cairo::Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    let corner = radius.max(0.0).min(width / 2.0).min(height / 2.0);
    if corner <= f64::EPSILON {
        cr.rectangle(x, y, width, height);
        return;
    }

    let two_pi = std::f64::consts::PI * 2.0;

    cr.new_sub_path();
    cr.arc(
        x + width - corner,
        y + corner,
        corner,
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    cr.arc(
        x + width - corner,
        y + height - corner,
        corner,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    cr.arc(
        x + corner,
        y + height - corner,
        corner,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + corner,
        y + corner,
        corner,
        std::f64::consts::PI,
        two_pi - std::f64::consts::FRAC_PI_2,
    );
    cr.close_path();
}

fn tile_color(tile: &TreemapTile, total_size: u64) -> (f64, f64, f64) {
    const DIR_PALETTE: [(f64, f64, f64); 6] = [
        (0.19, 0.47, 0.68),
        (0.16, 0.52, 0.62),
        (0.20, 0.44, 0.74),
        (0.14, 0.56, 0.70),
        (0.17, 0.50, 0.66),
        (0.22, 0.43, 0.64),
    ];
    const FILE_PALETTE: [(f64, f64, f64); 6] = [
        (0.46, 0.33, 0.56),
        (0.52, 0.31, 0.49),
        (0.42, 0.36, 0.58),
        (0.49, 0.30, 0.53),
        (0.45, 0.35, 0.50),
        (0.40, 0.37, 0.55),
    ];

    let pct = ratio_f64(tile.size, total_size);
    let depth = pct.sqrt().clamp(0.10, 0.96);
    let palette = if tile.is_dir {
        &DIR_PALETTE
    } else {
        &FILE_PALETTE
    };

    let idx = usize::try_from(stable_hash(&tile.path) % (palette.len() as u64)).unwrap_or(0);
    let (base_r, base_g, base_b) = palette[idx];

    let lift = if tile.is_dir {
        0.04 + depth * 0.16
    } else {
        0.03 + depth * 0.13
    };

    (
        (base_r + lift).clamp(0.0, 1.0),
        (base_g + lift).clamp(0.0, 1.0),
        (base_b + lift).clamp(0.0, 1.0),
    )
}

fn stable_hash(value: &str) -> u64 {
    let mut hash = 1_469_598_103_934_665_603u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(1_099_511_628_211);
    }
    hash
}

fn boost_color(r: f64, g: f64, b: f64, amount: f64) -> (f64, f64, f64) {
    (
        (r + amount).clamp(0.0, 1.0),
        (g + amount).clamp(0.0, 1.0),
        (b + amount).clamp(0.0, 1.0),
    )
}

fn fit_label(text: &str, max_width: f64, approx_char_px: f64) -> String {
    let raw_max = (max_width / approx_char_px).floor();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let max_chars = if raw_max.is_finite() && raw_max > 0.0 {
        raw_max as usize
    } else {
        0
    };

    if max_chars < 4 {
        return String::new();
    }

    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }

    let keep = max_chars.saturating_sub(1);
    let prefix: String = chars.into_iter().take(keep).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn treemap_tiles_stay_within_canvas_bounds() {
        let items = vec![
            disk::FolderUsage {
                name: "big".into(),
                path: "/big".into(),
                size: 700,
                is_dir: true,
            },
            disk::FolderUsage {
                name: "small".into(),
                path: "/small".into(),
                size: 300,
                is_dir: false,
            },
        ];

        let tiles = build_treemap_tiles(&items, 400.0, 200.0);
        assert_eq!(tiles.len(), 2);
        for tile in &tiles {
            assert!(tile.x >= 0.0 && tile.y >= 0.0);
            assert!(tile.x + tile.w <= 400.0);
            assert!(tile.y + tile.h <= 200.0);
            assert!(point_in_tile(tile, tile.x + 1.0, tile.y + 1.0));
        }
    }
}
