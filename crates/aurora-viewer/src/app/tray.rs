use super::*;

const TICK: Duration = Duration::from_millis(250);
const EVENT_BUDGET: Duration = Duration::from_millis(60);
const GIVE_BACK: [Duration; 3] = [Duration::ZERO, Duration::from_secs(3), Duration::from_secs(10)];
const GIVE_BACK_READ: Duration = Duration::from_secs(1);
const CHAT_TICK: Duration = Duration::from_millis(33);
const RETRY: Duration = Duration::from_secs(2);
const NAMES: Duration = Duration::from_millis(500);
const CHAT_WINDOW: &str = "conversations";
const CARRY: Duration = Duration::from_secs(2);
/// Time between two readings of the accounts' tints.
const SEVERAL: Duration = Duration::from_secs(5);
static AT_REST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Click {
    /// Do not disturb, on or off.
    Dnd,
    /// The account's tint (`avatar_tint::TINTS`).
    Color(u8),
    Chat,
    Viewer,
    Exit,
}

#[derive(Default)]
pub(super) struct Tray {
    window: Option<(gpu_recovery::WindowPlan, bool)>,
    icon: Option<icon::Icon>,
    pub(super) wanted: bool,
    pub(super) wake: bool,
    pub(super) chat_wanted: bool,
    give_back: Option<GiveBack>,
    chat: Option<Chat>,
    carried: Vec<ui::chat::ConvAction>,
    carried_until: Option<Instant>,
    due: Option<Instant>,
    retry: Option<Instant>,
    /// Whether several accounts of this PC go to the tray, and this
    /// account's tint then (`avatar_tint`), read again every `SEVERAL`.
    several: Option<(Instant, Option<usize>)>,
    /// This viewer among the other accounts' viewers (`icon::Presence`).
    presence: Option<icon::Presence>,
    #[cfg(target_os = "linux")]
    cards: Option<Cards>,
    /// The cards' surface could not be opened: not tried again.
    #[cfg(target_os = "linux")]
    cards_refused: bool,
    /// This desktop has a layer shell for the cards, once asked.
    #[cfg(target_os = "linux")]
    cards_possible: Option<bool>,
    /// The other viewers are being read afresh before the cards open: the
    /// round it was asked at, and when.
    #[cfg(target_os = "linux")]
    cards_asked: Option<(u64, Instant)>,
    /// This account's tint, as last read.
    own: Option<usize>,
}

/// Time between two pictures of the cards while one of them moves.
#[cfg(target_os = "linux")]
const CARDS_MOVING: Duration = Duration::from_millis(7);
/// Between two passes of the cards while a reply is typed in one.
#[cfg(target_os = "linux")]
const CARDS_TYPING: Duration = Duration::from_millis(16);
/// The longest the cards wait for a fresh read of the other viewers.
#[cfg(target_os = "linux")]
const CARDS_READ: Duration = Duration::from_millis(400);

/// The width of the cards' surface, in pixels.
#[cfg(target_os = "linux")]
const CARDS_WIDTH: u32 = 372;

/// The cards shown while the viewer is in the tray: their renderer, then
/// the surface it draws on (dropped in this order: the picture first).
#[cfg(target_os = "linux")]
struct Cards {
    light: aurora_render::Light,
    /// The system's clipboard for the reply typed in a card, on the
    /// surface's own connection (the keyboard is there, not in a window of
    /// the viewer); it lets go of the connection before the surface does.
    clipboard: Option<egui_winit::clipboard::Clipboard>,
    surface: tray_surface::Surface,
    replay: bool,
    last: Instant,
    /// When the surface opened, in milliseconds of the system's clock.
    since: u64,
}

struct Chat {
    light: aurora_render::Light,
    outside: bool,
    replay: bool,
    last: Instant,
}

struct GiveBack {
    since: Instant,
    round: usize,
    asked: Option<(Instant, u64)>,
}

impl Tray {
    pub(super) fn on(&self) -> bool {
        self.window.is_some()
    }

    /// The height of the cards' surface and when it opened, as the other
    /// viewers are told (`icon::Look`).
    #[cfg(target_os = "linux")]
    fn cards_said(&self) -> (u32, u64) {
        self.cards.as_ref().map_or((0, 0), |cards| (cards.surface.size().1, cards.since))
    }

    #[cfg(not(target_os = "linux"))]
    fn cards_said(&self) -> (u32, u64) {
        (0, 0)
    }

    /// The cards have a surface of their own on this desktop while the
    /// viewer is in the tray; where they have none (no layer shell: GNOME,
    /// X11, another system), the system's notifications tell of a message
    /// instead (`App::tell_system`).
    #[cfg(target_os = "linux")]
    pub(super) fn cards_hosted(&mut self) -> bool {
        !self.cards_refused && *self.cards_possible.get_or_insert_with(tray_surface::available)
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn cards_hosted(&mut self) -> bool {
        false
    }

    /// The tray's chat window is up.
    pub(super) fn chat_open(&self) -> bool {
        self.chat.is_some()
    }
    pub(super) fn carry(&mut self, mut said: Vec<ui::chat::ConvAction>) -> Vec<ui::chat::ConvAction> {
        if self.carried_until.take().is_some_and(|until| Instant::now() <= until) {
            said.append(&mut self.carried);
        } else {
            self.carried.clear();
        }
        said
    }
}

fn private_mb() -> u64 {
    crate::sys_probe::process_memory().map_or(0, |m| m.private >> 20)
}
fn resident_mb() -> u64 {
    crate::sys_probe::process_memory().map_or(0, |m| m.working_set >> 20)
}
fn plan_of(window: &Window) -> (gpu_recovery::WindowPlan, bool) {
    let plan = gpu_recovery::WindowPlan {
        size: window.inner_size().into(),
        position: window.outer_position().ok(),
        active: true,
        fullscreen: window.fullscreen(),
    };
    (plan, window.is_maximized())
}

impl App {
    fn let_go_of_renderer(&mut self, mut renderer: Renderer) {
        self.forget_gpu_scene(&mut renderer);
        self.scene.textures.staging = None;
        renderer.keep_instance();
        drop(renderer);
        aurora_render::pipeline_cache::flush(Duration::from_secs(2));
    }

    fn take_up_renderer(
        &mut self,
        window: Arc<Window>,
        shown: bool,
        maximized: bool,
    ) -> Result<(), (Arc<Window>, aurora_render::RenderError)> {
        let mut renderer = match self.open_renderer(&window) {
            Ok(r) => r,
            Err(e) => return Err((window, e)),
        };
        renderer.apply_settings(self.photo_render_settings());
        self.adopt_gpu_scene(&mut renderer);
        self.note_gpus(&renderer);
        self.screen_rate.poll(&window, Instant::now());
        let egui_state = self.egui_state_for(&window, &renderer);
        self.cursor_shown.forget();
        self.gfx = Some(Gfx {
            renderer,
            egui_state,
            window,
            shown,
            maximize_on_show: maximized,
        });
        self.egui_replay = true;
        self.outside
            .renderer_replaced(&self.egui_ctx, &mut self.settings.outside_window_placements);
        Ok(())
    }

    /// What the tray icon says of this viewer. `fresh`: the accounts' tints
    /// are read now, not taken from the last reading.
    pub(super) fn tray_look(&mut self, fresh: bool) -> icon::Look {
        let now = Instant::now();
        let read = fresh || self.tray.several.is_none_or(|(at, _)| now.duration_since(at) >= SEVERAL);
        let agent = self.world.agent_id;
        if read {
            // the account takes its tint at its first time here
            let own = crate::avatar_tint::of(&agent);
            self.tray.own = Some(own);
            let tint = crate::avatar_tint::several().then_some(own);
            self.tray.several = Some((now, tint));
        }
        let own = self.tray.own.unwrap_or_else(|| crate::avatar_tint::of(&agent));
        self.tray.own = Some(own);
        let mut look = icon::Look {
            name: self.world.own_name(),
            tint: None,
            unread: self.world.conversations_badge(),
            dnd: self.world.status.dnd,
            own,
            in_tray: self.tray.on(),
            cards: self.tray.cards_said().0,
            cards_since: self.tray.cards_said().1,
            others: Vec::new(),
        };
        if self.tray.presence.is_none() {
            self.tray.presence = icon::Presence::start(look.clone());
        }
        if let Some(presence) = &self.tray.presence {
            presence.say(look.clone());
            look.others = presence.others();
        }
        // several accounts of this PC: one that went to the tray before, or
        // one whose viewer runs now
        let several = self.tray.several.and_then(|(_, tint)| tint).is_some() || !look.others.is_empty();
        look.tint = several.then_some(own);
        // the windows that stand on the desktop on their own say it too
        let mark = look
            .tint
            .and_then(|tint| crate::avatar_tint::TINTS.get(tint))
            .map(|tint| (look.name.clone(), tint.rgb));
        ui::widgets::set_owner_mark(&self.egui_ctx, mark);
        look
    }

    /// Another account's viewer asked for this one's chats or its window,
    /// while its window is up (`icon::Peer`).
    pub(super) fn presence_asks(&mut self) {
        let Some(asked) = self.tray.presence.as_ref().and_then(icon::Presence::asked) else {
            return;
        };
        if matches!(asked, Click::Chat) {
            ui::notifications::open_conversations(&self.egui_ctx, &mut self.panels.chat);
        }
        if let Some(g) = &self.gfx {
            g.window.set_minimized(false);
            g.window.focus_window();
        }
    }

    fn still(&mut self) {
        self.down.clear();
        self.right_drag = false;
        self.mic_button_held = false;
        self.drop_clicks();
        self.on_left_release();
        self.release_object_hold();
        if self.temp_run.take().is_some() && !self.always_run {
            self.send(NetCommand::SetAlwaysRun(false));
        }
        self.set_mouselook_grab(false);
        self.autopilot = None;
        self.input = Default::default();
        let mut controls = self.world.agent.controls(&self.input, &self.camera, self.settings.draw_distance);
        controls.control_flags &= !aurora_net::control::MOUSELOOK;
        self.net.set_controls(controls);
    }

    pub(super) fn enter_tray(&mut self) {
        if self.tray.on() || !self.in_world() || self.vr_camera.is_some() || self.vr_set_up {
            return;
        }
        if self
            .gfx
            .as_ref()
            .is_none_or(|g| g.renderer.stalled_for().is_some() || g.renderer.device_lost())
        {
            log::warn!("tray: not now, the graphics card does not answer");
            return;
        }
        let Some(icon) = icon::Icon::show(self.tray_look(true)) else {
            log::warn!("tray: no tray takes the icon, the viewer stays open");
            self.world.notifications.push(
                crate::world::notifications::Kind::Alert,
                aurora_i18n::tr!("app-tray-missing-title"),
                aurora_i18n::tr!("app-tray-missing").to_owned(),
                crate::world::notifications::Data::None,
            );
            return;
        };
        self.still();
        let Some(old) = self.gfx.take() else {
            return;
        };
        let started = Instant::now();
        let before = private_mb();
        let (plan, maximized) = plan_of(&old.window);
        let Gfx { renderer, window, .. } = old;
        self.let_go_of_renderer(renderer);
        self.park(window, plan, maximized, Some(icon));
        log::info!(
            "tray: on in {} ms, private {} -> {} MB, icon {}",
            started.elapsed().as_millis(),
            before,
            private_mb(),
            if self.tray.icon.is_some() { "shown" } else { "none" }
        );
    }

    fn park(&mut self, window: Arc<Window>, plan: gpu_recovery::WindowPlan, maximized: bool, icon: Option<icon::Icon>) {
        self.outside
            .renderer_replaced(&self.egui_ctx, &mut self.settings.outside_window_placements);
        drop(window);
        self.scene.meshes.clear();
        self.scene.textures.forget_data();
        self.scene.jobs.on_every_thread(aurora_assets::j2k::release_decoder);
        rayon::spawn_broadcast(|_| aurora_assets::j2k::release_decoder());
        aurora_assets::j2k::release_decoder();
        self.media.clear();
        self.voice.restart();
        if let Some(engine) = &self.audio_engine {
            engine.set_muted(aurora_audio::Channel::Master, true);
            engine.set_enabled(aurora_audio::Channel::Music, false);
        }
        self.rest_joystick();
        self.scene.sounds.rest(self.audio_engine.as_ref());
        crate::scene::thunder::rest();
        if let Some(engine) = &self.audio_engine {
            engine.rest(true);
        }
        self.scene.gpu = Vec::new();
        self.release_memory();
        self.tray.give_back = Some(GiveBack {
            since: Instant::now(),
            round: 0,
            asked: None,
        });
        self.focused = false;
        self.tray.due = None;
        self.tray.retry = None;
        self.tray.window = Some((plan, maximized));
        self.tray.wake = false;
        self.tray.chat_wanted = false;
        self.tray.carried.clear();
        self.tray.carried_until = None;
        let look = self.tray_look(true);
        self.tray.icon = icon.or_else(|| icon::Icon::show(look));
    }

    fn tray_messages(&mut self) {
        // (in the tray the conversations are in sight only in the tray's own
        // chat window: the viewer's panel is not on screen)
        let in_sight = crate::ui::chat::conversations_in_sight(&self.egui_ctx, &self.chat_ui, self.tray.chat.is_some() && self.panels.chat);
        let world = &mut self.world;
        for m in std::mem::take(&mut world.im_messages) {
            world.notify_message(&m, in_sight.contains(&Some(m.session)));
            world.message_attention(&m);
        }
        world.acknowledge_read_messages();
        world.ui_sounds.clear();
        world.typing_started.clear();
        world.balance_changes.clear();
        world.health_changes.clear();
        world.nearby_news = false;
    }

    fn tray_duties(&mut self, now: Instant) {
        while let Ok((sent, ev)) = self.net.events.try_recv() {
            self.receive_event(ev, self.director_render_stamp(sent));
            self.net_profile.event_applied(sent, Instant::now());
            if now.elapsed() > EVENT_BUDGET {
                break;
            }
        }
        self.poll_inventory_offers();
        self.world.inventory.trash_origins.poll();
        self.world.poll_inventory_cache();
        self.world.poll_transcripts();
        self.world.tick_social();
        for cmd in self.world.take_social_commands() {
            self.send(cmd);
        }
        self.tray_messages();
        self.update_attention();
        self.attention_window();
        self.tray_give_back();
        self.session_heartbeat(now);
        if now.duration_since(self.last_social_poll) > NAMES {
            self.last_social_poll = now;
            self.poll_names();
        }
        if self.external.waiting() {
            self.tray.wake = true;
        }
        let look = self.tray_look(false);
        if let Some(icon) = &self.tray.icon {
            icon.say(look);
        }
        if self.tray.icon.as_ref().is_some_and(|icon| !icon.held()) {
            log::warn!("tray: no tray has held the icon for a while, the viewer comes back");
            self.tray.wake = true;
        }
    }

    pub(super) fn tray_tick(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.tray.due.is_none_or(|due| now >= due) {
            self.tray.due = Some(now + TICK);
            self.tray_duties(now);
        }
        let asked = self.tray.presence.as_ref().and_then(icon::Presence::asked);
        match self.tray.icon.as_ref().and_then(icon::Icon::clicked).max(asked) {
            Some(Click::Exit) => {
                self.tray_exit();
                event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(Instant::now() + CHAT_TICK));
                return;
            }
            Some(Click::Viewer) => self.tray.wake = true,
            Some(Click::Chat) => self.tray.chat_wanted = true,
            Some(Click::Dnd) => {
                let dnd = self.world.status.dnd;
                self.world.set_dnd(!dnd);
            }
            Some(Click::Color(tint)) => {
                crate::avatar_tint::set(&self.world.agent_id, usize::from(tint));
                self.tray.several = None;
            }
            None => {}
        }
        if (self.tray.wake || !self.in_world()) && self.tray.retry.is_none_or(|at| now >= at) {
            self.tray.wake = false;
            if self.leave_tray(event_loop) {
                return;
            }
            self.tray.wake = true;
            self.tray.retry = Some(now + RETRY);
        }
        if std::mem::take(&mut self.tray.chat_wanted) {
            self.tray_chat_open();
        }
        let wait = self.tray_chat_pass(event_loop).min(self.tray_cards_pass(event_loop));
        let next = self.tray.due.map_or(now + wait, |due| due.min(now + wait));
        event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(next));
    }

    pub(super) fn tray_exit(&mut self) {
        self.tray_chat_close();
        // (the cards go with it: nothing draws them once the viewer ends)
        self.tray_cards_close();
        self.confirm_exit(ui::exit::Action::Quit);
        if self.exit_prompt.quitting() {
            self.want_scene_capture = false;
            self.scene_capture_pending = false;
            log::info!("tray: exit");
        } else {
            self.tray.wake = true;
        }
    }

    fn tray_chat_open(&mut self) {
        let window = egui::Id::unique(CHAT_WINDOW);
        if self.tray.chat.is_none() {
            let light = match aurora_render::Light::new() {
                Ok(light) => light,
                Err(e) => {
                    log::error!("tray: no chat window ({e})");
                    return;
                }
            };
            let outside = crate::outside::wanted(&self.egui_ctx, window);
            crate::outside::want(&self.egui_ctx, window, true);
            self.tray.chat = Some(Chat {
                light,
                outside,
                replay: true,
                last: Instant::now(),
            });
            log::info!("tray: chat window opened");
        } else {
            crate::outside::raise(&self.egui_ctx, window);
        }
        crate::ui::notifications::open_conversations(&self.egui_ctx, &mut self.panels.chat);
    }

    fn tray_chat_close(&mut self) {
        let Some(chat) = self.tray.chat.take() else {
            return;
        };
        self.outside
            .renderer_replaced(&self.egui_ctx, &mut self.settings.outside_window_placements);
        crate::outside::want(&self.egui_ctx, egui::Id::unique(CHAT_WINDOW), chat.outside);
        drop(chat);
        log::info!("tray: chat window closed");
    }

    #[cfg(not(target_os = "linux"))]
    fn tray_cards_pass(&mut self, _: &ActiveEventLoop) -> Duration {
        TICK
    }

    #[cfg(not(target_os = "linux"))]
    fn tray_cards_close(&mut self) {}

    #[cfg(target_os = "linux")]
    fn tray_cards_close(&mut self) {
        self.tray.cards_asked = None;
        ui::widgets::set_card_owner(&self.egui_ctx, None);
        // (a reply left half typed does not wait for the next cards, to
        // take the keyboard with no field on screen)
        ui::card_reply::give_up(&self.egui_ctx);
        if let Some(mut cards) = self.tray.cards.take() {
            self.outside.close_foreign(&mut cards.light);
            // (the renderer lets go of its picture of the surface before
            // the surface goes)
            cards.light.present();
        }
    }

    /// The message and offer cards while the viewer is in the tray, on a
    /// surface at the corner of the screen (`tray_surface`): the cards of
    /// the notification center, drawn by its own code
    /// (`ui::notification_center::cards_alone`), in their own time. Not
    /// while the tray's chat window is up: one renderer draws everything
    /// outside, and its conversations are in sight there.
    #[cfg(target_os = "linux")]
    fn tray_cards_pass(&mut self, event_loop: &ActiveEventLoop) -> Duration {
        use aurora_render::OutsideHost;
        use ui::notification_center as center;
        if self.tray.chat.is_some() {
            self.tray_cards_close();
            return TICK;
        }
        let ctx = self.egui_ctx.clone();
        let now = Instant::now();
        let last = self.tray.cards.as_ref().map_or(now, |cards| cards.last);
        let time = ctx.input(|i| i.time) + now.duration_since(last).as_secs_f64();
        let seconds = f64::from(self.settings.im_toast_seconds);
        let moment = center::Moment {
            now: time,
            // (the pointer over the cards holds their time, as over the
            // center's in the viewer's window)
            hovered: self.tray.cards.as_ref().is_some_and(|cards| cards.surface.hovered()),
            dnd: self.world.status.dnd,
            hidden: false,
            open: false,
            under_bell: false,
        };
        self.notif_ui.center.hold = ui::card_reply::held(&ctx);
        center::update(&self.world.notifications, &mut self.notif_ui.center, moment, seconds);
        if center::visible(&self.notif_ui.center).0.is_empty() {
            self.tray_cards_close();
            return TICK;
        }
        if self.tray.cards.is_none() && !self.tray.cards_refused && self.tray.presence.is_some() {
            // where the cards go depends on the other viewers' (`cards_under`):
            // they are read afresh first, for a short while at most
            let round = self.tray.presence.as_ref().map_or(0, icon::Presence::round);
            match self.tray.cards_asked {
                None => {
                    if let Some(presence) = &self.tray.presence {
                        presence.refresh();
                    }
                    self.tray.cards_asked = Some((round, now));
                    return CARDS_MOVING;
                }
                Some((asked, at)) if asked == round && now.duration_since(at) < CARDS_READ => return CARDS_MOVING,
                Some(_) => {}
            }
        }
        if self.tray.cards.is_none() && !self.tray.cards_refused {
            let opened = aurora_render::Light::new().map_err(|e| e.to_string()).and_then(|mut light| {
                let surface = tray_surface::Surface::open(CARDS_WIDTH, 120).ok_or("no layer-shell surface")?;
                let handle = surface.handle().ok_or("no handle of the surface")?;
                self.outside.open_foreign(&mut light, handle, surface.size(), 1.0)?;
                Ok(Cards {
                    light,
                    surface,
                    replay: true,
                    last: now,
                    clipboard: None,
                    since: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(1, |since| since.as_millis() as u64),
                })
            });
            match opened {
                Ok(cards) => {
                    log::info!("tray: cards shown on a surface of their own");
                    self.tray.cards = Some(cards);
                }
                Err(e) => {
                    log::warn!("tray: no surface for the cards ({e})");
                    self.tray.cards_refused = true;
                }
            }
        }
        // under the cards of the viewers that were at the corner first,
        // and whose they are, once several accounts have a viewer (read
        // while the cards are in their place: the others are told their
        // height from there)
        let look = self.tray_look(false);
        let Some(mut cards) = self.tray.cards.take() else {
            return TICK;
        };
        cards.last = now;
        cards
            .surface
            .under(icon::cards_under((cards.since, icon::own_bus().as_str()), &look.others));
        let owner = look
            .tint
            .and_then(|tint| crate::avatar_tint::TINTS.get(tint))
            .map(|tint| (look.name.clone(), tint.rgb));
        ui::widgets::set_card_owner(&ctx, owner);
        cards.surface.pump();
        if cards.surface.closed() || cards.light.lost() {
            log::warn!("tray: the cards' surface is gone");
            self.outside.close_foreign(&mut cards.light);
            cards.light.present();
            return TICK;
        }
        let size = cards.surface.size();
        self.outside.foreign_sized(size);
        // A reply typed in a card takes the keyboard for as long as it is
        // typed. An input method does not compose on this surface: with
        // one set up, the reply is typed in the chat window.
        let mut replying = ui::card_reply::replying(&ctx);
        // The card being answered went (closed, made quiet): its reply goes
        // with it, and the keyboard is not kept for a field that is gone.
        if let Some(session) = replying {
            let list = &self.world.notifications.list;
            let shown = self.notif_ui.center.peek.iter().any(|peek| {
                peek.folding.is_none()
                    && list.iter().any(|n| {
                        n.id == peek.id && matches!(n.data, crate::world::notifications::Data::Message { session: of, .. } if of == session)
                    })
            });
            if !shown {
                ui::card_reply::give_up(&ctx);
                replying = None;
            }
        }
        // (the same where the keyboard's layout could not be read: nothing
        // could be typed, nor Escape heard)
        if let Some(session) = replying
            && (tray_surface::input_method() || !cards.surface.can_type())
        {
            ui::card_reply::give_up(&ctx);
            self.show_conversation_to_type(session);
            self.tray.chat_wanted = true;
            replying = None;
        }
        cards.surface.keyboard(replying.is_some());
        self.outside.foreign_focused(replying.is_some());
        if replying.is_some() && cards.clipboard.is_none() {
            cards.clipboard = Some(cards.surface.clipboard());
        }
        let mut events = cards.surface.take_events(ctx.zoom_factor());
        if cards.surface.take_paste()
            && let Some(text) = cards.clipboard.as_mut().and_then(egui_winit::clipboard::Clipboard::get)
        {
            events.push(egui::Event::Paste(text));
        }
        self.outside.foreign_events(events);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            time: Some(time),
            max_texture_side: Some(cards.light.max_texture_side()),
            focused: false,
            ..Default::default()
        };
        let palette = self.palette;
        ui::card_reply::set_quiet(&ctx, &self.world.notifications.quieted);
        // (the cards read the world for their links' names: the list
        // leaves it while they are drawn, as in the viewer's own pass)
        let mut list = std::mem::take(&mut self.world.notifications);
        let mut answers = Vec::new();
        let mut env = ui::notifications::ToastEnv {
            pics: &self.avatar_pics,
            images: &self.ui_images,
            emoji: &mut self.emoji,
            hidden: false,
            message_seconds: seconds,
            tip_seconds: f64::from(self.settings.tip_toast_seconds),
            restart: None,
            presence_at: self.settings.presence_position,
            classic_bars: false,
            toast_gap: crate::settings::toast_gap(self.settings.toast_gap),
        };
        let mut full = ctx.run_ui(raw, |ui| {
            crate::outside::show_foreign(ui.ctx(), |ui| {
                answers = center::cards_alone(ui, &palette, &self.skin.icons, &self.world, &mut list, &mut self.notif_ui, &mut env);
            });
        });
        self.world.notifications = list;
        let mut commands = self.outside.take_commands();
        commands.append(&mut full.platform_output.commands);
        // (a text copied from a card: no window is there to copy it through)
        commands.retain(|command| {
            let egui::OutputCommand::CopyText(text) = command else {
                return true;
            };
            cards
                .clipboard
                .get_or_insert_with(|| cards.surface.clipboard())
                .set_text(text.clone());
            false
        });
        self.outside.run_commands(event_loop, commands);
        let mut textures = self.outside.take_textures();
        textures.append(std::mem::take(&mut full.textures_delta));
        if gpu_recovery::shadow_kept() {
            self.egui_shadow.note(&textures);
        }
        if std::mem::take(&mut cards.replay) {
            textures = self.egui_shadow.replay(textures);
        }
        let changed = !textures.set.is_empty();
        cards.light.textures(textures);
        self.outside
            .hand(&ctx, &mut self.egui_hand_over, &mut cards.light, palette.panel, changed);
        cards.light.present();
        // As tall as its cards, at the next pass; while a card folds away
        // the surface keeps its height, and takes the new one once the
        // fold is over: a surface resized at each step of the fold stutters.
        let folding = self.notif_ui.center.peek.iter().any(|peek| peek.folding.is_some());
        let used = (self.outside.foreign_used() * ctx.zoom_factor()).ceil() as u32;
        if used > 0 && (!folding || used > size.1) {
            cards.surface.resize(CARDS_WIDTH, used);
        }
        self.tray.cards = Some(cards);
        for (id, answer) in answers {
            log::debug!("tray cards: card {id} answered {answer:?}");
            if matches!(answer, crate::world::notifications::Response::Open) {
                if open_notification_to_type(&ctx, &mut self.world, &mut self.panels.chat, id).is_some() {
                    self.tray.chat_wanted = true;
                }
                continue;
            }
            // as in the viewer's window (`App::render`); a teleport
            // accepted from a card brings the viewer back for it
            let (commands, url) = self.respond_card(id, answer);
            for command in commands {
                if matches!(command, NetCommand::AcceptLure { .. }) {
                    self.tray.wake = true;
                    self.request_user_teleport(command, String::new(), false);
                } else {
                    self.send(command);
                }
            }
            if let Some(url) = url.filter(|url| url.starts_with("https://") || url.starts_with("http://")) {
                self.open_web_link(url, None);
            }
        }
        let mut a = UiActions::default();
        for ask in ui::card_reply::take(&ctx) {
            match ask {
                ui::card_reply::Ask::Send(session, text) => {
                    log::debug!("tray cards: a reply of {} characters sent", text.chars().count());
                    a.ims.push((session, text));
                }
                ui::card_reply::Ask::Quiet(session) => {
                    log::debug!("tray cards: quiet for {session}");
                    self.world.notifications.quieted.insert(session);
                }
                ui::card_reply::Ask::Unquiet(session) => {
                    log::debug!("tray cards: quiet undone for {session}");
                    self.world.notifications.quieted.remove(&session);
                }
                // (no inventory window in the tray: the viewer comes back for it)
                ui::card_reply::Ask::ShowItem(_) => self.tray.wake = true,
                ui::card_reply::Ask::Mute { owner, group } => {
                    let (name, kind) = if group {
                        (self.world.session_title(&owner), crate::world::mutes::MuteType::Group)
                    } else {
                        (self.world.social.name_of(&owner), crate::world::mutes::MuteType::Agent)
                    };
                    if let Err(error) = self.world.block(owner, &name, kind) {
                        self.world.system_notice(error, crate::world::notice_topics::Topic::Items);
                    }
                }
            }
        }
        self.handle_actions(a, event_loop);
        // (a card that unrolls or folds is drawn at the screen's pace, as
        // in the viewer's window; one that stands still, at the chat's)
        if folding || ctx.has_requested_repaint() {
            CARDS_MOVING
        } else if replying.is_some() {
            // (a held key repeats at the keyboard's pace)
            CARDS_TYPING
        } else {
            CHAT_TICK
        }
    }

    fn tray_chat_pass(&mut self, event_loop: &ActiveEventLoop) -> Duration {
        use aurora_render::OutsideHost;
        let Some(mut chat) = self.tray.chat.take() else {
            return TICK;
        };
        let ctx = self.egui_ctx.clone();
        let _ = self.outside.answers(&mut chat.light, &ctx);
        let zoom = ctx.zoom_factor();
        let icon = self.window_icon.clone();
        let _ = self.outside.reconcile(
            event_loop,
            None,
            &mut chat.light,
            &ctx,
            false,
            &mut self.settings.outside_window_placements,
            |ask, was, _| {
                let least = if ask.content_sized { ask.rect.size() } else { ask.min_size };
                let attributes = crate::cli::with_desktop_id(Window::default_attributes())
                    .with_title(ask.title.clone())
                    .with_inner_size(winit::dpi::LogicalSize::new(ask.rect.width() * zoom, ask.rect.height() * zoom))
                    .with_min_inner_size(winit::dpi::LogicalSize::new(least.x * zoom, least.y * zoom))
                    .with_window_icon(icon.clone());
                match was.and_then(|was| was.at) {
                    Some(at) => attributes.with_position(at),
                    None => attributes,
                }
            },
        );
        let now = Instant::now();
        let time = ctx.input(|i| i.time) + now.duration_since(chat.last).as_secs_f64();
        chat.last = now;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            time: Some(time),
            max_texture_side: Some(chat.light.max_texture_side()),
            focused: false,
            ..Default::default()
        };
        let palette = self.palette;
        let mut open = self.panels.chat;
        let mut said = Vec::new();
        let mut full = ctx.run_ui(raw, |ui| {
            ui::close_key::begin(ui.ctx());
            ui::chat::shortcuts::publish(ui.ctx(), &self.settings.keybinds);
            said = ui::chat::show(
                ui.ctx(),
                &palette,
                &self.skin.icons,
                &mut self.emoji,
                &self.avatar_pics,
                &self.ui_images,
                &mut self.world,
                &self.gesture_state.manager,
                &mut self.chat_ui,
                &mut self.contacts_ui,
                &mut self.settings.contacts,
                self.settings.show_contacts_tab,
                None,
                &mut open,
            );
        });
        self.panels.chat = open;
        self.outside.platform(event_loop);
        let mut commands = self.outside.take_commands();
        commands.append(&mut full.platform_output.commands);
        self.outside.run_commands(event_loop, commands);
        let mut textures = self.outside.take_textures();
        textures.append(std::mem::take(&mut full.textures_delta));
        if gpu_recovery::shadow_kept() {
            self.egui_shadow.note(&textures);
        }
        if std::mem::take(&mut chat.replay) {
            textures = self.egui_shadow.replay(textures);
        }
        let changed = !textures.set.is_empty();
        chat.light.textures(textures);
        self.outside
            .hand(&ctx, &mut self.egui_hand_over, &mut chat.light, palette.panel, changed);
        chat.light.present();
        let mut a = UiActions::default();
        for c in said {
            match c {
                ui::chat::ConvAction::ColumnCollapsed(collapsed) => {
                    if self
                        .chat_ui
                        .column_collapsed_by_button(&mut self.settings.chat_column_collapsed, collapsed, self.demo)
                    {
                        self.settings.save();
                    }
                }
                ui::chat::ConvAction::Local(out) => a.chat = Some(out),
                ui::chat::ConvAction::Im { to, text } => a.ims.push((to, text)),
                ui::chat::ConvAction::SendSysinfo(to) => a.sysinfo.push(to),
                ui::chat::ConvAction::OfferTeleport(id) => a.offer_tp.push(id),
                ui::chat::ConvAction::ToggleBlock(id) => a.ctx_action = Some(ui::context::CtxAction::ToggleBlock(id)),
                ui::chat::ConvAction::Close(id) => self.chat_ui.close_im(&mut self.world, id),
                ui::chat::ConvAction::CloseAll => self.chat_ui.request_close_all(&mut self.world, self.settings.confirm_close_all_ims),
                ui::chat::ConvAction::BlockGroupChat(id) => {
                    self.world.conversation_closed(&id);
                    self.world.set_group_chat_blocked(id, true);
                    self.chat_ui.forget(id);
                    self.chat_ui.selected = None;
                }
                ui::chat::ConvAction::OpenIm(id) => self.world.start_text_conference(vec![id]),
                ui::chat::ConvAction::StartGroupChat(group) => self.world.start_group_chat(group, true),
                ui::chat::ConvAction::Typing { to, typing } => a.typing.push(NetCommand::SendImDialog {
                    to,
                    dialog: if typing {
                        crate::world::IM_TYPING_START
                    } else {
                        crate::world::IM_TYPING_STOP
                    },
                    id: uuid::Uuid::from_u128(self.world.agent_id.as_u128() ^ to.as_u128()),
                    message: "typing".to_owned(),
                    bucket: Vec::new(),
                }),
                ui::chat::ConvAction::HangUp => self.world.end_call(),
                ui::chat::ConvAction::Contacts(
                    c @ (ui::contacts::ContactsAction::Im(_)
                    | ui::contacts::ContactsAction::OfferTeleport(_)
                    | ui::contacts::ContactsAction::SendTeleportOffer { .. }
                    | ui::contacts::ContactsAction::GroupChat(_)
                    | ui::contacts::ContactsAction::Net(_)
                    | ui::contacts::ContactsAction::OfferFriendship { .. }
                    | ui::contacts::ContactsAction::Conference(_)),
                ) => self.on_contacts_action(c, &mut a),
                ui::chat::ConvAction::PopOut(_) | ui::chat::ConvAction::DockBack(_) | ui::chat::ConvAction::PopOutAt(..) => {}
                other => {
                    self.tray.carried.push(other);
                    self.tray.wake = true;
                }
            }
        }
        self.handle_actions(a, event_loop);
        let wait = if self.outside.focused() { CHAT_TICK } else { TICK };
        let lost = chat.light.lost();
        if lost {
            log::error!("tray: the chat window's graphics card was lost, the window closes");
        }
        let closed = lost || !self.panels.chat || !crate::outside::wanted(&ctx, egui::Id::unique(CHAT_WINDOW));
        self.tray.chat = Some(chat);
        if closed {
            self.tray_chat_close();
            return TICK;
        }
        wait
    }

    fn tray_give_back(&mut self) {
        let Some(g) = self.tray.give_back.as_mut() else {
            return;
        };
        let now = Instant::now();
        match g.asked {
            None if now >= g.since + GIVE_BACK[g.round] => {
                g.asked = Some((now, private_mb()));
                self.scene.jobs.on_every_thread(crate::allocator::collect);
                rayon::spawn_broadcast(|_| crate::allocator::collect());
                crate::allocator::collect();
            }
            Some((at, before)) if now >= at + GIVE_BACK_READ => {
                let collected = private_mb();
                crate::allocator::trim();
                log::info!(
                    "tray: memory given back, round {}: all threads {} -> {} MB, C heap -> {} MB",
                    g.round + 1,
                    before,
                    collected,
                    private_mb()
                );
                g.round += 1;
                g.asked = None;
                if g.round == GIVE_BACK.len() {
                    self.tray.give_back = None;
                    AT_REST.store(true, std::sync::atomic::Ordering::Relaxed);
                    let _ = std::thread::Builder::new().name("aurora-tray-rest".into()).spawn(|| {
                        let before = resident_mb();
                        crate::allocator::page_out(&AT_REST);
                        log::info!("tray: memory at rest, resident {} -> {} MB", before, resident_mb());
                    });
                }
            }
            _ => {}
        }
    }

    pub(super) fn leave_tray(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let Some((plan, maximized)) = self.tray.window.take() else {
            return true;
        };
        AT_REST.store(false, std::sync::atomic::Ordering::Relaxed);
        self.tray_chat_close();
        self.tray_cards_close();
        self.scene.sounds.rest(self.audio_engine.as_ref());
        let started = Instant::now();
        let window = match self.open_window(event_loop, &plan) {
            Ok(w) => w,
            Err(e) => {
                log::error!("tray: no window ({e})");
                self.tray.window = Some((plan, maximized));
                return false;
            }
        };
        if let Err((window, e)) = self.take_up_renderer(window, false, maximized) {
            log::error!("tray: no renderer ({e})");
            drop(window);
            self.tray.window = Some((plan, maximized));
            return false;
        }
        self.tray.icon = None;
        if !self.tray.carried.is_empty() && self.in_world() {
            self.panels.chat = true;
            self.tray.carried_until = Some(Instant::now() + CARRY);
        }
        if let Some(engine) = &self.audio_engine {
            engine.set_muted(
                aurora_audio::Channel::Master,
                self.minimized_mute.active || self.settings.audio.muted[0],
            );
            engine.set_enabled(aurora_audio::Channel::Music, self.settings.audio.enabled[4]);
            engine.rest(false);
        }
        log::info!("tray: off in {} ms", started.elapsed().as_millis());
        true
    }
}

#[cfg(target_os = "linux")]
mod icon {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crossbeam_channel::{Receiver, Sender};
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, StructureBuilder, Value};

    use super::Click;

    const PATH: &str = "/StatusNotifierItem";
    const MENU: &str = "/MenuBar";
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    const VIEWER: i32 = 1;
    const CHAT: i32 = 2;
    const EXIT: i32 = 3;
    const DND: i32 = 4;
    const COLOR: i32 = 5;
    const HEADER: i32 = 10;
    const OTHERS: i32 = 11;
    const RULE: i32 = 20;
    const RULE_OTHERS: i32 = 21;
    /// The first of the other accounts' rows: ten ids each, the row, then
    /// its Open chats (+1) and its Open viewer (+2).
    const OTHER: i32 = 200;
    /// The first of the colors' rows (`avatar_tint::TINTS`, in order).
    const COLORS: i32 = 100;

    /// What the icon and its menu say of this viewer.
    #[derive(Clone, Default, PartialEq)]
    pub(in crate::app) struct Look {
        /// The account's name.
        pub name: String,
        /// Its tint (`avatar_tint`), while several accounts of this PC go
        /// to the tray; else Aurora's own icon and its short menu.
        pub tint: Option<usize>,
        pub unread: usize,
        pub dnd: bool,
        /// The account's own tint, shown or not.
        pub own: usize,
        /// The viewer is in the tray, else its window is up.
        pub in_tray: bool,
        /// The height of its cards' surface at the corner of the screen,
        /// in pixels, and when it opened (milliseconds of the system's
        /// clock); zero with none. The viewers stack theirs by it
        /// (`cards_under`).
        pub cards: u32,
        pub cards_since: u64,
        /// The other accounts' viewers running on this PC (`Presence`).
        pub others: Vec<Other>,
    }

    /// Another account's viewer, as it tells of itself (`Peer`).
    #[derive(Clone, Default, PartialEq)]
    pub(in crate::app) struct Other {
        /// Its name on the session bus.
        pub bus: String,
        pub name: String,
        pub tint: usize,
        pub unread: usize,
        pub in_tray: bool,
        pub cards: u32,
        pub cards_since: u64,
    }

    type Shared = Arc<Mutex<Look>>;
    type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

    fn look(shared: &Shared) -> Look {
        shared.lock().map(|look| look.clone()).unwrap_or_default()
    }

    fn put(properties: &mut HashMap<String, OwnedValue>, key: &str, value: Value<'_>) {
        if let Ok(value) = value.try_to_owned() {
            properties.insert(key.to_owned(), value);
        }
    }

    /// A square of the tint, for a row of the menu (PNG).
    fn swatch(tint: usize) -> Vec<u8> {
        let Some(t) = crate::avatar_tint::TINTS.get(tint) else {
            return Vec::new();
        };
        let square = image::RgbaImage::from_pixel(16, 16, image::Rgba([t.rgb[0], t.rgb[1], t.rgb[2], 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        if image::DynamicImage::ImageRgba8(square)
            .write_to(&mut png, image::ImageFormat::Png)
            .is_err()
        {
            return Vec::new();
        }
        png.into_inner()
    }

    fn unread(count: usize) -> String {
        aurora_i18n::tr!("tray-unread", count = count).to_string()
    }

    fn properties(id: i32, look: &Look) -> HashMap<String, OwnedValue> {
        let mut p = HashMap::new();
        let label = match id {
            0 => {
                put(&mut p, "children-display", Value::from("submenu"));
                return p;
            }
            RULE | RULE_OTHERS => {
                put(&mut p, "type", Value::from("separator"));
                return p;
            }
            OTHERS => {
                put(&mut p, "enabled", Value::from(false));
                put(&mut p, "label", Value::from(aurora_i18n::tr!("tray-menu-others").to_string()));
                put(&mut p, "visible", Value::from(true));
                return p;
            }
            id if id >= OTHER => {
                let Some(other) = look.others.get(usize::try_from((id - OTHER) / 10).unwrap_or(usize::MAX)) else {
                    return p;
                };
                let label = match (id - OTHER) % 10 {
                    1 => aurora_i18n::tr!("tray-menu-chats").to_string(),
                    2 if other.in_tray => aurora_i18n::tr!("tray-menu-viewer").to_string(),
                    2 => aurora_i18n::tr!("tray-menu-front").to_string(),
                    _ => {
                        put(&mut p, "children-display", Value::from("submenu"));
                        put(&mut p, "icon-data", Value::from(swatch(other.tint)));
                        if other.unread > 0 {
                            format!("{}  ·  {}", other.name, unread(other.unread))
                        } else if other.in_tray {
                            other.name.clone()
                        } else {
                            format!("{}  ·  {}", other.name, aurora_i18n::tr!("tray-in-world"))
                        }
                    }
                };
                put(&mut p, "label", Value::from(label));
                put(&mut p, "enabled", Value::from(true));
                put(&mut p, "visible", Value::from(true));
                return p;
            }
            HEADER => {
                if let Some(tint) = look.tint {
                    put(&mut p, "icon-data", Value::from(swatch(tint)));
                }
                put(&mut p, "enabled", Value::from(false));
                if look.unread > 0 {
                    format!("{}  ·  {}", look.name, unread(look.unread))
                } else {
                    look.name.clone()
                }
            }
            VIEWER if look.tint.is_some() => aurora_i18n::tr!("tray-menu-viewer").to_string(),
            CHAT if look.tint.is_some() => aurora_i18n::tr!("tray-menu-chats").to_string(),
            EXIT if look.tint.is_some() => aurora_i18n::tr!("tray-menu-exit-named", name = look.name.clone()).to_string(),
            VIEWER => aurora_i18n::tr!("tray-menu-open-viewer").to_string(),
            CHAT => aurora_i18n::tr!("tray-menu-open-chats").to_string(),
            EXIT => aurora_i18n::tr!("tray-menu-exit").to_string(),
            DND => {
                put(&mut p, "toggle-type", Value::from("checkmark"));
                put(&mut p, "toggle-state", Value::from(i32::from(look.dnd)));
                aurora_i18n::tr!("common-do-not-disturb").to_string()
            }
            COLOR => {
                put(&mut p, "children-display", Value::from("submenu"));
                aurora_i18n::tr!("tray-menu-color").to_string()
            }
            _ => {
                let tint = usize::try_from(id - COLORS).unwrap_or(0);
                put(&mut p, "icon-data", Value::from(swatch(tint)));
                put(&mut p, "toggle-type", Value::from("radio"));
                put(&mut p, "toggle-state", Value::from(i32::from(look.tint == Some(tint))));
                crate::avatar_tint::label(tint).to_string()
            }
        };
        put(&mut p, "label", Value::from(label));
        if id != HEADER {
            put(&mut p, "enabled", Value::from(true));
        }
        put(&mut p, "visible", Value::from(true));
        p
    }

    fn entry(id: i32, look: &Look, children: Vec<OwnedValue>) -> Option<OwnedValue> {
        StructureBuilder::new()
            .add_field(id)
            .add_field(properties(id, look))
            .add_field(children)
            .build()
            .ok()
            .and_then(|entry| Value::Structure(entry).try_to_owned().ok())
    }

    /// One account alone: Open Aurora, Open Chats, Exit Aurora. Several:
    /// whose icon it is first, its chats before its viewer, do not
    /// disturb, its color, and its own exit.
    fn layout(look: &Look) -> Layout {
        let mut rows: Vec<i32> = if look.tint.is_some() {
            vec![HEADER, CHAT, VIEWER, DND, COLOR]
        } else {
            vec![VIEWER, CHAT, EXIT]
        };
        if look.tint.is_some() {
            if !look.others.is_empty() {
                rows.extend([RULE_OTHERS, OTHERS]);
                rows.extend((0..look.others.len()).map(|other| OTHER + 10 * i32::try_from(other).unwrap_or(0)));
            }
            rows.extend([RULE, EXIT]);
        }
        let children = rows
            .into_iter()
            .filter_map(|id| {
                let inner = if id == COLOR {
                    (0..crate::avatar_tint::TINTS.len())
                        .filter_map(|tint| entry(COLORS + i32::try_from(tint).unwrap_or(0), look, Vec::new()))
                        .collect()
                } else if id >= OTHER {
                    [1, 2].into_iter().filter_map(|part| entry(id + part, look, Vec::new())).collect()
                } else {
                    Vec::new()
                };
                entry(id, look, inner)
            })
            .collect();
        (0, properties(0, look), children)
    }

    struct Menu {
        clicks: Sender<Click>,
        look: Shared,
        revision: Arc<AtomicU32>,
    }

    impl Menu {
        fn clicked(&self, id: i32, event: &str) {
            if event != "clicked" {
                return;
            }
            let click = match id {
                VIEWER => Click::Viewer,
                CHAT => Click::Chat,
                EXIT => Click::Exit,
                DND => Click::Dnd,
                id if id >= OTHER => {
                    let look = look(&self.look);
                    let other = look.others.get(usize::try_from((id - OTHER) / 10).unwrap_or(usize::MAX));
                    match (other, (id - OTHER) % 10) {
                        (Some(other), 1) => ask(other.bus.clone(), "OpenChats"),
                        (Some(other), 2) => ask(other.bus.clone(), "OpenViewer"),
                        _ => {}
                    }
                    return;
                }
                id if id >= COLORS => Click::Color(u8::try_from(id - COLORS).unwrap_or(0)),
                _ => return,
            };
            let _ = self.clicks.send(click);
        }
    }

    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl Menu {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }
        #[zbus(property)]
        fn status(&self) -> String {
            "normal".into()
        }
        #[zbus(property)]
        fn text_direction(&self) -> String {
            "ltr".into()
        }
        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_layout(&self, _parent: i32, _depth: i32, _names: Vec<String>) -> (u32, Layout) {
            (self.revision.load(Ordering::Relaxed), layout(&look(&self.look)))
        }
        fn get_group_properties(&self, ids: Vec<i32>, _names: Vec<String>) -> Vec<(i32, HashMap<String, OwnedValue>)> {
            let look = look(&self.look);
            ids.into_iter().map(|id| (id, properties(id, &look))).collect()
        }
        fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
            properties(id, &look(&self.look))
                .remove(&name)
                .ok_or(zbus::fdo::Error::InvalidArgs(name))
        }
        fn event(&self, id: i32, event: String, _data: OwnedValue, _timestamp: u32) {
            self.clicked(id, &event);
        }
        fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
            for (id, event, _, _) in events {
                self.clicked(id, &event);
            }
            Vec::new()
        }
        fn about_to_show(&self, _id: i32) -> bool {
            false
        }
        fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
            (Vec::new(), Vec::new())
        }
    }

    struct Item {
        clicks: Sender<Click>,
        look: Shared,
    }

    type Pixmap = Vec<(i32, i32, Vec<u8>)>;

    /// Aurora's logo: the icon of one account alone.
    fn pixmap() -> &'static [(i32, i32, Vec<u8>)] {
        static PIXMAP: std::sync::OnceLock<Pixmap> = std::sync::OnceLock::new();
        PIXMAP.get_or_init(|| {
            let Ok(logo) = image::load_from_memory(crate::app::LOGO_PNG) else {
                return Vec::new();
            };
            let icon = logo.resize(64, 64, image::imageops::FilterType::Triangle).to_rgba8();
            let (Ok(width), Ok(height)) = (i32::try_from(icon.width()), i32::try_from(icon.height())) else {
                return Vec::new();
            };
            vec![(width, height, icon.pixels().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect())]
        })
    }

    /// The icon of an account among several: the wolf of the brand's
    /// one-color marks (assets/branding, `ui::icons::wolf_mask`) over a tile
    /// of the account's tint, white over a dark tint and black over a light
    /// one, as docs/BRANDING.md lists the white and the black silhouettes.
    /// Nothing is drawn around the wolf.
    fn tile(tint: usize) -> Pixmap {
        const SIDE: usize = 64;
        let Some(t) = crate::avatar_tint::TINTS.get(tint) else {
            return pixmap().to_vec();
        };
        // (the mask comes back cut to the wolf itself: its own size)
        let Some(wolf) = crate::ui::icons::wolf_mask(52).filter(|w| w.size[0] <= SIDE && w.size[1] <= SIDE) else {
            return pixmap().to_vec();
        };
        let [wide, high] = wolf.size;
        let (left, top) = ((SIDE - wide) / 2, (SIDE - high) / 2);
        let ink: [f32; 3] = if t.light { [17.0, 19.0, 26.0] } else { [255.0, 255.0, 255.0] };
        let radius = SIDE as f32 * 0.22;
        let mut argb = Vec::with_capacity(SIDE * SIDE * 4);
        for y in 0..SIDE {
            for x in 0..SIDE {
                // the tile's rounded corners, softened over one pixel
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                let dx = (radius - cx).max(cx - (SIDE as f32 - radius)).max(0.0);
                let dy = (radius - cy).max(cy - (SIDE as f32 - radius)).max(0.0);
                let cover = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                let mark = if (left..left + wide).contains(&x) && (top..top + high).contains(&y) {
                    wolf.pixels
                        .get((y - top) * wide + (x - left))
                        .map_or(0.0, |pixel| f32::from(pixel.a()) / 255.0)
                } else {
                    0.0
                };
                argb.push((cover * 255.0) as u8);
                for (channel, ink) in t.rgb.iter().zip(ink) {
                    argb.push((f32::from(*channel) * (1.0 - mark) + ink * mark) as u8);
                }
            }
        }
        vec![(SIDE as i32, SIDE as i32, argb)]
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Item {
        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".into()
        }
        #[zbus(property)]
        fn id(&self) -> String {
            if look(&self.look).tint.is_some() {
                format!("aurora-viewer-{}", std::process::id())
            } else {
                "aurora-viewer".into()
            }
        }
        #[zbus(property)]
        fn title(&self) -> String {
            let look = look(&self.look);
            if look.tint.is_some() {
                format!("{} · Aurora Viewer", look.name)
            } else {
                "Aurora Viewer".into()
            }
        }
        #[zbus(property)]
        fn status(&self) -> String {
            "Active".into()
        }
        #[zbus(property)]
        fn icon_name(&self) -> String {
            // a name would win over the picture: none with a tint
            if look(&self.look).tint.is_some() {
                String::new()
            } else {
                "aurora-viewer".into()
            }
        }
        #[zbus(property)]
        fn icon_pixmap(&self) -> Pixmap {
            match look(&self.look).tint {
                Some(tint) => tile(tint),
                None => pixmap().to_vec(),
            }
        }
        #[zbus(property)]
        fn tool_tip(&self) -> (String, Pixmap, String, String) {
            let look = look(&self.look);
            if look.tint.is_none() {
                return (String::new(), Vec::new(), "Aurora Viewer".into(), String::new());
            }
            let more = if look.unread > 0 { unread(look.unread) } else { String::new() };
            (String::new(), Vec::new(), format!("{} · Aurora Viewer", look.name), more)
        }
        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }
        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            ObjectPath::from_static_str_unchecked(MENU).into()
        }
        fn activate(&self, _x: i32, _y: i32) {
            let _ = self.clicks.send(Click::Chat);
        }
        fn secondary_activate(&self, _x: i32, _y: i32) {
            let _ = self.clicks.send(Click::Viewer);
        }
        fn context_menu(&self, _x: i32, _y: i32) {}
        fn scroll(&self, _delta: i32, _orientation: String) {}
    }

    const PEER: &str = "/Peer";
    const PEER_FACE: &str = "org.auroraviewer.Peer";
    const PEER_NAME: &str = "org.auroraviewer.Peer-";
    /// Time between two looks at the other accounts' viewers.
    const PEERS: Duration = Duration::from_secs(2);
    /// The same while this viewer's cards are up.
    const PEERS_CARDS: Duration = Duration::from_millis(250);

    /// Ask another account's viewer to show its chats or its window, from a
    /// thread and a connection of its own: the menu's own connection is
    /// answering its tray.
    fn ask(bus: String, method: &'static str) {
        let asked = std::thread::Builder::new().name("aurora-tray-ask".into()).spawn(move || {
            let told = zbus::blocking::Connection::session()
                .and_then(|session| session.call_method(Some(bus.as_str()), PEER, Some(PEER_FACE), method, &()));
            if let Err(e) = told {
                log::warn!("tray: {method} not asked of {bus} ({e})");
            }
        });
        if let Err(e) = asked {
            log::warn!("tray: no thread to ask another viewer ({e})");
        }
    }

    /// What this viewer tells the other accounts' viewers of this PC, and
    /// what they may ask of it: its chats, or its window.
    struct Peer {
        clicks: Sender<Click>,
        look: Shared,
    }

    #[zbus::interface(name = "org.auroraviewer.Peer")]
    impl Peer {
        #[zbus(property)]
        fn name(&self) -> String {
            look(&self.look).name
        }
        #[zbus(property)]
        fn tint(&self) -> u32 {
            u32::try_from(look(&self.look).own).unwrap_or(0)
        }
        #[zbus(property)]
        fn unread(&self) -> u32 {
            u32::try_from(look(&self.look).unread).unwrap_or(u32::MAX)
        }
        #[zbus(property)]
        fn in_tray(&self) -> bool {
            look(&self.look).in_tray
        }
        #[zbus(property)]
        fn cards_height(&self) -> u32 {
            look(&self.look).cards
        }
        #[zbus(property)]
        fn cards_since(&self) -> u64 {
            look(&self.look).cards_since
        }
        fn open_chats(&self) {
            let _ = self.clicks.send(Click::Chat);
        }
        fn open_viewer(&self) {
            let _ = self.clicks.send(Click::Viewer);
        }
    }

    /// This viewer among the other accounts' viewers of this PC, from the
    /// world's start to the viewer's end, in the tray or not: it tells them
    /// of itself (`Peer`) and reads them.
    pub(super) struct Presence {
        clicks: Receiver<Click>,
        look: Shared,
        others: Arc<Mutex<Vec<Other>>>,
        /// How many times the others were read.
        round: Arc<AtomicU64>,
        wake: Sender<()>,
        _stop: Sender<()>,
    }

    /// This viewer's name on the session bus.
    pub(super) fn own_bus() -> String {
        format!("{PEER_NAME}{}", std::process::id())
    }

    /// Between two of a viewer's stacks of cards.
    const CARDS_GAP: u32 = 8;

    /// How far under the corner this viewer's cards go: under those of
    /// the viewers whose cards were there first (the same instant: the
    /// first name on the bus), so that no two stacks cover each other.
    pub(super) fn cards_under(own: (u64, &str), others: &[Other]) -> u32 {
        others
            .iter()
            .filter(|other| other.cards > 0 && (other.cards_since, other.bus.as_str()) < own)
            .map(|other| other.cards + CARDS_GAP)
            .sum()
    }

    fn read(bus: &zbus::blocking::Connection, name: &str) -> Option<Other> {
        let peer = zbus::blocking::Proxy::new(bus, name.to_owned(), PEER, PEER_FACE).ok()?;
        Some(Other {
            bus: name.to_owned(),
            name: peer.get_property::<String>("Name").ok()?,
            tint: usize::try_from(peer.get_property::<u32>("Tint").ok()?).ok()?,
            unread: usize::try_from(peer.get_property::<u32>("Unread").ok()?).ok()?,
            in_tray: peer.get_property::<bool>("InTray").ok()?,
            // (a viewer from before the cards has neither)
            cards: peer.get_property::<u32>("CardsHeight").unwrap_or(0),
            cards_since: peer.get_property::<u64>("CardsSince").unwrap_or(0),
        })
    }

    fn present(
        clicks: Sender<Click>,
        look: Shared,
        others: Arc<Mutex<Vec<Other>>>,
        round: Arc<AtomicU64>,
        wake: Receiver<()>,
        stop: Receiver<()>,
    ) {
        let own = own_bus();
        let said = look.clone();
        let bus = match zbus::blocking::connection::Builder::session()
            .and_then(|b| b.serve_at(PEER, Peer { clicks, look }))
            .and_then(|b| b.name(own.as_str()))
            .and_then(|b| b.build())
        {
            Ok(bus) => bus,
            Err(e) => {
                log::warn!("tray: the other viewers are not told of this one ({e})");
                return;
            }
        };
        loop {
            // (with cards up, the others' are followed closely: theirs
            // grow and go, and this viewer's move with them)
            let wait = if self::look(&said).cards > 0 { PEERS_CARDS } else { PEERS };
            crossbeam_channel::select! {
                recv(stop) -> _ => break,
                recv(wake) -> _ => {}
                default(wait) => {}
            }
            let names = zbus::blocking::fdo::DBusProxy::new(&bus)
                .ok()
                .and_then(|dbus| dbus.list_names().ok())
                .unwrap_or_default();
            let mut found: Vec<Other> = names
                .iter()
                .map(|name| name.as_str())
                .filter(|name| name.starts_with(PEER_NAME) && *name != own)
                .filter_map(|name| read(&bus, name))
                .collect();
            found.sort_by(|a, b| a.name.cmp(&b.name));
            if let Ok(mut others) = others.lock() {
                *others = found;
            }
            round.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Presence {
        pub(super) fn start(first: Look) -> Option<Presence> {
            let (tx, rx) = crossbeam_channel::unbounded();
            let (stop_tx, stop_rx) = crossbeam_channel::bounded(0);
            let look = Arc::new(Mutex::new(first));
            let others = Arc::new(Mutex::new(Vec::new()));
            let (theirs, read) = (look.clone(), others.clone());
            let round = Arc::new(AtomicU64::new(0));
            let rounds = round.clone();
            let (wake, woken) = crossbeam_channel::bounded(1);
            std::thread::Builder::new()
                .name("aurora-presence".into())
                .spawn(move || present(tx, theirs, read, rounds, woken, stop_rx))
                .ok()?;
            Some(Presence {
                clicks: rx,
                look,
                others,
                round,
                wake,
                _stop: stop_tx,
            })
        }

        /// The others are read again now, not at the next turn.
        pub(super) fn refresh(&self) {
            let _ = self.wake.try_send(());
        }

        /// How many times the others were read so far.
        pub(super) fn round(&self) -> u64 {
            self.round.load(Ordering::Relaxed)
        }

        pub(super) fn say(&self, now: Look) {
            if let Ok(mut look) = self.look.lock() {
                *look = now;
            }
        }

        pub(super) fn others(&self) -> Vec<Other> {
            self.others.lock().map(|others| others.clone()).unwrap_or_default()
        }

        /// What another viewer's menu asked of this one.
        pub(super) fn asked(&self) -> Option<Click> {
            self.clicks.try_iter().max()
        }
    }

    const CHECK: Duration = Duration::from_secs(5);
    const LOST: Duration = Duration::from_secs(30);
    const START: Duration = Duration::from_secs(3);

    /// Time between two looks at what the icon must say.
    const TICK: Duration = Duration::from_millis(250);

    pub(super) struct Icon {
        clicks: Receiver<Click>,
        held: Arc<AtomicBool>,
        look: Shared,
        changed: Arc<AtomicBool>,
        _stop: Sender<()>,
    }

    fn connect(clicks: Sender<Click>, look: &Shared, revision: &Arc<AtomicU32>) -> Option<(zbus::blocking::Connection, String)> {
        let item = Item {
            clicks: clicks.clone(),
            look: look.clone(),
        };
        let menu = Menu {
            clicks,
            look: look.clone(),
            revision: revision.clone(),
        };
        let bus = match zbus::blocking::connection::Builder::session()
            .and_then(|b| b.serve_at(PATH, item))
            .and_then(|b| b.serve_at(MENU, menu))
            .and_then(|b| b.build())
        {
            Ok(bus) => bus,
            Err(e) => {
                log::warn!("tray icon: no session bus ({e})");
                return None;
            }
        };
        static SHOWN: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "org.kde.StatusNotifierItem-{}-{}",
            std::process::id(),
            SHOWN.fetch_add(1, Ordering::Relaxed) + 1
        );
        if let Err(e) = bus.request_name(name.as_str()) {
            log::warn!("tray icon: {e}");
            return None;
        }
        Some((bus, name))
    }

    fn watcher(bus: &zbus::blocking::Connection) -> zbus::Result<zbus::blocking::Proxy<'static>> {
        zbus::blocking::Proxy::new_owned(bus.clone(), WATCHER, "/StatusNotifierWatcher", WATCHER)
    }

    fn register(bus: &zbus::blocking::Connection, name: &str) -> zbus::Result<()> {
        watcher(bus)?.call("RegisterStatusNotifierItem", &(name,))
    }

    fn owner(bus: &zbus::blocking::Connection) -> Option<String> {
        zbus::blocking::fdo::DBusProxy::new(bus)
            .ok()?
            .get_name_owner(zbus::names::BusName::from_static_str(WATCHER).ok()?)
            .ok()
            .map(|owner| owner.to_string())
    }

    fn listed(bus: &zbus::blocking::Connection, name: &str) -> Option<bool> {
        let items: Vec<String> = watcher(bus).ok()?.get_property("RegisteredStatusNotifierItems").ok()?;
        let unique = bus.unique_name().map(|unique| unique.to_string());
        Some(
            items
                .iter()
                .any(|item| item.contains(name) || unique.as_deref().is_some_and(|unique| item.contains(unique))),
        )
    }

    /// The icon's picture, name and tip, and its menu, changed: the tray
    /// reads them again.
    fn tell(bus: &zbus::blocking::Connection, revision: &AtomicU32) {
        const ITEM: &str = "org.kde.StatusNotifierItem";
        for signal in ["NewIcon", "NewTitle", "NewToolTip"] {
            if let Err(e) = bus.emit_signal(None::<&str>, PATH, ITEM, signal, &()) {
                log::debug!("tray icon: {signal} not told ({e})");
            }
        }
        let revision = revision.fetch_add(1, Ordering::Relaxed) + 1;
        if let Err(e) = bus.emit_signal(None::<&str>, MENU, "com.canonical.dbusmenu", "LayoutUpdated", &(revision, 0i32)) {
            log::debug!("tray icon: menu not told ({e})");
        }
    }

    fn serve(
        clicks: Sender<Click>,
        ready: Sender<bool>,
        stop: Receiver<()>,
        held: Arc<AtomicBool>,
        look: Shared,
        changed: Arc<AtomicBool>,
    ) {
        let revision = Arc::new(AtomicU32::new(1));
        let Some((bus, name)) = connect(clicks, &look, &revision) else {
            let _ = ready.send(false);
            return;
        };
        let mut host = match register(&bus, &name) {
            Ok(()) => owner(&bus),
            Err(e) => {
                log::warn!("tray icon: no tray to show it in ({e})");
                let _ = ready.send(false);
                return;
            }
        };
        let _ = ready.send(true);
        let mut lost: Option<Instant> = None;
        let mut checked = Instant::now();
        while stop.recv_timeout(TICK) == Err(crossbeam_channel::RecvTimeoutError::Timeout) {
            if changed.swap(false, Ordering::Relaxed) {
                tell(&bus, &revision);
            }
            if checked.elapsed() < CHECK {
                continue;
            }
            checked = Instant::now();
            let now = owner(&bus);
            let shown = now.is_some() && now == host && listed(&bus, &name) != Some(false);
            if !shown && now.is_some() && register(&bus, &name).is_ok() {
                log::info!("tray icon: shown again in the tray that came back");
                host.clone_from(&now);
            }
            if now.is_some() && now == host {
                lost = None;
                held.store(true, Ordering::Relaxed);
            } else if lost.get_or_insert_with(Instant::now).elapsed() >= LOST {
                held.store(false, Ordering::Relaxed);
            }
        }
    }

    impl Icon {
        pub(super) fn show(first: Look) -> Option<Icon> {
            pixmap();
            let (tx, rx) = crossbeam_channel::unbounded();
            let (ready_tx, ready_rx) = crossbeam_channel::bounded(1);
            let (stop_tx, stop_rx) = crossbeam_channel::bounded(0);
            let held = Arc::new(AtomicBool::new(true));
            let shared = held.clone();
            let look = Arc::new(Mutex::new(first));
            let changed = Arc::new(AtomicBool::new(false));
            let (theirs, told) = (look.clone(), changed.clone());
            if let Err(e) = std::thread::Builder::new()
                .name("aurora-tray".into())
                .spawn(move || serve(tx, ready_tx, stop_rx, shared, theirs, told))
            {
                log::warn!("tray icon: no thread for it ({e})");
                return None;
            }
            match ready_rx.recv_timeout(START) {
                Ok(true) => Some(Icon {
                    clicks: rx,
                    held,
                    look,
                    changed,
                    _stop: stop_tx,
                }),
                Ok(false) => None,
                Err(_) => {
                    log::warn!("tray icon: the tray did not answer in {START:?}");
                    None
                }
            }
        }

        pub(super) fn clicked(&self) -> Option<Click> {
            self.clicks.try_iter().max()
        }

        pub(super) fn held(&self) -> bool {
            self.held.load(Ordering::Relaxed)
        }

        /// What the icon says now; the tray is told when it changed.
        pub(super) fn say(&self, now: Look) {
            if let Ok(mut look) = self.look.lock()
                && *look != now
            {
                *look = now;
                self.changed.store(true, Ordering::Relaxed);
            }
        }
    }

    #[cfg(test)]
    mod cards_tests {
        use super::*;

        fn other(bus: &str, cards: u32, cards_since: u64) -> Other {
            Other {
                bus: bus.to_owned(),
                cards,
                cards_since,
                ..Default::default()
            }
        }

        #[test]
        fn the_cards_go_under_those_that_were_there_first() {
            let others = [other("a", 200, 10), other("b", 100, 30), other("c", 0, 5)];
            // first at the corner: at the top
            assert_eq!(cards_under((5, "me"), &others), 0);
            // after the first of them: under it and the gap
            assert_eq!(cards_under((20, "me"), &others), 200 + CARDS_GAP);
            // after both; the viewer with no cards takes no room
            assert_eq!(cards_under((40, "me"), &others), 300 + 2 * CARDS_GAP);
        }

        #[test]
        fn two_viewers_of_the_same_instant_do_not_cover_each_other() {
            let a = [other("b", 120, 7)];
            let b = [other("a", 90, 7)];
            assert_eq!(cards_under((7, "a"), &a), 0);
            assert_eq!(cards_under((7, "b"), &b), 90 + CARDS_GAP);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod icon {
    #[derive(Clone, Default, PartialEq)]
    pub(in crate::app) struct Look {
        pub name: String,
        pub tint: Option<usize>,
        pub unread: usize,
        pub dnd: bool,
        pub own: usize,
        pub in_tray: bool,
        pub cards: u32,
        pub cards_since: u64,
        pub others: Vec<Other>,
    }

    #[derive(Clone, Default, PartialEq)]
    pub(in crate::app) struct Other {
        pub bus: String,
        pub name: String,
        pub tint: usize,
        pub unread: usize,
        pub in_tray: bool,
        pub cards: u32,
        pub cards_since: u64,
    }

    pub(super) struct Presence;

    impl Presence {
        pub(super) fn start(_first: Look) -> Option<Presence> {
            None
        }

        pub(super) fn say(&self, _now: Look) {}

        pub(super) fn others(&self) -> Vec<Other> {
            Vec::new()
        }

        pub(super) fn asked(&self) -> Option<super::Click> {
            None
        }
    }

    pub(super) struct Icon;

    impl Icon {
        pub(super) fn show(_first: Look) -> Option<Icon> {
            None
        }

        pub(super) fn say(&self, _now: Look) {}

        pub(super) fn clicked(&self) -> Option<super::Click> {
            None
        }

        pub(super) fn held(&self) -> bool {
            true
        }
    }
}
