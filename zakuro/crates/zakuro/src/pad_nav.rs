//! Full gamepad navigation for Zakuro's Pause & Settings UI (matching Nintendo Switch UX).
//!
//! Converts controller buttons, D-pad, and Left Stick inputs into clean menu commands and
//! synthetic `egui::Event::Key` events with console-style repeat timing, automatic initial
//! widget focus, ComboBox popup navigation, ScrollArea auto-scrolling, and a high-contrast
//! focus ring.

use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Event, Id, Key, Modifiers, Stroke, StrokeKind};

use crate::menus::SettingsTab;

/// Initial hold delay before a held D-pad or Left Stick direction starts repeating.
pub const INITIAL_REPEAT_DELAY: Duration = Duration::from_millis(320);
/// Cadence between repeated steps while a direction remains held.
pub const REPEAT_INTERVAL: Duration = Duration::from_millis(110);
/// Analog Left Stick deflection threshold for discrete menu navigation.
pub const STICK_NAV_THRESHOLD: f32 = 0.55;

/// Snapshot of controller navigation inputs for a single frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PadNavInput {
    /// Held directional states (combined D-pad + Left Stick).
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    /// Analog Right Stick vertical deflection (`+1.0` = up, `-1.0` = down) for smooth scrolling.
    pub scroll_y: f32,
    /// Rising-edge Confirm button (`settings.pad.a` — e.g. Nintendo A / East, or custom binding).
    pub confirm: bool,
    /// Rising-edge Cancel button (`settings.pad.b` — e.g. Nintendo B / South, or custom binding).
    pub cancel: bool,
    /// Rising-edge Previous Tab bumper (`Button::LeftTrigger` — L / LB / L1).
    pub prev_tab: bool,
    /// Rising-edge Next Tab bumper (`Button::RightTrigger` — R / RB / R1).
    pub next_tab: bool,
    /// Rising-edge Menu Toggle (`Button::Select` in KIU mode, or `Button::Mode` / Home).
    pub toggle_menu: bool,
    /// Rising-edge Tip button (`Button::North` — X on Nintendo, Y on Xbox, Triangle on PlayStation).
    pub show_tip: bool,
}

/// Relevant UI state read by [`PadNavigator::update`] each frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PadNavContext {
    /// Whether a game is currently loaded and running.
    pub game_running: bool,
    /// Whether the app is running in KIU-first mode.
    pub kiu_mode: bool,
    /// Whether the in-game Pause menu is open (`menus.menu_open`).
    pub menu_open: bool,
    /// Whether the Settings overlay is open (`menus.settings_open`).
    pub settings_open: bool,
    /// Whether the legacy KIU options overlay is open (`menus.options_open`).
    pub options_open: bool,
    /// Whether a secondary sub-window (Cheats / Multiplayer / Achievements / HUD Editor) is open.
    pub subwindow_open: bool,
    /// Whether the Multiplayer parchment dialog is open (and disconnected, so L/R can cycle tabs).
    pub multiplayer_tabs_active: bool,
    /// Whether a modal error/notice message box (`menus.message`) is currently open.
    pub message_open: bool,
    /// Whether a question inside the Settings (such as replacing the saved Custom HUD) is open:
    /// B answers it with Escape (Cancel) and closes nothing, and L / R do not switch tabs.
    pub dialog_open: bool,
    /// Whether an egui popup (such as a ComboBox dropdown) is currently open.
    pub popup_open: bool,
    /// Whether a controller button rebind is in progress (`menus.rebinding_pad.is_some()`).
    pub rebinding_pad: bool,
    /// Whether a keyboard key rebind is in progress (`menus.rebinding.is_some()`).
    pub rebinding_key: bool,
    /// Active tab in the unified parchment Settings page.
    pub current_tab: SettingsTab,
}

impl PadNavContext {
    /// Whether any menu or settings overlay controlled by [`PadNavigator`] is currently open.
    pub fn overlay_open(self) -> bool {
        self.menu_open || self.settings_open || self.options_open || self.subwindow_open || self.message_open
    }
}

/// High-level menu/tab transitions produced by [`PadNavigator::update`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PadNavCommand {
    /// Open the in-game Pause menu.
    OpenMenu,
    /// Close all overlays (Pause, Settings, sub-windows) and resume gameplay.
    CloseAll,
    /// Dismiss the active modal error/notice dialog (`menus.message`) without closing underlying menus.
    DismissMessage,
    /// Close Settings / Options back to the Pause menu (or Setup screen).
    CloseSettings,
    /// Close secondary sub-windows (Cheats / Multiplayer) back to Pause.
    CloseSubwindow,
    /// Cancel an active keyboard rebinding prompt.
    CancelKeyRebind,
    /// Jump directly from Pause into Settings on the given tab.
    OpenSettings(SettingsTab),
    /// Switch active Settings tab with horizontal slide direction (`-1.0` prev, `+1.0` next).
    SelectTab { tab: SettingsTab, dir: f32 },
    /// Cycle active Multiplayer tab (`-1.0` prev, `+1.0` next) when disconnected.
    CycleMpTab { dir: f32 },
}

/// Result of a single [`PadNavigator::update`] tick.
#[derive(Debug, Default)]
pub struct PadNavOutput {
    /// Synthetic `egui::Event::Key` events to append to `RawInput::events` this frame.
    pub events: Vec<Event>,
    /// High-level menu/tab commands to apply to `Menus`.
    pub commands: Vec<PadNavCommand>,
    /// Smooth scroll delta in egui points (`+` scrolls down toward bottom, `-` scrolls up)
    /// driven by the Right Stick while an overlay is open.
    pub scroll_delta: f32,
    /// True when focus should be reset and auto-assigned to the first focusable widget.
    pub reset_focus: bool,
    /// True when controller navigation interacted with the overlay this frame.
    pub engaged: bool,
    /// True when the focused Settings row's hint card should open (or close, if it is open).
    pub toggle_tip: bool,
}

/// Cycles to the next [`SettingsTab`], wrapping from `System` back to `Graphics`.
pub fn next_settings_tab(tab: SettingsTab) -> SettingsTab {
    let all = SettingsTab::ALL;
    all[(tab.index() + 1) % all.len()]
}

/// Cycles to the previous [`SettingsTab`], wrapping from `Graphics` back to `System`.
pub fn prev_settings_tab(tab: SettingsTab) -> SettingsTab {
    let all = SettingsTab::ALL;
    all[(tab.index() + all.len() - 1) % all.len()]
}

/// Combines digital D-pad directions `(up, down, left, right)` with an analog Left Stick `(x, y)`
/// (`y` up-positive, matching gilrs) using dominant-axis resolution so slight diagonal drift
/// while scrolling vertically does not accidentally nudge sliders horizontally.
pub fn stick_and_dpad_to_dirs(dpad: (bool, bool, bool, bool), stick: (f32, f32)) -> (bool, bool, bool, bool) {
    let (mut up, mut down, mut left, mut right) = dpad;
    let (lx, ly) = stick;
    let ax = lx.abs();
    let ay = ly.abs();
    if ax.max(ay) >= STICK_NAV_THRESHOLD {
        if ay >= ax {
            if ly > 0.0 {
                up = true;
            } else {
                down = true;
            }
        } else if lx > 0.0 {
            right = true;
        } else {
            left = true;
        }
    }
    if up && down {
        up = false;
        down = false;
    }
    if left && right {
        left = false;
        right = false;
    }
    (up, down, left, right)
}

/// Builds a matched key press + release event pair so egui sees a single clean key tap
/// without leaving the synthetic key stuck in `InputState::keys_down`.
pub fn key_tap_events(key: Key, modifiers: Modifiers) -> [Event; 2] {
    [
        Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        },
        Event::Key {
            key,
            physical_key: Some(key),
            pressed: false,
            repeat: false,
            modifiers,
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VertDir {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HorizDir {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy)]
struct AxisRepeater<T: Copy + Eq> {
    held: Option<T>,
    next_fire: Option<Instant>,
}

impl<T: Copy + Eq> Default for AxisRepeater<T> {
    fn default() -> Self {
        Self { held: None, next_fire: None }
    }
}

impl<T: Copy + Eq> AxisRepeater<T> {
    fn reset(&mut self) {
        self.held = None;
        self.next_fire = None;
    }

    fn update(&mut self, current: Option<T>, now: Instant) -> Option<T> {
        let Some(dir) = current else {
            self.reset();
            return None;
        };
        if self.held != Some(dir) {
            self.held = Some(dir);
            self.next_fire = Some(now + INITIAL_REPEAT_DELAY);
            return Some(dir);
        }
        if let Some(next) = self.next_fire {
            if now >= next {
                self.next_fire = Some(now + REPEAT_INTERVAL);
                return Some(dir);
            }
        }
        None
    }
}

/// Stateful controller menu navigator with repeat timing and Switch-style menu flow.
#[derive(Debug, Default)]
pub struct PadNavigator {
    vert: AxisRepeater<VertDir>,
    horiz: AxisRepeater<HorizDir>,
    last_scroll_tick: Option<Instant>,
    was_overlay_open: bool,
}

impl PadNavigator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears held-direction repeat state (for example when pausing nav during button rebinding).
    pub fn reset_repeaters(&mut self) {
        self.vert.reset();
        self.horiz.reset();
        self.last_scroll_tick = None;
    }

    /// Advances the navigation state machine for one frame at timestamp `now`.
    pub fn update(&mut self, input: PadNavInput, ctx: PadNavContext, now: Instant) -> PadNavOutput {
        let mut out = PadNavOutput::default();

        // Completely pause controller navigation while waiting for a button rebind.
        if ctx.rebinding_pad {
            self.reset_repeaters();
            return out;
        }

        let overlay_open = ctx.overlay_open();

        // Modal error/notice dialog (`menus.message`) captures Confirm, Cancel, and Menu Toggle
        // cleanly so controller users can always dismiss it with A or B without activating or
        // closing the menu behind it.
        if ctx.message_open {
            self.reset_repeaters();
            self.was_overlay_open = true;
            if input.confirm || input.cancel || input.toggle_menu {
                out.engaged = true;
                out.commands.push(PadNavCommand::DismissMessage);
            }
            return out;
        }

        // Select (Minus / View / Share in KIU mode) or Mode (Home) toggles the overlay cleanly.
        if input.toggle_menu {
            self.reset_repeaters();
            if overlay_open {
                self.was_overlay_open = false;
                out.commands.push(PadNavCommand::CloseAll);
                return out;
            }
            if ctx.game_running {
                self.was_overlay_open = true;
                out.engaged = true;
                out.reset_focus = true;
                out.commands.push(PadNavCommand::OpenMenu);
                return out;
            }
            return out;
        }

        if !overlay_open {
            self.was_overlay_open = false;
            self.reset_repeaters();
            return out;
        }

        if !self.was_overlay_open {
            // Overlay was opened externally (e.g. Escape or mouse click); start repeaters fresh.
            self.was_overlay_open = true;
            self.reset_repeaters();
        }

        // L / R bumpers: cycle Settings tabs when Settings is open (not behind a sub-window
        // like the HUD Layout Designer), cycle Multiplayer tabs when Multiplayer is open,
        // or jump straight into Settings from the Pause menu.
        if (input.prev_tab ^ input.next_tab) && ctx.dialog_open {
            self.reset_repeaters();
        } else if input.prev_tab ^ input.next_tab {
            self.reset_repeaters();
            out.engaged = true;
            out.reset_focus = true;
            if ctx.multiplayer_tabs_active {
                if ctx.popup_open {
                    out.events.extend(key_tap_events(Key::Escape, Modifiers::NONE));
                }
                let dir = if input.next_tab { 1.0 } else { -1.0 };
                out.commands.push(PadNavCommand::CycleMpTab { dir });
                return out;
            }
            if (ctx.settings_open || ctx.options_open) && !ctx.subwindow_open {
                if ctx.popup_open {
                    out.events.extend(key_tap_events(Key::Escape, Modifiers::NONE));
                }
                let (tab, dir) = if input.next_tab {
                    (next_settings_tab(ctx.current_tab), 1.0)
                } else {
                    (prev_settings_tab(ctx.current_tab), -1.0)
                };
                out.commands.push(PadNavCommand::SelectTab { tab, dir });
                return out;
            }
            if ctx.menu_open && !ctx.subwindow_open {
                out.commands.push(PadNavCommand::OpenSettings(ctx.current_tab));
                return out;
            }
        }

        // Cancel (B): close ComboBox popup first, then sub-window, then Settings, then Pause.
        if input.cancel {
            self.reset_repeaters();
            out.engaged = true;
            if ctx.rebinding_key {
                out.commands.push(PadNavCommand::CancelKeyRebind);
                return out;
            }
            if ctx.dialog_open {
                out.events.extend(key_tap_events(Key::Escape, Modifiers::NONE));
                return out;
            }
            if ctx.popup_open {
                out.events.extend(key_tap_events(Key::Escape, Modifiers::NONE));
                return out;
            }
            if ctx.subwindow_open {
                out.events.extend(key_tap_events(Key::Escape, Modifiers::NONE));
                out.commands.push(PadNavCommand::CloseSubwindow);
                out.reset_focus = true;
                return out;
            }
            if ctx.settings_open || ctx.options_open {
                out.events.extend(key_tap_events(Key::Escape, Modifiers::NONE));
                out.commands.push(PadNavCommand::CloseSettings);
                if ctx.menu_open {
                    out.reset_focus = true;
                }
                return out;
            }
            if ctx.menu_open {
                self.was_overlay_open = false;
                out.commands.push(PadNavCommand::CloseAll);
                return out;
            }
        }

        // Tip (X): shows or hides the hint card of the focused Settings row.
        if input.show_tip
            && (ctx.settings_open || ctx.options_open)
            && !ctx.subwindow_open
            && !ctx.popup_open
            && !ctx.dialog_open
            && !ctx.rebinding_key
        {
            out.engaged = true;
            out.toggle_tip = true;
        }

        // Confirm (A): activates focused button, toggles checkbox, or opens/selects ComboBox.
        if input.confirm {
            out.engaged = true;
            out.events.extend(key_tap_events(Key::Enter, Modifiers::NONE));
        }

        // Directional D-pad / Left Stick with initial delay + smooth repeat cadence.
        // - Outside popups: ArrowUp / ArrowDown for true 2D vertical row navigation (never walking
        //   sideways across horizontal buttons or tab bars).
        // - Inside open ComboBox popups: Tab / Shift+Tab, because egui 0.36's modal layer strictly
        //   confines Tab/Shift+Tab to the open popup layer (whereas ArrowUp/ArrowDown searches
        //   egui's stale cross-layer `focus_widgets_cache` and can escape the dropdown).
        let vert_dir = match (input.up, input.down) {
            (true, false) => Some(VertDir::Up),
            (false, true) => Some(VertDir::Down),
            _ => None,
        };
        if let Some(dir) = self.vert.update(vert_dir, now) {
            out.engaged = true;
            match (dir, ctx.popup_open) {
                (VertDir::Down, true) => out.events.extend(key_tap_events(Key::Tab, Modifiers::NONE)),
                (VertDir::Up, true) => out.events.extend(key_tap_events(Key::Tab, Modifiers::SHIFT)),
                (VertDir::Down, false) => out.events.extend(key_tap_events(Key::ArrowDown, Modifiers::NONE)),
                (VertDir::Up, false) => out.events.extend(key_tap_events(Key::ArrowUp, Modifiers::NONE)),
            }
        }

        // Ignore horizontal navigation while a dropdown popup is open so stray Left/Right
        // input never escapes the popup.
        let horiz_dir = if ctx.popup_open {
            self.horiz.reset();
            None
        } else {
            match (input.left, input.right) {
                (true, false) => Some(HorizDir::Left),
                (false, true) => Some(HorizDir::Right),
                _ => None,
            }
        };
        if let Some(dir) = self.horiz.update(horiz_dir, now) {
            out.engaged = true;
            match dir {
                HorizDir::Left => out.events.extend(key_tap_events(Key::ArrowLeft, Modifiers::NONE)),
                HorizDir::Right => out.events.extend(key_tap_events(Key::ArrowRight, Modifiers::NONE)),
            }
        }

        // Smooth Right Stick scrolling for any open ScrollArea (Settings, Changelog, Achievements,
        // Multiplayer, Pause), suppressed while a ComboBox popup or modal dialog is open.
        const RIGHT_STICK_SCROLL_DEADZONE: f32 = 0.15;
        const RIGHT_STICK_SCROLL_SPEED_DPS: f32 = 520.0;
        if !ctx.popup_open && !ctx.dialog_open && input.scroll_y.abs() >= RIGHT_STICK_SCROLL_DEADZONE {
            let dt = self
                .last_scroll_tick
                .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.004, 0.05))
                .unwrap_or(1.0 / 60.0);
            self.last_scroll_tick = Some(now);
            let mag = ((input.scroll_y.abs() - RIGHT_STICK_SCROLL_DEADZONE)
                / (1.0 - RIGHT_STICK_SCROLL_DEADZONE))
                .clamp(0.0, 1.0);
            // `scroll_y` is +up / -down; `ScrollArea::offset.y` is +down / -up.
            out.scroll_delta = -input.scroll_y.signum() * mag * RIGHT_STICK_SCROLL_SPEED_DPS * dt;
            out.engaged = true;
        } else {
            self.last_scroll_tick = None;
        }

        out
    }
}

/// Vertical step in egui points when scrolling past the first/last focusable element
/// (or inside pure-text/card modals like Changelog & Achievements) via D-pad / Left Stick.
const PAD_SCROLL_STEP: f32 = 96.0;

/// Per-frame record of a visible scrollable `ScrollArea` (Settings, Pause, Multiplayer,
/// Changelog, Achievements, etc.) so controller navigation can always reach 0% top and 100% bottom.
#[derive(Clone, Copy, Debug)]
struct ActiveScrollEntry {
    layer_id: egui::LayerId,
    scroll_id: Id,
    viewport_rect: egui::Rect,
    content_size: egui::Vec2,
}

impl ActiveScrollEntry {
    fn max_offset(&self) -> f32 {
        (self.content_size.y - self.viewport_rect.height()).max(0.0)
    }
}

const ACTIVE_SCROLL_META_ID: &str = "kiu_active_scroll_meta";

/// Registers a rendered `ScrollArea` for the current frame so Right Stick and D-pad / Left Stick
/// controller scrolling can reach the full top and bottom of its content.
pub fn record_active_scroll(
    ctx: &egui::Context,
    layer_id: egui::LayerId,
    scroll_id: Id,
    viewport_rect: egui::Rect,
    content_size: egui::Vec2,
) {
    if let Some(state) = egui::scroll_area::State::load(ctx, scroll_id) {
        crate::ui_sfx::track_scroll(ctx, scroll_id, state.offset.y);
    }
    ctx.data_mut(|d| {
        let list = d.get_temp_mut_or_default::<Vec<ActiveScrollEntry>>(Id::new(ACTIVE_SCROLL_META_ID));
        let entry = ActiveScrollEntry {
            layer_id,
            scroll_id,
            viewport_rect,
            content_size,
        };
        if let Some(existing) = list.iter_mut().find(|e| e.scroll_id == scroll_id) {
            *existing = entry;
        } else {
            list.push(entry);
        }
    });
}

fn load_active_scrolls(ctx: &egui::Context) -> Vec<ActiveScrollEntry> {
    ctx.data(|d| {
        d.get_temp::<Vec<ActiveScrollEntry>>(Id::new(ACTIVE_SCROLL_META_ID))
            .unwrap_or_default()
    })
}

fn clear_active_scrolls(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.insert_temp(Id::new(ACTIVE_SCROLL_META_ID), Vec::<ActiveScrollEntry>::new());
    });
}

/// Lightweight per-frame layout metadata published by `kiu_options.rs` so [`PadFocusState`]
/// can provide rock-solid 2D console navigation across the Tab Bar, ScrollArea rows, and Back footer.
#[derive(Clone, Default)]
struct SettingsNavMeta {
    tab_index: usize,
    tab_ids: Vec<Id>,
    active_tab_id: Option<Id>,
    back_id: Option<Id>,
    scroll_id: Option<Id>,
    scroll_rect: Option<egui::Rect>,
    scroll_content_size: Option<egui::Vec2>,
    in_scroll: bool,
    row_ids: Vec<Id>,
}

const SETTINGS_NAV_META_ID: &str = "kiu_settings_nav_meta";

/// Starts collecting per-frame Settings navigation metadata for `tab_index`.
pub fn begin_settings_nav_frame(ctx: &egui::Context, tab_index: usize) {
    ctx.data_mut(|d| {
        d.insert_temp(
            Id::new(SETTINGS_NAV_META_ID),
            SettingsNavMeta {
                tab_index,
                ..Default::default()
            },
        );
    });
}

/// Marks whether `kiu_options.rs` is currently laying out widgets inside the active tab's `ScrollArea`.
pub fn set_settings_nav_in_scroll(ctx: &egui::Context, in_scroll: bool) {
    ctx.data_mut(|d| {
        if let Some(meta) = d.get_temp_mut_or_default::<SettingsNavMeta>(Id::new(SETTINGS_NAV_META_ID)).into() {
            meta.in_scroll = in_scroll;
        }
    });
}

/// Records a tab button in the Settings top tab bar.
pub fn record_settings_tab(ctx: &egui::Context, id: Id, active: bool) {
    ctx.data_mut(|d| {
        let meta = d.get_temp_mut_or_default::<SettingsNavMeta>(Id::new(SETTINGS_NAV_META_ID));
        if !meta.tab_ids.contains(&id) {
            meta.tab_ids.push(id);
        }
        if active {
            meta.active_tab_id = Some(id);
        }
    });
}

/// Records a focusable control inside the active Settings `ScrollArea` (no-op outside Settings scroll).
pub fn record_settings_row(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| {
        if let Some(meta) = d.get_temp::<SettingsNavMeta>(Id::new(SETTINGS_NAV_META_ID)) {
            if !meta.in_scroll || meta.row_ids.contains(&id) {
                return;
            }
            let mut updated = meta;
            updated.row_ids.push(id);
            d.insert_temp(Id::new(SETTINGS_NAV_META_ID), updated);
        }
    });
}

/// Records the Settings `ScrollArea` id, visible viewport rectangle, and full scrollable content size.
pub fn record_settings_scroll(
    ctx: &egui::Context,
    layer_id: egui::LayerId,
    scroll_id: Id,
    scroll_rect: egui::Rect,
    content_size: egui::Vec2,
) {
    ctx.data_mut(|d| {
        let meta = d.get_temp_mut_or_default::<SettingsNavMeta>(Id::new(SETTINGS_NAV_META_ID));
        meta.scroll_id = Some(scroll_id);
        meta.scroll_rect = Some(scroll_rect);
        meta.scroll_content_size = Some(content_size);
    });
    record_active_scroll(ctx, layer_id, scroll_id, scroll_rect, content_size);
}

/// Records the pinned Settings `← Back` button id.
pub fn record_settings_back(ctx: &egui::Context, id: Id) {
    ctx.data_mut(|d| {
        let meta = d.get_temp_mut_or_default::<SettingsNavMeta>(Id::new(SETTINGS_NAV_META_ID));
        meta.back_id = Some(id);
    });
}

/// Set for one frame when the Tip button was pressed; the Settings row holding focus takes it.
const ROW_TIP_PRESS_ID: &str = "kiu_row_tip_press";
/// The focused widget whose Settings row hint card the controller opened.
const ROW_TIP_PINNED_ID: &str = "kiu_row_tip_pinned";
/// Whether controller navigation focus feedback is currently active in egui temp data.
const PAD_FOCUS_VISIBLE_ID: &str = "kiu_pad_focus_visible";
/// Frame number on which an in-UI modal dialog (e.g. Custom HUD replace prompt, backend trial)
/// was actively open so [`PadFocusState`] suppresses background scrolling and ComboBox restoration.
const ACTIVE_DIALOG_FRAME_ID: &str = "kiu_active_dialog_frame";

/// Takes this frame's Tip button press, so that only one Settings row answers it.
pub fn take_row_tip_press(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(Id::new(ROW_TIP_PRESS_ID))).unwrap_or(false)
}

/// The focused widget whose Settings row shows its hint card for the controller, if any.
pub fn row_tip_pinned(ctx: &egui::Context) -> Option<Id> {
    ctx.data(|d| d.get_temp::<Id>(Id::new(ROW_TIP_PINNED_ID)))
}

/// Opens the hint card of the row holding `focused`, or closes it with `None`.
pub fn set_row_tip_pinned(ctx: &egui::Context, focused: Option<Id>) {
    ctx.data_mut(|d| match focused {
        Some(id) => {
            d.insert_temp(Id::new(ROW_TIP_PINNED_ID), id);
        }
        None => d.remove::<Id>(Id::new(ROW_TIP_PINNED_ID)),
    });
}

/// Whether controller navigation focus feedback is currently active.
pub fn is_focus_visible(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new(PAD_FOCUS_VISIBLE_ID)).unwrap_or(false))
}

fn set_ctx_focus_visible(ctx: &egui::Context, visible: bool) {
    ctx.data_mut(|d| d.insert_temp(Id::new(PAD_FOCUS_VISIBLE_ID), visible));
}

/// Marks that an in-UI modal dialog is actively open on the current frame.
pub fn record_active_dialog(ctx: &egui::Context) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(Id::new(ACTIVE_DIALOG_FRAME_ID), frame));
}

/// Clears the active in-UI modal dialog marker immediately when a dialog closes.
pub fn clear_active_dialog(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<u64>(Id::new(ACTIVE_DIALOG_FRAME_ID)));
}

fn is_dialog_active_prev_frame(ctx: &egui::Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(Id::new(ACTIVE_DIALOG_FRAME_ID)))
        .is_some_and(|recorded| frame.saturating_sub(recorded) <= 1)
}

fn is_dialog_active_this_frame(ctx: &egui::Context) -> bool {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(Id::new(ACTIVE_DIALOG_FRAME_ID))) == Some(frame)
}

fn load_settings_nav_meta(ctx: &egui::Context) -> Option<SettingsNavMeta> {
    ctx.data(|d| d.get_temp::<SettingsNavMeta>(Id::new(SETTINGS_NAV_META_ID)))
}

fn active_open_popup_layer(ctx: &egui::Context) -> Option<egui::LayerId> {
    let layers: Vec<egui::LayerId> = ctx.memory(|m| {
        m.layer_ids()
            .filter(|l| l.order == egui::Order::Foreground)
            .collect()
    });
    layers
        .into_iter()
        .filter(|l| egui::Popup::is_id_open(ctx, l.id))
        .last()
}

fn is_popup_container_widget(id: Id, popup_layer: egui::LayerId) -> bool {
    id == popup_layer.id || id == popup_layer.id.with("move")
}

fn strip_key_events(events: &mut Vec<Event>, target_key: Key) -> bool {
    let mut removed = false;
    events.retain(|ev| match ev {
        Event::Key { key, .. } if *key == target_key => {
            removed = true;
            false
        }
        _ => true,
    });
    removed
}

/// Per-GUI focus, popup-restoration, scroll-tracking, and highlight-ring state driven by
/// [`PadNavigator`]. Kept cleanly decoupled from `winit` so it can be unit-tested headlessly.
#[derive(Debug, Default)]
pub struct PadFocusState {
    pending_events: Vec<Event>,
    pending_scroll_delta: f32,
    pending_tip_toggle: bool,
    focus_visible: bool,
    needs_initial_focus: bool,
    initial_focus_wait_frames: u8,
    needs_popup_initial_focus: bool,
    popup_focus_entered: bool,
    was_popup_open: bool,
    pre_popup_focus: Option<Id>,
    last_popup_focused: Option<Id>,
    last_focused: Option<Id>,
    pending_vert_check: Option<(VertDir, Id)>,
    pending_generic_scroll_check: Option<(VertDir, Id, Id)>,
    active_settings_tab: Option<usize>,
}

impl PadFocusState {
    pub fn queue_events(&mut self, events: impl IntoIterator<Item = Event>) {
        self.pending_events.extend(events);
    }

    pub fn queue_scroll_delta(&mut self, delta: f32) {
        if delta.is_finite() && delta != 0.0 {
            self.pending_scroll_delta += delta;
        }
    }

    /// Queues a Tip button press for the focused Settings row's hint card.
    pub fn queue_tip_toggle(&mut self) {
        self.pending_tip_toggle = true;
    }

    pub fn set_focus_visible(&mut self, visible: bool) {
        self.focus_visible = visible;
        if !visible {
            self.needs_initial_focus = false;
            self.initial_focus_wait_frames = 0;
            self.needs_popup_initial_focus = false;
            self.popup_focus_entered = false;
            self.last_popup_focused = None;
            self.pending_vert_check = None;
            self.pending_generic_scroll_check = None;
            self.pending_scroll_delta = 0.0;
            self.pending_tip_toggle = false;
        }
    }

    pub fn is_focus_visible(&self) -> bool {
        self.focus_visible
    }

    pub fn set_active_settings_tab(&mut self, tab_index: Option<usize>) {
        self.active_settings_tab = tab_index;
    }

    /// Clears stale widget focus and requests that the first focusable widget receive focus
    /// as soon as the newly shown window/tab becomes interactable.
    pub fn request_initial_focus(&mut self, ctx: &egui::Context) {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        self.needs_initial_focus = true;
        self.initial_focus_wait_frames = 0;
        self.needs_popup_initial_focus = false;
        self.popup_focus_entered = false;
        self.last_popup_focused = None;
        self.focus_visible = true;
        set_ctx_focus_visible(ctx, true);
        self.last_focused = None;
        self.pending_vert_check = None;
        self.pending_generic_scroll_check = None;
        self.pending_scroll_delta = 0.0;
        ctx.request_repaint();
    }

    /// Resets all controller focus state and closes any open egui popups when the overlay closes.
    pub fn clear(&mut self, ctx: &egui::Context) {
        self.pending_events.clear();
        self.pending_scroll_delta = 0.0;
        self.pending_tip_toggle = false;
        set_row_tip_pinned(ctx, None);
        clear_active_dialog(ctx);
        self.focus_visible = false;
        set_ctx_focus_visible(ctx, false);
        self.needs_initial_focus = false;
        self.initial_focus_wait_frames = 0;
        self.needs_popup_initial_focus = false;
        self.popup_focus_entered = false;
        self.was_popup_open = false;
        self.pre_popup_focus = None;
        self.last_popup_focused = None;
        self.last_focused = None;
        self.pending_vert_check = None;
        self.pending_generic_scroll_check = None;
        self.active_settings_tab = None;
        clear_active_scrolls(ctx);
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        egui::Popup::close_all(ctx);
    }

    /// Appends queued synthetic controller navigation events (plus initial-focus placement
    /// for newly opened overlays/popups and deterministic Settings zone transitions) into
    /// `raw_input.events`.
    pub fn inject_into_raw_input(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        set_ctx_focus_visible(ctx, self.focus_visible);
        if !self.focus_visible {
            self.pending_tip_toggle = false;
            set_row_tip_pinned(ctx, None);
        }
        let open_popup = active_open_popup_layer(ctx);
        let popup_open = open_popup.is_some() || egui::Popup::is_any_open(ctx);
        let dialog_open = is_dialog_active_prev_frame(ctx);
        let active_scrolls = load_active_scrolls(ctx);
        clear_active_scrolls(ctx);
        if std::mem::take(&mut self.pending_tip_toggle) && !dialog_open && self.focus_visible {
            ctx.data_mut(|d| d.insert_temp(Id::new(ROW_TIP_PRESS_ID), true));
            ctx.request_repaint();
        }

        // Apply Right Stick analog scroll to the topmost active modal's ScrollArea.
        let scroll_delta = std::mem::take(&mut self.pending_scroll_delta);
        if !popup_open && !dialog_open && scroll_delta.abs() > 0.01 {
            let focused_layer = ctx
                .memory(|m| m.focused())
                .and_then(|id| ctx.read_response(id))
                .map(|r| r.layer_id);
            if let Some(entry) = find_target_scroll_entry(ctx, &active_scrolls, focused_layer) {
                let max_offset = entry.max_offset();
                if max_offset > 0.5 {
                    if let Some(mut st) = egui::scroll_area::State::load(ctx, entry.scroll_id) {
                        let next_y = (st.offset.y + scroll_delta).clamp(0.0, max_offset);
                        if (next_y - st.offset.y).abs() > 0.01 {
                            st.offset.y = next_y;
                            st.store(ctx, entry.scroll_id);
                            ctx.request_repaint();
                        }
                    }
                }
            }
        }

        // Apply post-`end_pass` Settings vertical guard from the previous frame's ArrowUp/ArrowDown
        // (egui's `find_widget_in_direction` runs during `end_pass`, after `post_frame`).
        if !popup_open && !dialog_open && self.focus_visible {
            if let (Some((dir, prev_id)), Some(active_tab), Some(meta)) =
                (self.pending_vert_check.take(), self.active_settings_tab, load_settings_nav_meta(ctx))
            {
                if meta.tab_index == active_tab {
                    let curr = ctx.memory(|m| m.focused());
                    if let Some(override_id) =
                        resolve_settings_vert_fallback(ctx, &meta, dir, prev_id, curr)
                    {
                        ctx.memory_mut(|m| m.request_focus(override_id));
                        ctx.request_repaint();
                    }
                }
            }
            if let Some((dir, prev_id, scroll_id)) = self.pending_generic_scroll_check.take() {
                if let Some(entry) = active_scrolls.iter().find(|e| e.scroll_id == scroll_id) {
                    let max_offset = entry.max_offset();
                    if max_offset > 1.0 {
                        if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                            let curr = ctx.memory(|m| m.focused());
                            let curr_rect = curr.and_then(|id| ctx.read_response(id)).map(|r| r.rect);
                            match dir {
                                VertDir::Down if st.offset.y < max_offset - 1.5 => {
                                    let stuck_or_jumped_below = curr == Some(prev_id)
                                        || curr.is_none()
                                        || curr_rect.is_some_and(|r| r.min.y >= entry.viewport_rect.max.y - 2.0);
                                    if stuck_or_jumped_below {
                                        st.offset.y = (st.offset.y + PAD_SCROLL_STEP).min(max_offset);
                                        st.store(ctx, scroll_id);
                                        ctx.memory_mut(|m| m.request_focus(prev_id));
                                        ctx.request_repaint();
                                    }
                                }
                                VertDir::Up if st.offset.y > 1.5 => {
                                    let stuck_or_jumped_above = curr == Some(prev_id)
                                        || curr.is_none()
                                        || curr_rect.is_some_and(|r| r.max.y <= entry.viewport_rect.min.y + 2.0);
                                    if stuck_or_jumped_above {
                                        st.offset.y = (st.offset.y - PAD_SCROLL_STEP).max(0.0);
                                        st.store(ctx, scroll_id);
                                        ctx.memory_mut(|m| m.request_focus(prev_id));
                                        ctx.request_repaint();
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        } else {
            self.pending_vert_check = None;
            self.pending_generic_scroll_check = None;
        }

        let currently_focused = ctx.memory(|m| m.focused());

        // Inside an open popup, translate any stray ArrowUp/ArrowDown into Shift+Tab/Tab so focus
        // stays strictly trapped inside the modal popup layer (even if queued directly in tests).
        if popup_open && self.focus_visible {
            for ev in &mut self.pending_events {
                if let Event::Key { key, physical_key, modifiers, .. } = ev {
                    match *key {
                        Key::ArrowDown => {
                            *key = Key::Tab;
                            *physical_key = Some(Key::Tab);
                            *modifiers = Modifiers::NONE;
                        }
                        Key::ArrowUp => {
                            *key = Key::Tab;
                            *physical_key = Some(Key::Tab);
                            *modifiers = Modifiers::SHIFT;
                        }
                        _ => {}
                    }
                }
            }
        }

        // Handle clean Settings Tab-Bar <-> Content <-> Back transitions AND ScrollArea continuation
        // past the first/last focusable element so the user can always reach 0% top and 100% bottom.
        if !popup_open && !dialog_open && self.focus_visible {
            let has_down = self.pending_events.iter().any(|ev| {
                matches!(ev, Event::Key { key: Key::ArrowDown, pressed: true, .. })
            });
            let has_up = self.pending_events.iter().any(|ev| {
                matches!(ev, Event::Key { key: Key::ArrowUp, pressed: true, .. })
            });
            let curr_resp = currently_focused.and_then(|id| ctx.read_response(id));
            let in_settings_window = self.active_settings_tab.is_some()
                && curr_resp
                    .as_ref()
                    .is_some_and(|r| r.layer_id.id == Id::new("kiu options"));

            if in_settings_window {
                if let (Some(active_tab), Some(meta), Some(curr)) =
                    (self.active_settings_tab, load_settings_nav_meta(ctx), currently_focused)
                {
                    if meta.tab_index == active_tab {
                        if has_down && meta.tab_ids.contains(&curr) {
                            if let Some(&first_row) = meta.row_ids.first() {
                                strip_key_events(&mut self.pending_events, Key::ArrowDown);
                                ctx.memory_mut(|m| m.request_focus(first_row));
                                if let Some(scroll_id) = meta.scroll_id {
                                    if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                                        st.offset.y = 0.0;
                                        st.store(ctx, scroll_id);
                                    }
                                }
                                ctx.request_repaint();
                            }
                        } else if has_up && meta.back_id == Some(curr) {
                            // If scrolled deep into trailing non-focusable content (so the last
                            // focusable row is scrolled above the viewport), scroll back up first;
                            // otherwise jump directly onto the last focusable row.
                            let mut scrolled_up = false;
                            if let (Some(scroll_id), Some(scroll_rect), Some(&last_row)) =
                                (meta.scroll_id, meta.scroll_rect, meta.row_ids.last())
                            {
                                let last_above = ctx
                                    .read_response(last_row)
                                    .is_some_and(|r| r.rect.max.y < scroll_rect.min.y + 4.0);
                                if last_above {
                                    if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                                        if st.offset.y > 1.5 {
                                            strip_key_events(&mut self.pending_events, Key::ArrowUp);
                                            st.offset.y = (st.offset.y - PAD_SCROLL_STEP).max(0.0);
                                            st.store(ctx, scroll_id);
                                            ctx.request_repaint();
                                            scrolled_up = true;
                                        }
                                    }
                                }
                            }
                            if !scrolled_up {
                                if let Some(&last_row) = meta.row_ids.last() {
                                    strip_key_events(&mut self.pending_events, Key::ArrowUp);
                                    ctx.memory_mut(|m| m.request_focus(last_row));
                                    ctx.request_repaint();
                                }
                            }
                        } else if has_down {
                            self.pending_vert_check = Some((VertDir::Down, curr));
                            ctx.request_repaint();
                        } else if has_up {
                            self.pending_vert_check = Some((VertDir::Up, curr));
                            ctx.request_repaint();
                        }
                    }
                }
            } else if let (Some(curr), Some(resp)) = (currently_focused, curr_resp) {
                if has_down || has_up {
                    if let Some(entry) = find_target_scroll_entry(ctx, &active_scrolls, Some(resp.layer_id)) {
                        let max_offset = entry.max_offset();
                        if max_offset > 1.0 {
                            let is_footer_btn = resp.rect.min.y >= entry.viewport_rect.max.y - 2.0;
                            if is_footer_btn {
                                if let Some(mut st) = egui::scroll_area::State::load(ctx, entry.scroll_id) {
                                    if has_down && st.offset.y < max_offset - 1.5 {
                                        strip_key_events(&mut self.pending_events, Key::ArrowDown);
                                        st.offset.y = (st.offset.y + PAD_SCROLL_STEP).min(max_offset);
                                        st.store(ctx, entry.scroll_id);
                                        ctx.request_repaint();
                                    } else if has_up && st.offset.y > 1.5 {
                                        strip_key_events(&mut self.pending_events, Key::ArrowUp);
                                        st.offset.y = (st.offset.y - PAD_SCROLL_STEP).max(0.0);
                                        st.store(ctx, entry.scroll_id);
                                        ctx.request_repaint();
                                    }
                                }
                            } else if has_down {
                                self.pending_generic_scroll_check = Some((VertDir::Down, curr, entry.scroll_id));
                                ctx.request_repaint();
                            } else if has_up {
                                self.pending_generic_scroll_check = Some((VertDir::Up, curr, entry.scroll_id));
                                ctx.request_repaint();
                            }
                        }
                    }
                }
            }
        }

        let had_events = !self.pending_events.is_empty();
        if had_events {
            // Shift+Tab inside egui defers focus by one frame via `id_next_frame`; request repaint
            // so the newly focused item renders immediately.
            if self.pending_events.iter().any(|ev| {
                matches!(ev, Event::Key { key: Key::Tab, modifiers, .. } if modifiers.shift)
            }) {
                ctx.request_repaint();
            }
            raw_input.events.append(&mut self.pending_events);
        }

        let focused_now = ctx.memory(|m| m.focused());
        if popup_open && self.focus_visible {
            // `Popup::new` registers its outer container `Area` (`popup_layer.id`) with
            // `Sense::click()` before its items. Never leave controller focus parked on the
            // invisible popup background:
            // - If we already entered the popup's items (e.g. user pressed Up / Shift+Tab from
            //   item 0 and wrapped onto `popup_layer.id`), clamp cleanly back to the item.
            // - Otherwise (just opened), advance one `Tab` past `popup_layer.id` onto item 0.
            if let Some(popup_layer) = open_popup {
                if focused_now.is_some_and(|id| is_popup_container_widget(id, popup_layer)) {
                    if self.popup_focus_entered {
                        if let Some(last_item) = self.last_popup_focused {
                            ctx.memory_mut(|m| m.request_focus(last_item));
                            ctx.request_repaint();
                        }
                    } else if !had_events {
                        raw_input.events.extend(key_tap_events(Key::Tab, Modifiers::NONE));
                        ctx.request_repaint();
                    }
                    return;
                }
            }
            if self.needs_popup_initial_focus && focused_now.is_none() && !had_events {
                raw_input.events.extend(key_tap_events(Key::Tab, Modifiers::NONE));
                ctx.request_repaint();
            }
            return;
        }

        if focused_now.is_some() {
            self.needs_initial_focus = false;
            self.initial_focus_wait_frames = 0;
        } else if (self.needs_initial_focus || self.focus_visible) && !had_events {
            // In Settings, land initial focus directly on the first setting control of the active tab
            // (not on the first tab button in the top bar) once the tab's content has rendered.
            if !dialog_open {
                if let Some(active_tab) = self.active_settings_tab {
                    if let Some(meta) = load_settings_nav_meta(ctx) {
                        if meta.tab_index == active_tab {
                            if let Some(&first_row) = meta.row_ids.first() {
                                if ctx.read_response(first_row).is_some_and(|r| r.enabled() && r.sense.is_focusable()) {
                                    ctx.memory_mut(|m| m.request_focus(first_row));
                                    self.needs_initial_focus = false;
                                    self.initial_focus_wait_frames = 0;
                                    ctx.request_repaint();
                                    return;
                                }
                            }
                        }
                    }
                    if self.initial_focus_wait_frames < 4 {
                        self.initial_focus_wait_frames += 1;
                        ctx.request_repaint();
                        return;
                    }
                }
            }
            raw_input.events.extend(key_tap_events(Key::Tab, Modifiers::NONE));
        }
    }

    /// Runs at the end of the egui pass (inside `Context::run_ui`) to:
    /// - trap controller focus strictly inside open ComboBox popups and auto-close on Confirm,
    /// - restore ComboBox anchor focus when a popup closes via Confirm or Cancel,
    /// - scroll newly focused widgets into view (`scroll_to_me` + Settings `ScrollArea` offset),
    /// - paint a filled interior glow + high-contrast Kid Icarus focus ring around the focused widget.
    pub fn post_frame(&mut self, ctx: &egui::Context) {
        set_ctx_focus_visible(ctx, self.focus_visible);
        let open_popup = active_open_popup_layer(ctx);
        let mut popup_open = open_popup.is_some() || egui::Popup::is_any_open(ctx);
        let dialog_open = is_dialog_active_this_frame(ctx);
        let mut focused = ctx.memory(|m| m.focused());

        // A Tip press no row took is dropped, and a row's hint card closes once focus leaves it
        // (or when controller mode ends / a modal dialog opens).
        ctx.data_mut(|d| d.remove::<bool>(Id::new(ROW_TIP_PRESS_ID)));
        if !self.focus_visible || dialog_open || row_tip_pinned(ctx).is_some_and(|id| Some(id) != focused) {
            set_row_tip_pinned(ctx, None);
        }

        if popup_open && !self.was_popup_open {
            // Popup just opened: remember the ComboBox anchor and trap focus inside the popup layer.
            self.pre_popup_focus = focused.or(self.last_focused);
            self.popup_focus_entered = false;
            self.last_popup_focused = None;
            if self.focus_visible {
                if let Some(popup_layer) = open_popup {
                    ctx.memory_mut(|m| {
                        m.set_modal_layer(popup_layer);
                        if let Some(id) = focused {
                            m.surrender_focus(id);
                        }
                    });
                    focused = None;
                    self.needs_popup_initial_focus = true;
                    ctx.request_repaint();
                }
            }
        } else if popup_open && self.was_popup_open {
            if self.focus_visible {
                if let Some(popup_layer) = open_popup {
                    let focused_on_popup_bg =
                        focused.is_some_and(|id| is_popup_container_widget(id, popup_layer));
                    let focused_in_popup_item = !focused_on_popup_bg
                        && focused
                            .and_then(|id| ctx.read_response(id))
                            .is_some_and(|r| r.layer_id == popup_layer);
                    if self.popup_focus_entered && focused_in_popup_item && ctx.input(|i| i.key_pressed(Key::Enter)) {
                        // Confirming an item inside a ComboBox popup via controller Enter already fired
                        // `selectable_value`'s `.clicked()` this frame; close the popup cleanly and
                        // return focus to the ComboBox anchor button.
                        egui::Popup::close_all(ctx);
                        popup_open = false;
                        self.popup_focus_entered = false;
                        self.needs_popup_initial_focus = false;
                        self.last_popup_focused = None;
                        let prev = self.pre_popup_focus.take();
                        if !dialog_open {
                            if let Some(prev) = prev {
                                ctx.memory_mut(|m| m.request_focus(prev));
                                focused = Some(prev);
                            }
                        }
                        ctx.request_repaint();
                    } else {
                        ctx.memory_mut(|m| m.set_modal_layer(popup_layer));
                        if focused_in_popup_item {
                            self.popup_focus_entered = true;
                            self.needs_popup_initial_focus = false;
                            self.last_popup_focused = focused;
                        } else if focused_on_popup_bg {
                            if self.popup_focus_entered {
                                // Shift+Tab from item 0 landed on the popup container Area; clamp
                                // cleanly back onto item 0 so Up at the top never leaves item 0!
                                if let Some(last_item) = self.last_popup_focused {
                                    ctx.memory_mut(|m| m.request_focus(last_item));
                                    focused = Some(last_item);
                                }
                            } else {
                                // First Tab landed on the popup container Area; next frame's
                                // `inject_into_raw_input` advances one Tab directly onto item 0.
                                self.needs_popup_initial_focus = true;
                            }
                            ctx.request_repaint();
                        } else if self.popup_focus_entered && focused.is_none() {
                            // Tab past the bottom of the dropdown cleared focus; clamp cleanly on
                            // the last focused popup item rather than dropping focus or exiting!
                            if let Some(last_item) = self.last_popup_focused {
                                ctx.memory_mut(|m| m.request_focus(last_item));
                                focused = Some(last_item);
                                ctx.request_repaint();
                            } else {
                                self.needs_popup_initial_focus = true;
                                ctx.request_repaint();
                            }
                        } else {
                            if let Some(id) = focused {
                                ctx.memory_mut(|m| m.surrender_focus(id));
                                focused = None;
                            }
                            self.needs_popup_initial_focus = true;
                            ctx.request_repaint();
                        }
                    }
                }
            }
        } else if !popup_open && self.was_popup_open {
            self.popup_focus_entered = false;
            self.needs_popup_initial_focus = false;
            self.last_popup_focused = None;
            let prev = self.pre_popup_focus.take();
            if !dialog_open {
                if let Some(prev) = prev {
                    if self.focus_visible || focused.is_none() {
                        ctx.memory_mut(|m| m.request_focus(prev));
                        focused = Some(prev);
                        ctx.request_repaint();
                    }
                }
            }
        }
        self.was_popup_open = popup_open;

        // When Multiplayer modal is open (and no dropdown popup is open), trap focus inside it so
        // controller navigation never escapes to the dimmed Pause menu underneath.
        if !popup_open && self.focus_visible {
            let mp_layer = egui::LayerId::new(egui::Order::Middle, Id::new("kiu_multiplayer_modal"));
            if ctx.memory(|m| m.areas().is_visible(&mp_layer)) {
                ctx.memory_mut(|m| m.set_modal_layer(mp_layer));
            }
        }

        if focused.is_some() {
            self.needs_initial_focus = false;
        }

        let focus_changed = focused != self.last_focused;
        self.last_focused = focused;

        if !self.focus_visible {
            return;
        }
        let Some(focused_id) = focused else {
            return;
        };
        if let Some(resp) = ctx.read_response(focused_id) {
            if focus_changed {
                resp.scroll_to_me(None);
                if let Some(tab_idx) = self.active_settings_tab {
                    scroll_kiu_settings_into_view(ctx, tab_idx, &resp);
                }
                ctx.request_repaint();
            }
            paint_pad_focus_ring(ctx, &resp);
        }
    }
}

/// Picks the best visible scrollable `ScrollArea` to target for controller scrolling:
/// prefers a scroll area on `preferred_layer` (if any), falling back to the topmost visible
/// scroll area that has overflow (`max_offset > 0.5`).
fn find_target_scroll_entry(
    ctx: &egui::Context,
    scrolls: &[ActiveScrollEntry],
    preferred_layer: Option<egui::LayerId>,
) -> Option<ActiveScrollEntry> {
    if let Some(layer) = preferred_layer {
        if let Some(&entry) = scrolls
            .iter()
            .rev()
            .find(|e| e.layer_id == layer && e.max_offset() > 0.5)
        {
            return Some(entry);
        }
    }
    scrolls
        .iter()
        .rev()
        .find(|e| e.max_offset() > 0.5 && ctx.memory(|m| m.areas().is_visible(&e.layer_id)))
        .copied()
}

/// Computes the maximum vertical scroll offset for the active Settings `ScrollArea`, if known.
fn settings_scroll_max_offset(meta: &SettingsNavMeta) -> Option<(Id, f32)> {
    let scroll_id = meta.scroll_id?;
    let scroll_rect = meta.scroll_rect?;
    let content_size = meta.scroll_content_size?;
    Some((scroll_id, (content_size.y - scroll_rect.height()).max(0.0)))
}

/// Ensures vertical navigation inside Settings never skips narrow rows (e.g. Checkboxes),
/// never gets stuck on horizontally offset buttons (e.g. `[Clear]`), never jumps prematurely
/// to the pinned `← Back` button while scrolled rows or trailing content still lie below,
/// and lets pressing Down/Up scroll all the way to 100% bottom / 0% top.
fn resolve_settings_vert_fallback(
    ctx: &egui::Context,
    meta: &SettingsNavMeta,
    dir: VertDir,
    prev_id: Id,
    curr_focused: Option<Id>,
) -> Option<Id> {
    let prev_resp = ctx.read_response(prev_id)?;
    if prev_resp.layer_id.id != Id::new("kiu options") {
        return None;
    }
    let prev_rect = prev_resp.rect;

    let rows: Vec<(Id, egui::Rect)> = meta
        .row_ids
        .iter()
        .filter_map(|&id| {
            let r = ctx.read_response(id)?;
            if r.enabled() && r.sense.is_focusable() {
                Some((id, r.rect))
            } else {
                None
            }
        })
        .collect();

    match dir {
        VertDir::Down => {
            let next_row = rows
                .iter()
                .filter(|(_, r)| r.min.y > prev_rect.center().y + 4.0)
                .min_by(|a, b| a.1.min.y.total_cmp(&b.1.min.y))
                .copied();

            // 1. Prevent premature jump to Back footer while rows or remaining scroll content exist below.
            if curr_focused == meta.back_id {
                if let Some((next_id, _)) = next_row {
                    return Some(next_id);
                }
                if let Some((scroll_id, max_offset)) = settings_scroll_max_offset(meta) {
                    if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                        if st.offset.y < max_offset - 1.5 {
                            st.offset.y = (st.offset.y + PAD_SCROLL_STEP).min(max_offset);
                            st.store(ctx, scroll_id);
                            return Some(prev_id);
                        }
                    }
                }
                return None;
            }
            // 2. If focus stayed stuck on prev_id (cone miss or last row with trailing content),
            //    advance to next row, keep scrolling to 100% bottom, or move to Back.
            if curr_focused == Some(prev_id) || curr_focused.is_none() {
                if let Some((next_id, _)) = next_row {
                    return Some(next_id);
                }
                if let Some((scroll_id, max_offset)) = settings_scroll_max_offset(meta) {
                    if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                        if st.offset.y < max_offset - 1.5 {
                            st.offset.y = (st.offset.y + PAD_SCROLL_STEP).min(max_offset);
                            st.store(ctx, scroll_id);
                            return Some(prev_id);
                        }
                    }
                }
                if meta.back_id.is_some_and(|b| b != prev_id) {
                    return meta.back_id;
                }
                return None;
            }
            // 3. If egui jumped over an intermediate row (e.g. from a right-hand button past a narrow Checkbox),
            //    snap to the intermediate row instead.
            if let (Some((next_id, next_rect)), Some(curr_id)) = (next_row, curr_focused) {
                if curr_id != next_id {
                    if let Some(curr_resp) = ctx.read_response(curr_id) {
                        if curr_resp.rect.min.y > next_rect.max.y + 4.0 {
                            return Some(next_id);
                        }
                    }
                }
            }
            None
        }
        VertDir::Up => {
            let prev_row = rows
                .iter()
                .filter(|(_, r)| r.max.y < prev_rect.center().y - 4.0)
                .max_by(|a, b| a.1.max.y.total_cmp(&b.1.max.y))
                .copied();

            // 1. Prevent jumping to the top Tab Bar while scrolled rows or top content still exist above.
            if curr_focused.is_some_and(|id| meta.tab_ids.contains(&id)) {
                if let Some((up_id, _)) = prev_row {
                    return Some(up_id);
                }
                if let Some((scroll_id, _)) = settings_scroll_max_offset(meta) {
                    if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                        if st.offset.y > 1.5 {
                            st.offset.y = (st.offset.y - PAD_SCROLL_STEP).max(0.0);
                            st.store(ctx, scroll_id);
                            return Some(prev_id);
                        }
                    }
                }
                // Snap cleanly to the active tab button instead of an arbitrary horizontal tab.
                if let Some(active_tab) = meta.active_tab_id {
                    if curr_focused != Some(active_tab) {
                        return Some(active_tab);
                    }
                }
                return None;
            }
            // 2. If focus stayed stuck on prev_id (cone miss or top header still scrolled off),
            //    move to previous row, scroll to 0% top, or jump to active tab.
            if curr_focused == Some(prev_id) || curr_focused.is_none() {
                if let Some((up_id, _)) = prev_row {
                    return Some(up_id);
                }
                if !meta.tab_ids.contains(&prev_id) {
                    if let Some((scroll_id, _)) = settings_scroll_max_offset(meta) {
                        if let Some(mut st) = egui::scroll_area::State::load(ctx, scroll_id) {
                            if st.offset.y > 1.5 {
                                st.offset.y = (st.offset.y - PAD_SCROLL_STEP).max(0.0);
                                st.store(ctx, scroll_id);
                                return Some(prev_id);
                            }
                        }
                    }
                    return meta.active_tab_id;
                }
                return None;
            }
            // 3. If egui jumped over an intermediate row going upward, snap to it instead.
            if let (Some((up_id, up_rect)), Some(curr_id)) = (prev_row, curr_focused) {
                if curr_id != up_id {
                    if let Some(curr_resp) = ctx.read_response(curr_id) {
                        if curr_resp.rect.max.y < up_rect.min.y - 4.0 {
                            return Some(up_id);
                        }
                    }
                }
            }
            None
        }
    }
}

/// Computes the deterministic egui `Id` of `kiu_options.rs`'s `ScrollArea` for `tab_index`.
fn kiu_settings_scroll_id(tab_index: usize) -> Id {
    // `Window::new("Settings").id(Id::new("kiu options")).title_bar(false)` nests 4 anonymous
    // child UIs (`window_frame` -> `resize` -> `collapsing` -> `Frame::NONE`) before calling
    // `ScrollArea::vertical().id_salt(("kiu_settings_scroll", tab_index))`.
    let mut id = Id::new("kiu options");
    for _ in 0..4 {
        id = id.with(egui::IdSalt::new("child"));
    }
    id.with(egui::IdSalt::new(("kiu_settings_scroll", tab_index)))
}

/// Adjusts the KIU Settings `ScrollArea` offset when controller focus moves to a widget that
/// lies above, below, or near the edge of the visible scroll viewport, and snaps cleanly to
/// 0% top / 100% bottom when landing on the first or last focusable row (so top section headers
/// and trailing hint/footer text are never clipped off).
fn scroll_kiu_settings_into_view(ctx: &egui::Context, tab_index: usize, resp: &egui::Response) {
    // Only scroll widgets living inside the `kiu options` window (not popups or Pause).
    if resp.layer_id.id != Id::new("kiu options") {
        return;
    }
    let meta = load_settings_nav_meta(ctx).filter(|m| m.tab_index == tab_index);
    if let Some(m) = &meta {
        if m.tab_ids.contains(&resp.id) || m.back_id == Some(resp.id) {
            return;
        }
    }

    let scroll_id = meta
        .as_ref()
        .and_then(|m| m.scroll_id)
        .unwrap_or_else(|| kiu_settings_scroll_id(tab_index));
    let Some(mut state) = egui::scroll_area::State::load(ctx, scroll_id) else {
        return;
    };

    let (viewport_top, viewport_bottom) = if let Some(sr) = meta.as_ref().and_then(|m| m.scroll_rect) {
        (sr.min.y, sr.max.y)
    } else {
        let Some(window_rect) = ctx.memory(|m| m.area_rect(Id::new("kiu options"))) else {
            return;
        };
        (window_rect.min.y + 108.0, window_rect.max.y - 96.0)
    };
    if viewport_bottom <= viewport_top {
        return;
    }

    let max_offset = meta
        .as_ref()
        .and_then(|m| m.scroll_content_size)
        .map(|cs| (cs.y - (viewport_bottom - viewport_top)).max(0.0));

    let rect = resp.rect;
    const PAD: f32 = 20.0;
    let orig_offset = state.offset.y;
    let mut new_offset = orig_offset;

    if rect.min.y < viewport_top + PAD {
        let delta = (viewport_top + PAD) - rect.min.y;
        new_offset = (orig_offset - delta).max(0.0);
    } else if rect.max.y > viewport_bottom - PAD {
        let delta = rect.max.y - (viewport_bottom - PAD);
        new_offset = orig_offset + delta;
    }

    // If this is the first or last focusable row in the tab, snap cleanly to the very top (0.0)
    // or very bottom (`max_offset`) whenever doing so keeps the focused row comfortably on-screen.
    if let Some(m) = &meta {
        let is_first = m.row_ids.first() == Some(&resp.id);
        let is_last = m.row_ids.last() == Some(&resp.id);
        if is_first && orig_offset > 0.0 {
            let final_max_y = rect.max.y + orig_offset;
            if final_max_y <= viewport_bottom - 8.0 {
                new_offset = 0.0;
            }
        } else if is_last {
            if let Some(max_off) = max_offset {
                if max_off > 0.0 && new_offset < max_off {
                    let final_min_y = rect.min.y - (max_off - orig_offset);
                    if final_min_y >= viewport_top + 8.0 {
                        new_offset = max_off;
                    }
                }
            }
        }
    }

    if let Some(max_off) = max_offset {
        new_offset = new_offset.clamp(0.0, max_off);
    } else {
        new_offset = new_offset.max(0.0);
    }

    if (new_offset - orig_offset).abs() > 0.01 {
        state.offset.y = new_offset;
        state.store(ctx, scroll_id);
    }
}

/// Paints a translucent warm golden interior fill plus a high-contrast Kid Icarus gold-and-ink
/// focus ring around the focused widget, so both custom widgets (`parchment_button`) and native
/// egui controls (`ComboBox`, dropdown options, `Checkbox`, `Slider`, `Button`) show unmistakable
/// filled selection feedback under controller navigation.
fn paint_pad_focus_ring(ctx: &egui::Context, resp: &egui::Response) {
    if !resp.interact_rect.is_positive() {
        return;
    }
    let ring_rect = resp.rect.expand(2.0);
    let clip = ctx
        .memory(|m| m.area_rect(resp.layer_id.id))
        .unwrap_or_else(|| ctx.content_rect())
        .expand(6.0);
    let painter = ctx.layer_painter(resp.layer_id).with_clip_rect(clip);
    let inner_radius = CornerRadius::same(5);
    let radius = CornerRadius::same(7);

    // Subtle warm Kid Icarus gold interior wash so native buttons, ComboBoxes, and dropdown items
    // visibly fill inside (not just a thin outline) while keeping dark ink text sharp and readable.
    painter.rect_filled(
        resp.rect,
        inner_radius,
        Color32::from_rgba_unmultiplied(247, 201, 72, 62),
    );
    // Crisp dark ink outer halo + bright Kid Icarus gold ring so it stands out on both
    // light cream parchment and crimson primary buttons.
    painter.rect_stroke(
        ring_rect.expand(1.2),
        radius,
        Stroke::new(1.4, Color32::from_rgb(31, 25, 22)),
        StrokeKind::Outside,
    );
    painter.rect_stroke(
        ring_rect,
        radius,
        Stroke::new(2.4, Color32::from_rgb(247, 201, 72)),
        StrokeKind::Outside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menus::Menus;
    use crate::settings::Settings;

    fn pressed_keys(events: &[Event]) -> Vec<(Key, Modifiers)> {
        events
            .iter()
            .filter_map(|ev| match ev {
                Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            })
            .collect()
    }

    fn released_keys(events: &[Event]) -> Vec<(Key, Modifiers)> {
        events
            .iter()
            .filter_map(|ev| match ev {
                Event::Key { key, pressed: false, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn select_and_mode_toggle_menu_open_and_close() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();

        // In-game with overlay closed: Select/Mode opens Pause menu and requests initial focus.
        let ctx_in_game = PadNavContext {
            game_running: true,
            kiu_mode: true,
            ..Default::default()
        };
        let open = nav.update(PadNavInput { toggle_menu: true, ..Default::default() }, ctx_in_game, t0);
        assert_eq!(open.commands, vec![PadNavCommand::OpenMenu]);
        assert!(open.reset_focus);
        assert!(open.engaged);

        // From Pause menu: Select/Mode closes overlay cleanly.
        let ctx_pause = PadNavContext {
            game_running: true,
            kiu_mode: true,
            menu_open: true,
            ..Default::default()
        };
        let close = nav.update(PadNavInput { toggle_menu: true, ..Default::default() }, ctx_pause, t0 + Duration::from_millis(50));
        assert_eq!(close.commands, vec![PadNavCommand::CloseAll]);

        // From Settings page inside Pause: Select/Mode closes entire overlay immediately.
        let ctx_settings = PadNavContext {
            game_running: true,
            kiu_mode: true,
            menu_open: true,
            settings_open: true,
            ..Default::default()
        };
        let close_settings = nav.update(
            PadNavInput { toggle_menu: true, ..Default::default() },
            ctx_settings,
            t0 + Duration::from_millis(100),
        );
        assert_eq!(close_settings.commands, vec![PadNavCommand::CloseAll]);

        // Without a running game and with overlay closed: toggle does nothing.
        let ctx_setup = PadNavContext {
            game_running: false,
            kiu_mode: true,
            ..Default::default()
        };
        let noop = nav.update(PadNavInput { toggle_menu: true, ..Default::default() }, ctx_setup, t0 + Duration::from_millis(150));
        assert!(noop.commands.is_empty());
        assert!(noop.events.is_empty());
    }

    #[test]
    fn bumpers_cycle_settings_tabs_and_wrap_cleanly() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();

        // Forward cycle through every SettingsTab variant and wrap back to Graphics.
        let mut tab = SettingsTab::Graphics;
        let expected_forward = [
            SettingsTab::Hud,
            SettingsTab::AudioWindow,
            SettingsTab::Controls,
            SettingsTab::Controller,
            SettingsTab::Mods,
            SettingsTab::System,
            SettingsTab::Community,
            SettingsTab::Graphics,
        ];
        for (i, &want) in expected_forward.iter().enumerate() {
            let out = nav.update(
                PadNavInput { next_tab: true, ..Default::default() },
                PadNavContext {
                    game_running: true,
                    kiu_mode: true,
                    menu_open: true,
                    settings_open: true,
                    current_tab: tab,
                    ..Default::default()
                },
                t0 + Duration::from_millis(i as u64 * 20),
            );
            assert_eq!(out.commands, vec![PadNavCommand::SelectTab { tab: want, dir: 1.0 }]);
            assert!(out.reset_focus);
            tab = want;
        }

        // Backward cycle from Graphics wraps directly to Community, then walks backwards.
        let expected_back = [
            SettingsTab::Community,
            SettingsTab::System,
            SettingsTab::Mods,
            SettingsTab::Controller,
            SettingsTab::Controls,
            SettingsTab::AudioWindow,
            SettingsTab::Hud,
            SettingsTab::Graphics,
        ];
        for (i, &want) in expected_back.iter().enumerate() {
            let out = nav.update(
                PadNavInput { prev_tab: true, ..Default::default() },
                PadNavContext {
                    game_running: true,
                    kiu_mode: true,
                    menu_open: true,
                    settings_open: true,
                    current_tab: tab,
                    ..Default::default()
                },
                t0 + Duration::from_millis(200 + i as u64 * 20),
            );
            assert_eq!(out.commands, vec![PadNavCommand::SelectTab { tab: want, dir: -1.0 }]);
            assert!(out.reset_focus);
            tab = want;
        }

        // Switching tabs while a ComboBox popup is open injects Escape to dismiss it first.
        let out_popup = nav.update(
            PadNavInput { next_tab: true, ..Default::default() },
            PadNavContext {
                settings_open: true,
                popup_open: true,
                current_tab: SettingsTab::Graphics,
                ..Default::default()
            },
            t0 + Duration::from_millis(400),
        );
        assert_eq!(pressed_keys(&out_popup.events), vec![(Key::Escape, Modifiers::NONE)]);
        assert_eq!(out_popup.commands, vec![PadNavCommand::SelectTab { tab: SettingsTab::Hud, dir: 1.0 }]);

        // Pressing L/R on Pause menu jumps straight into Settings!
        let from_pause = nav.update(
            PadNavInput { next_tab: true, ..Default::default() },
            PadNavContext {
                game_running: true,
                kiu_mode: true,
                menu_open: true,
                settings_open: false,
                current_tab: SettingsTab::AudioWindow,
                ..Default::default()
            },
            t0 + Duration::from_millis(500),
        );
        assert_eq!(from_pause.commands, vec![PadNavCommand::OpenSettings(SettingsTab::AudioWindow)]);
        assert!(from_pause.reset_focus);
    }

    #[test]
    fn b_answers_an_open_settings_question_without_closing_anything() {
        let t0 = Instant::now();
        for subwindow_open in [false, true] {
            let mut nav = PadNavigator::new();
            let ctx = PadNavContext {
                menu_open: true,
                settings_open: true,
                subwindow_open,
                dialog_open: true,
                ..Default::default()
            };
            // B: Escape for the question, no close command
            let cancel = nav.update(PadNavInput { cancel: true, ..Default::default() }, ctx, t0);
            assert_eq!(pressed_keys(&cancel.events), vec![(Key::Escape, Modifiers::NONE)]);
            assert!(cancel.commands.is_empty());
            // L / R do not switch tabs under it
            let bumper = nav.update(PadNavInput { next_tab: true, ..Default::default() }, ctx, t0);
            assert!(bumper.commands.is_empty() && bumper.events.is_empty());
            // A and the D-pad work as usual for its buttons
            let confirm = nav.update(PadNavInput { confirm: true, ..Default::default() }, ctx, t0);
            assert_eq!(pressed_keys(&confirm.events), vec![(Key::Enter, Modifiers::NONE)]);
            let right = nav.update(PadNavInput { right: true, ..Default::default() }, ctx, t0);
            assert_eq!(pressed_keys(&right.events), vec![(Key::ArrowRight, Modifiers::NONE)]);
        }
    }

    #[test]
    fn dpad_and_stick_repeat_delay_cadence_and_release_reset() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();
        let ctx = PadNavContext { menu_open: true, settings_open: true, ..Default::default() };

        // Initial press at t=0 fires immediately (ArrowDown) and emits paired press+release.
        let out0 = nav.update(PadNavInput { down: true, ..Default::default() }, ctx, t0);
        assert_eq!(pressed_keys(&out0.events), vec![(Key::ArrowDown, Modifiers::NONE)]);
        assert_eq!(released_keys(&out0.events), vec![(Key::ArrowDown, Modifiers::NONE)]);

        // Still held before 320 ms -> silent.
        let out_wait1 = nav.update(
            PadNavInput { down: true, ..Default::default() },
            ctx,
            t0 + INITIAL_REPEAT_DELAY - Duration::from_millis(1),
        );
        assert!(out_wait1.events.is_empty());

        // Held at 320 ms -> first repeat fires.
        let t1 = t0 + INITIAL_REPEAT_DELAY;
        let out1 = nav.update(PadNavInput { down: true, ..Default::default() }, ctx, t1);
        assert_eq!(pressed_keys(&out1.events), vec![(Key::ArrowDown, Modifiers::NONE)]);

        // Held before +110 ms -> silent.
        let out_wait2 = nav.update(
            PadNavInput { down: true, ..Default::default() },
            ctx,
            t1 + REPEAT_INTERVAL - Duration::from_millis(1),
        );
        assert!(out_wait2.events.is_empty());

        // Held at +110 ms -> second repeat fires.
        let t2 = t1 + REPEAT_INTERVAL;
        let out2 = nav.update(PadNavInput { down: true, ..Default::default() }, ctx, t2);
        assert_eq!(pressed_keys(&out2.events), vec![(Key::ArrowDown, Modifiers::NONE)]);

        // Release resets repeater; re-pressing 10 ms later fires immediately.
        let t3 = t2 + Duration::from_millis(10);
        let out_rel = nav.update(PadNavInput::default(), ctx, t3);
        assert!(out_rel.events.is_empty());

        let t4 = t3 + Duration::from_millis(10);
        let out_refire = nav.update(PadNavInput { down: true, ..Default::default() }, ctx, t4);
        assert_eq!(pressed_keys(&out_refire.events), vec![(Key::ArrowDown, Modifiers::NONE)]);

        // Instant direction reversal (Down -> Up) fires ArrowUp immediately.
        let t5 = t4 + Duration::from_millis(15);
        let out_rev = nav.update(PadNavInput { up: true, ..Default::default() }, ctx, t5);
        assert_eq!(pressed_keys(&out_rev.events), vec![(Key::ArrowUp, Modifiers::NONE)]);

        // Horizontal Left/Right repeat timing works identically with ArrowLeft/ArrowRight.
        let t6 = t5 + Duration::from_millis(20);
        let out_r0 = nav.update(PadNavInput { right: true, ..Default::default() }, ctx, t6);
        assert_eq!(pressed_keys(&out_r0.events), vec![(Key::ArrowRight, Modifiers::NONE)]);
        let out_r_wait = nav.update(
            PadNavInput { right: true, ..Default::default() },
            ctx,
            t6 + Duration::from_millis(200),
        );
        assert!(out_r_wait.events.is_empty());
        let out_r1 = nav.update(
            PadNavInput { right: true, ..Default::default() },
            ctx,
            t6 + INITIAL_REPEAT_DELAY,
        );
        assert_eq!(pressed_keys(&out_r1.events), vec![(Key::ArrowRight, Modifiers::NONE)]);
        let out_l = nav.update(
            PadNavInput { left: true, ..Default::default() },
            ctx,
            t6 + INITIAL_REPEAT_DELAY + Duration::from_millis(10),
        );
        assert_eq!(pressed_keys(&out_l.events), vec![(Key::ArrowLeft, Modifiers::NONE)]);
    }

    #[test]
    fn stick_and_dpad_direction_resolution_respects_threshold_and_dominant_axis() {
        // Below deadzone threshold -> no directions.
        assert_eq!(stick_and_dpad_to_dirs((false, false, false, false), (0.3, -0.4)), (false, false, false, false));

        // Up-positive Left Stick Y maps to Up; slight horizontal drift is suppressed.
        assert_eq!(stick_and_dpad_to_dirs((false, false, false, false), (0.25, 0.85)), (true, false, false, false));
        assert_eq!(stick_and_dpad_to_dirs((false, false, false, false), (-0.20, -0.80)), (false, true, false, false));

        // Horizontal dominant stick maps cleanly to Left/Right without vertical leak.
        assert_eq!(stick_and_dpad_to_dirs((false, false, false, false), (0.90, 0.30)), (false, false, false, true));
        assert_eq!(stick_and_dpad_to_dirs((false, false, false, false), (-0.75, -0.20)), (false, false, true, false));

        // Opposing D-pad + Stick cancels cleanly rather than flickering.
        assert_eq!(stick_and_dpad_to_dirs((true, false, false, false), (0.0, -0.9)), (false, false, false, false));
    }

    #[test]
    fn vertical_navigation_uses_arrow_keys_when_combobox_popup_is_open() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();
        let popup_ctx = PadNavContext {
            settings_open: true,
            popup_open: true,
            ..Default::default()
        };

        let down = nav.update(PadNavInput { down: true, ..Default::default() }, popup_ctx, t0);
        assert_eq!(pressed_keys(&down.events), vec![(Key::Tab, Modifiers::NONE)]);

        let up = nav.update(
            PadNavInput { up: true, ..Default::default() },
            popup_ctx,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(pressed_keys(&up.events), vec![(Key::Tab, Modifiers::SHIFT)]);

        // Horizontal Left/Right are ignored while a dropdown popup is open.
        let side = nav.update(
            PadNavInput { right: true, ..Default::default() },
            popup_ctx,
            t0 + Duration::from_millis(40),
        );
        assert!(side.events.is_empty(), "Left/Right should be suppressed while dropdown popup is open");
    }

    #[test]
    fn confirm_cancel_hierarchy_and_rebinding_suppression() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();

        // Confirm emits Enter.
        let confirm = nav.update(
            PadNavInput { confirm: true, ..Default::default() },
            PadNavContext { menu_open: true, ..Default::default() },
            t0,
        );
        assert_eq!(pressed_keys(&confirm.events), vec![(Key::Enter, Modifiers::NONE)]);
        assert!(confirm.commands.is_empty());

        // Cancel with ComboBox popup open injects Escape only — does NOT close Settings.
        let cancel_popup = nav.update(
            PadNavInput { cancel: true, ..Default::default() },
            PadNavContext { menu_open: true, settings_open: true, popup_open: true, ..Default::default() },
            t0 + Duration::from_millis(20),
        );
        assert_eq!(pressed_keys(&cancel_popup.events), vec![(Key::Escape, Modifiers::NONE)]);
        assert!(cancel_popup.commands.is_empty());

        // Cancel with Settings open (no popup) closes Settings back to Pause and resets focus.
        let cancel_settings = nav.update(
            PadNavInput { cancel: true, ..Default::default() },
            PadNavContext { menu_open: true, settings_open: true, popup_open: false, ..Default::default() },
            t0 + Duration::from_millis(40),
        );
        assert_eq!(pressed_keys(&cancel_settings.events), vec![(Key::Escape, Modifiers::NONE)]);
        assert_eq!(cancel_settings.commands, vec![PadNavCommand::CloseSettings]);
        assert!(cancel_settings.reset_focus);

        // Cancel on Pause menu closes overlay and resumes gameplay.
        let cancel_pause = nav.update(
            PadNavInput { cancel: true, ..Default::default() },
            PadNavContext { game_running: true, menu_open: true, settings_open: false, ..Default::default() },
            t0 + Duration::from_millis(60),
        );
        assert_eq!(cancel_pause.commands, vec![PadNavCommand::CloseAll]);

        // Cancel while keyboard rebinding cancels key rebind without closing Settings.
        let cancel_key_rebind = nav.update(
            PadNavInput { cancel: true, ..Default::default() },
            PadNavContext { settings_open: true, rebinding_key: true, ..Default::default() },
            t0 + Duration::from_millis(80),
        );
        assert_eq!(cancel_key_rebind.commands, vec![PadNavCommand::CancelKeyRebind]);

        // While rebinding a controller button (`rebinding_pad = true`), EVERYTHING is suppressed!
        let suppressed = nav.update(
            PadNavInput {
                up: true,
                right: true,
                confirm: true,
                cancel: true,
                prev_tab: true,
                next_tab: true,
                toggle_menu: true,
                ..Default::default()
            },
            PadNavContext {
                game_running: true,
                kiu_mode: true,
                menu_open: true,
                settings_open: true,
                rebinding_pad: true,
                ..Default::default()
            },
            t0 + Duration::from_millis(100),
        );
        assert!(suppressed.events.is_empty());
        assert!(suppressed.commands.is_empty());
        assert!(!suppressed.engaged);
        assert!(!suppressed.reset_focus);
    }

    #[test]
    fn headless_egui_pause_and_settings_focus_activation_and_scroll() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.menu_open = true;
        let mut settings = Settings::default();
        let mut focus_state = PadFocusState::default();
        focus_state.request_initial_focus(&ctx);
        let empty_slots: [Option<String>; 9] = std::array::from_fn(|_| None);

        // Helper running one frame of Pause + Settings with PadFocusState hooked in.
        let step_frame = |time: f64, menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            let mut actions = Vec::new();
            ctx.run_ui(raw, |ui| {
                actions.extend(menus.game(ui, "Kid Icarus: Uprising", None, true, false, &[], &empty_slots));
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                actions.extend(menus.options(ui.ctx(), settings, None, &mut hud_preview));
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
            actions
        };

        // Settle egui's initial centered Window layout pass so rects are stable, then check focus on "Resume".
        let _ = step_frame(0.0, &mut menus, &mut settings, &mut focus_state);
        let _ = step_frame(0.016, &mut menus, &mut settings, &mut focus_state);
        let _ = step_frame(0.032, &mut menus, &mut settings, &mut focus_state);
        let first_focus = ctx.memory(|m| m.focused());
        assert!(first_focus.is_some(), "expected first Pause button to auto-focus");
        let first_rect = ctx.read_response(first_focus.unwrap()).unwrap().rect;

        // Pressing Down (ArrowDown) moves strictly downward to the Settings/Fullscreen row!
        focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
        let _ = step_frame(0.032, &mut menus, &mut settings, &mut focus_state);
        let second_focus = ctx.memory(|m| m.focused());
        assert!(second_focus.is_some() && second_focus != first_focus, "ArrowDown should move focus from Resume to next row");
        let second_rect = ctx.read_response(second_focus.unwrap()).unwrap().rect;
        assert!(
            second_rect.min.y > first_rect.max.y,
            "ArrowDown must move vertically downward: first={first_focus:?} {first_rect:?} second={second_focus:?} {second_rect:?}"
        );

        // Pressing Down again moves strictly downward to the Save State slot dropdown (NOT sideways to Fullscreen!).
        focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
        let _ = step_frame(0.048, &mut menus, &mut settings, &mut focus_state);
        let third_focus = ctx.memory(|m| m.focused()).unwrap();
        let third_rect = ctx.read_response(third_focus).unwrap().rect;
        assert!(
            third_rect.min.y > second_rect.max.y,
            "second ArrowDown must move to the next vertical row (Save State dropdown), not sideways"
        );

        // Move back up to Settings row, press Left to guarantee we're on Settings, then Confirm (Enter)!
        focus_state.queue_events(key_tap_events(Key::ArrowUp, Modifiers::NONE));
        let _ = step_frame(0.064, &mut menus, &mut settings, &mut focus_state);
        focus_state.queue_events(key_tap_events(Key::ArrowLeft, Modifiers::NONE));
        let _ = step_frame(0.080, &mut menus, &mut settings, &mut focus_state);
        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        let _ = step_frame(0.096, &mut menus, &mut settings, &mut focus_state);
        assert!(menus.settings_open, "Confirming focused Settings button should open Settings");

        // Let the slide-in animation settle with initial focus requested on Settings.
        focus_state.set_active_settings_tab(Some(menus.settings_tab.index()));
        focus_state.request_initial_focus(&ctx);
        for i in 1..=20 {
            let _ = step_frame(0.100 + i as f64 * 0.025, &mut menus, &mut settings, &mut focus_state);
        }
        assert!(ctx.memory(|m| m.focused()).is_some(), "Settings should auto-focus once settled");

        // Verify ArrowDown walks straight down Graphics rows and auto-scrolls the ScrollArea.
        let scroll_id = load_settings_nav_meta(&ctx)
            .and_then(|m| m.scroll_id)
            .unwrap_or_else(|| kiu_settings_scroll_id(SettingsTab::Graphics.index()));
        assert!(
            egui::scroll_area::State::load(&ctx, scroll_id).is_some(),
            "expected kiu_settings_scroll State to exist"
        );
        let mut saw_scrolled = false;
        for i in 0..15 {
            focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
            let _ = step_frame(1.0 + i as f64 * 0.02, &mut menus, &mut settings, &mut focus_state);
            if let Some(st) = egui::scroll_area::State::load(&ctx, scroll_id) {
                if st.offset.y > 0.5 {
                    saw_scrolled = true;
                }
            }
        }
        assert!(saw_scrolled, "expected ArrowDown through Graphics settings to auto-scroll the ScrollArea");
    }

    #[test]
    fn headless_egui_combobox_popup_traps_up_confirms_and_slider_steps() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.settings_open = true;
        menus.settings_tab = SettingsTab::Graphics;
        let mut settings = Settings::default();
        settings.hardware_rasterizer = true;
        let initial_resolution = settings.resolution;

        let mut focus_state = PadFocusState::default();
        focus_state.set_active_settings_tab(Some(SettingsTab::Graphics.index()));
        focus_state.request_initial_focus(&ctx);

        let mut time = 0.0;
        let mut step = |menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            time += 0.02;
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            ctx.run_ui(raw, |ui| {
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                menus.options(ui.ctx(), settings, None, &mut hud_preview);
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
        };

        // Settle initial Settings window: initial focus lands DIRECTLY on the first Graphics control ("Backend" ComboBox)!
        for _ in 0..4 {
            step(&mut menus, &mut settings, &mut focus_state);
        }
        let combo_id = ctx.memory(|m| m.focused()).expect("first Graphics ComboBox should auto-focus directly");

        // Confirm (Enter) opens the ComboBox popup and traps focus inside the popup layer.
        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        step(&mut menus, &mut settings, &mut focus_state);
        step(&mut menus, &mut settings, &mut focus_state);
        assert!(egui::Popup::is_any_open(&ctx), "Enter should open focused ComboBox popup");
        let popup_layer = active_open_popup_layer(&ctx).expect("popup layer should be active");
        let focused_item_0 = ctx.memory(|m| m.focused()).expect("first dropdown item should be focused");
        assert_eq!(
            ctx.read_response(focused_item_0).map(|r| r.layer_id),
            Some(popup_layer),
            "focus must move inside the open dropdown popup"
        );

        // Regression test for issue #67: pressing ArrowUp on item 0 MUST NOT exit the dropdown!
        for _ in 0..3 {
            focus_state.queue_events(key_tap_events(Key::ArrowUp, Modifiers::NONE));
            step(&mut menus, &mut settings, &mut focus_state);
        }
        assert!(egui::Popup::is_any_open(&ctx), "ArrowUp at top of dropdown must NOT close/exit dropdown");
        let still_in_popup = ctx.memory(|m| m.focused()).expect("focus must stay inside popup");
        assert_eq!(
            ctx.read_response(still_in_popup).map(|r| r.layer_id),
            Some(popup_layer),
            "ArrowUp at top of dropdown must stay trapped inside the popup layer"
        );

        // Cancel (Escape) closes the popup and restores focus back to the ComboBox anchor!
        focus_state.queue_events(key_tap_events(Key::Escape, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        step(&mut menus, &mut settings, &mut focus_state);
        assert!(!egui::Popup::is_any_open(&ctx), "Escape should close ComboBox popup");
        assert_eq!(ctx.memory(|m| m.focused()), Some(combo_id), "focus should restore to ComboBox after Cancel");

        // ArrowDown twice: Backend ComboBox -> Hardware 3D rasterizer checkbox -> Internal resolution slider.
        for _ in 0..2 {
            focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
            step(&mut menus, &mut settings, &mut focus_state);
        }
        // One settle frame so egui's Slider installs its horizontal_arrows focus lock filter.
        step(&mut menus, &mut settings, &mut focus_state);
        focus_state.queue_events(key_tap_events(Key::ArrowRight, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        assert_eq!(
            settings.resolution,
            initial_resolution + 1,
            "ArrowRight should increment focused Internal resolution slider by 1"
        );
        focus_state.queue_events(key_tap_events(Key::ArrowLeft, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        assert_eq!(
            settings.resolution,
            initial_resolution,
            "ArrowLeft should decrement focused Internal resolution slider back to initial"
        );
    }

    #[test]
    fn headless_egui_save_state_dropdown_9_slots_controller_selection() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.menu_open = true;
        menus.slot = 1;
        let mut slots: [Option<String>; 9] = std::array::from_fn(|_| None);
        slots[3] = Some("saved 1 minute ago".to_owned());

        let mut focus_state = PadFocusState::default();
        focus_state.request_initial_focus(&ctx);

        let mut time = 0.0;
        let mut step = |menus: &mut Menus, focus: &mut PadFocusState| {
            time += 0.02;
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            ctx.run_ui(raw, |ui| {
                let _ = menus.game(ui, "Kid Icarus: Uprising", None, true, false, &[], &slots);
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
        };

        // Initial focus -> Resume -> Down -> Settings row -> Down -> Save State Slot ComboBox.
        step(&mut menus, &mut focus_state);
        step(&mut menus, &mut focus_state);
        focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
        step(&mut menus, &mut focus_state);
        focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
        step(&mut menus, &mut focus_state);
        let slot_combo_id = ctx.memory(|m| m.focused()).expect("Save State dropdown should have focus");

        // Confirm (Enter) opens the 9-slot dropdown and enters item 0 (Slot 1).
        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        for _ in 0..4 {
            step(&mut menus, &mut focus_state);
        }
        assert!(egui::Popup::is_any_open(&ctx), "Save State dropdown should open on Confirm");
        let popup_layer = active_open_popup_layer(&ctx).expect("dropdown popup layer should exist");
        let item_0 = ctx.memory(|m| m.focused()).expect("Slot 1 item should be focused");
        assert!(
            !is_popup_container_widget(item_0, popup_layer),
            "focus must skip popup container Area onto Slot 1"
        );

        // Pressing Up on Slot 1 must stay clamped on Slot 1 (never exit dropdown or land on Area).
        focus_state.queue_events(key_tap_events(Key::ArrowUp, Modifiers::NONE));
        step(&mut menus, &mut focus_state);
        step(&mut menus, &mut focus_state);
        assert!(egui::Popup::is_any_open(&ctx), "ArrowUp at Slot 1 must keep dropdown open");
        assert_eq!(ctx.memory(|m| m.focused()), Some(item_0), "ArrowUp at Slot 1 must clamp cleanly on Slot 1");

        // Move Down past the bottom (12 times on a 9-slot dropdown): must clamp cleanly on Slot 9!
        for _ in 0..12 {
            focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
            step(&mut menus, &mut focus_state);
        }
        assert!(egui::Popup::is_any_open(&ctx), "ArrowDown past Slot 9 must keep dropdown open");

        // Move back Up 5 times (Slot 9 -> Slot 4) and Confirm (Enter) -> selects Slot 4 and closes!
        for _ in 0..5 {
            focus_state.queue_events(key_tap_events(Key::ArrowUp, Modifiers::NONE));
            step(&mut menus, &mut focus_state);
            // Allow Shift+Tab's deferred id_next_frame to settle (matches real 60Hz frames).
            step(&mut menus, &mut focus_state);
        }
        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        step(&mut menus, &mut focus_state);
        step(&mut menus, &mut focus_state);
        assert_eq!(menus.slot, 4, "Navigating down to bottom and back up 5 to Slot 4 then confirming should select Slot 4");
        assert!(!egui::Popup::is_any_open(&ctx), "Confirming a dropdown option must close the dropdown");
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(slot_combo_id),
            "focus must return to the Save State dropdown button after selection"
        );
    }

    #[test]
    fn bumpers_do_not_switch_settings_tabs_behind_open_subwindow() {
        let mut nav = PadNavigator::new();
        let ctx = PadNavContext {
            game_running: true,
            kiu_mode: true,
            menu_open: false,
            settings_open: true,
            options_open: false,
            subwindow_open: true, // e.g. HUD Layout Designer open
            multiplayer_tabs_active: false,
            message_open: false,
            dialog_open: false,
            popup_open: false,
            rebinding_pad: false,
            rebinding_key: false,
            current_tab: SettingsTab::Graphics,
        };
        let out = nav.update(PadNavInput { next_tab: true, ..Default::default() }, ctx, Instant::now());
        assert!(
            out.commands.is_empty(),
            "LB/RB must not switch Settings tabs behind an open HUD Layout Designer sub-window"
        );
    }

    #[test]
    fn idle_pad_focus_state_preserves_keyboard_text_edit_focus_and_typing() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut focus_state = PadFocusState::default();
        let mut text = String::new();
        let mut time = 0.0;

        let mut step = |events: Vec<Event>, text: &mut String, focus: &mut PadFocusState| {
            time += 0.02;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            focus.inject_into_raw_input(&ctx, &mut raw);
            let mut field_id = None;
            ctx.run_ui(raw, |ui| {
                egui::Window::new("Keyboard").show(ui.ctx(), |ui| {
                    let field = ui.add(egui::TextEdit::singleline(text));
                    field_id = Some(field.id);
                    if time <= 0.03 {
                        field.request_focus();
                    }
                });
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
            field_id.unwrap()
        };

        let field_id = step(Vec::new(), &mut text, &mut focus_state);
        assert_eq!(ctx.memory(|m| m.focused()), Some(field_id));

        // Idle frames with PadFocusState::default() (overlays closed) must preserve TextEdit focus.
        for _ in 0..3 {
            step(Vec::new(), &mut text, &mut focus_state);
            assert_eq!(ctx.memory(|m| m.focused()), Some(field_id));
            assert!(ctx.egui_wants_keyboard_input());
        }

        // Typed text reaches the TextEdit across frames.
        step(vec![Event::Text("Pit".to_owned())], &mut text, &mut focus_state);
        assert_eq!(text, "Pit");
    }

    #[test]
    fn modal_error_message_dismisses_with_confirm_or_cancel_without_closing_pause() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();
        let ctx = PadNavContext {
            game_running: true,
            kiu_mode: true,
            menu_open: true,
            message_open: true,
            ..Default::default()
        };

        // Confirm (A) dismisses the error dialog without sending Enter to widgets behind it.
        let ok = nav.update(PadNavInput { confirm: true, ..Default::default() }, ctx, t0);
        assert_eq!(ok.commands, vec![PadNavCommand::DismissMessage]);
        assert!(ok.events.is_empty(), "Confirm on error dialog must not leak Enter to Pause menu");

        // Cancel (B) dismisses the error dialog without closing Pause menu behind it.
        let back = nav.update(
            PadNavInput { cancel: true, ..Default::default() },
            ctx,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(back.commands, vec![PadNavCommand::DismissMessage]);
        assert!(back.events.is_empty());

        // Directional presses are suppressed while error dialog is up.
        let dir = nav.update(
            PadNavInput { down: true, ..Default::default() },
            ctx,
            t0 + Duration::from_millis(40),
        );
        assert!(dir.commands.is_empty());
        assert!(dir.events.is_empty());
    }

    #[test]
    fn headless_egui_settings_controls_tab_reaches_full_scroll_bottom_and_back() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.settings_open = true;
        menus.settings_tab = SettingsTab::Controls;
        menus.tab_anim = 1.0;
        let mut settings = Settings::default();
        let mut focus_state = PadFocusState::default();
        focus_state.set_active_settings_tab(Some(SettingsTab::Controls.index()));
        focus_state.request_initial_focus(&ctx);

        let step_frame = |time: f64, menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            ctx.run_ui(raw, |ui| {
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                let _ = menus.options(ui.ctx(), settings, None, &mut hud_preview);
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
        };

        for i in 0..8 {
            step_frame(i as f64 * 0.02, &mut menus, &mut settings, &mut focus_state);
        }
        let meta = load_settings_nav_meta(&ctx).expect("settings nav meta should exist");
        let (scroll_id, max_offset) = settings_scroll_max_offset(&meta).expect("Controls tab should record scroll bounds");
        assert!(max_offset > 100.0, "Controls tab should overflow vertically: max_offset={max_offset}");
        let back_id = meta.back_id.expect("Back button id should be recorded");

        // Walk all the way down through Controls rows + trailing tip text below Reset Default Keys.
        let mut reached_full_bottom = false;
        let mut reached_back = false;
        let mut t = 1.0;
        for _ in 0..90 {
            focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
            step_frame(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;
            step_frame(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;

            let offset_y = egui::scroll_area::State::load(&ctx, scroll_id)
                .map(|s| s.offset.y)
                .unwrap_or(0.0);
            if offset_y >= max_offset - 2.0 {
                reached_full_bottom = true;
            }
            if ctx.memory(|m| m.focused()) == Some(back_id) {
                reached_back = true;
                assert!(
                    offset_y >= max_offset - 2.0,
                    "focus jumped to Back before scrolling to bottom: offset={offset_y}, max_offset={max_offset}"
                );
                break;
            }
        }
        assert!(reached_full_bottom, "ArrowDown must reach 100% bottom of Controls ScrollArea (max_offset={max_offset})");
        assert!(reached_back, "ArrowDown after reaching 100% bottom should land cleanly on Back");

        // Walk back up and verify the ScrollArea reaches 0% top cleanly.
        let mut reached_top = false;
        for _ in 0..90 {
            focus_state.queue_events(key_tap_events(Key::ArrowUp, Modifiers::NONE));
            step_frame(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;
            step_frame(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;

            let offset_y = egui::scroll_area::State::load(&ctx, scroll_id)
                .map(|s| s.offset.y)
                .unwrap_or(0.0);
            if offset_y <= 1.0 {
                reached_top = true;
                break;
            }
        }
        assert!(reached_top, "ArrowUp must scroll Controls ScrollArea all the way back to 0.0");
    }

    #[test]
    fn headless_egui_changelog_and_achievements_scroll_to_bottom_with_controller() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.changelog_open = true;
        let mut focus_state = PadFocusState::default();
        focus_state.request_initial_focus(&ctx);

        let step_changelog = |time: f64, menus: &mut Menus, focus: &mut PadFocusState| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            ctx.run_ui(raw, |ui| {
                menus.changelog_modal(ui.ctx());
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
        };

        for i in 0..5 {
            step_changelog(i as f64 * 0.02, &mut menus, &mut focus_state);
        }
        let scrolls = load_active_scrolls(&ctx);
        let entry = scrolls.first().copied().expect("Changelog ScrollArea should be recorded");
        let max_offset = entry.max_offset();
        assert!(max_offset > 100.0, "Changelog should overflow vertically: max_offset={max_offset}");

        let mut t = 1.0;
        for _ in 0..150 {
            focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
            step_changelog(t, &mut menus, &mut focus_state);
            t += 0.02;
            let off = egui::scroll_area::State::load(&ctx, entry.scroll_id)
                .map(|s| s.offset.y)
                .unwrap_or(0.0);
            if off >= max_offset - 2.0 {
                break;
            }
        }
        let bottom_off = egui::scroll_area::State::load(&ctx, entry.scroll_id)
            .map(|s| s.offset.y)
            .unwrap_or(0.0);
        assert!(
            bottom_off >= max_offset - 2.0,
            "Changelog should scroll to 100% bottom with D-pad/Left Stick Down: off={bottom_off} max={max_offset}"
        );

        // Right Stick scroll smoothly returns Changelog to the very top.
        let mut nav = PadNavigator::new();
        let nav_ctx = PadNavContext {
            game_running: true,
            kiu_mode: true,
            subwindow_open: true,
            ..Default::default()
        };
        let t0 = Instant::now();
        for i in 0..500 {
            let out = nav.update(
                PadNavInput { scroll_y: 1.0, ..Default::default() },
                nav_ctx,
                t0 + Duration::from_millis(i * 45),
            );
            focus_state.queue_scroll_delta(out.scroll_delta);
            step_changelog(t, &mut menus, &mut focus_state);
            t += 0.045;
            let off = egui::scroll_area::State::load(&ctx, entry.scroll_id)
                .map(|s| s.offset.y)
                .unwrap_or(0.0);
            if off <= 1.0 {
                break;
            }
        }
        let top_off = egui::scroll_area::State::load(&ctx, entry.scroll_id)
            .map(|s| s.offset.y)
            .unwrap_or(999.0);
        assert!(top_off <= 1.0, "Right Stick up should scroll Changelog back to top: off={top_off}");

        // Now verify Achievements modal (focusable filter/toggle controls at top, non-focusable cards below).
        menus.changelog_open = false;
        menus.achievements_open = true;
        focus_state.request_initial_focus(&ctx);
        let mut settings = Settings::default();
        let step_ach = |time: f64, menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            ctx.run_ui(raw, |ui| {
                let _ = menus.achievements_modal(ui.ctx(), settings);
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
        };
        for _ in 0..5 {
            step_ach(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;
        }
        let ach_scroll = load_active_scrolls(&ctx)
            .into_iter()
            .last()
            .expect("Achievements ScrollArea should be recorded");
        let ach_max = ach_scroll.max_offset();
        assert!(ach_max > 100.0, "Achievements should overflow vertically: max={ach_max}");

        for _ in 0..120 {
            focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
            step_ach(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;
            step_ach(t, &mut menus, &mut settings, &mut focus_state);
            t += 0.02;
            let off = egui::scroll_area::State::load(&ctx, ach_scroll.scroll_id)
                .map(|s| s.offset.y)
                .unwrap_or(0.0);
            if off >= ach_max - 2.0 {
                break;
            }
        }
        let ach_bottom = egui::scroll_area::State::load(&ctx, ach_scroll.scroll_id)
            .map(|s| s.offset.y)
            .unwrap_or(0.0);
        assert!(
            ach_bottom >= ach_max - 2.0,
            "Achievements should scroll all the way to 100% bottom with Down: off={ach_bottom} max={ach_max}"
        );
    }

    #[test]
    fn tip_button_toggles_hint_card_only_in_settings() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();
        let tip = PadNavInput { show_tip: true, ..Default::default() };
        let settings = PadNavContext { kiu_mode: true, settings_open: true, ..Default::default() };

        let out = nav.update(tip, settings, t0);
        assert!(out.toggle_tip && out.engaged);
        assert!(out.events.is_empty() && out.commands.is_empty(), "X must not move, confirm or close anything");

        let popup = PadNavContext { popup_open: true, ..settings };
        assert!(!nav.update(tip, popup, t0 + Duration::from_millis(50)).toggle_tip);
        let pause = PadNavContext { kiu_mode: true, menu_open: true, ..Default::default() };
        assert!(!nav.update(tip, pause, t0 + Duration::from_millis(100)).toggle_tip);
        let designer = PadNavContext { subwindow_open: true, ..settings };
        assert!(!nav.update(tip, designer, t0 + Duration::from_millis(150)).toggle_tip);
        let dialog = PadNavContext { dialog_open: true, ..settings };
        assert!(!nav.update(tip, dialog, t0 + Duration::from_millis(200)).toggle_tip);
        let scroll_in_dialog = nav.update(
            PadNavInput { scroll_y: -1.0, ..Default::default() },
            dialog,
            t0 + Duration::from_millis(250),
        );
        assert_eq!(scroll_in_dialog.scroll_delta, 0.0, "Right Stick scroll must be suppressed while a dialog is open");
    }

    /// Whether any text painted this frame reads `needle`.
    fn painted_text(shapes: &[egui::epaint::ClippedShape], needle: &str) -> bool {
        fn walk(shape: &egui::Shape, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => text.galley.text() == needle,
                egui::Shape::Vec(shapes) => shapes.iter().any(|s| walk(s, needle)),
                _ => false,
            }
        }
        shapes.iter().any(|clipped| walk(&clipped.shape, needle))
    }

    #[test]
    fn headless_egui_tip_button_opens_focused_row_hint_and_closes_when_focus_moves() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.settings_open = true;
        menus.settings_tab = SettingsTab::Graphics;
        let mut settings = Settings::default();

        let mut focus_state = PadFocusState::default();
        focus_state.set_active_settings_tab(Some(SettingsTab::Graphics.index()));
        focus_state.request_initial_focus(&ctx);

        let mut time = 0.0;
        // Runs one frame and says whether the first Graphics row's hint card ("BACKEND") was painted.
        let mut step = |menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            time += 0.02;
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            let mut output = ctx.run_ui(raw, |ui| {
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                menus.options(ui.ctx(), settings, None, &mut hud_preview);
                focus.post_frame(ui.ctx());
            });
            output.textures_delta.clear();
            painted_text(&output.shapes, "BACKEND")
        };

        for _ in 0..4 {
            step(&mut menus, &mut settings, &mut focus_state);
        }
        let backend = ctx.memory(|m| m.focused()).expect("first Graphics control should auto-focus");
        for _ in 0..30 {
            assert!(!step(&mut menus, &mut settings, &mut focus_state), "no hint card before X is pressed");
        }

        // X opens the focused row's card; it stays up while focus rests there.
        focus_state.queue_tip_toggle();
        assert!(step(&mut menus, &mut settings, &mut focus_state), "X should open the focused row's hint card");
        assert_eq!(row_tip_pinned(&ctx), Some(backend));
        for _ in 0..20 {
            assert!(step(&mut menus, &mut settings, &mut focus_state), "the hint card should stay up");
        }
        assert_eq!(ctx.memory(|m| m.focused()), Some(backend), "X must not move focus");

        // Moving down closes it: it fades out and is gone.
        focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
        for _ in 0..3 {
            step(&mut menus, &mut settings, &mut focus_state);
        }
        let next = ctx.memory(|m| m.focused()).expect("ArrowDown should focus the next row");
        assert_ne!(next, backend);
        assert_eq!(row_tip_pinned(&ctx), None, "moving focus closes the hint card");
        for _ in 0..10 {
            step(&mut menus, &mut settings, &mut focus_state);
        }
        assert!(!step(&mut menus, &mut settings, &mut focus_state), "the old row's card should have faded out");

        // X on the next row opens its card, and X again puts it away.
        focus_state.queue_tip_toggle();
        step(&mut menus, &mut settings, &mut focus_state);
        assert_eq!(row_tip_pinned(&ctx), Some(next));
        focus_state.queue_tip_toggle();
        step(&mut menus, &mut settings, &mut focus_state);
        assert_eq!(row_tip_pinned(&ctx), None, "a second X closes the hint card");
        assert_eq!(ctx.memory(|m| m.focused()), Some(next));
    }

    #[test]
    fn headless_egui_row_tip_no_ghost_flash_and_clears_on_mouse_and_scroll() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.settings_open = true;
        menus.settings_anim = 1.0;
        menus.settings_tab = SettingsTab::Graphics;
        menus.tab_anim = 1.0;
        let mut settings = Settings::default();

        let mut focus_state = PadFocusState::default();
        focus_state.set_active_settings_tab(Some(SettingsTab::Graphics.index()));
        focus_state.request_initial_focus(&ctx);

        let mut time = 0.0;
        let mut step = |menus: &mut Menus,
                        settings: &mut Settings,
                        focus: &mut PadFocusState,
                        pointer: Option<egui::Pos2>| {
            time += 0.05;
            let mut events = Vec::new();
            if let Some(pos) = pointer {
                events.push(Event::PointerMoved(pos));
            }
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            focus.inject_into_raw_input(&ctx, &mut raw);
            let mut output = ctx.run_ui(raw, |ui| {
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                menus.options(ui.ctx(), settings, None, &mut hud_preview);
                focus.post_frame(ui.ctx());
            });
            output.textures_delta.clear();
            painted_text(&output.shapes, "BACKEND")
        };

        for _ in 0..4 {
            step(&mut menus, &mut settings, &mut focus_state, None);
        }
        let backend = ctx.memory(|m| m.focused()).expect("first Graphics control should auto-focus");
        let backend_center = ctx.read_response(backend).expect("backend response").rect.center();

        // Stationary pointer resting over BACKEND while controller focus is visible must NOT open tip.
        step(&mut menus, &mut settings, &mut focus_state, Some(backend_center));
        for _ in 0..25 {
            assert!(
                !step(&mut menus, &mut settings, &mut focus_state, None),
                "stationary cursor must not trigger hover tooltip in controller mode"
            );
        }

        // Open tip with X, then switch to mouse mode (`set_focus_visible(false)`): pin clears cleanly.
        focus_state.queue_tip_toggle();
        assert!(step(&mut menus, &mut settings, &mut focus_state, None));
        assert_eq!(row_tip_pinned(&ctx), Some(backend));
        focus_state.queue_tip_toggle();
        focus_state.set_focus_visible(false);
        step(&mut menus, &mut settings, &mut focus_state, None);
        assert_eq!(row_tip_pinned(&ctx), None, "set_focus_visible(false) must clear row_tip_pinned and pending toggle");

        // Re-enable controller mode, open tip fully, switch tabs away and back -> must NOT ghost-flash!
        focus_state.set_focus_visible(true);
        ctx.memory_mut(|m| m.request_focus(backend));
        focus_state.queue_tip_toggle();
        for _ in 0..6 {
            assert!(step(&mut menus, &mut settings, &mut focus_state, None));
        }
        menus.settings_tab = SettingsTab::AudioWindow;
        focus_state.set_active_settings_tab(Some(SettingsTab::AudioWindow.index()));
        for _ in 0..2 {
            step(&mut menus, &mut settings, &mut focus_state, None);
        }
        menus.settings_tab = SettingsTab::Graphics;
        focus_state.set_active_settings_tab(Some(SettingsTab::Graphics.index()));
        assert!(
            !step(&mut menus, &mut settings, &mut focus_state, None),
            "returning to a tab must not ghost-flash a previously open tooltip"
        );

        // Pin BACKEND, then scroll it out of the ScrollArea -> pin must auto-close.
        ctx.memory_mut(|m| m.request_focus(backend));
        focus_state.queue_tip_toggle();
        assert!(step(&mut menus, &mut settings, &mut focus_state, None));
        assert_eq!(row_tip_pinned(&ctx), Some(backend));
        let scroll_id = load_settings_nav_meta(&ctx)
            .and_then(|m| m.scroll_id)
            .expect("Graphics scroll_id");
        if let Some(mut st) = egui::scroll_area::State::load(&ctx, scroll_id) {
            st.offset.y = 400.0;
            st.store(&ctx, scroll_id);
        }
        step(&mut menus, &mut settings, &mut focus_state, None);
        assert_eq!(
            row_tip_pinned(&ctx),
            None,
            "scrolling a pinned row out of the ScrollArea must auto-close its tooltip"
        );
    }

    #[test]
    fn headless_egui_modal_dialog_blocks_combobox_restore_and_background_scroll() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let mut menus = Menus::default();
        menus.kiu_mode = true;
        menus.settings_open = true;
        menus.settings_anim = 1.0;
        menus.settings_tab = SettingsTab::Hud;
        menus.tab_anim = 1.0;

        let mut settings = Settings::default();
        // Save a Ground Custom HUD (health hidden), then switch back to Full preset.
        settings.hud.show_health = false;
        settings.hud.sync_preset();
        settings.hud.apply_preset(crate::settings::HudPreset::Full);

        let mut focus_state = PadFocusState::default();
        focus_state.set_active_settings_tab(Some(SettingsTab::Hud.index()));
        focus_state.request_initial_focus(&ctx);

        let mut time = 0.0;
        let mut step = |menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            time += 0.02;
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            let mut out = ctx.run_ui(raw, |ui| {
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                let _ = menus.options(ui.ctx(), settings, None, &mut hud_preview);
                focus.post_frame(ui.ctx());
            });
            let events = std::mem::take(&mut out.platform_output.events);
            out.drop_without_applying_deltas();
            events
        };

        for _ in 0..4 {
            step(&mut menus, &mut settings, &mut focus_state);
        }
        let anchor_id = ctx.memory(|m| m.focused()).expect("first HUD control should be focused");

        // Walk with Tab to the "Score" checkbox so toggling it on the Full preset opens the modal.
        let mut found_score = false;
        for _ in 0..120 {
            focus_state.queue_events(key_tap_events(Key::Tab, Modifiers::NONE));
            let events = step(&mut menus, &mut settings, &mut focus_state);
            if events.iter().any(|ev| {
                matches!(ev, egui::output::OutputEvent::FocusGained(info)
                    if info.typ == egui::WidgetType::Checkbox && info.label.as_deref() == Some("Score"))
            }) {
                found_score = true;
                break;
            }
        }
        assert!(found_score, "expected Score checkbox to be reachable on HUD tab");

        // Simulate a ComboBox closing on the exact same frame the replace modal opens.
        focus_state.was_popup_open = true;
        focus_state.pre_popup_focus = Some(anchor_id);
        focus_state.queue_events(key_tap_events(Key::Space, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);

        assert!(menus.hud_replace_prompt.is_some(), "modal should be open");
        let modal_cancel = ctx.memory(|m| m.focused()).expect("modal Cancel button should hold focus");
        assert_ne!(
            modal_cancel, anchor_id,
            "ComboBox close must not steal focus back behind the newly opened modal"
        );

        let scroll_id = load_settings_nav_meta(&ctx)
            .and_then(|m| m.scroll_id)
            .expect("HUD scroll_id");
        let scroll_before = egui::scroll_area::State::load(&ctx, scroll_id)
            .map(|s| s.offset.y)
            .unwrap_or(0.0);

        // Pressing ArrowDown while modal is open must move inside the modal (not scroll Settings behind it).
        focus_state.queue_events(key_tap_events(Key::ArrowDown, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        let modal_edit_custom = ctx.memory(|m| m.focused()).expect("modal should still hold focus");
        assert_ne!(
            modal_edit_custom, modal_cancel,
            "ArrowDown must reach 'Edit my Custom HUD instead' without being stripped"
        );
        let scroll_after = egui::scroll_area::State::load(&ctx, scroll_id)
            .map(|s| s.offset.y)
            .unwrap_or(0.0);
        assert!(
            (scroll_after - scroll_before).abs() < 0.5,
            "ArrowDown inside modal must not scroll Settings behind it: before={scroll_before}, after={scroll_after}"
        );

        // Cancel closes the modal and does not leave focus stuck on a modal button.
        focus_state.queue_events(key_tap_events(Key::ArrowUp, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        assert!(menus.hud_replace_prompt.is_none(), "Enter on Cancel should close modal");
        assert_ne!(
            ctx.memory(|m| m.focused()),
            Some(modal_cancel),
            "closing modal must not leave stale focus on the dismissed Cancel button"
        );
    }
}
