//! Declarative TOML registry and touch/pointer coordinate inversion for KIU's
//! region-independent `ScreenLayout::MenuBoard` submenus.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use serde::Deserialize;
use zakuro_gpu::{BoardScreen, MenuBoardSpec, NodeAction, PivotKind, ScreenLayout};

const EMBEDDED_MENU_BOARDS_TOML: &str = include_str!("../layouts/menu_boards.toml");

#[derive(Debug, Deserialize)]
struct MenuBoardsFile {
    #[serde(default)]
    boards: Vec<MenuBoardSpec>,
}

/// Compiled `MenuID -> Arc<MenuBoardSpec>` registry shared across PC, Android, and Switch.
#[derive(Debug, Default)]
pub struct MenuBoardRegistry {
    by_id: HashMap<u8, Arc<MenuBoardSpec>>,
}

impl MenuBoardRegistry {
    pub fn parse_toml(src: &str) -> Result<Self, String> {
        let parsed: MenuBoardsFile =
            toml::from_str(src).map_err(|err| format!("menu_boards.toml parse error: {err}"))?;
        let mut by_id = HashMap::with_capacity(parsed.boards.len());
        for mut spec in parsed.boards {
            spec.compile();
            if by_id.insert(spec.menu_id, Arc::new(spec)).is_some() {
                return Err("menu_boards.toml contains duplicate menu_id entry".to_owned());
            }
        }
        Ok(Self { by_id })
    }

    #[inline]
    pub fn get(&self, menu_id: u8) -> Option<Arc<MenuBoardSpec>> {
        self.by_id.get(&menu_id).cloned()
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

static REGISTRY: OnceLock<RwLock<Arc<MenuBoardRegistry>>> = OnceLock::new();
static REGISTRY_GEN: AtomicU64 = AtomicU64::new(1);

fn registry_lock() -> &'static RwLock<Arc<MenuBoardRegistry>> {
    REGISTRY.get_or_init(|| {
        let parsed = MenuBoardRegistry::parse_toml(EMBEDDED_MENU_BOARDS_TOML)
            .unwrap_or_else(|err| panic!("embedded menu_boards.toml invalid: {err}"));
        RwLock::new(Arc::new(parsed))
    })
}

/// Returns the compiled board spec for `menu_id`, if declared in `menu_boards.toml`.
#[inline]
pub fn lookup_board(menu_id: u8) -> Option<Arc<MenuBoardSpec>> {
    registry_lock().read().ok()?.get(menu_id)
}

/// Monotonic generation bumped on every dev hot-reload so callers know when to push
/// a refreshed `Arc<MenuBoardSpec>` in-band to `zakuro-gpu`.
#[inline]
pub fn registry_generation() -> u64 {
    REGISTRY_GEN.load(Ordering::Relaxed)
}

/// Dev-only hot-reload (`Shift+F9`) reading `KIU_MENU_BOARDS_PATH` or the workspace
/// `crates/kiu-common/layouts/menu_boards.toml` without restarting the emulator.
#[cfg(any(debug_assertions, feature = "dev-tools"))]
pub fn reload_from_disk() -> Result<usize, String> {
    let path = std::env::var_os("KIU_MENU_BOARDS_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("layouts")
                .join("menu_boards.toml")
        });
    let text = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let parsed = MenuBoardRegistry::parse_toml(&text)?;
    let count = parsed.len();
    let mut guard = registry_lock()
        .write()
        .map_err(|_| "menu board registry lock poisoned".to_owned())?;
    *guard = Arc::new(parsed);
    REGISTRY_GEN.fetch_add(1, Ordering::Relaxed);
    Ok(count)
}

/// Maps a host window coordinate `(x, y)` back to native 3DS bottom-screen `(0..=319, 0..=239)`
/// for `ScreenLayout::MenuBoard`, automatically inverting `modal_rect`, any bottom-screen
/// `Transform` rule carrying an explicit `touch_box` (respecting `collapsed`), and `spec.bot_rect`.
#[allow(clippy::too_many_arguments)]
pub fn touch_on_menu_board(
    win_w: u32,
    win_h: u32,
    top_width: f32,
    integer: bool,
    spec: &MenuBoardSpec,
    modal_open: bool,
    collapsed: bool,
    x: f32,
    y: f32,
) -> Option<(u16, u16)> {
    let (_, bottom_vp) =
        zakuro_gpu::layout(win_w, win_h, ScreenLayout::MenuBoard, top_width, integer);
    let bottom = bottom_vp?;
    let u = (x - bottom.x) / bottom.width;
    let v = (y - bottom.y) / bottom.height;
    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
        return None;
    }
    let wx = u * 426.66666;
    let wy = v * 240.0;

    if modal_open {
        let [bx, by, bw, bh] = spec.bot_rect;
        if wx < bx || wx > bx + bw || wy < by || wy > by + bh {
            return None;
        }
        let [mx, my, mw, mh] = spec.modal_rect;
        if mw <= 1.0 || mh <= 1.0 {
            return None;
        }
        let sx = (wx - mx) / mw * 320.0;
        let sy = (wy - my) / mh * 240.0;
        if (0.0..320.0).contains(&sx) && (0.0..240.0).contains(&sy) {
            return Some((sx.round().clamp(0.0, 319.0) as u16, sy.round().clamp(0.0, 239.0) as u16));
        }
        return None;
    }

    let [bx, by, bw, bh] = spec.bot_rect;
    if bw <= 1.0 || bh <= 1.0 {
        return None;
    }
    let nx = (wx - bx) / bw * 320.0;
    let ny = (wy - by) / bh * 240.0;

    // 1. Check explicit transformed touch boxes (e.g. Back button pinned outside `bot_rect`).
    let mut has_explicit_touch_box = false;
    for rule in &spec.rules {
        if rule.screen != BoardScreen::Bottom {
            continue;
        }
        if rule.after_modal.is_some_and(|want| want != modal_open) {
            continue;
        }
        if rule
            .when_no_mii
            .is_some_and(|want| !zakuro_gpu::mii_resources_loaded() != want)
        {
            continue;
        }
        if matches!(rule.action, NodeAction::Transform { touch_box: Some(_), .. }) {
            has_explicit_touch_box = true;
        }
        let eff_action = if collapsed {
            rule.collapsed_action.as_ref().unwrap_or(&rule.action)
        } else {
            &rule.action
        };
        if let NodeAction::Transform {
            scale_x,
            scale_y,
            offset_x,
            offset_y,
            pivot,
            touch_box: Some([tx0, ty0, tx1, ty1]),
            ..
        } = *eff_action
        {
            has_explicit_touch_box = true;
            if scale_x.abs() < 1e-4 || scale_y.abs() < 1e-4 {
                continue;
            }
            let (px, py) = match pivot {
                PivotKind::Center => (160.0, 120.0),
                PivotKind::Origin => (0.0, 0.0),
                PivotKind::Custom { x, y } => (x, y),
            };
            let sx = px + (nx - offset_x - px) / scale_x;
            let sy = py + (ny - offset_y - py) / scale_y;
            if (tx0..=tx1).contains(&sx) && (ty0..=ty1).contains(&sy) {
                return Some((
                    sx.round().clamp(0.0, 319.0) as u16,
                    sy.round().clamp(0.0, 239.0) as u16,
                ));
            }
        }
    }

    // 2. Skip raw `bot_rect` fallback when any bottom rule declares an explicit `touch_box`
    //    (or when collapsed) so tapping empty showcase artwork never fires phantom clicks.
    if has_explicit_touch_box || (collapsed && spec.collapsible) {
        return None;
    }
    if (0.0..320.0).contains(&nx) && (0.0..240.0).contains(&ny) {
        return Some((
            nx.round().clamp(0.0, 319.0) as u16,
            ny.round().clamp(0.0, 239.0) as u16,
        ));
    }
    None
}

/// Returns `true` when host window coordinate `(x, y)` hits the active `MenuBoard`
/// slide-out pull-tab (inflated by `3.5` logical units for comfortable mouse/touch input).
#[allow(clippy::too_many_arguments)]
pub fn hit_collapse_tab(
    win_w: u32,
    win_h: u32,
    top_width: f32,
    integer: bool,
    spec: &MenuBoardSpec,
    collapse_t: f32,
    modal_open: bool,
    x: f32,
    y: f32,
) -> bool {
    if !spec.collapsible || modal_open || spec.collapse_tab.is_none() {
        return false;
    }
    let (_, bottom_vp) =
        zakuro_gpu::layout(win_w, win_h, ScreenLayout::MenuBoard, top_width, integer);
    let Some(bottom) = bottom_vp else {
        return false;
    };
    let u = (x - bottom.x) / bottom.width;
    let v = (y - bottom.y) / bottom.height;
    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
        return false;
    }
    let wx = u * 426.66666;
    let wy = v * 240.0;
    let [tx, ty, tw, th] = spec.effective_tab_rect(collapse_t);
    if tw <= 0.5 || th <= 0.5 {
        return false;
    }
    let pad = 3.5;
    wx >= tx - pad && wx <= tx + tw + pad && wy >= ty - pad && wy <= ty + th + pad
}

/// Returns `true` when host window coordinate `(x, y)` hits the active `MenuBoard`
/// secondary List/Detail toggle pill directly beneath the collapse tab.
#[allow(clippy::too_many_arguments)]
pub fn hit_list_tab(
    win_w: u32,
    win_h: u32,
    top_width: f32,
    integer: bool,
    spec: &MenuBoardSpec,
    collapse_t: f32,
    modal_open: bool,
    x: f32,
    y: f32,
) -> bool {
    if !spec.list_tab || modal_open {
        return false;
    }
    let (_, bottom_vp) =
        zakuro_gpu::layout(win_w, win_h, ScreenLayout::MenuBoard, top_width, integer);
    let Some(bottom) = bottom_vp else {
        return false;
    };
    let u = (x - bottom.x) / bottom.width;
    let v = (y - bottom.y) / bottom.height;
    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
        return false;
    }
    let wx = u * 426.66666;
    let wy = v * 240.0;
    let [tx, ty, tw, th] = spec.effective_list_tab_rect(collapse_t);
    if tw <= 0.5 || th <= 0.5 {
        return false;
    }
    let pad = 3.5;
    wx >= tx - pad && wx <= tx + tw + pad && wy >= ty - pad && wy <= ty + th + pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_menu_boards_parse_all_twenty_seven_screens() {
        let reg = MenuBoardRegistry::parse_toml(EMBEDDED_MENU_BOARDS_TOML)
            .expect("embedded menu_boards.toml must parse");
        assert_eq!(reg.len(), 27);
        for id in [
            8u8, 10, 11, 12, 13, 16, 17, 19, 21, 22, 23, 24, 30, 36, 38, 39, 40, 41, 46, 47, 48,
            50, 54, 56, 57, 58, 212,
        ] {
            let spec = reg.get(id).expect("board missing");
            assert!(!spec.name.is_empty());
            assert!(!spec.rules.is_empty());
        }
        // Boss Battles Results screens use collision-free green chroma, no hover, and tap-anywhere dismiss.
        for id in [30u8, 56, 57, 58] {
            let spec = reg.get(id).expect("boss battles board missing");
            assert_eq!(spec.chroma_key, zakuro_gpu::ChromaKey::Green);
            assert!(!spec.hover_safe);
            assert_eq!(
                touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 640.0, 360.0),
                Some((160, 120))
            );
            assert_eq!(
                touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 40.0, 40.0),
                Some((10, 13))
            );
        }
    }

    #[test]
    fn touch_on_menu_board_inverts_bot_rect_pinned_back_and_modal() {
        let spec = lookup_board(17).expect("Options board");
        // Centered 1280x720 window: bottom_vp spans full 1280x720 -> 1 wx = 3 px.
        // Options cards rule: scale_x = 0.54, scale_y = 0.72, offset_x = 50.0, offset_y = -24.0,
        // pivot = center (160, 120).
        // Empty left showcase (px 300, 360) must return None (no phantom touch fallback!).
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 300.0, 360.0),
            None
        );
        // Transformed card center (nx = 210 -> wx = 280 -> x = 840, ny = 96 -> y = 288)
        // maps back to exact native (160, 120).
        let card_center =
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 840.0, 288.0);
        assert_eq!(card_center, Some((160, 120)));

        // Pinned Back button (`scale_x = 0.75, pivot = origin`, touch_box [0..56, 194..240]):
        // native (24, 220) -> wx = 24, wy = 220 -> x = 72 px, y = 660 px.
        let back = touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 72.0, 660.0);
        assert_eq!(back, Some((24, 220)));

        // Vault (16) and Records (36) pinned Back clicks map cleanly to native bottom coords.
        let vault = lookup_board(16).expect("Vault board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &vault, false, false, 72.0, 660.0),
            Some((24, 220))
        );
        let records = lookup_board(36).expect("Records board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &records, false, false, 72.0, 660.0),
            Some((24, 220))
        );

        // Modal open: modal_rect [85.33333, 24, 256, 192] center is (640, 360) -> (160, 120).
        let modal_center =
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, true, false, 640.0, 360.0);
        assert_eq!(modal_center, Some((160, 120)));
        // Outside modal_rect -> None.
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, true, false, 72.0, 660.0),
            None
        );
    }

    #[test]
    fn vault_collapsible_tabs_and_offering_hitboxes() {
        // Idols (46) pull-tab tracks expanded -> collapsed edge.
        let idols = lookup_board(46).expect("Idols board");
        assert!(idols.collapsible);
        assert!(hit_collapse_tab(1280, 720, 426.66666, false, &idols, 0.0, false, 680.0, 340.0));
        assert!(!hit_collapse_tab(1280, 720, 426.66666, false, &idols, 0.0, false, 1265.0, 340.0));
        assert!(hit_collapse_tab(1280, 720, 426.66666, false, &idols, 1.0, false, 1265.0, 340.0));
        assert!(!hit_collapse_tab(1280, 720, 426.66666, false, &idols, 1.0, true, 1265.0, 340.0));
        // Expanded card hit works; collapsed card area returns None so empty Idol space stays inert.
        assert!(touch_on_menu_board(1280, 720, 426.66666, false, &idols, false, false, 960.0, 340.0).is_some());
        assert_eq!(touch_on_menu_board(1280, 720, 426.66666, false, &idols, false, true, 960.0, 340.0), None);
        // Back button stays clickable even when Idols card is collapsed.
        assert!(touch_on_menu_board(1280, 720, 426.66666, false, &idols, false, true, 84.0, 663.0).is_some());

        // Power Portrait (47) hides Back when dismissed.
        let portrait = lookup_board(47).expect("Power Portrait board");
        assert!(portrait.collapsible);
        assert!(touch_on_menu_board(1280, 720, 426.66666, false, &portrait, false, false, 72.0, 650.0).is_some());
        assert_eq!(touch_on_menu_board(1280, 720, 426.66666, false, &portrait, false, true, 72.0, 650.0), None);

        // Offering (48) top-left compact Back, bottom-right OFFER heart, and tumbler invert cleanly.
        let offering = lookup_board(48).expect("Offering board");
        assert!(touch_on_menu_board(1280, 720, 426.66666, false, &offering, false, false, 58.0, 48.0).is_some());
        let offer = touch_on_menu_board(1280, 720, 426.66666, false, &offering, false, false, 1165.0, 645.0)
            .expect("OFFER heart hit");
        assert!((122..=198).contains(&offer.0) && (178..=238).contains(&offer.1));
        let tumbler = touch_on_menu_board(1280, 720, 426.66666, false, &offering, false, false, 830.0, 645.0)
            .expect("Tumbler hit");
        assert!((82..=181).contains(&tumbler.1));
    }

    #[test]
    fn solo_high_impact_menu_boards_hitboxes_and_inert_regions() {
        // MenuID 8 — How to Play: relocated bottom-left Back -> native top-left [0..56, 0..44].
        let htp = lookup_board(8).expect("How to Play board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &htp, false, false, 94.0, 645.0),
            Some((24, 20))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &htp, false, false, 992.0, 360.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &htp, false, false, 300.0, 360.0),
            None
        );

        // MenuID 10 — Practice Hub: Back, Air Battle, Land Battle, Gear, and inert left parchment.
        let prac = lookup_board(10).expect("Practice Hub board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &prac, false, false, 88.0, 654.0),
            Some((24, 220))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &prac, false, false, 1008.0, 343.2),
            Some((160, 50))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &prac, false, false, 1008.0, 472.8),
            Some((160, 140))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &prac, false, false, 1009.6, 621.6),
            Some((180, 215))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &prac, false, false, 320.0, 420.0),
            None
        );

        // MenuID 11 — Arms Altar: Back, right 4-button cluster, and inert left altar.
        let altar = lookup_board(11).expect("Arms Altar board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &altar, false, false, 88.0, 654.0),
            Some((24, 220))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &altar, false, false, 992.0, 450.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &altar, false, false, 320.0, 360.0),
            None
        );
        let grad_idx = altar
            .rules
            .iter()
            .position(|r| {
                r.screen == BoardScreen::Top
                    && r.model == "MenAlterUp0000"
                    && r.node == "NN_U0022"
                    && r.mat == "Up0008"
                    && matches!(r.action, NodeAction::Transform { scale_x, .. } if scale_x > 1.0)
            })
            .expect("Viridi Arms Altar bottom gradient stretch rule");
        let keep_idx = altar
            .rules
            .iter()
            .position(|r| {
                r.screen == BoardScreen::Top
                    && r.model == "MenAlterUp0000"
                    && r.node.is_empty()
                    && r.mat.is_empty()
                    && matches!(r.action, NodeAction::Keep)
            })
            .expect("MenAlterUp0000 keep rule");
        assert!(grad_idx < keep_idx, "Viridi gradient rule must precede MenAlterUp0000 keep");

        // MenuID 12 — Buy Weapons: compact top-left Back, left shop list, inert right showcase, modal.
        let buy = lookup_board(12).expect("Buy Weapons board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &buy, false, false, 78.8, 34.74),
            Some((20, 220))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &buy, false, false, 308.0, 315.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &buy, false, false, 980.0, 480.0),
            None
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &buy, true, false, 816.0, 399.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &buy, true, false, 200.0, 400.0),
            None
        );

        // MenuID 13 — Treasure Hunt: compact bottom-left Back, lifted right grid, inert left showcase, modal.
        let hunt = lookup_board(13).expect("Treasure Hunt board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &hunt, false, false, 50.0, 678.0),
            Some((20, 220))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &hunt, false, false, 908.0, 369.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &hunt, false, false, 300.0, 360.0),
            None
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &hunt, true, false, 640.0, 360.0),
            Some((160, 120))
        );
    }

    #[test]
    fn buy_weapons_purchase_212_and_idols_list_tab_hitboxes() {
        let reg = MenuBoardRegistry::parse_toml(EMBEDDED_MENU_BOARDS_TOML)
            .expect("embedded menu_boards.toml must parse");
        let purchase = reg.get(212).expect("MenuID 212 Buy Weapons (Purchase)");
        assert_eq!(purchase.bot_rect, [0.0, 0.0, 426.66666, 240.0]);
        assert_eq!(purchase.modal_dim, 0.0);
        // Center of transformed `*` panel (`scale_x=0.405, scale_y=0.54, offset_x=95.0`) -> (1020, 360) in 1280x720.
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &purchase, false, false, 1020.0, 360.0),
            Some((160, 120))
        );
        // Left spotlight / weapon showcase area must return None.
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &purchase, false, false, 400.0, 360.0),
            None
        );

        let idols = lookup_board(46).expect("Idols board");
        assert!(idols.list_tab);
        assert!(idols.default_collapsed);
        // List pill sits directly beneath collapse_tab [220.5, 88, 12.2, 30] + 6 -> y=124..154 -> px 372..462.
        assert!(hit_list_tab(1280, 720, 426.66666, false, &idols, 0.0, false, 680.0, 417.0));
        assert!(!hit_list_tab(1280, 720, 426.66666, false, &idols, 1.0, false, 680.0, 417.0));
        assert!(!hit_list_tab(1280, 720, 426.66666, false, &idols, 0.0, true, 680.0, 417.0));

        let offering = reg.get(48).expect("MenuID 48 Offering");
        let heart_rule = offering
            .rules
            .iter()
            .find(|r| r.screen == BoardScreen::Bottom && r.model == "MenColGifBt0003")
            .expect("MenColGifBt0003 rule");
        assert!(matches!(
            heart_rule.action,
            NodeAction::Transform { flight_lift: Some([12.0, 7.5]), .. }
        ));
    }

    #[test]
    fn options_submenu_boards_use_cyan_chroma_and_invert_touch_hitboxes() {
        for id in [19u8, 21, 22, 23, 24, 39] {
            let spec = lookup_board(id).expect("Options submenu board missing");
            assert_eq!(spec.chroma_key, zakuro_gpu::ChromaKey::Cyan, "board {id}");
        }

        let sound = lookup_board(21).expect("Sound board");
        assert_eq!(
            sound.blocked_hover_bodies,
            vec!["music", "se", "voice", "*barhandle*"]
        );

        // Right-column Options submenus: pinned Back (72, 660), content center, inert left showcase.
        for (id, cx, cy) in [
            (19u8, 848.0, 306.0),
            (21, 968.0, 306.0),
            (22, 840.0, 312.0),
            (24, 840.0, 330.0),
            (39, 840.0, 348.0),
        ] {
            let spec = lookup_board(id).expect("board");
            assert_eq!(
                touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 72.0, 660.0),
                Some((24, 220)),
                "back button on board {id}"
            );
            assert_eq!(
                touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, cx, cy),
                Some((160, 120)),
                "content center on board {id}"
            );
            assert_eq!(
                touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, false, 300.0, 360.0),
                None,
                "inert left showcase on board {id}"
            );
        }

        // MenuID 23 (Subtitles): centered buttons, inert top/bottom edges.
        let sub = lookup_board(23).expect("Subtitles board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sub, false, false, 640.0, 306.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sub, false, false, 640.0, 60.0),
            None
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sub, false, false, 640.0, 690.0),
            None
        );

        // StreetPass Hub (41) & View Gems (50): pinned Back, right-column controls, Pouch hitbox, inert left showcase, modal remap.
        let sp_hub = lookup_board(41).expect("StreetPass Hub board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_hub, false, false, 59.2, 684.0),
            Some((24, 220))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_hub, false, false, 1056.0, 300.0),
            Some((160, 120))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_hub, false, false, 1199.0, 460.0),
            Some((284, 209))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_hub, false, false, 300.0, 360.0),
            None
        );

        let sp_view = lookup_board(50).expect("View Gems board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_view, false, false, 59.2, 684.0),
            Some((24, 220))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_view, false, false, 1032.0, 396.0),
            Some((160, 120))
        );
        // Centered scrollbar track (`offset_x = 80.0`, `offset_y = 12.0`, `scale = 0.405/0.54`).
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_view, false, false, 960.0, 487.0),
            Some((160, 176))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_view, false, false, 300.0, 360.0),
            None
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_view, true, false, 640.0, 360.0),
            Some((160, 120))
        );

        // StreetPass Help (40): bottom-right NEXT/QUIT button (`offset_x=100, offset_y=38, scale=0.45/0.60`), inert sky/text.
        let sp_help = lookup_board(40).expect("StreetPass Help board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_help, false, false, 1040.0, 614.0),
            Some((160, 198))
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_help, false, false, 300.0, 360.0),
            None
        );
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &sp_help, false, false, 450.0, 614.0),
            None
        );

        // Missing-Mii black quad hide rules on StreetPass Hub (41) and View Gems (50).
        for spec in [sp_hub, sp_view] {
            assert!(
                spec.rules.iter().any(|r| {
                    r.model == "MenPresentSeedUp0002"
                        && r.node == "NN_U0603"
                        && r.mat == "Dynamic_05"
                        && r.when_no_mii == Some(true)
                        && matches!(r.action, NodeAction::Hide)
                }),
                "missing when_no_mii Mii-quad hide rule on board {}",
                spec.menu_id
            );
        }
    }
}
