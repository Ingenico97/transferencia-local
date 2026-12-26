//! The conversation. Only messages near the window are laid out; the rest count with their last
//! known height. The message being read stays in place when anything above it changes size (zoom,
//! window width, older history), because the scroll position is stored relative to that message.

use std::collections::HashMap;
use std::sync::Arc;

use core_storage::{
    now_unix_ms, sanitize_filename, AttachmentMeta, DeviceId, MessageBody, MessageRecord,
};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    pos2, vec2, Align, Color32, FontId, Id, Key, Label, Layout, Margin, Rect, RichText, Sense, Stroke,
    Ui, UiBuilder,
};

use crate::app::{format_bytes, BlobUiState};
use crate::delivery::{Delivery, DeliveryInfo};
use crate::icons::dot;
use crate::images::{looks_like_image, Images, ThumbView};
use crate::local_time::{format_day, format_time, local_time};
use crate::markdown::{self, Block, BlockKind, Span};
use crate::search::{find, Hit};
use crate::selection::Selection;
use crate::theme::{bold, Colors};

type MsgId = [u8; 16];
type Hash = [u8; 32];

const BASE_SIZE: f32 = 14.5;
const GAP: f32 = 8.0;
/// Fraction of the window height where the "message being read" is.
const READING_LINE: f32 = 0.35;
const HIT: Color32 = Color32::from_rgb(0xff, 0xe0, 0x66);
const CURRENT_HIT: Color32 = Color32::from_rgb(0xff, 0x9f, 0x43);
const HIT_INK: Color32 = Color32::from_rgb(0x1b, 0x1b, 0x1b);

/// A message ready to draw.
pub struct Parsed {
    pub blocks: Vec<Block>,
    /// Shortened version of a long message.
    pub preview: Option<Vec<Block>>,
    /// Name shown for an attachment, sanitized again on this PC.
    pub file_name: Option<String>,
}

impl Parsed {
    fn new(record: &MessageRecord) -> Self {
        let (text, file_name) = match &record.body {
            MessageBody::Text { content } => (content.as_str(), None),
            MessageBody::Attachment(meta) => (
                meta.caption.as_deref().map(str::trim).unwrap_or(""),
                Some(sanitize_filename(&meta.original_name, &meta.blake3)),
            ),
        };
        let blocks = if text.is_empty() {
            Vec::new()
        } else {
            markdown::parse(text)
        };
        Self {
            preview: markdown::preview(&blocks),
            blocks,
            file_name,
        }
    }

    pub fn has_links(&self) -> bool {
        self.blocks.iter().any(Block::has_links)
    }

    fn links(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for href in self.blocks.iter().flat_map(|b| &b.spans).filter_map(|s| s.link.as_deref()) {
            if !out.contains(&href) {
                out.push(href);
            }
        }
        out
    }

    pub fn count_hits(&self, needle: &[char]) -> usize {
        let name = self.file_name.iter().map(|n| find(n, needle).len());
        let text = self.blocks.iter().map(|b| find(&b.text, needle).len());
        name.chain(text).sum()
    }
}

pub enum ChatAction {
    OpenUrl(String),
    OpenFile(Hash, String),
    ViewImage(Hash, String, String),
    Retry(Hash),
    /// Open the reading view.
    Read(MsgId),
    /// Leave the filter and go to the message in its place.
    ShowInChat(MsgId),
    LoadOlder,
    CopyText(String),
    CopyImage(String),
    Reveal(String),
    /// Stop sending or receiving a file.
    Cancel(Hash),
    /// Try again to get a message of ours to the others.
    Resend(Option<Hash>),
    AskDelete(MsgId),
    /// Add it to the selection, or take it off.
    Select(MsgId),
    /// Select everything from the last one touched to this one.
    SelectTo(MsgId),
    Rename(DeviceId),
}

/// Right-click menu, open over a message.
struct Menu {
    id: MsgId,
    link: Option<String>,
    at: egui::Pos2,
    /// The click that opened it must not close it.
    fresh: bool,
}

pub struct ChatInput<'a> {
    pub messages: &'a [MessageRecord],
    /// Positions to show, when a filter is on.
    pub visible: Option<&'a [usize]>,
    pub blobs: &'a HashMap<Hash, BlobUiState>,
    pub blob_errors: &'a HashMap<Hash, String>,
    pub peer_names: &'a HashMap<DeviceId, String>,
    pub any_peer_online: bool,
    pub delivery: DeliveryInfo<'a>,
    /// How the deletions ordered on other devices go, by message.
    pub deletions: &'a HashMap<MsgId, String>,
    pub selection: &'a Selection,
    pub local_id: DeviceId,
    pub scale: f32,
    pub needle: &'a [char],
    pub current_hit: Option<Hit>,
    pub has_more_older: bool,
    pub loading_older: bool,
    pub older_failed: bool,
    pub rt: &'a tokio::runtime::Runtime,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Anchor {
    id: MsgId,
    /// Point of the message (0 to 1) that is on the reading line.
    fraction: f32,
}

pub struct ChatView {
    parsed: HashMap<MsgId, Arc<Parsed>>,
    heights: HashMap<MsgId, f32>,
    anchor: Option<Anchor>,
    /// Message to bring into view, for the few frames its real position takes to settle.
    seek: Option<(MsgId, u8)>,
    /// Distance from the top of a message to its selected match.
    hit_y: Option<(MsgId, f32)>,
    pub at_bottom: bool,
    /// Messages received while reading further up.
    pub unseen: usize,
    menu: Option<Menu>,
}

impl Default for ChatView {
    fn default() -> Self {
        Self {
            parsed: HashMap::new(),
            heights: HashMap::new(),
            anchor: None,
            seek: None,
            hit_y: None,
            at_bottom: true,
            unseen: 0,
            menu: None,
        }
    }
}

/// Scroll offset that leaves the anchor on the reading line.
fn offset_for(anchor: &Anchor, ids: &[MsgId], tops: &[f32], heights: &[f32], view_h: f32) -> Option<f32> {
    let i = ids.iter().position(|id| *id == anchor.id)?;
    Some((tops[i] + heights[i] * anchor.fraction - view_h * READING_LINE).max(0.0))
}

fn anchor_at(offset: f32, ids: &[MsgId], tops: &[f32], heights: &[f32], view_h: f32) -> Option<Anchor> {
    let line = offset + view_h * READING_LINE;
    let i = tops.partition_point(|t| *t <= line).saturating_sub(1);
    let id = *ids.get(i)?;
    // Not clamped above 1: the line can be in the gap below the message.
    let fraction = (line - tops[i]) / heights[i].max(1.0);
    Some(Anchor { id, fraction })
}

impl ChatView {
    pub fn parsed(&mut self, record: &MessageRecord) -> Arc<Parsed> {
        Arc::clone(
            self.parsed
                .entry(record.msg_id)
                .or_insert_with(|| Arc::new(Parsed::new(record))),
        )
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Returns `true` if there was a menu to close.
    pub fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    fn show_menu(&mut self, ctx: &egui::Context, input: &ChatInput<'_>, actions: &mut Vec<ChatAction>) {
        let Some(menu) = &mut self.menu else {
            return;
        };
        let Some(record) = input.messages.iter().find(|m| m.msg_id == menu.id) else {
            self.menu = None;
            return;
        };
        let (at, link) = (menu.at, menu.link.clone());
        let fresh = std::mem::replace(&mut menu.fresh, false);
        let parsed = self.parsed(record);
        let links = parsed.links();
        // Over a link, or with a single one, there is no doubt about which.
        let link = link.or_else(|| match links.as_slice() {
            [only] => Some((*only).to_string()),
            _ => None,
        });
        let mut chosen = None;
        let area = egui::Area::new(Id::new("message_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(190.0);
                    ui.style_mut().visuals.button_frame = false;
                    ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                        let mut item = |ui: &mut Ui, label: &str, action: ChatAction| {
                            if ui.button(label).clicked() {
                                chosen = Some(action);
                            }
                        };
                        if let Some(href) = link {
                            item(ui, "Abrir enlace", ChatAction::OpenUrl(href.clone()));
                            item(ui, "Copiar enlace", ChatAction::CopyText(href));
                        }
                        match &record.body {
                            MessageBody::Text { content } => {
                                item(ui, "Copiar mensaje", ChatAction::CopyText(content.clone()));
                            }
                            MessageBody::Attachment(meta) => {
                                let name = parsed.file_name.clone().unwrap_or_default();
                                if let Some(path) = local_path(input.blobs.get(&meta.blake3)) {
                                    item(ui, "Abrir", ChatAction::OpenFile(meta.blake3, path.into()));
                                    item(ui, "Mostrar en carpeta", ChatAction::Reveal(path.into()));
                                    if looks_like_image(&name, meta.size_bytes) {
                                        item(ui, "Copiar imagen", ChatAction::CopyImage(path.into()));
                                    }
                                }
                                item(ui, "Copiar nombre", ChatAction::CopyText(name));
                            }
                        }
                        ui.separator();
                        item(ui, "Seleccionar", ChatAction::Select(record.msg_id));
                        item(ui, "Borrar…", ChatAction::AskDelete(record.msg_id));
                    });
                });
            })
            .response;
        let outside = !fresh
            && ctx.input(|i| i.pointer.any_pressed())
            && !area.contains_pointer();
        if chosen.is_some() || outside {
            self.menu = None;
        }
        actions.extend(chosen);
    }

    pub fn go_to_bottom(&mut self) {
        self.at_bottom = true;
        self.seek = None;
        self.unseen = 0;
    }

    pub fn go_to(&mut self, id: MsgId) {
        self.at_bottom = false;
        self.seek = Some((id, 8));
        self.hit_y = None;
        self.anchor = Some(Anchor { id, fraction: 0.0 });
    }

    fn estimate(&self, record: &MessageRecord, width: f32, scale: f32) -> f32 {
        if let Some(h) = self.heights.get(&record.msg_id) {
            return *h;
        }
        match &record.body {
            MessageBody::Text { content } => {
                let per_line = (width * 0.8 / (7.0 * scale)).max(10.0);
                let lines: f32 = content
                    .split('\n')
                    .take(18)
                    .map(|l| (l.len() as f32 / per_line).ceil().max(1.0))
                    .sum();
                44.0 + lines.min(18.0) * 20.0 * scale
            }
            MessageBody::Attachment(_) => 130.0,
        }
    }

    pub fn show(&mut self, ui: &mut Ui, input: &ChatInput<'_>, images: &mut Images) -> Vec<ChatAction> {
        let mut actions = Vec::new();
        let mut opened = None;
        let view = ui.available_rect_before_wrap();
        let view_h = view.height();
        let c = Colors::get(ui.ctx());

        let all: Vec<usize>;
        let shown: &[usize] = match input.visible {
            Some(list) => list,
            None => {
                all = (0..input.messages.len()).collect();
                &all
            }
        };
        let ids: Vec<MsgId> = shown.iter().map(|i| input.messages[*i].msg_id).collect();
        let width = ui.available_width() - 20.0;
        let mut heights: Vec<f32> = shown
            .iter()
            .map(|i| self.estimate(&input.messages[*i], width, input.scale))
            .collect();

        let head = if input.has_more_older { 40.0 } else { 8.0 };
        let layout = |heights: &[f32]| -> (Vec<f32>, f32) {
            let mut y = head;
            let tops = heights
                .iter()
                .map(|h| {
                    let top = y;
                    y += h + GAP;
                    top
                })
                .collect();
            (tops, y + 4.0)
        };
        let (tops, total) = layout(&heights);

        if let Some((id, frames)) = self.seek {
            if let Some(i) = ids.iter().position(|x| *x == id) {
                let y = self.hit_y.filter(|(h, _)| *h == id).map_or(0.0, |(_, y)| y);
                self.anchor = Some(Anchor {
                    id,
                    fraction: y / heights[i].max(1.0),
                });
                self.seek = (frames > 1).then_some((id, frames - 1));
                ui.ctx().request_repaint();
            }
        }
        let forced = if self.at_bottom {
            Some((total - view_h).max(0.0))
        } else {
            self.anchor
                .as_ref()
                .and_then(|a| offset_for(a, &ids, &tops, &heights, view_h))
        };

        let mut area = egui::ScrollArea::vertical()
            .id_salt("chat")
            .auto_shrink([false, false]);
        if let Some(offset) = forced {
            area = area.vertical_scroll_offset(offset);
        }

        let today = local_time(now_unix_ms());
        let out = area.show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            let full = Rect::from_min_size(origin, vec2(ui.available_width(), 0.0));
            let mut y = head;

            if input.has_more_older && viewport.top() < head {
                let rect = Rect::from_min_size(origin, vec2(full.width(), head));
                let mut top = ui.new_child(
                    UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
                );
                if input.older_failed {
                    if top.button("Reintentar cargar mensajes anteriores").clicked() {
                        actions.push(ChatAction::LoadOlder);
                    }
                } else {
                    top.label(RichText::new("Cargando mensajes anteriores…").color(c.muted));
                }
            }

            for (n, index) in shown.iter().enumerate() {
                let near = y + heights[n] > viewport.top() - 200.0 && y < viewport.bottom() + 200.0;
                if near {
                    let record = &input.messages[*index];
                    let day = local_time(record.created_at_ms);
                    let new_day = n == 0 || {
                        let before = &input.messages[shown[n - 1]];
                        local_time(before.created_at_ms).day_number() != day.day_number()
                    };
                    let rect = Rect::from_min_size(
                        origin + vec2(10.0, y),
                        vec2(full.width() - 20.0, 1.0e5),
                    );
                    // An id of its own: with `new_child` it would depend on which messages are
                    // on screen, and scrolling would lose the focus and the text selection.
                    let mut child = Ui::new(
                        ui.ctx().clone(),
                        Id::new(("msg", record.msg_id)),
                        UiBuilder::new()
                            .layer_id(ui.layer_id())
                            .max_rect(rect)
                            .layout(Layout::top_down(Align::LEFT)),
                    );
                    child.set_clip_rect(ui.clip_rect());
                    if new_day {
                        child.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(format_day(&day, &today))
                                    .size(12.5)
                                    .color(c.muted),
                            );
                        });
                    }
                    let parsed = self.parsed(record);
                    let selecting = input.selection.is_active();
                    let ctrl = ui.input(|i| i.modifiers.command);
                    let mut from_inside = Vec::new();
                    let mut item = Item {
                        input,
                        images,
                        c,
                        on_current: input.current_hit.is_some_and(|h| h.msg_id == record.msg_id),
                        occurrence: 0,
                        hit_y: None,
                        hovered_link: None,
                        menu: &mut opened,
                        actions: &mut from_inside,
                    };
                    let bubble = item.bubble(&mut child, record, &parsed);
                    if let Some(hit) = item.hit_y {
                        self.hit_y = Some((record.msg_id, hit - rect.top()));
                    }
                    if selecting || ctrl {
                        // Over the whole row and on top of it, so nothing inside gets the click.
                        let row = Rect::from_x_y_ranges(rect.x_range(), bubble.y_range());
                        actions.extend(select_row(&child, row, bubble, record.msg_id, input.selection));
                    }
                    // Not from the keyboard either.
                    if !selecting {
                        actions.append(&mut from_inside);
                    }
                    let h = child.min_rect().height();
                    if (h - heights[n]).abs() > 0.5 {
                        ui.ctx().request_repaint();
                    }
                    heights[n] = h;
                    self.heights.insert(record.msg_id, h);
                }
                y += heights[n] + GAP;
            }
            ui.allocate_rect(
                Rect::from_min_size(origin, vec2(full.width(), y + 4.0)),
                Sense::hover(),
            );
        });

        let (tops, total) = layout(&heights);
        let max = (total - view_h).max(0.0);
        let offset = out.state.offset.y.clamp(0.0, max);
        let untouched = forced.is_some_and(|f| (out.state.offset.y - f).abs() < 0.5);
        if !untouched {
            self.seek = None;
        }
        if !(self.at_bottom && untouched) && self.seek.is_none() {
            self.at_bottom = offset >= max - 3.0;
        }
        if self.at_bottom {
            self.unseen = 0;
        }
        if self.seek.is_none() && !(untouched && !self.at_bottom) {
            self.anchor = anchor_at(offset, &ids, &tops, &heights, view_h);
        }

        if input.has_more_older
            && !input.loading_older
            && !input.older_failed
            && (offset < 400.0 || self.at_bottom && total < view_h)
        {
            actions.push(ChatAction::LoadOlder);
        }

        if !self.at_bottom && max - offset > 160.0 && input.needle.is_empty() {
            let text = match self.unseen {
                0 => "↓ Ir a lo último".to_string(),
                1 => "↓ 1 nuevo".to_string(),
                n => format!("↓ {n} nuevos"),
            };
            let size = vec2(150.0, 34.0);
            let rect = Rect::from_center_size(pos2(view.center().x, view.bottom() - 28.0), size);
            let button = egui::Button::new(RichText::new(text).font(bold(13.5)).color(c.on_accent))
                .fill(c.accent)
                .corner_radius(17.0);
            if ui.put(rect, button).clicked() {
                self.go_to_bottom();
            }
        }
        if opened.is_some() && !input.selection.is_active() {
            self.menu = opened;
        }
        self.show_menu(ui.ctx(), input, &mut actions);
        actions
    }
}

/// The row of a message while choosing several.
fn select_row(ui: &Ui, row: Rect, bubble: Rect, id: MsgId, selection: &Selection) -> Option<ChatAction> {
    let c = Colors::get(ui.ctx());
    let on = selection.contains(&id);
    // Dragging too: the text below would otherwise be selected with the mouse.
    let r = ui.interact(row, Id::new(("select", id)), Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, "Seleccionar mensaje"));
    if selection.is_active() {
        if on || r.has_focus() {
            ui.painter().rect_filled(row.expand2(vec2(6.0, 3.0)), 8.0, c.accent.gamma_multiply(0.18));
        }
        // On the side that the bubble leaves free.
        let x = if bubble.left() - row.left() > 24.0 { row.left() + 12.0 } else { row.right() - 12.0 };
        let center = pos2(x, row.center().y);
        if on {
            ui.painter().circle_filled(center, 10.0, c.accent);
            let tick = [vec2(-4.5, 0.0), vec2(-1.0, 3.5), vec2(5.0, -3.5)].map(|v| center + v);
            ui.painter().add(egui::Shape::line(tick.to_vec(), Stroke::new(2.0_f32, c.on_accent)));
        } else {
            ui.painter().circle_stroke(center, 9.5, Stroke::new(1.5_f32, c.muted));
        }
    }
    let shift = ui.input(|i| i.modifiers.shift);
    r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then_some(if shift {
        ChatAction::SelectTo(id)
    } else {
        ChatAction::Select(id)
    })
}

struct Item<'a, 'b> {
    input: &'a ChatInput<'b>,
    images: &'a mut Images,
    c: Colors,
    /// The selected match is in this message.
    on_current: bool,
    occurrence: usize,
    hit_y: Option<f32>,
    hovered_link: Option<String>,
    menu: &'a mut Option<Menu>,
    actions: &'a mut Vec<ChatAction>,
}

impl Item<'_, '_> {
    /// Returns the place it took.
    fn bubble(&mut self, ui: &mut Ui, record: &MessageRecord, parsed: &Parsed) -> Rect {
        const PAD_X: f32 = 12.0;
        let c = self.c;
        let scale = self.input.scale;
        let mine = record.origin_device == self.input.local_id;
        let searching = !self.input.needle.is_empty();
        // A match inside the hidden part must be visible.
        let short = parsed
            .preview
            .as_deref()
            .filter(|_| !searching || parsed.count_hits(self.input.needle) == 0);
        let blocks = short.unwrap_or(&parsed.blocks);

        let avail = ui.available_width();
        let max_inner = (avail * 0.86).min(560.0 * scale).max(160.0) - 2.0 * PAD_X;
        let mut natural = text_width(ui, blocks, scale);
        if let MessageBody::Attachment(meta) = &record.body {
            let downloading = !matches!(
                self.input.blobs.get(&meta.blake3),
                Some(BlobUiState::Available { .. })
            );
            natural = natural.max(if meta_is_image(meta) || downloading { 360.0 } else { 280.0 });
        }
        let delivery = self.input.delivery.of(record);
        // Room for the time, "Copiar" and the delivery, so the bubble never changes size.
        let footer = if self.input.visible.is_some() { 200.0 } else { 110.0 }
            + delivery.label().map_or(0.0, |label| {
                let retry = if delivery.can_retry() { "  Reintentar" } else { "" };
                let text = format!("{label}{retry}");
                let font = FontId::proportional(12.0);
                14.0 + ui.fonts(|f| f.layout_no_wrap(text, font, c.ink)).size().x
            });
        let inner = natural.max(footer).min(max_inner);
        let outer = inner + 2.0 * PAD_X;

        let start = ui.cursor().min + vec2(if mine { avail - outer } else { 0.0 }, 0.0);
        let mut bubble_ui = ui.new_child(
            UiBuilder::new()
                .id_salt("bubble")
                .max_rect(Rect::from_min_size(start, vec2(outer, 1.0e5))),
        );
        let response = egui::Frame::new()
            .fill(if mine { c.mine } else { c.other })
            .corner_radius(14.0)
            .inner_margin(Margin::symmetric(PAD_X as i8, 8))
            .show(&mut bubble_ui, |ui| {
                ui.set_width(inner);
                ui.spacing_mut().item_spacing = vec2(6.0, 3.0);
                ui.spacing_mut().interact_size.y = 18.0;
                if !mine {
                    let name = self
                        .input
                        .peer_names
                        .get(&record.origin_device)
                        .cloned()
                        .unwrap_or_else(|| "Equipo sin nombre".into());
                    let r = ui.add(
                        Label::new(RichText::new(name).font(bold(12.5)).color(c.link))
                            .selectable(false)
                            .sense(Sense::click())
                            .truncate(),
                    );
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Cambiar el nombre de este equipo")
                        .clicked()
                    {
                        self.actions.push(ChatAction::Rename(record.origin_device));
                    }
                }
                if let MessageBody::Attachment(meta) = &record.body {
                    let name = parsed.file_name.as_deref().unwrap_or("archivo");
                    self.attachment(ui, meta, name, &delivery);
                }
                self.blocks(ui, blocks);
                if short.is_some() && ui.link("Leer completo").clicked() {
                    self.actions.push(ChatAction::Read(record.msg_id));
                }
                if let Some(text) = self.input.deletions.get(&record.msg_id) {
                    ui.add(Label::new(RichText::new(text).size(12.0).color(c.muted)).selectable(false));
                }
                self.footer(ui, record, &delivery, Rect::from_min_size(start, vec2(outer, 0.0)));
            })
            .response;

        if ui.rect_contains_pointer(response.rect) {
            if let Some(at) = ui.input(|i| {
                i.pointer
                    .secondary_clicked()
                    .then(|| i.pointer.interact_pos())
                    .flatten()
            }) {
                *self.menu = Some(Menu {
                    id: record.msg_id,
                    link: self.hovered_link.take(),
                    at,
                    fresh: true,
                });
            }
        }

        ui.allocate_rect(response.rect, Sense::hover());
        response.rect
    }

    fn footer(&mut self, ui: &mut Ui, record: &MessageRecord, delivery: &Delivery, bubble: Rect) {
        let c = self.c;
        ui.horizontal(|ui| {
            if self.input.visible.is_some() && ui.link("Ver en el chat").clicked() {
                self.actions.push(ChatAction::ShowInChat(record.msg_id));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(
                    Label::new(
                        RichText::new(format_time(record.created_at_ms))
                            .size(12.0)
                            .color(c.muted),
                    )
                    .selectable(false),
                );
                if delivery.can_retry() && ui.link(RichText::new("Reintentar").size(12.0)).clicked() {
                    self.actions.push(ChatAction::Resend(match &record.body {
                        MessageBody::Attachment(meta) => Some(meta.blake3),
                        MessageBody::Text { .. } => None,
                    }));
                }
                if let Some(label) = delivery.label() {
                    let color = if delivery.is_problem() { c.error } else { c.muted };
                    ui.add(
                        Label::new(RichText::new(label).size(12.0).color(color)).selectable(false),
                    );
                }
                if let MessageBody::Text { content } = &record.body {
                    // Always there for the keyboard; drawn only when useful.
                    let area = Rect::from_min_max(
                        bubble.min,
                        pos2(bubble.max.x, ui.min_rect().bottom() + 10.0),
                    );
                    let hovered = ui.rect_contains_pointer(area) && !self.input.selection.is_active();
                    let id = ui.next_auto_id();
                    let focused = ui.memory(|m| m.has_focus(id));
                    let color = if hovered || focused { c.link } else { Color32::TRANSPARENT };
                    let r = ui.add(
                        Label::new(RichText::new("Copiar").size(12.0).color(color))
                            .selectable(false)
                            .sense(Sense::click()),
                    );
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Copiar mensaje")
                    });
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.actions.push(ChatAction::CopyText(content.clone()));
                    }
                }
            });
        });
    }

    /// Text with its formats and search highlights.
    fn job(&mut self, text: &str, spans: &[Span], style: &TextLook, y: f32) -> LayoutJob {
        // `spans` can be a part of the block; matches are looked up in the whole of it.
        let hits = find(text, self.input.needle);
        let base = self.occurrence;
        let mut job = LayoutJob::default();
        for span in spans {
            let mut at = span.range.start;
            let mut push = |job: &mut LayoutJob, to: usize, mark: Option<Color32>| {
                if to > at {
                    job.append(&text[at..to], 0.0, style.format(span, mark));
                    at = to;
                }
            };
            for (n, hit) in hits.iter().enumerate() {
                if hit.end <= span.range.start || hit.start >= span.range.end {
                    continue;
                }
                push(&mut job, hit.start.max(span.range.start), None);
                let current = self.is_current(base + n);
                if current {
                    self.hit_y.get_or_insert(y);
                }
                push(
                    &mut job,
                    hit.end.min(span.range.end),
                    Some(if current { CURRENT_HIT } else { HIT }),
                );
            }
            push(&mut job, span.range.end, None);
        }
        job
    }

    fn is_current(&self, occurrence: usize) -> bool {
        self.on_current
            && self
                .input
                .current_hit
                .is_some_and(|h| h.occurrence == occurrence)
    }

    fn inline(&mut self, ui: &mut Ui, block: &Block, look: &TextLook) {
        let y = ui.cursor().top();
        if !block.has_links() {
            let job = self.job(&block.text, &block.spans, look, y);
            ui.add(Label::new(job).wrap());
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let mut from = 0;
                while from < block.spans.len() {
                    let span = &block.spans[from];
                    if let Some(href) = &span.link {
                        let job = self.job(&block.text, std::slice::from_ref(span), look, y);
                        let r = ui.add(egui::Link::new(job)).on_hover_text(href);
                        if r.contains_pointer() {
                            self.hovered_link = Some(href.clone());
                        }
                        if r.clicked() {
                            self.actions.push(ChatAction::OpenUrl(href.clone()));
                        }
                        from += 1;
                    } else {
                        let len = block.spans[from..]
                            .iter()
                            .take_while(|s| s.link.is_none())
                            .count();
                        let job = self.job(&block.text, &block.spans[from..from + len], look, y);
                        ui.add(Label::new(job).wrap());
                        from += len;
                    }
                }
            });
        }
        self.occurrence += find(&block.text, self.input.needle).len();
    }

    fn blocks(&mut self, ui: &mut Ui, blocks: &[Block]) {
        let (c, scale) = (self.c, self.input.scale);
        for block in blocks {
            let look = TextLook::of(&block.kind, scale, c);
            match &block.kind {
                BlockKind::Gap => ui.add_space(7.0 * scale),
                BlockKind::Paragraph | BlockKind::Heading(_) => self.inline(ui, block, &look),
                BlockKind::Bullet { indent } => {
                    self.list_item(ui, block, "•", *indent, &look);
                }
                BlockKind::Numbered { indent, label } => {
                    self.list_item(ui, block, label, *indent, &look);
                }
                BlockKind::Quote => {
                    let r = egui::Frame::new()
                        .inner_margin(Margin {
                            left: 12,
                            ..Margin::ZERO
                        })
                        .show(ui, |ui| self.inline(ui, block, &look))
                        .response
                        .rect;
                    ui.painter().line_segment(
                        [r.left_top() + vec2(3.0, 1.0), r.left_bottom() + vec2(3.0, -1.0)],
                        Stroke::new(2.0_f32, c.muted),
                    );
                }
                BlockKind::Code => {
                    egui::Frame::new()
                        .fill(c.code)
                        .corner_radius(8.0)
                        .inner_margin(Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.inline(ui, block, &look);
                            ui.horizontal(|ui| {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let text = RichText::new("Copiar código").size(12.0);
                                    if ui.link(text).clicked() {
                                        ui.ctx().copy_text(block.text.clone());
                                    }
                                });
                            });
                        });
                }
            }
        }
    }

    fn list_item(&mut self, ui: &mut Ui, block: &Block, mark: &str, indent: u8, look: &TextLook) {
        ui.horizontal_top(|ui| {
            ui.add_space(4.0 + f32::from(indent) * 16.0);
            ui.add(Label::new(
                RichText::new(mark).font(look.font.clone()).color(look.ink),
            ).selectable(false));
            ui.vertical(|ui| self.inline(ui, block, look));
        });
    }

    fn attachment(&mut self, ui: &mut Ui, meta: &AttachmentMeta, name: &str, delivery: &Delivery) {
        let c = self.c;
        let hash = meta.blake3;
        let state = self.input.blobs.get(&hash);
        let path = local_path(state).map(str::to_string);

        if let Some(path) = path.as_ref().filter(|_| looks_like_image(name, meta.size_bytes)) {
            match self.images.thumb(self.input.rt, ui.ctx(), hash, path) {
                ThumbView::Ready(tex) => {
                    let limit = vec2(ui.available_width(), 260.0);
                    let natural = tex.size_vec2() / 2.0;
                    let size = natural * (limit / natural).min_elem().min(1.0);
                    let image = egui::Image::new((tex.id(), size)).corner_radius(8.0);
                    let r = ui
                        .add(egui::ImageButton::new(image).frame(false))
                        .on_hover_cursor(egui::CursorIcon::ZoomIn);
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::ImageButton,
                            true,
                            format!("Ver imagen {name}"),
                        )
                    });
                    if r.clicked() {
                        self.actions
                            .push(ChatAction::ViewImage(hash, name.into(), path.clone()));
                    }
                }
                ThumbView::Loading => {
                    let (rect, _) = ui
                        .allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
                    ui.painter().rect_filled(rect, 8.0, c.code);
                }
                ThumbView::None => {}
            }
        }

        ui.horizontal(|ui| {
            let (badge, _) = ui.allocate_exact_size(vec2(38.0, 42.0), Sense::hover());
            ui.painter().rect_filled(badge, 7.0, c.accent);
            let ext = std::path::Path::new(name)
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| e.len() <= 4)
                .map_or_else(|| "···".into(), str::to_uppercase);
            ui.painter().text(
                badge.center(),
                egui::Align2::CENTER_CENTER,
                ext,
                bold(11.5),
                c.on_accent,
            );
            // "Abrir" stays next to the name, so a file takes a single row.
            let button_width = if path.is_some() { 62.0 } else { 0.0 };
            let text_width = (ui.available_width() - button_width).max(60.0);
            ui.vertical(|ui| {
                ui.set_width(text_width);
                let block = Block {
                    kind: BlockKind::Paragraph,
                    text: name.into(),
                    spans: vec![Span {
                        range: 0..name.len(),
                        style: markdown::Style {
                            bold: true,
                            ..Default::default()
                        },
                        link: None,
                    }],
                };
                let look = TextLook::of(&block.kind, self.input.scale, c);
                self.inline(ui, &block, &look);
                ui.label(
                    RichText::new(format_bytes(meta.size_bytes))
                        .size(12.5)
                        .color(c.muted),
                );
            });
            if let Some(path) = &path {
                if ui.button("Abrir").clicked() {
                    self.actions.push(ChatAction::OpenFile(hash, path.clone()));
                }
            }
        });
        if let Some(path) = &path {
            ui.horizontal(|ui| {
                let small = |text: &str| RichText::new(text).size(12.5);
                if ui.link(small("Mostrar en carpeta")).clicked() {
                    self.actions.push(ChatAction::Reveal(path.clone()));
                }
                if looks_like_image(name, meta.size_bytes) {
                    ui.add_space(8.0);
                    if ui.link(small("Copiar imagen")).clicked() {
                        self.actions.push(ChatAction::CopyImage(path.clone()));
                    }
                }
            });
            if let Delivery::Uploading { sent, total } = delivery {
                self.progress(ui, hash, "Enviando", *sent, *total);
            }
            return;
        }
        if self.input.delivery.meta.cancelled.contains(&hash) {
            ui.label(RichText::new("Descarga cancelada").size(13.0).color(c.muted));
            if ui.button("Reintentar descarga").clicked() {
                self.actions.push(ChatAction::Retry(hash));
            }
            return;
        }

        // A failure replaces the progress bar, which would look like it is still advancing.
        let mut problem = None;
        if let Some(error) = self.input.blob_errors.get(&hash) {
            problem = Some((error.clone(), "Reintentar"));
        } else {
            match state {
                Some(BlobUiState::Partial {
                    received_bytes,
                    total_bytes,
                }) => {
                    let label = if self.input.any_peer_online {
                        "Descargando"
                    } else {
                        "En pausa, sin conexión"
                    };
                    self.progress(ui, hash, label, *received_bytes, *total_bytes);
                }
                Some(BlobUiState::UnavailableAtSource) => {
                    problem = Some((
                        "Archivo no disponible en el origen".into(),
                        "Reintentar descarga",
                    ));
                }
                Some(BlobUiState::SourceChanged) => {
                    problem = Some((
                        "El archivo original cambió después de enviarse. Pide que lo envíen otra vez.".into(),
                        "Reintentar descarga",
                    ));
                }
                Some(BlobUiState::MissingLocally) => {
                    problem = Some((
                        "Archivo movido o borrado de este PC".into(),
                        "Reintentar descarga",
                    ));
                }
                _ => {
                    ui.horizontal(|ui| {
                        dot(ui, c.muted);
                        ui.label(RichText::new("Pendiente de descarga").size(12.5).color(c.muted));
                    });
                    if ui.button("Reintentar descarga").clicked() {
                        self.actions.push(ChatAction::Retry(hash));
                    }
                }
            }
        }
        if let Some((text, button)) = problem {
            ui.label(RichText::new(text).size(13.0).color(c.error));
            if ui.button(button).clicked() {
                self.actions.push(ChatAction::Retry(hash));
            }
        }
    }
}

impl Item<'_, '_> {
    fn progress(&mut self, ui: &mut Ui, hash: Hash, label: &str, done: u64, total: u64) {
        let fraction = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
        ui.add(
            egui::ProgressBar::new(fraction)
                .desired_height(8.0)
                .fill(self.c.accent),
        );
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.link(RichText::new("Cancelar").size(12.5)).clicked() {
                    self.actions.push(ChatAction::Cancel(hash));
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let text = format!("{label}: {} de {}", format_bytes(done), format_bytes(total));
                    ui.add(Label::new(RichText::new(text).size(12.5)).truncate());
                });
            });
        });
    }
}

/// Where a complete file is on this PC.
fn local_path(state: Option<&BlobUiState>) -> Option<&str> {
    match state {
        Some(BlobUiState::Available { local_locator }) if !local_locator.is_empty() => {
            Some(local_locator)
        }
        _ => None,
    }
}

fn meta_is_image(meta: &AttachmentMeta) -> bool {
    looks_like_image(&meta.original_name, meta.size_bytes)
}

struct TextLook {
    font: FontId,
    bold: FontId,
    mono: FontId,
    ink: Color32,
    code: Color32,
    is_code_block: bool,
}

impl TextLook {
    fn of(kind: &BlockKind, scale: f32, c: Colors) -> Self {
        let (factor, heading) = match kind {
            BlockKind::Heading(1) => (1.3, true),
            BlockKind::Heading(2) => (1.18, true),
            BlockKind::Heading(_) => (1.06, true),
            _ => (1.0, false),
        };
        let size = BASE_SIZE * scale * factor;
        Self {
            font: if heading { bold(size) } else { FontId::proportional(size) },
            bold: bold(size),
            mono: FontId::monospace(size * 0.94),
            ink: if *kind == BlockKind::Quote { c.muted } else { c.ink },
            code: c.code,
            is_code_block: *kind == BlockKind::Code,
        }
    }

    fn format(&self, span: &Span, mark: Option<Color32>) -> TextFormat {
        let font_id = if span.style.code {
            &self.mono
        } else if span.style.bold {
            &self.bold
        } else {
            &self.font
        };
        TextFormat {
            font_id: font_id.clone(),
            color: match (mark, &span.link) {
                (Some(_), _) => HIT_INK,
                // `Link` puts its own color and underline here.
                (None, Some(_)) => Color32::PLACEHOLDER,
                (None, None) => self.ink,
            },
            background: match mark {
                Some(color) => color,
                None if span.style.code && !self.is_code_block => self.code,
                None => Color32::TRANSPARENT,
            },
            italics: span.style.italic,
            ..Default::default()
        }
    }
}

/// Width the text would take without wrapping, so short messages get small bubbles.
fn text_width(ui: &Ui, blocks: &[Block], scale: f32) -> f32 {
    let c = Colors::get(ui.ctx());
    let mut widest: f32 = 0.0;
    for block in blocks {
        if block.text.len() > 400 {
            return f32::INFINITY;
        }
        let look = TextLook::of(&block.kind, scale, c);
        let mut job = LayoutJob::default();
        for span in &block.spans {
            job.append(&block.text[span.range.clone()], 0.0, look.format(span, None));
        }
        job.wrap.max_width = f32::INFINITY;
        let extra = match &block.kind {
            BlockKind::Bullet { indent } => 26.0 + f32::from(*indent) * 16.0 + 6.0 * scale,
            BlockKind::Numbered { indent, .. } => 26.0 + f32::from(*indent) * 16.0 + 18.0 * scale,
            BlockKind::Quote => 14.0,
            BlockKind::Code => 24.0,
            _ => 1.0,
        };
        widest = widest.max(ui.fonts(|f| f.layout_job(job)).size().x.ceil() + extra);
    }
    widest
}

/// Full message in a comfortable column. Returns the links clicked and whether to close.
pub fn show_reader(
    ui: &mut Ui,
    input: &ChatInput<'_>,
    images: &mut Images,
    record: &MessageRecord,
    parsed: &Parsed,
) -> (Vec<ChatAction>, bool) {
    let c = Colors::get(ui.ctx());
    let mut actions = Vec::new();
    let mut menu = None;
    let mut close = ui.input(|i| i.key_pressed(Key::Escape));
    ui.horizontal(|ui| {
        if crate::icons::icon_button(ui, crate::icons::Icon::Back, "Volver al chat").clicked() {
            close = true;
        }
        ui.label(RichText::new("Mensaje completo").font(bold(16.0)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let MessageBody::Text { content } = &record.body {
                if ui.button("Copiar todo").clicked() {
                    ui.ctx().copy_text(content.clone());
                }
            }
        });
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt(("reader", record.msg_id))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let column = (640.0 * input.scale).min(ui.available_width() - 32.0);
            let side = ((ui.available_width() - column) / 2.0).max(0.0);
            ui.horizontal_top(|ui| {
                ui.add_space(side);
                ui.vertical(|ui| {
                    ui.set_width(column);
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                    ui.spacing_mut().interact_size.y = 18.0;
                    ui.add_space(8.0);
                    let mut item = Item {
                        input,
                        images,
                        c,
                        on_current: false,
                        occurrence: 0,
                        hit_y: None,
                        hovered_link: None,
                        menu: &mut menu,
                        actions: &mut actions,
                    };
                    item.blocks(ui, &parsed.blocks);
                    ui.add_space(24.0);
                });
            });
        });
    (actions, close)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tops(heights: &[f32]) -> Vec<f32> {
        let mut y = 0.0;
        heights
            .iter()
            .map(|h| {
                let t = y;
                y += h;
                t
            })
            .collect()
    }

    #[test]
    fn reading_position_survives_zoom_and_older_messages() {
        let id = |n: u8| [n; 16];
        let ids = [id(1), id(2), id(3), id(4)];
        let heights = [100.0, 200.0, 300.0, 400.0];
        let anchor = anchor_at(350.0, &ids, &tops(&heights), &heights, 200.0).unwrap();
        // The reading line is at 350 + 70 = 420, inside message 3 (300..600).
        assert_eq!(anchor.id, id(3));
        assert!((anchor.fraction - 0.4).abs() < 1e-4);

        // Everything doubles: the same point of message 3 goes back to the reading line.
        let bigger = heights.map(|h| h * 2.0);
        let offset = offset_for(&anchor, &ids, &tops(&bigger), &bigger, 200.0).unwrap();
        assert!((offset + 70.0 - (600.0 + 0.4 * 600.0)).abs() < 1e-2);

        // Older history above: it moves by exactly what was added.
        let more_ids = [id(0), id(1), id(2), id(3), id(4)];
        let more = [500.0, 100.0, 200.0, 300.0, 400.0];
        let offset = offset_for(&anchor, &more_ids, &tops(&more), &more, 200.0).unwrap();
        assert!((offset - 850.0).abs() < 1e-2);
    }

    /// Clicks all along a message with a link and gathers what the chat asked for.
    fn click_everywhere(selection: &Selection, modifiers: egui::Modifiers) -> Vec<ChatAction> {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let messages = [MessageRecord {
            msg_id: [1; 16],
            origin_device: [2; 16],
            origin_seq: 1,
            created_at_ms: 1,
            body: MessageBody::Text { content: "https://ejemplo.cl/una/pagina".into() },
        }];
        let (blobs, errors, names, captions) =
            (HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new());
        let (meta, uploads, interrupted) = Default::default();
        let mut chat = ChatView::default();
        let mut images = Images::default();
        let mut actions = Vec::new();
        let mut frame = |events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 300.0))),
                modifiers,
                events,
                ..Default::default()
            };
            let _ = ctx.run(raw, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let input = ChatInput {
                        messages: &messages,
                        visible: None,
                        blobs: &blobs,
                        blob_errors: &errors,
                        peer_names: &names,
                        any_peer_online: false,
                        delivery: DeliveryInfo {
                            local_id: [1; 16],
                            meta: &meta,
                            peers: &[],
                            uploads: &uploads,
                            interrupted: &interrupted,
                            now_ms: 1,
                        },
                        deletions: &captions,
                        selection,
                        local_id: [1; 16],
                        scale: 1.0,
                        needle: &[],
                        current_hit: None,
                        has_more_older: false,
                        loading_older: false,
                        older_failed: false,
                        rt: &rt,
                    };
                    actions.extend(chat.show(ui, &input, &mut images));
                });
            });
        };
        frame(vec![]);
        frame(vec![]);
        for y in (4..296).step_by(6) {
            let pos = pos2(60.0, y as f32);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers,
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
        }
        actions
    }

    #[test]
    fn while_selecting_a_click_only_selects() {
        let opens = |a: &ChatAction| matches!(a, ChatAction::OpenUrl(_));
        let selects = |a: &ChatAction| matches!(a, ChatAction::Select(_));
        let mut selection = Selection::default();
        let normal = click_everywhere(&selection, egui::Modifiers::NONE);
        assert!(normal.iter().any(opens) && !normal.iter().any(selects));
        let ctrl = click_everywhere(&selection, egui::Modifiers::COMMAND);
        assert!(!ctrl.is_empty() && ctrl.iter().all(selects), "Ctrl+Click starts it");
        let shift = click_everywhere(&selection, egui::Modifiers::SHIFT);
        assert!(!shift.iter().any(|a| matches!(a, ChatAction::SelectTo(_))), "text as always");

        selection.toggle([1; 16]);
        let chosen = click_everywhere(&selection, egui::Modifiers::NONE);
        assert!(!chosen.is_empty() && chosen.iter().all(selects));
        let range = click_everywhere(&selection, egui::Modifiers::SHIFT);
        assert!(!range.is_empty() && range.iter().all(|a| matches!(a, ChatAction::SelectTo(_))));
    }

    #[test]
    fn empty_chat_has_no_anchor() {
        assert_eq!(anchor_at(0.0, &[], &[], &[], 100.0), None);
    }
}
