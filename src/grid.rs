//! The results / table-data grid: paging, sorting, selection and cell editing.

use crate::db::{Cell, RowsPage, DEFAULT_PAGE_SIZE};
use crate::theme;
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use std::collections::{BTreeMap, BTreeSet};

pub const ROW_H: f32 = 22.0;

/// Pending edit value meaning "set this cell to NULL".
pub const NULL_MARK: &str = "\u{0}null";

pub struct Grid {
    pub page: RowsPage,
    pub page_size: usize,
    pub total: Option<i64>,
    /// (column, ascending) — sorts the rows of the current page.
    pub sort: Option<(usize, bool)>,
    order: Vec<usize>,
    pub selected: Option<(usize, usize)>,
    pub editing: Option<(usize, usize, String)>,
    /// Pending changes (row index in page or new-row index ≥ rows.len()).
    pub edits: BTreeMap<(usize, usize), String>,
    pub deleted: BTreeSet<usize>,
    pub new_rows: usize,
    widths: Vec<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridAction {
    None,
    FirstPage,
    PrevPage,
    NextPage,
    LastPage,
    CountRows,
}

impl Grid {
    pub fn new(page: RowsPage) -> Self {
        let mut g = Grid {
            page,
            page_size: DEFAULT_PAGE_SIZE,
            total: None,
            sort: None,
            order: Vec::new(),
            selected: None,
            editing: None,
            edits: BTreeMap::new(),
            deleted: BTreeSet::new(),
            new_rows: 0,
            widths: Vec::new(),
        };
        g.reset_view();
        g
    }

    pub fn replace_page(&mut self, page: RowsPage) {
        self.page = page;
        self.edits.clear();
        self.deleted.clear();
        self.new_rows = 0;
        self.editing = None;
        self.selected = None;
        self.reset_view();
    }

    fn reset_view(&mut self) {
        self.order = (0..self.page.rows.len()).collect();
        self.apply_sort();
        self.widths = self
            .page
            .columns
            .iter()
            .enumerate()
            .map(|(c, name)| {
                let mut chars = name.chars().count() + 2;
                for row in self.page.rows.iter().take(200) {
                    let n = row.get(c).map(|v| v.display().chars().count()).unwrap_or(0);
                    chars = chars.max(n);
                }
                (chars as f32 * 7.6 + 18.0).clamp(64.0, 340.0)
            })
            .collect();
    }

    fn apply_sort(&mut self) {
        let rows = &self.page.rows;
        if let Some((c, asc)) = self.sort {
            self.order.sort_by(|&a, &b| {
                let o = rows[a][c].cmp_sql(&rows[b][c]);
                if asc {
                    o
                } else {
                    o.reverse()
                }
            });
        } else {
            self.order.sort_unstable();
        }
    }

    pub fn has_changes(&self) -> bool {
        !self.edits.is_empty() || !self.deleted.is_empty() || self.new_rows > 0
    }

    pub fn revert(&mut self) {
        self.edits.clear();
        self.deleted.clear();
        self.new_rows = 0;
        self.editing = None;
    }

    pub fn row_count(&self) -> usize {
        self.page.rows.len() + self.new_rows
    }

    pub fn range_label(&self) -> String {
        let n = self.page.rows.len();
        if n == 0 {
            return "0 rows".into();
        }
        let first = self.page.start + 1;
        let last = self.page.start + n;
        match self.total {
            Some(t) => format!("{first}-{last} of {t}"),
            None if self.page.has_more => format!("{first}-{last} of {}+", last),
            None => format!("{first}-{last} of {last}"),
        }
    }

    pub fn selected_value(&self) -> Option<String> {
        let (r, c) = self.selected?;
        if let Some(v) = self.edits.get(&(r, c)) {
            return Some(v.clone());
        }
        self.page.rows.get(r).and_then(|row| row.get(c)).map(|v| v.plain())
    }

    /// Toolbar above the grid: paging controls and row count.
    pub fn toolbar(&mut self, ui: &mut egui::Ui) -> GridAction {
        let mut act = GridAction::None;
        let first = self.page.start == 0;
        let last = !self.page.has_more;
        if theme::icon_button(ui, "⏮", !first, "First Page").clicked() {
            act = GridAction::FirstPage;
        }
        if theme::icon_button(ui, "◀", !first, "Previous Page").clicked() {
            act = GridAction::PrevPage;
        }
        let label = ui.add(
            egui::Label::new(egui::RichText::new(self.range_label()).color(theme::TEXT).size(12.5)).sense(Sense::click()),
        );
        if label.on_hover_text("Click to count all rows").clicked() {
            act = GridAction::CountRows;
        }
        if theme::icon_button(ui, "▶", !last, "Next Page").clicked() {
            act = GridAction::NextPage;
        }
        if theme::icon_button(ui, "⏭", !last, "Last Page").clicked() {
            act = GridAction::LastPage;
        }
        act
    }

    /// Draw the grid. `editable` enables double-click editing.
    pub fn show(&mut self, ui: &mut egui::Ui, editable: bool) {
        let font = FontId::monospace(12.5);
        let head_font = FontId::proportional(12.5);
        let nrows = self.row_count();
        let num_w = ((nrows + self.page.start).max(1).to_string().len() as f32 * 8.0 + 22.0).max(36.0);
        let total_w = num_w + self.widths.iter().sum::<f32>();
        let total_h = ROW_H * (nrows as f32 + 1.0);

        let mut clicked_cell: Option<(usize, usize)> = None;
        let mut double_cell: Option<(usize, usize)> = None;
        let mut clicked_header: Option<usize> = None;
        let mut commit_edit = false;
        let mut cancel_edit = false;

        egui::ScrollArea::both().auto_shrink([false, false]).id_salt("grid").show_viewport(ui, |ui, viewport| {
            let size = Vec2::new(total_w.max(ui.available_width()), total_h.max(ui.available_height()));
            let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
            let origin = rect.min;
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, theme::EDITOR_BG);

            let first_row = ((viewport.min.y / ROW_H).floor() as usize).saturating_sub(1);
            let last_row = (((viewport.max.y / ROW_H).ceil() as usize) + 1).min(nrows);
            let header_y = origin.y + viewport.min.y;

            // Body rows.
            for vis in first_row..last_row {
                let y = origin.y + ROW_H * (vis as f32 + 1.0);
                let (data_idx, is_new) = if vis < self.order.len() { (self.order[vis], false) } else { (vis, true) };
                let row_rect = Rect::from_min_size(Pos2::new(origin.x, y), Vec2::new(size.x, ROW_H));
                let deleted = self.deleted.contains(&data_idx);
                if deleted {
                    painter.rect_filled(row_rect, 0.0, Color32::from_rgb(0x4A, 0x2B, 0x2E));
                } else if is_new {
                    painter.rect_filled(row_rect, 0.0, Color32::from_rgb(0x29, 0x3D, 0x2C));
                } else if self.selected.map(|s| s.0) == Some(data_idx) {
                    painter.rect_filled(row_rect, 0.0, theme::ROW_SELECTED);
                }
                // Row number.
                let num_rect = Rect::from_min_size(Pos2::new(origin.x + viewport.min.x, y), Vec2::new(num_w, ROW_H));
                painter.rect_filled(num_rect, 0.0, theme::PANEL_BG);
                let label = if is_new { "+".to_string() } else { (self.page.start + vis + 1).to_string() };
                painter.text(num_rect.right_center() - Vec2::new(8.0, 0.0), Align2::RIGHT_CENTER, label, font.clone(), theme::TEXT_DIM);
                let mut x = origin.x + num_w;
                for (c, w) in self.widths.iter().enumerate() {
                    let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(*w, ROW_H));
                    x += w;
                    if cell_rect.max.x < origin.x + viewport.min.x || cell_rect.min.x > origin.x + viewport.max.x {
                        continue;
                    }
                    if self.selected == Some((data_idx, c)) {
                        painter.rect_stroke(cell_rect.shrink(0.5), 0.0, Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
                    }
                    let edited = self.edits.get(&(data_idx, c));
                    let (text, color) = match edited {
                        Some(v) if v == NULL_MARK => ("<null>".to_string(), Color32::from_rgb(0x8F, 0xC8, 0xFF)),
                        Some(v) => (v.clone(), Color32::from_rgb(0x8F, 0xC8, 0xFF)),
                        None if is_new => (String::new(), theme::TEXT),
                        None => {
                            let v = &self.page.rows[data_idx][c];
                            let color = match v {
                                Cell::Null => theme::TEXT_DIM,
                                Cell::Int(_) | Cell::Real(_) => crate::sql::PALETTE.number,
                                _ => theme::TEXT,
                            };
                            (v.display().replace('\n', "↵"), color)
                        }
                    };
                    let numeric = !is_new && edited.is_none() && self.page.rows[data_idx][c].is_numeric();
                    let p = painter.with_clip_rect(cell_rect.shrink2(Vec2::new(6.0, 0.0)).intersect(rect));
                    if numeric {
                        p.text(cell_rect.right_center() - Vec2::new(8.0, 0.0), Align2::RIGHT_CENTER, text, font.clone(), color);
                    } else {
                        p.text(cell_rect.left_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, text, font.clone(), color);
                    }
                    if deleted {
                        painter.hline(cell_rect.x_range(), cell_rect.center().y, Stroke::new(1.0, theme::TEXT_DIM));
                    }
                }
                painter.hline(origin.x..=origin.x + size.x, y + ROW_H - 0.5, Stroke::new(1.0, theme::GRID_LINE));
            }

            // Column separators.
            let mut x = origin.x + num_w;
            for w in &self.widths {
                x += w;
                painter.vline(x - 0.5, origin.y..=origin.y + total_h, Stroke::new(1.0, theme::GRID_LINE));
            }

            // Sticky header.
            let head_rect = Rect::from_min_size(Pos2::new(origin.x, header_y), Vec2::new(size.x, ROW_H));
            painter.rect_filled(head_rect, 0.0, theme::PANEL_BG);
            let mut x = origin.x + num_w;
            for (c, w) in self.widths.iter().enumerate() {
                let r = Rect::from_min_size(Pos2::new(x, header_y), Vec2::new(*w, ROW_H));
                let p = painter.with_clip_rect(r.shrink2(Vec2::new(4.0, 0.0)));
                let mut name = self.page.columns[c].clone();
                if let Some((sc, asc)) = self.sort {
                    if sc == c {
                        name.push_str(if asc { "  ↑" } else { "  ↓" });
                    }
                }
                p.text(r.left_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, name, head_font.clone(), theme::TEXT_BRIGHT);
                painter.vline(r.max.x - 0.5, r.y_range(), Stroke::new(1.0, theme::BORDER));
                x += w;
            }
            let corner = Rect::from_min_size(Pos2::new(origin.x + viewport.min.x, header_y), Vec2::new(num_w, ROW_H));
            painter.rect_filled(corner, 0.0, theme::PANEL_BG);
            painter.hline(origin.x..=origin.x + size.x, header_y + ROW_H - 0.5, Stroke::new(1.0, theme::BORDER));

            // Hit testing.
            let hit = |pos: Pos2| -> Option<(Option<usize>, Option<usize>)> {
                let local = pos - origin;
                let col = {
                    let mut x = num_w;
                    let mut found = None;
                    for (c, w) in self.widths.iter().enumerate() {
                        if local.x >= x && local.x < x + w {
                            found = Some(c);
                        }
                        x += w;
                    }
                    found
                };
                if pos.y < header_y + ROW_H {
                    return Some((None, col));
                }
                let vis = (local.y / ROW_H).floor() as usize;
                if vis == 0 || vis > nrows {
                    return None;
                }
                let vis = vis - 1;
                let data = if vis < self.order.len() { self.order[vis] } else { vis };
                Some((Some(data), col))
            };
            if let Some(pos) = resp.interact_pointer_pos() {
                if let Some((row, col)) = hit(pos) {
                    match (row, col) {
                        (None, Some(c)) if resp.clicked() => clicked_header = Some(c),
                        (Some(r), Some(c)) if resp.double_clicked() => double_cell = Some((r, c)),
                        (Some(r), Some(c)) if resp.clicked() || resp.secondary_clicked() => clicked_cell = Some((r, c)),
                        (Some(r), None) if resp.clicked() => clicked_cell = Some((r, 0)),
                        _ => {}
                    }
                }
            }

            // Inline editor.
            if let Some((r, c, text)) = self.editing.as_mut() {
                let vis = if *r < self.page.rows.len() { self.order.iter().position(|x| x == r).unwrap_or(0) } else { *r };
                let x = origin.x + num_w + self.widths[..*c].iter().sum::<f32>();
                let y = origin.y + ROW_H * (vis as f32 + 1.0);
                let er = Rect::from_min_size(Pos2::new(x, y), Vec2::new(self.widths[*c].max(160.0), ROW_H));
                let te = ui.put(er, egui::TextEdit::singleline(text).font(font.clone()).margin(Vec2::new(6.0, 3.0)));
                te.request_focus();
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    cancel_edit = true;
                } else if te.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    commit_edit = true;
                }
            }
        });

        if cancel_edit {
            self.editing = None;
        } else if commit_edit {
            if let Some((r, c, text)) = self.editing.take() {
                let original = self.page.rows.get(r).map(|row| row[c].plain());
                if original.as_deref() != Some(text.as_str()) || r >= self.page.rows.len() {
                    self.edits.insert((r, c), text);
                }
            }
        }
        if let Some(c) = clicked_header {
            self.sort = match self.sort {
                Some((sc, true)) if sc == c => Some((c, false)),
                Some((sc, false)) if sc == c => None,
                _ => Some((c, true)),
            };
            self.apply_sort();
        }
        if let Some(cell) = clicked_cell {
            if self.editing.is_none() {
                self.selected = Some(cell);
            }
        }
        if let Some((r, c)) = double_cell {
            self.selected = Some((r, c));
            if editable && !self.deleted.contains(&r) {
                let current = self.edits.get(&(r, c)).cloned().unwrap_or_else(|| {
                    self.page.rows.get(r).map(|row| match &row[c] {
                        Cell::Null => String::new(),
                        v => v.plain(),
                    }).unwrap_or_default()
                });
                self.editing = Some((r, c, current));
            }
        }
    }

    /// Text for CSV export of the visible page.
    pub fn to_csv(columns: &[String], rows: &[Vec<Cell>]) -> String {
        fn esc(s: &str) -> String {
            if s.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        }
        let mut out = columns.iter().map(|c| esc(c)).collect::<Vec<_>>().join(",");
        out.push('\n');
        for row in rows {
            out.push_str(&row.iter().map(|v| esc(&v.plain())).collect::<Vec<_>>().join(","));
            out.push('\n');
        }
        out
    }
}
