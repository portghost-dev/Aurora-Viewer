//! The card of an offered item in Aurora's center, and what it becomes once
//! answered: one card, changed in place, with the row of the message cards
//! (`card_reply::row`, never more than three buttons).
//!
//! A resident's offer: Keep and Reject, the Legacy Viewer's answers as
//! `world::inventory_offers` ports them; then the card says "Kept" or
//! "Rejected" and takes the message cards' Reply, Quiet and Open, to answer
//! the giver. An object's offer: Accept, Discard and Mute Owner; then Quiet
//! and Mute Owner, the two ways to stop what that owner's objects give.
//!
//! Deliberate differences from the Legacy Viewer, whose toast leaves once
//! answered: the card stays for its time with what follows an answer; and
//! what a resident gives is a link from the start, where the Legacy Viewer
//! shows it once kept (it is in the inventory before the answer, see
//! `World::on_instant_message`'s offer branch). This file draws; it ports
//! no source of its own.

use super::card_reply::{self, Ask, Slot};
use super::icons::Icons;
use super::notifications::text;
use crate::theme::Palette;
use crate::world::World;
use crate::world::inventory_offers::{item_label, kind_label};
use crate::world::notifications::{Data, NameTarget, Notification, Response};
use egui::{RichText, Vec2};
use std::collections::HashMap;
use uuid::Uuid;

const PIC: f32 = 30.0;
/// Where the item's label goes in a translated phrase.
const WHAT: &str = "\u{1}";

/// What an answered offer's card shows.
#[derive(Clone)]
pub struct After {
    /// Kept or accepted, else rejected or discarded.
    pub kept: bool,
    /// An object's offer, else a resident's.
    pub task: bool,
    /// The item's label, as the offer named it (`item_label`).
    pub item: String,
    pub asset_type: i8,
    /// What a resident gave, in the inventory (nil for an object's offer).
    pub object: Uuid,
    /// The giver, or the owner of the object that gave.
    pub giver: Uuid,
    pub from_group: bool,
    /// Mute Owner is offered: an object of someone else.
    pub mutable: bool,
    /// The card's title: the giver's name, or the object's.
    pub title: String,
    /// The owner's name as the offer showed it (an object's offer).
    pub owner: String,
}

fn after_id() -> egui::Id {
    egui::Id::unique("card_offer_after")
}

/// The card `id` shows the answered offer `after`.
pub fn set_after(ctx: &egui::Context, id: u64, after: After) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<HashMap<u64, After>>(after_id()).insert(id, after));
}

pub fn after(ctx: &egui::Context, id: u64) -> Option<After> {
    ctx.data(|d| d.get_temp::<HashMap<u64, After>>(after_id()))?.get(&id).cloned()
}

/// What an offer's card needs of its answer, taken before the answer
/// removes the entry (`App::respond_card`).
pub fn answered(world: &World, n: &Notification, kept: bool) -> Option<After> {
    let Data::Inventory {
        from,
        asset_type,
        object,
        task,
        task_offer,
        ..
    } = &n.data
    else {
        return None;
    };
    if from.is_nil() {
        return None;
    }
    let linked = n.name_links.first().map(|l| l.name.clone());
    Some(match task_offer {
        Some(offer) if *task => After {
            kept,
            task: true,
            item: item_label(&offer.item_name),
            asset_type: *asset_type,
            object: Uuid::nil(),
            giver: *from,
            from_group: offer.from_group,
            mutable: !offer.own_object,
            title: n.title.clone(),
            owner: linked.unwrap_or_default(),
        },
        _ => {
            let item = world
                .inventory_offers
                .list
                .iter()
                .find(|v| v.notification == n.id)
                .map(|v| item_label(&v.item))?;
            After {
                kept,
                task: false,
                item,
                asset_type: *asset_type,
                object: *object,
                giver: *from,
                from_group: false,
                mutable: false,
                title: linked.unwrap_or_else(|| world.social.name_of(from)),
                owner: String::new(),
            }
        }
    })
}

/// A translated phrase around the item's label: the words before it in
/// `tint`, the label (a link when `linked`), the words after. Returns the
/// label's place.
fn phrase(ui: &mut egui::Ui, p: &Palette, phrase: &str, tint: egui::Color32, item: &str, linked: bool) -> egui::Rect {
    let (before, behind) = phrase.split_once(WHAT).unwrap_or((phrase, ""));
    let mut place = egui::Rect::NOTHING;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if !before.is_empty() {
            ui.label(RichText::new(before).size(12.5).color(tint));
        }
        let label = RichText::new(item).size(12.5);
        let label = if linked {
            label.color(p.violet_pale).underline()
        } else {
            label.color(p.ink)
        };
        place = ui.add(egui::Label::new(label).truncate()).rect;
        if !behind.is_empty() {
            ui.label(RichText::new(behind).size(12.5).color(tint));
        }
    });
    place
}

/// What the card's frame gathered for its cover.
struct Drawn {
    cover: egui::Response,
    on_close: bool,
    /// The row's place, over the cover.
    row: egui::Rect,
    /// The item's label.
    item: egui::Rect,
    /// A linked name under the pointer.
    name: Option<NameTarget>,
}

/// The card: the gift's mark, the title with its time and cross, `lines`
/// under it, then `row_height` kept for the row.
#[allow(clippy::too_many_arguments)]
fn frame(
    ui: &mut egui::Ui,
    p: &Palette,
    icons: &Icons,
    world: &World,
    n: &Notification,
    title: &str,
    row_height: f32,
    lines: impl FnOnce(&mut egui::Ui, &mut Option<NameTarget>) -> egui::Rect,
) -> Drawn {
    let mut close = egui::Rect::NOTHING;
    let mut row = egui::Rect::NOTHING;
    let mut item = egui::Rect::NOTHING;
    let mut name = None;
    let scope = world.notifications.names_of(n);
    let width = ui.available_width() - 16.0;
    let body = |ui: &mut egui::Ui| {
        ui.set_width(width);
        super::widgets::card_owner_line(ui, p);
        ui.horizontal_top(|ui| {
            // the mark of an offer, as `notifications::card` draws it: its
            // kind's icon on a disc of the kind's color
            let (icon, accent) = super::notifications::kind_style(p, crate::world::notifications::Kind::Inventory);
            let (pic, _) = ui.allocate_exact_size(Vec2::splat(PIC), egui::Sense::hover());
            ui.painter().circle_filled(pic.center(), PIC / 2.0, accent);
            if let Some(t) = icons.get(icon) {
                egui::Image::new(t)
                    .tint(p.on_accent)
                    .paint_at(ui, egui::Rect::from_center_size(pic.center(), Vec2::splat(15.0)));
            }
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let time = super::chat::hhmm(n.time);
                    let w = (ui.available_width() - 34.0 - super::notifications::time_width(ui, &time)).max(40.0);
                    ui.allocate_ui(Vec2::new(w, 18.0), |ui| {
                        name = text::show(ui, p, title, &n.name_links, 12.5, p.ink, true, false, scope);
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (r, resp) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                        close = r;
                        if resp.hovered() {
                            ui.painter().rect_filled(r, ui.visuals().window_corner_radius, p.raised);
                        }
                        if let Some(t) = icons.get("x") {
                            ui.painter().image(
                                t.id(),
                                egui::Rect::from_center_size(r.center(), Vec2::splat(11.0)),
                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                if resp.hovered() { p.ink } else { p.muted },
                            );
                        }
                        ui.label(RichText::new(time).size(10.5).color(p.muted_dim));
                    });
                });
                item = lines(ui, &mut name);
                ui.add_space(4.0);
                row = ui
                    .allocate_exact_size(Vec2::new(ui.available_width(), row_height), egui::Sense::hover())
                    .0;
            });
        });
    };
    let shown = egui::Frame::new()
        // the face of the center's cards that wait for an answer
        // (`notifications::card`), kept once answered: the same card
        .fill(p.field)
        .corner_radius(ui.visuals().window_corner_radius)
        .inner_margin(egui::Margin::same(8))
        .show(ui, body)
        .response;
    let cover = ui.interact(shown.rect, egui::Id::unique(("offer_card", n.id)), egui::Sense::click());
    let on_close = cover.hover_pos().is_some_and(|pos| close.contains(pos));
    Drawn {
        cover,
        on_close,
        row,
        item,
        name,
    }
}

/// The small line under the phrase: the kind of the item, then `more`,
/// where the names the entry links are links.
fn kind_line(ui: &mut egui::Ui, p: &Palette, world: &World, n: &Notification, asset_type: i8, more: &str, name: &mut Option<NameTarget>) {
    let line = format!("{} · {more}", kind_label(asset_type));
    let scope = world.notifications.names_of(n);
    let hovered = text::show(ui, p, &line, &n.name_links, 11.0, p.muted_dim, true, false, scope);
    *name = name.take().or(hovered);
}

fn row_ui(ui: &mut egui::Ui, place: egui::Rect) -> egui::Ui {
    ui.new_child(
        egui::UiBuilder::new()
            .max_rect(place)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    )
}

/// The cross, a linked name and the item answer the cover's click before
/// the card does. Returns the cross's answer, and whether the click is
/// spent.
fn cover_click(ui: &egui::Ui, world: &World, n: &Notification, drawn: &Drawn, item: Option<Uuid>) -> (Option<Response>, bool) {
    let over_item = item.is_some() && drawn.cover.hover_pos().is_some_and(|pos| drawn.item.contains(pos));
    if over_item || drawn.name.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if !drawn.cover.clicked() {
        return (None, false);
    }
    if drawn.on_close {
        return (Some(Response::Dismiss), true);
    }
    if let Some(target) = drawn.name {
        text::open(ui.ctx(), world.notifications.names_of(n), target);
        return (None, true);
    }
    if let (true, Some(item)) = (over_item, item) {
        card_reply::ask(ui.ctx(), Ask::ShowItem(item));
        return (None, true);
    }
    let on_row = drawn.cover.interact_pointer_pos().is_some_and(|pos| drawn.row.contains(pos));
    (None, on_row)
}

/// An offer still to answer.
pub fn offer(ui: &mut egui::Ui, p: &Palette, icons: &Icons, world: &World, n: &Notification) -> Option<Response> {
    let Data::Inventory {
        from,
        asset_type,
        object,
        task,
        task_offer,
        ..
    } = &n.data
    else {
        return None;
    };
    let gives = aurora_i18n::tr!("ui-card-offer-gives", what = WHAT).to_string();
    let object_offer = task_offer.as_ref().filter(|_| *task);
    let (title, item, link, more) = match object_offer {
        Some(offer) => {
            let owner = n.name_links.first().map(|l| l.name.clone()).unwrap_or_default();
            (
                n.title.clone(),
                item_label(&offer.item_name),
                None,
                aurora_i18n::tr!("ui-card-offer-owned", owner = owner).to_string(),
            )
        }
        None => {
            let item = world
                .inventory_offers
                .list
                .iter()
                .find(|v| v.notification == n.id)
                .map_or_else(|| item_label(""), |v| item_label(&v.item));
            let title = n.name_links.first().map_or_else(|| world.social.name_of(from), |l| l.name.clone());
            let link = (!object.is_nil()).then_some(*object);
            (title, item, link, aurora_i18n::tr!("ui-card-offer-arrived").to_string())
        }
    };
    let drawn = frame(ui, p, icons, world, n, &title, card_reply::ROW, |ui, name| {
        let place = phrase(ui, p, &gives, p.muted, &item, link.is_some());
        kind_line(ui, p, world, n, *asset_type, &more, name);
        place
    });
    let slots = match object_offer {
        Some(offer) => [
            Some(Slot {
                icon: "check",
                label: aurora_i18n::tr!("ui-notifications-accept"),
                primary: true,
                tip: "",
            }),
            Some(Slot {
                icon: "trash-filled",
                label: aurora_i18n::tr!("ui-notifications-discard"),
                primary: false,
                tip: "",
            }),
            (!from.is_nil() && !offer.own_object).then_some(Slot {
                icon: "ban",
                label: aurora_i18n::tr!("ui-notifications-mute-owner"),
                primary: false,
                tip: "",
            }),
        ],
        None => [
            Some(Slot {
                icon: "check",
                label: aurora_i18n::tr!("ui-notifications-keep"),
                primary: true,
                tip: "",
            }),
            Some(Slot {
                icon: "x",
                label: aurora_i18n::tr!("ui-notifications-reject"),
                primary: false,
                tip: "",
            }),
            None,
        ],
    };
    match card_reply::row(&mut row_ui(ui, drawn.row), p, slots) {
        Some(0) => return Some(Response::Accept),
        Some(1) => return Some(Response::Decline),
        Some(_) => return Some(Response::Block),
        None => {}
    }
    cover_click(ui, world, n, &drawn, link).0
}

/// An answered offer (`After`), on the card that took its place.
pub fn answered_card(ui: &mut egui::Ui, p: &Palette, icons: &Icons, world: &World, n: &Notification, a: &After) -> Option<Response> {
    let said = match (a.task, a.kept) {
        (false, true) => aurora_i18n::tr!("ui-card-offer-kept", what = WHAT),
        (false, false) => aurora_i18n::tr!("ui-card-offer-rejected", what = WHAT),
        (true, true) => aurora_i18n::tr!("ui-card-offer-accepted", what = WHAT),
        (true, false) => aurora_i18n::tr!("ui-card-offer-discarded", what = WHAT),
    }
    .to_string();
    let more = match (a.task, a.kept) {
        (_, true) => aurora_i18n::tr!("ui-card-offer-inventory").to_string(),
        (false, false) => aurora_i18n::tr!("ui-card-offer-trash").to_string(),
        (true, false) => aurora_i18n::tr!("ui-card-offer-owned", owner = a.owner.clone()).to_string(),
    };
    let link = (a.kept && !a.object.is_nil()).then_some(a.object);
    let tint = if a.kept { p.success } else { p.muted };
    let row_height = if a.task {
        card_reply::ROW
    } else {
        card_reply::height(ui.ctx(), world, a.giver)
    };
    let drawn = frame(ui, p, icons, world, n, &a.title, row_height, |ui, name| {
        let place = phrase(ui, p, &said, tint, &a.item, link.is_some());
        kind_line(ui, p, world, n, a.asset_type, &more, name);
        place
    });
    if a.task {
        let ctx = ui.ctx().clone();
        let slots = [
            Some(card_reply::quiet_slot(&ctx, a.giver)),
            a.mutable.then_some(Slot {
                icon: "ban",
                label: aurora_i18n::tr!("ui-notifications-mute-owner"),
                primary: false,
                tip: "",
            }),
            None,
        ];
        match card_reply::row(&mut row_ui(ui, drawn.row), p, slots) {
            Some(0) => card_reply::quiet_clicked(&ctx, a.giver),
            Some(_) => {
                card_reply::ask(
                    &ctx,
                    Ask::Mute {
                        owner: a.giver,
                        group: a.from_group,
                    },
                );
                return Some(Response::Dismiss);
            }
            None => {}
        }
        return cover_click(ui, world, n, &drawn, link).0;
    }
    match card_reply::show(ui, p, world, drawn.row, a.giver, &a.title) {
        Some(card_reply::Out::Open) => return Some(Response::Open),
        Some(card_reply::Out::Dismiss) => return Some(Response::Dismiss),
        None => {}
    }
    let (answer, spent) = cover_click(ui, world, n, &drawn, link);
    if answer.is_some() || spent {
        return answer;
    }
    drawn.cover.clicked().then_some(Response::Open)
}
