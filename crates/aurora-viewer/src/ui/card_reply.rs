//! The actions of a message card (`notifications::person_card`): Reply,
//! Quiet and Open under the message, and the reply written in the card
//! itself. The cards of the offers use the same row (`card_offer`).
//!
//! Reply turns the row into a field under the conversation's last lines;
//! Enter sends the line as the conversation's own field would, Escape goes
//! back to the row. A card being answered does not time out
//! (`notification_center::CenterUi::hold`). Quiet stops the cards of that
//! conversation, and of what its resident gives, until the viewer is
//! restarted: the messages still arrive and still count as unread, and a
//! line that holds one of the keyword alerts or our name still shows its
//! card (`World::notify_message`). The button then reads Undo.
//!
//! The Legacy Viewer has no such row: its IM toast only opens the
//! conversation. Aurora's own.

use crate::theme::Palette;
use crate::world::{ChatKind, World};
use egui::{RichText, Vec2};
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

/// Lines of the conversation shown over the field.
const LINES: usize = 3;
const LINE: f32 = 18.0;
pub const ROW: f32 = 24.0;
const FIELD: f32 = 26.0;
const GAP: f32 = 6.0;
/// Seconds the sent line stays before the card leaves.
const SENT: f64 = 1.4;
/// Seconds before Undo answers a click: the second click of a double click
/// on Quiet lands on the button that replaces it.
const ARMED: f64 = 0.4;

#[derive(Clone)]
enum Mode {
    Reply { text: String, focus: bool },
    Sent { at: f64 },
}

#[derive(Clone)]
struct State {
    session: Uuid,
    mode: Mode,
}

/// What a card asks of the viewer, taken once a frame (`take`).
#[derive(Clone)]
pub enum Ask {
    /// Send the line to the conversation.
    Send(Uuid, String),
    /// No card for this resident's messages and offers until the viewer
    /// is restarted.
    Quiet(Uuid),
    Unquiet(Uuid),
    /// Show an item of the inventory (what a resident gave).
    ShowItem(Uuid),
    /// Block the owner of an object, a resident or a group (Mute Owner).
    Mute {
        owner: Uuid,
        group: bool,
    },
}

/// What the card's cover does after its row was shown.
pub enum Out {
    Open,
    Dismiss,
}

fn state_id() -> egui::Id {
    egui::Id::unique("card_reply_state")
}

fn asks_id() -> egui::Id {
    egui::Id::unique("card_reply_asks")
}

fn quiet_id() -> egui::Id {
    egui::Id::unique("card_reply_quiet")
}

fn state(ctx: &egui::Context) -> Option<State> {
    ctx.data(|d| d.get_temp::<State>(state_id()))
}

fn set(ctx: &egui::Context, state: Option<State>) {
    ctx.data_mut(|d| match state {
        Some(s) => {
            d.insert_temp(state_id(), s);
        }
        None => d.remove::<State>(state_id()),
    });
}

pub fn ask(ctx: &egui::Context, ask: Ask) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<Ask>>(asks_id()).push(ask));
}

/// The asks of this frame's cards.
pub fn take(ctx: &egui::Context) -> Vec<Ask> {
    ctx.data_mut(|d| d.remove_temp::<Vec<Ask>>(asks_id())).unwrap_or_default()
}

/// The quiet residents (`Notifications::quieted`), told before the cards
/// are drawn: the notifications leave the world while they are.
pub fn set_quiet(ctx: &egui::Context, quiet: &HashSet<Uuid>) {
    let known = ctx.data(|d| d.get_temp::<Arc<HashSet<Uuid>>>(quiet_id()));
    if known.as_deref() != Some(quiet) {
        ctx.data_mut(|d| d.insert_temp(quiet_id(), Arc::new(quiet.clone())));
    }
}

fn quiet(ctx: &egui::Context, who: Uuid) -> bool {
    ctx.data(|d| d.get_temp::<Arc<HashSet<Uuid>>>(quiet_id()))
        .is_some_and(|q| q.contains(&who))
}

/// The conversation whose card must stay as it is: being answered, or
/// showing what was just sent.
pub fn held(ctx: &egui::Context) -> Option<Uuid> {
    state(ctx).map(|s| s.session)
}

/// The conversation whose reply is being typed in its card.
pub fn replying(ctx: &egui::Context) -> Option<Uuid> {
    state(ctx).filter(|s| matches!(s.mode, Mode::Reply { .. })).map(|s| s.session)
}

/// The reply being typed in a card is given up (it is typed elsewhere).
pub fn give_up(ctx: &egui::Context) {
    if replying(ctx).is_some() {
        set(ctx, None);
    }
}

/// The card of `session` takes the keyboard for a reply (its Reply button,
/// or the shortcut).
pub fn begin(ctx: &egui::Context, session: Uuid) {
    set(
        ctx,
        Some(State {
            session,
            mode: Mode::Reply {
                text: String::new(),
                focus: true,
            },
        }),
    );
}

/// `AURORA_DEMO_TOASTS=reply`: the card of `session` being answered, `text`
/// already typed.
pub fn demo_reply(ctx: &egui::Context, session: Uuid, text: &str) {
    set(
        ctx,
        Some(State {
            session,
            mode: Mode::Reply {
                text: text.to_owned(),
                focus: true,
            },
        }),
    );
}

/// `AURORA_DEMO_TOASTS=quiet`: the Quiet button of the card of `session`.
pub fn demo_quiet(ctx: &egui::Context, session: Uuid) {
    ask(ctx, Ask::Quiet(session));
}

fn lines(world: &World, session: Uuid) -> Vec<(String, String, bool)> {
    let Some(im) = world.social.ims.iter().find(|s| s.other == session) else {
        return Vec::new();
    };
    let n = im.lines.len();
    im.lines
        .iter()
        .skip(n.saturating_sub(LINES))
        .filter(|l| !l.blocked)
        .map(|l| (l.from.clone(), l.text.clone(), matches!(l.kind, ChatKind::Own(_))))
        .collect()
}

/// The height the card keeps under its message for `session`.
pub fn height(ctx: &egui::Context, world: &World, session: Uuid) -> f32 {
    match state(ctx).filter(|s| s.session == session).map(|s| s.mode) {
        Some(Mode::Reply { .. }) => lines(world, session).len() as f32 * LINE + GAP + FIELD,
        Some(Mode::Sent { .. }) => lines(world, session).len() as f32 * LINE + GAP + ROW,
        None => ROW,
    }
}

fn history(ui: &mut egui::Ui, p: &Palette, world: &World, session: Uuid) {
    for (from, text, own) in lines(world, session) {
        // one line each, cut at the card's width: the card's height is known
        // before it is drawn (`height`)
        let (place, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), LINE), egui::Sense::hover());
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(place)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        row.set_clip_rect(place.intersect(ui.clip_rect()));
        row.spacing_mut().item_spacing.x = 6.0;
        let who = if own { aurora_i18n::tr!("ui-card-you").to_owned() } else { from };
        row.label(RichText::new(who).size(11.5).color(p.muted_dim));
        row.add(egui::Label::new(RichText::new(text).size(11.5).color(if own { p.ink } else { p.muted })).truncate());
    }
}

/// A button of a card's row: its icon, its label, whether it is the one
/// the card is for, and its tip.
pub struct Slot<'a> {
    pub icon: &'a str,
    pub label: &'a str,
    pub primary: bool,
    pub tip: &'a str,
}

/// The row of every card: three places of one width, evenly apart, each
/// with a button or left empty, so that a button has the same size on a
/// card with two as on a card with three. Returns the place clicked.
pub fn row(ui: &mut egui::Ui, p: &Palette, slots: [Option<Slot<'_>>; 3]) -> Option<usize> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let size = Vec2::new(((ui.available_width() - 12.0) / 3.0).floor(), ROW);
        for (i, slot) in slots.into_iter().enumerate() {
            let Some(slot) = slot else {
                ui.allocate_exact_size(size, egui::Sense::hover());
                continue;
            };
            let kind = if slot.primary {
                super::widgets::ActionKind::Primary
            } else {
                super::widgets::ActionKind::Flat
            };
            let button = super::widgets::action_button(ui, p, slot.icon, slot.label, kind, size);
            let button = if slot.tip.is_empty() {
                button
            } else {
                button.on_hover_text(slot.tip)
            };
            if button.clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

/// Quiet, or Undo once `who` is quiet, as a place of a card's row.
pub fn quiet_slot(ctx: &egui::Context, who: Uuid) -> Slot<'static> {
    if quiet(ctx, who) {
        Slot {
            icon: "restore",
            label: aurora_i18n::tr!("ui-card-undo"),
            primary: false,
            tip: aurora_i18n::tr!("ui-card-undo-tip"),
        }
    } else {
        Slot {
            icon: "bell-z-filled",
            label: aurora_i18n::tr!("ui-card-quiet"),
            primary: false,
            tip: aurora_i18n::tr!("ui-card-quiet-tip"),
        }
    }
}

/// The Quiet or Undo button of `who` was clicked.
pub fn quiet_clicked(ctx: &egui::Context, who: Uuid) {
    let now = ctx.input(|i| i.time);
    let at_id = egui::Id::unique(("card_reply_quiet_at", who));
    if quiet(ctx, who) {
        let armed = ctx.data(|d| d.get_temp::<f64>(at_id)).is_none_or(|at| now - at >= ARMED);
        if armed {
            ask(ctx, Ask::Unquiet(who));
        }
    } else {
        ctx.data_mut(|d| d.insert_temp(at_id, now));
        ask(ctx, Ask::Quiet(who));
    }
}

/// The row of a message card, in the place the card kept for it
/// (`height`), over the card's cover. `name`: who a reply goes to, for the
/// empty field.
pub fn show(ui: &mut egui::Ui, p: &Palette, world: &World, place: egui::Rect, session: Uuid, name: &str) -> Option<Out> {
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    let mine = state(&ctx).filter(|s| s.session == session);
    let mut out = None;
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(place)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    let ui = &mut child;
    ui.spacing_mut().item_spacing.y = 0.0;
    match mine.map(|s| s.mode) {
        None => {
            let slots = [
                Some(Slot {
                    icon: "arrow-back-up",
                    label: aurora_i18n::tr!("ui-card-reply"),
                    primary: true,
                    tip: "",
                }),
                Some(quiet_slot(&ctx, session)),
                Some(Slot {
                    icon: "external-link",
                    label: aurora_i18n::tr!("common-open"),
                    primary: false,
                    tip: aurora_i18n::tr!("ui-notifications-open-conversation"),
                }),
            ];
            match row(ui, p, slots) {
                Some(0) => begin(&ctx, session),
                Some(1) => quiet_clicked(&ctx, session),
                Some(_) => out = Some(Out::Open),
                None => {}
            }
        }
        Some(Mode::Reply { mut text, focus }) => {
            history(ui, p, world, session);
            ui.add_space(GAP);
            let id = egui::Id::unique(("card_reply_field", session));
            let field = ui.add_sized(
                Vec2::new(ui.available_width(), FIELD),
                egui::TextEdit::singleline(&mut text)
                    .id(id)
                    .hint_text(aurora_i18n::tr!("ui-chat-write-to", name = name.to_owned())),
            );
            if focus {
                field.request_focus();
            }
            let enter = field.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Enter));
            let escape = field.lost_focus() && ctx.input(|i| i.key_pressed(egui::Key::Escape));
            let line = text.trim().to_owned();
            if enter && !line.is_empty() {
                ask(&ctx, Ask::Send(session, line));
                set(
                    &ctx,
                    Some(State {
                        session,
                        mode: Mode::Sent { at: now },
                    }),
                );
            } else if escape || (enter && line.is_empty()) {
                set(&ctx, None);
            } else {
                set(
                    &ctx,
                    Some(State {
                        session,
                        mode: Mode::Reply { text, focus: false },
                    }),
                );
            }
        }
        Some(Mode::Sent { at }) => {
            history(ui, p, world, session);
            ui.add_space(GAP);
            sent(ui, p);
            if now - at >= SENT {
                set(&ctx, None);
                out = Some(Out::Dismiss);
            } else {
                ctx.request_repaint();
            }
        }
    }
    out
}

/// "Sent", told apart from the lines above it: a strip across the card on
/// the raised face, its check first.
fn sent(ui: &mut egui::Ui, p: &Palette) {
    let (place, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW), egui::Sense::hover());
    ui.painter().rect_filled(place, ui.visuals().window_corner_radius, p.raised);
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(place.shrink2(Vec2::new(10.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.spacing_mut().item_spacing.x = 7.0;
    let (at, _) = row.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
    if let Some(t) = super::icons::global("check") {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        row.painter().image(t.id(), at, uv, p.success);
    }
    row.label(RichText::new(aurora_i18n::tr!("ui-card-sent")).size(12.0).color(p.ink));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_being_typed_is_told_from_one_just_sent() {
        let ctx = egui::Context::default();
        let session = Uuid::from_u128(7);
        assert_eq!(replying(&ctx), None);
        begin(&ctx, session);
        assert_eq!(replying(&ctx), Some(session));
        assert_eq!(held(&ctx), Some(session));
        set(
            &ctx,
            Some(State {
                session,
                mode: Mode::Sent { at: 0.0 },
            }),
        );
        // the card is still held, with nothing more to type in it
        assert_eq!(replying(&ctx), None);
        assert_eq!(held(&ctx), Some(session));
    }

    #[test]
    fn giving_up_a_reply_leaves_a_sent_one_alone() {
        let ctx = egui::Context::default();
        let session = Uuid::from_u128(9);
        begin(&ctx, session);
        give_up(&ctx);
        assert_eq!(held(&ctx), None);
        set(
            &ctx,
            Some(State {
                session,
                mode: Mode::Sent { at: 0.0 },
            }),
        );
        give_up(&ctx);
        assert_eq!(held(&ctx), Some(session));
    }
}
