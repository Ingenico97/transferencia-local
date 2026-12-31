//! Line icons drawn with the painter, so they do not depend on any font.

use egui::{pos2, vec2, Color32, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, WidgetInfo, WidgetType};

use crate::theme::Colors;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Search,
    Folder,
    Settings,
    Close,
    Up,
    Down,
    Plus,
    Send,
    Back,
    Clipboard,
    Copy,
    Trash,
    Devices,
    Bell,
    Look,
    Assistant,
    Plug,
}

const SIZE: f32 = 36.0;

/// Draws `icon` in the middle of `rect`.
pub fn paint_icon(ui: &Ui, rect: Rect, icon: Icon, color: Color32) {
    // Drawn on a 24x24 grid, 20 points wide.
    let k = 20.0 / 24.0;
    let origin = rect.center() - vec2(12.0, 12.0) * k;
    let p = |x: f32, y: f32| -> Pos2 { origin + vec2(x, y) * k };
    let stroke = Stroke::new(1.7_f32, color);
    let painter = ui.painter();
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(
            points.iter().map(|(x, y)| p(*x, *y)).collect(),
            stroke,
        ));
    };
    match icon {
        Icon::Search => {
            painter.circle_stroke(p(10.5, 10.5), 6.5 * k, stroke);
            line(&[(15.3, 15.3), (20.5, 20.5)]);
        }
        Icon::Folder => line(&[
            (3.0, 18.5),
            (3.0, 5.5),
            (9.0, 5.5),
            (11.0, 8.0),
            (21.0, 8.0),
            (21.0, 18.5),
            (3.0, 18.5),
            (3.0, 17.5),
        ]),
        Icon::Settings => {
            line(&[(3.5, 7.0), (12.9, 7.0)]);
            line(&[(18.1, 7.0), (20.5, 7.0)]);
            line(&[(3.5, 17.0), (5.9, 17.0)]);
            line(&[(11.1, 17.0), (20.5, 17.0)]);
            painter.circle_stroke(p(15.5, 7.0), 2.6 * k, stroke);
            painter.circle_stroke(p(8.5, 17.0), 2.6 * k, stroke);
        }
        Icon::Close => {
            line(&[(6.0, 6.0), (18.0, 18.0)]);
            line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::Up => line(&[(6.0, 15.0), (12.0, 9.0), (18.0, 15.0)]),
        Icon::Down => line(&[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
        Icon::Plus => {
            line(&[(12.0, 5.0), (12.0, 19.0)]);
            line(&[(5.0, 12.0), (19.0, 12.0)]);
        }
        Icon::Send => line(&[
            (4.0, 12.0),
            (20.0, 4.0),
            (15.0, 20.0),
            (11.0, 14.0),
            (4.0, 12.0),
            (5.0, 11.5),
        ]),
        // A clipboard with an arrow going out.
        Icon::Clipboard => {
            line(&[(8.5, 5.0), (5.0, 5.0), (5.0, 20.5), (12.0, 20.5)]);
            line(&[(15.5, 5.0), (19.0, 5.0), (19.0, 10.5)]);
            line(&[(8.5, 3.5), (15.5, 3.5), (15.5, 7.0), (8.5, 7.0), (8.5, 3.5), (9.5, 3.5)]);
            line(&[(11.5, 15.5), (21.0, 15.5)]);
            line(&[(17.5, 12.0), (21.0, 15.5), (17.5, 19.0)]);
        }
        Icon::Copy => {
            line(&[(8.5, 8.5), (19.5, 8.5), (19.5, 20.5), (8.5, 20.5), (8.5, 8.5), (9.5, 8.5)]);
            line(&[(5.5, 15.5), (4.5, 15.5), (4.5, 3.5), (15.5, 3.5), (15.5, 5.5)]);
        }
        Icon::Trash => {
            line(&[(4.0, 6.5), (20.0, 6.5)]);
            line(&[(9.0, 6.5), (9.0, 3.5), (15.0, 3.5), (15.0, 6.5)]);
            line(&[(6.0, 6.5), (7.0, 20.5), (17.0, 20.5), (18.0, 6.5)]);
            line(&[(10.0, 10.5), (10.0, 16.5)]);
            line(&[(14.0, 10.5), (14.0, 16.5)]);
        }
        Icon::Devices => {
            line(&[(3.0, 5.0), (15.0, 5.0), (15.0, 14.0), (3.0, 14.0), (3.0, 5.0), (4.0, 5.0)]);
            line(&[(6.0, 18.0), (12.5, 18.0)]);
            line(&[(17.5, 9.0), (21.5, 9.0), (21.5, 19.0), (17.5, 19.0), (17.5, 9.0), (18.5, 9.0)]);
        }
        Icon::Bell => {
            line(&[
                (4.5, 18.0),
                (6.0, 16.0),
                (6.0, 11.0),
                (7.8, 6.8),
                (12.0, 5.0),
                (16.2, 6.8),
                (18.0, 11.0),
                (18.0, 16.0),
                (19.5, 18.0),
                (4.5, 18.0),
                (5.0, 17.3),
            ]);
            line(&[(10.0, 21.0), (14.0, 21.0)]);
        }
        // A big and a small letter A.
        Icon::Look => {
            line(&[(3.5, 18.5), (8.5, 5.5), (13.5, 18.5)]);
            line(&[(5.4, 14.0), (11.6, 14.0)]);
            line(&[(15.0, 18.5), (18.0, 11.0), (21.0, 18.5)]);
            line(&[(16.1, 16.0), (19.9, 16.0)]);
        }
        Icon::Assistant => {
            line(&[(4.5, 8.5), (19.5, 8.5), (19.5, 19.0), (4.5, 19.0), (4.5, 8.5), (5.5, 8.5)]);
            line(&[(12.0, 8.5), (12.0, 4.0)]);
            line(&[(9.0, 12.5), (9.0, 15.0)]);
            line(&[(15.0, 12.5), (15.0, 15.0)]);
        }
        Icon::Plug => {
            line(&[(9.0, 3.0), (9.0, 8.0)]);
            line(&[(15.0, 3.0), (15.0, 8.0)]);
            line(&[
                (6.0, 8.0),
                (18.0, 8.0),
                (18.0, 11.5),
                (16.0, 15.5),
                (12.0, 17.0),
                (8.0, 15.5),
                (6.0, 11.5),
                (6.0, 8.0),
                (7.0, 8.0),
            ]);
            line(&[(12.0, 17.0), (12.0, 21.5)]);
        }
        Icon::Back => {
            line(&[(20.0, 12.0), (4.5, 12.0)]);
            line(&[(11.0, 5.5), (4.5, 12.0), (11.0, 18.5)]);
        }
    }
}

fn button(ui: &mut Ui, icon: Icon, label: &str, filled: bool, enabled: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(SIZE, SIZE), sense);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, label));
    let c = Colors::get(ui.ctx());
    let hot = enabled && (response.hovered() || response.has_focus());
    let (fill, ink) = match (filled, enabled) {
        (true, true) => (c.accent, c.on_accent),
        (true, false) => (c.other, c.muted),
        (false, _) if hot => (c.other, c.ink),
        (false, true) => (Color32::TRANSPARENT, c.ink),
        (false, false) => (Color32::TRANSPARENT, c.muted),
    };
    ui.painter().rect_filled(rect, 10.0, fill);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            10.0,
            Stroke::new(2.0_f32, c.link),
            egui::StrokeKind::Inside,
        );
    }
    paint_icon(ui, rect, icon, ink);
    response.on_hover_text(label)
}

pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str) -> Response {
    button(ui, icon, label, false, true)
}

pub fn accent_icon_button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    button(ui, icon, label, true, enabled)
}

/// Small status dot, aligned with a line of text.
pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 16.0), Sense::hover());
    ui.painter()
        .circle_filled(pos2(rect.center().x, rect.center().y + 0.5), 4.0, color);
}
