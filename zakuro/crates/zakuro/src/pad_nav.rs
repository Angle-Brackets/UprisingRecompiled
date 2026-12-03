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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PadNavInput {
    /// Held directional states (combined D-pad + Left Stick).
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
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
    /// Whether a secondary sub-window (Cheats / Multiplayer) is open.
    pub subwindow_open: bool,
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
        self.menu_open || self.settings_open || self.options_open || self.subwindow_open
    }
}

/// High-level menu/tab transitions produced by [`PadNavigator::update`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PadNavCommand {
    /// Open the in-game Pause menu.
    OpenMenu,
    /// Close all overlays (Pause, Settings, sub-windows) and resume gameplay.
    CloseAll,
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
}

/// Result of a single [`PadNavigator::update`] tick.
#[derive(Debug, Default)]
pub struct PadNavOutput {
    /// Synthetic `egui::Event::Key` events to append to `RawInput::events` this frame.
    pub events: Vec<Event>,
    /// High-level menu/tab commands to apply to `Menus`.
    pub commands: Vec<PadNavCommand>,
    /// True when focus should be reset and auto-assigned to the first focusable widget.
    pub reset_focus: bool,
    /// True when controller navigation interacted with the overlay this frame.
    pub engaged: bool,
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
        // like the HUD Layout Designer), or jump straight into Settings from the Pause menu.
        if input.prev_tab ^ input.next_tab {
            self.reset_repeaters();
            out.engaged = true;
            out.reset_focus = true;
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

        // Confirm (A): activates focused button, toggles checkbox, or opens/selects ComboBox.
        if input.confirm {
            out.engaged = true;
            out.events.extend(key_tap_events(Key::Enter, Modifiers::NONE));
        }

        // Directional D-pad / Left Stick with initial delay + smooth repeat cadence.
        let vert_dir = match (input.up, input.down) {
            (true, false) => Some(VertDir::Up),
            (false, true) => Some(VertDir::Down),
            _ => None,
        };
        if let Some(dir) = self.vert.update(vert_dir, now) {
            out.engaged = true;
            match (dir, ctx.popup_open) {
                (VertDir::Down, true) => out.events.extend(key_tap_events(Key::ArrowDown, Modifiers::NONE)),
                (VertDir::Up, true) => out.events.extend(key_tap_events(Key::ArrowUp, Modifiers::NONE)),
                (VertDir::Down, false) => out.events.extend(key_tap_events(Key::Tab, Modifiers::NONE)),
                (VertDir::Up, false) => out.events.extend(key_tap_events(Key::Tab, Modifiers::SHIFT)),
            }
        }

        let horiz_dir = match (input.left, input.right) {
            (true, false) => Some(HorizDir::Left),
            (false, true) => Some(HorizDir::Right),
            _ => None,
        };
        if let Some(dir) = self.horiz.update(horiz_dir, now) {
            out.engaged = true;
            match dir {
                HorizDir::Left => out.events.extend(key_tap_events(Key::ArrowLeft, Modifiers::NONE)),
                HorizDir::Right => out.events.extend(key_tap_events(Key::ArrowRight, Modifiers::NONE)),
            }
        }

        out
    }
}

/// Per-GUI focus, popup-restoration, scroll-tracking, and highlight-ring state driven by
/// [`PadNavigator`]. Kept cleanly decoupled from `winit` so it can be unit-tested headlessly.
#[derive(Debug, Default)]
pub struct PadFocusState {
    pending_events: Vec<Event>,
    focus_visible: bool,
    needs_initial_focus: bool,
    was_popup_open: bool,
    pre_popup_focus: Option<Id>,
    last_focused: Option<Id>,
    active_settings_tab: Option<usize>,
}

impl PadFocusState {
    pub fn queue_events(&mut self, events: impl IntoIterator<Item = Event>) {
        self.pending_events.extend(events);
    }

    pub fn set_focus_visible(&mut self, visible: bool) {
        self.focus_visible = visible;
        if !visible {
            self.needs_initial_focus = false;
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
        self.focus_visible = true;
        self.last_focused = None;
        ctx.request_repaint();
    }

    /// Resets all controller focus state and closes any open egui popups when the overlay closes.
    pub fn clear(&mut self, ctx: &egui::Context) {
        self.pending_events.clear();
        self.focus_visible = false;
        self.needs_initial_focus = false;
        self.was_popup_open = false;
        self.pre_popup_focus = None;
        self.last_focused = None;
        self.active_settings_tab = None;
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        egui::Popup::close_all(ctx);
    }

    /// Appends queued synthetic controller navigation events (plus an initial-focus `Tab`
    /// whenever controller nav is active and no widget currently holds focus, e.g. right
    /// after a page/tab slide-in transition becomes interactable) into `raw_input.events`.
    pub fn inject_into_raw_input(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let had_events = !self.pending_events.is_empty();
        if had_events {
            raw_input.events.append(&mut self.pending_events);
        }
        let currently_focused = ctx.memory(|m| m.focused());
        if currently_focused.is_some() {
            self.needs_initial_focus = false;
        } else if (self.needs_initial_focus || self.focus_visible) && !had_events {
            raw_input.events.extend(key_tap_events(Key::Tab, Modifiers::NONE));
        }
    }

    /// Runs at the end of the egui pass (inside `Context::run_ui`) to:
    /// - restore ComboBox anchor focus when a popup closes via Cancel/Escape,
    /// - scroll newly focused widgets into view (`scroll_to_me` + Settings `ScrollArea` offset),
    /// - paint a clear high-contrast Kid Icarus focus ring around the focused widget.
    pub fn post_frame(&mut self, ctx: &egui::Context) {
        let popup_open = egui::Popup::is_any_open(ctx);
        let mut focused = ctx.memory(|m| m.focused());

        if popup_open && !self.was_popup_open {
            self.pre_popup_focus = focused.or(self.last_focused);
        } else if !popup_open && self.was_popup_open {
            if focused.is_none() {
                if let Some(prev) = self.pre_popup_focus.take() {
                    ctx.memory_mut(|m| m.request_focus(prev));
                    focused = Some(prev);
                    ctx.request_repaint();
                }
            } else {
                self.pre_popup_focus = None;
            }
        }
        self.was_popup_open = popup_open;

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
/// lies above or below the scroll viewport.
fn scroll_kiu_settings_into_view(ctx: &egui::Context, tab_index: usize, resp: &egui::Response) {
    // Only scroll widgets living inside the `kiu options` window (not popups or Pause).
    if resp.layer_id.id != Id::new("kiu options") {
        return;
    }
    let scroll_id = kiu_settings_scroll_id(tab_index);
    let Some(mut state) = egui::scroll_area::State::load(ctx, scroll_id) else {
        return;
    };
    let Some(window_rect) = ctx.memory(|m| m.area_rect(Id::new("kiu options"))) else {
        return;
    };

    // Approximate visible vertical bounds of the scroll viewport inside the parchment card
    // (below title + tab bar, above the pinned Back footer).
    let viewport_top = window_rect.min.y + 108.0;
    let viewport_bottom = window_rect.max.y - 96.0;
    if viewport_bottom <= viewport_top {
        return;
    }

    let rect = resp.rect;
    // Ignore header tabs (strictly above viewport_top while unclipped) and pinned Back footer
    // (strictly below viewport_bottom while unclipped).
    let is_clipped = !resp.interact_rect.is_positive()
        || resp.interact_rect.height() + 1.0 < rect.height();
    if !is_clipped {
        return;
    }

    const PAD: f32 = 18.0;
    if rect.min.y < viewport_top {
        let delta = (viewport_top - rect.min.y) + PAD;
        state.offset.y = (state.offset.y - delta).max(0.0);
        state.store(ctx, scroll_id);
    } else if rect.max.y > viewport_bottom {
        let delta = (rect.max.y - viewport_bottom) + PAD;
        state.offset.y += delta;
        state.store(ctx, scroll_id);
    }
}

/// Paints a high-contrast Kid Icarus gold-and-ink focus ring around the focused widget,
/// so custom widgets like `parchment_button` and native egui controls alike show crystal-clear
/// gamepad selection feedback.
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
    let radius = CornerRadius::same(7);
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
    fn dpad_and_stick_repeat_delay_cadence_and_release_reset() {
        let mut nav = PadNavigator::new();
        let t0 = Instant::now();
        let ctx = PadNavContext { menu_open: true, settings_open: true, ..Default::default() };

        // Initial press at t=0 fires immediately (Tab down) and emits paired press+release.
        let out0 = nav.update(PadNavInput { down: true, ..Default::default() }, ctx, t0);
        assert_eq!(pressed_keys(&out0.events), vec![(Key::Tab, Modifiers::NONE)]);
        assert_eq!(released_keys(&out0.events), vec![(Key::Tab, Modifiers::NONE)]);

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
        assert_eq!(pressed_keys(&out1.events), vec![(Key::Tab, Modifiers::NONE)]);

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
        assert_eq!(pressed_keys(&out2.events), vec![(Key::Tab, Modifiers::NONE)]);

        // Release resets repeater; re-pressing 10 ms later fires immediately.
        let t3 = t2 + Duration::from_millis(10);
        let out_rel = nav.update(PadNavInput::default(), ctx, t3);
        assert!(out_rel.events.is_empty());

        let t4 = t3 + Duration::from_millis(10);
        let out_refire = nav.update(PadNavInput { down: true, ..Default::default() }, ctx, t4);
        assert_eq!(pressed_keys(&out_refire.events), vec![(Key::Tab, Modifiers::NONE)]);

        // Instant direction reversal (Down -> Up) fires Shift+Tab immediately.
        let t5 = t4 + Duration::from_millis(15);
        let out_rev = nav.update(PadNavInput { up: true, ..Default::default() }, ctx, t5);
        assert_eq!(pressed_keys(&out_rev.events), vec![(Key::Tab, Modifiers::SHIFT)]);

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
        assert_eq!(pressed_keys(&down.events), vec![(Key::ArrowDown, Modifiers::NONE)]);

        let up = nav.update(
            PadNavInput { up: true, ..Default::default() },
            popup_ctx,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(pressed_keys(&up.events), vec![(Key::ArrowUp, Modifiers::NONE)]);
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

        // Helper running one frame of Pause + Settings with PadFocusState hooked in.
        let step_frame = |time: f64, menus: &mut Menus, settings: &mut Settings, focus: &mut PadFocusState| {
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
            focus.inject_into_raw_input(&ctx, &mut raw);
            let mut actions = Vec::new();
            ctx.run_ui(raw, |ui| {
                actions.extend(menus.game(ui, "Kid Icarus: Uprising", None, true, false, &[], None));
                let mut hud_preview = crate::hud_preview::HudPreviewCache::default();
                actions.extend(menus.options(ui.ctx(), settings, None, &mut hud_preview));
                focus.post_frame(ui.ctx());
            })
            .drop_without_applying_deltas();
            actions
        };

        // Frame 0 is egui's initial Window sizing pass; by Frame 1 initial focus lands on "Resume".
        let _ = step_frame(0.0, &mut menus, &mut settings, &mut focus_state);
        let _ = step_frame(0.016, &mut menus, &mut settings, &mut focus_state);
        let first_focus = ctx.memory(|m| m.focused());
        assert!(first_focus.is_some(), "expected first Pause button to auto-focus");

        // Pressing Down (Tab) moves focus to the next button ("Settings"), and Confirm (Enter) opens Settings!
        focus_state.queue_events(key_tap_events(Key::Tab, Modifiers::NONE));
        let _ = step_frame(0.032, &mut menus, &mut settings, &mut focus_state);
        let second_focus = ctx.memory(|m| m.focused());
        assert!(second_focus.is_some() && second_focus != first_focus, "Tab should move focus from Resume to Settings");

        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        let _ = step_frame(0.048, &mut menus, &mut settings, &mut focus_state);
        assert!(menus.settings_open, "Confirming focused Settings button should open Settings");

        // Let the slide-in animation settle with initial focus requested on Settings.
        focus_state.set_active_settings_tab(Some(menus.settings_tab.index()));
        focus_state.request_initial_focus(&ctx);
        for i in 1..=20 {
            let _ = step_frame(0.048 + i as f64 * 0.025, &mut menus, &mut settings, &mut focus_state);
        }
        assert!(ctx.memory(|m| m.focused()).is_some(), "Settings should auto-focus once settled");

        // Verify the deterministic ScrollArea ID matches kiu_options's live ScrollArea state,
        // and tabbing down through Graphics rows scrolls the ScrollArea as off-screen rows focus.
        let scroll_id = kiu_settings_scroll_id(SettingsTab::Graphics.index());
        assert!(
            egui::scroll_area::State::load(&ctx, scroll_id).is_some(),
            "expected kiu_settings_scroll State to exist at computed Id"
        );
        let mut saw_scrolled = false;
        for i in 0..25 {
            focus_state.queue_events(key_tap_events(Key::Tab, Modifiers::NONE));
            let _ = step_frame(1.0 + i as f64 * 0.02, &mut menus, &mut settings, &mut focus_state);
            if let Some(st) = egui::scroll_area::State::load(&ctx, scroll_id) {
                if st.offset.y > 0.5 {
                    saw_scrolled = true;
                }
            }
        }
        assert!(saw_scrolled, "expected tabbing down Graphics settings to auto-scroll the ScrollArea");
    }

    #[test]
    fn headless_egui_combobox_popup_open_cancel_restores_focus_and_slider_steps() {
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

        // Settle initial Settings window & initial focus (6 tab buttons precede Graphics rows).
        for _ in 0..4 {
            step(&mut menus, &mut settings, &mut focus_state);
        }
        assert!(ctx.memory(|m| m.focused()).is_some());

        // Walk Tab past the Settings tab buttons onto the first Graphics ComboBox ("Backend").
        for _ in 0..SettingsTab::ALL.len() {
            focus_state.queue_events(key_tap_events(Key::Tab, Modifiers::NONE));
            step(&mut menus, &mut settings, &mut focus_state);
        }
        let combo_id = ctx.memory(|m| m.focused()).expect("ComboBox should have focus");

        // Confirm (Enter) opens the ComboBox popup.
        focus_state.queue_events(key_tap_events(Key::Enter, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        step(&mut menus, &mut settings, &mut focus_state);
        assert!(egui::Popup::is_any_open(&ctx), "Enter should open focused ComboBox popup");

        // Cancel (Escape) closes the popup and restores focus back to the ComboBox anchor!
        focus_state.queue_events(key_tap_events(Key::Escape, Modifiers::NONE));
        step(&mut menus, &mut settings, &mut focus_state);
        step(&mut menus, &mut settings, &mut focus_state);
        assert!(!egui::Popup::is_any_open(&ctx), "Escape should close ComboBox popup");
        assert_eq!(ctx.memory(|m| m.focused()), Some(combo_id), "focus should restore to ComboBox after Cancel");

        // Tab twice: Backend ComboBox -> Hardware 3D rasterizer checkbox -> Internal resolution slider.
        for _ in 0..2 {
            focus_state.queue_events(key_tap_events(Key::Tab, Modifiers::NONE));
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
    fn bumpers_do_not_switch_settings_tabs_behind_open_subwindow() {
        let mut nav = PadNavigator::new();
        let ctx = PadNavContext {
            game_running: true,
            kiu_mode: true,
            menu_open: false,
            settings_open: true,
            options_open: false,
            subwindow_open: true, // e.g. HUD Layout Designer open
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
}
