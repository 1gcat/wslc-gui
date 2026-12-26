use std::fmt::Display;
use std::hash::Hash;

use cpui::{Color, FillRule, IconName, Path, Rect, Side, StrokeStyle, Ui};
use wslc_core::SparklineSample;

use crate::theme::SemanticColors;

/// Semantic tone used by [`status_dot`] and status badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Running,
    Starting,
    Warning,
    Error,
    Idle,
    Compose,
    RemoteNfs,
}

/// Maps a [`StatusTone`] to its Arctic Slate & Precision Cyan semantic color.
#[must_use]
pub const fn status_color(tone: StatusTone) -> Color {
    let p = SemanticColors::palette();
    match tone {
        StatusTone::Running => p.emerald,
        StatusTone::Starting | StatusTone::Warning => p.amber,
        StatusTone::Error => p.rose,
        StatusTone::Idle => p.slate_muted,
        StatusTone::Compose => p.indigo,
        StatusTone::RemoteNfs => p.violet,
    }
}

/// Renders a crisp circular 8×8 semantic status indicator dot.
pub fn status_dot(ui: &mut Ui<'_>, tone: StatusTone) {
    let color = status_color(tone);
    ui.canvas(8, 8).paint(move |p| {
        p.rounded(Rect::new(0.0, 0.0, 8.0, 8.0), 4.0, color);
    });
}

/// Renders a compact rounded pill badge with explicit background and foreground colors.
pub fn badge_pill(ui: &mut Ui<'_>, label: impl Display, bg: Color, fg: Color) {
    ui.row()
        .px(8)
        .py(2)
        .rounded_full()
        .bg(bg)
        .items_center()
        .children(|ui| {
            ui.text(label).text_sm().font_medium().text_color(fg);
        });
}

/// Compact `(i)` icon button showing the exact CLI flag name and plain-language explanation
/// on hover tooltip and click popover.
pub fn info_tip(ui: &mut Ui<'_>, id: impl Hash, flag: &str, help_text: &str) {
    ui.key(id, |ui| {
        let trigger = ui
            .button("")
            .ghost()
            .small()
            .icon(IconName::Info)
            .icon_only()
            .aria_label(flag)
            .tooltip(format!("{flag}: {help_text}"))
            .response();

        ui.popover(&trigger).side(Side::Bottom).children(|ui| {
            ui.column().max_w(280).p(10).gap(4).children(|ui| {
                let accent = ui.theme().accent;
                ui.text(flag)
                    .mono()
                    .font_bold()
                    .text_sm()
                    .text_color(accent);
                ui.text(help_text).text_sm().muted();
            });
        });
    });
}

/// Renders a lightweight area + polyline sparkline over CPU samples using pure `cpui::Canvas`.
pub fn sparkline(
    ui: &mut Ui<'_>,
    samples: &[SparklineSample],
    color: Color,
    width: f32,
    height: f32,
) {
    let values: Vec<f32> = samples.iter().map(|s| s.cpu_pct).collect();
    sparkline_values(ui, &values, color, width, height);
}

/// Renders a lightweight area + polyline sparkline over an arbitrary numeric series.
pub fn sparkline_values(ui: &mut Ui<'_>, values: &[f32], color: Color, width: f32, height: f32) {
    let baseline_color = ui.theme().border;
    let pts: Vec<f32> = values
        .iter()
        .map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 })
        .collect();

    ui.canvas(width, height).paint(move |p| {
        let (w, h) = p.size();
        if w <= 1.0 || h <= 1.0 {
            return;
        }

        let pad_y = 2.0_f32;
        let inner_h = (h - pad_y * 2.0).max(1.0);
        p.line((0.0, h - 1.0), (w, h - 1.0), 1.0, baseline_color);

        if pts.is_empty() {
            return;
        }

        let max_val = pts.iter().copied().fold(1.0_f32, f32::max).max(1.0);

        if pts.len() == 1 {
            let y = h - pad_y - (pts[0] / max_val) * inner_h;
            p.line((0.0, y), (w, y), 1.5, color);
            return;
        }

        let step_x = w / (pts.len() - 1) as f32;
        let mut line_path = Path::new();
        let mut area_path = Path::new();

        for (idx, &val) in pts.iter().enumerate() {
            let x = idx as f32 * step_x;
            let y = h - pad_y - (val / max_val).clamp(0.0, 1.0) * inner_h;
            if idx == 0 {
                line_path.move_to(x, y);
                area_path.move_to(x, h - 1.0);
                area_path.line_to(x, y);
            } else {
                line_path.line_to(x, y);
                area_path.line_to(x, y);
            }
        }

        area_path.line_to(w, h - 1.0);
        area_path.close();

        p.fill_path(&area_path, FillRule::NonZero, color.alpha(0.18));
        p.stroke_path(&line_path, StrokeStyle::new(1.5), color);
    });
}

/// Renders a crisp 24×24 isometric hexagonal container cube brand mark in Arctic Slate & Cyan.
pub fn brand_logo_mark(ui: &mut Ui<'_>, size: f32) {
    ui.canvas(size, size).paint(|p| {
        let (w, h) = p.size();
        let s = w.min(h) / 24.0;
        let bg = Color::hex(0x0F172A);
        p.rounded(Rect::new(0.0, 0.0, w, h), 5.5 * s, bg);

        // Top facet (Arctic Cyan).
        let mut top = Path::new();
        top.move_to(12.0 * s, 4.0 * s)
            .line_to(19.0 * s, 8.0 * s)
            .line_to(12.0 * s, 12.0 * s)
            .line_to(5.0 * s, 8.0 * s)
            .close();
        p.fill_path(&top, FillRule::NonZero, Color::hex(0x38BDF8));

        // Left facet (Cobalt).
        let mut left = Path::new();
        left.move_to(5.0 * s, 8.0 * s)
            .line_to(12.0 * s, 12.0 * s)
            .line_to(12.0 * s, 20.0 * s)
            .line_to(5.0 * s, 16.0 * s)
            .close();
        p.fill_path(&left, FillRule::NonZero, Color::hex(0x0284C7));

        // Right facet (Deep Indigo-Slate with bright cyan edge).
        let mut right = Path::new();
        right
            .move_to(12.0 * s, 12.0 * s)
            .line_to(19.0 * s, 8.0 * s)
            .line_to(19.0 * s, 16.0 * s)
            .line_to(12.0 * s, 20.0 * s)
            .close();
        p.fill_path(&right, FillRule::NonZero, Color::hex(0x1E3A8A));

        let mut edge = Path::new();
        edge.move_to(12.0 * s, 12.0 * s).line_to(19.0 * s, 8.0 * s);
        p.stroke_path(&edge, StrokeStyle::new(1.0 * s), Color::hex(0x7DD3FC));
    });
}

/// Renders a clean centered empty state card with icon, heading, and supporting copy.
pub fn empty_state(ui: &mut Ui<'_>, icon: IconName, title: impl Display, subtitle: impl Display) {
    let muted = ui.theme().muted_foreground;
    ui.card()
        .w_fill()
        .p(28)
        .items_center()
        .gap(8)
        .children(|ui| {
            ui.icon(icon).size(28).text_color(muted);
            ui.text(title).font_semibold();
            ui.text(subtitle).text_sm().muted();
        });
}
