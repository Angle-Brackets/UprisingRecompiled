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
/// `Transform` rule carrying an explicit `touch_box`, and `spec.bot_rect`.
#[allow(clippy::too_many_arguments)]
pub fn touch_on_menu_board(
    win_w: u32,
    win_h: u32,
    top_width: f32,
    integer: bool,
    spec: &MenuBoardSpec,
    modal_open: bool,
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
    let mut has_catchall_touch_box = false;
    for rule in &spec.rules {
        if rule.screen != BoardScreen::Bottom {
            continue;
        }
        if rule.after_modal.is_some_and(|want| want != modal_open) {
            continue;
        }
        if let NodeAction::Transform {
            scale_x,
            scale_y,
            offset_x,
            offset_y,
            pivot,
            touch_box: Some([tx0, ty0, tx1, ty1]),
            ..
        } = rule.action
        {
            if tx0 <= 0.0 && ty0 <= 0.0 && tx1 >= 320.0 && ty1 >= 240.0 {
                has_catchall_touch_box = true;
            }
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

    // 2. Skip raw `bot_rect` fallback when a catch-all transformed `touch_box` covers the whole
    //    bottom UI so tapping empty left showcase artwork or margins never fires phantom clicks.
    if has_catchall_touch_box {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_menu_boards_parse_with_three_poc_screens() {
        let reg = MenuBoardRegistry::parse_toml(EMBEDDED_MENU_BOARDS_TOML)
            .expect("embedded menu_boards.toml must parse");
        assert!(reg.len() >= 3);
        for id in [16u8, 17, 36] {
            let spec = reg.get(id).expect("POC board missing");
            assert!(!spec.name.is_empty());
            assert!(!spec.rules.is_empty());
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
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, 300.0, 360.0),
            None
        );
        // Transformed card center (nx = 210 -> wx = 280 -> x = 840, ny = 96 -> y = 288)
        // maps back to exact native (160, 120).
        let card_center =
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, 840.0, 288.0);
        assert_eq!(card_center, Some((160, 120)));

        // Pinned Back button (`scale_x = 0.75, pivot = origin`, touch_box [0..56, 194..240]):
        // native (24, 220) -> wx = 24, wy = 220 -> x = 72 px, y = 660 px.
        let back = touch_on_menu_board(1280, 720, 426.66666, false, &spec, false, 72.0, 660.0);
        assert_eq!(back, Some((24, 220)));

        // Vault (16) and Records (36) pinned Back clicks map cleanly to native bottom coords.
        let vault = lookup_board(16).expect("Vault board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &vault, false, 72.0, 660.0),
            Some((24, 220))
        );
        let records = lookup_board(36).expect("Records board");
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &records, false, 72.0, 660.0),
            Some((24, 220))
        );

        // Modal open: modal_rect [85.33333, 24, 256, 192] center is (640, 360) -> (160, 120).
        let modal_center =
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, true, 640.0, 360.0);
        assert_eq!(modal_center, Some((160, 120)));
        // Outside modal_rect -> None.
        assert_eq!(
            touch_on_menu_board(1280, 720, 426.66666, false, &spec, true, 72.0, 660.0),
            None
        );
    }
}
