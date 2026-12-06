//! Maps live Zakuro settings (`ButtonPromptStyle`, `Keys`, `PadButtons`,
//! and auto-detected last-used input device) into `zakuro_core::services::shared_font::PromptGlyphSet`
//! and `zakuro_gpu::pack::DynamicInputState` for zero-restart in-game button prompts.

use std::collections::HashMap;

use gilrs::Button;
use winit::keyboard::KeyCode;
use zakuro_core::services::shared_font::{
    DpadHighlight, MouseIcon, PromptDevice, PromptGlyph, PromptGlyphSet, PromptLabel, PsSymbol,
};
use zakuro_gpu::pack::DynamicInputState;

use crate::settings::{ButtonLabels, ButtonPromptStyle, InputAtom, KeyBind, Keys, ModifierKey, MouseBind, PadButtons};

/// Resolves the active [`PromptDevice`] from the user's `ButtonPromptStyle`
/// setting, whether the last active input came from a gamepad, and the
/// configured/detected controller label style.
pub fn resolve_prompt_device(
    style: ButtonPromptStyle,
    last_used_gamepad: bool,
    pad_labels: ButtonLabels,
    detected_style: ButtonLabels,
) -> PromptDevice {
    #[cfg(target_os = "horizon")]
    {
        let _ = (style, last_used_gamepad, pad_labels, detected_style);
        return PromptDevice::Original3ds;
    }
    #[cfg(not(target_os = "horizon"))]
    match style {
        ButtonPromptStyle::Original3ds => PromptDevice::Original3ds,
        ButtonPromptStyle::KeyboardMouse => PromptDevice::KeyboardMouse,
        ButtonPromptStyle::Xbox => PromptDevice::Xbox,
        ButtonPromptStyle::PlayStation => PromptDevice::PlayStation,
        ButtonPromptStyle::Nintendo => PromptDevice::Nintendo,
        ButtonPromptStyle::Auto => {
            if !last_used_gamepad {
                return PromptDevice::KeyboardMouse;
            }
            let effective_pad = match pad_labels {
                ButtonLabels::Auto => detected_style,
                explicit => explicit,
            };
            match effective_pad {
                ButtonLabels::PlayStation => PromptDevice::PlayStation,
                ButtonLabels::Nintendo => PromptDevice::Nintendo,
                ButtonLabels::Xbox | ButtonLabels::Generic | ButtonLabels::Auto => PromptDevice::Xbox,
            }
        }
    }
}

/// Builds the live [`PromptGlyphSet`] for `device` reflecting the player's
/// current keyboard/mouse (`keys`) and controller (`pad`) bindings.
pub fn build_prompt_glyph_set(
    device: PromptDevice,
    keys: &Keys,
    pad: &PadButtons,
) -> PromptGlyphSet {
    match device {
        PromptDevice::Original3ds => PromptGlyphSet::original_3ds(),
        PromptDevice::KeyboardMouse => build_kbm_glyph_set(keys),
        PromptDevice::Xbox | PromptDevice::PlayStation | PromptDevice::Nintendo => {
            build_pad_glyph_set(device, pad)
        }
    }
}

/// Builds the [`DynamicInputState`] for Dolphin-style `dynamic_input_textures/*.json`
/// mod packs matching the active device and live bindings.
pub fn build_dynamic_input_state(
    device: PromptDevice,
    keys: &Keys,
    pad: &PadButtons,
) -> DynamicInputState {
    let mut bindings = HashMap::with_capacity(16);
    match device {
        PromptDevice::Original3ds => {
            for (k, v) in [
                ("A", "A"),
                ("B", "B"),
                ("X", "X"),
                ("Y", "Y"),
                ("L", "L"),
                ("R", "R"),
                ("ZL", "ZL"),
                ("ZR", "ZR"),
                ("Start", "Start"),
                ("Select", "Select"),
                ("DPad", "DPad"),
                ("DPadUp", "DPadUp"),
                ("DPadDown", "DPadDown"),
                ("DPadLeft", "DPadLeft"),
                ("DPadRight", "DPadRight"),
                ("CirclePad", "CirclePad"),
            ] {
                bindings.insert(k.to_owned(), v.to_owned());
            }
        }
        PromptDevice::KeyboardMouse => {
            for (name, bind) in [
                ("A", keys.a),
                ("B", keys.b),
                ("X", keys.x),
                ("Y", keys.y),
                ("L", keys.l),
                ("R", keys.r),
                ("ZL", keys.zl),
                ("ZR", keys.zr),
                ("Start", keys.start),
                ("Select", keys.select),
                ("DPadUp", keys.up),
                ("DPadDown", keys.down),
                ("DPadLeft", keys.left),
                ("DPadRight", keys.right),
            ] {
                bindings.insert(name.to_owned(), keybind_token(bind));
            }
            let cpad = format!(
                "{}{}{}{}",
                keybind_single_char(keys.circle_up, 'W'),
                keybind_single_char(keys.circle_left, 'A'),
                keybind_single_char(keys.circle_down, 'S'),
                keybind_single_char(keys.circle_right, 'D'),
            );
            bindings.insert("CirclePad".to_owned(), cpad);
            bindings.insert("DPad".to_owned(), "DPad".to_owned());
        }
        PromptDevice::Xbox | PromptDevice::PlayStation | PromptDevice::Nintendo => {
            for (name, btn) in [
                ("A", pad.a),
                ("B", pad.b),
                ("X", pad.x),
                ("Y", pad.y),
                ("L", pad.l),
                ("R", pad.r),
                ("ZL", pad.zl),
                ("ZR", pad.zr),
                ("Start", pad.start),
                ("Select", pad.select),
                ("DPadUp", pad.up),
                ("DPadDown", pad.down),
                ("DPadLeft", pad.left),
                ("DPadRight", pad.right),
            ] {
                bindings.insert(name.to_owned(), pad_button_token(device, btn).to_owned());
            }
            let stick = match device {
                PromptDevice::Xbox => "LS",
                _ => "LStick",
            };
            bindings.insert("CirclePad".to_owned(), stick.to_owned());
            bindings.insert("DPad".to_owned(), "DPad".to_owned());
        }
    }
    DynamicInputState {
        device: device.pack_key().to_owned(),
        bindings,
    }
}

fn build_kbm_glyph_set(keys: &Keys) -> PromptGlyphSet {
    let du = keybind_single_char(keys.up, 'C');
    let dl = keybind_single_char(keys.left, 'Q');
    let dd = keybind_single_char(keys.down, 'F');
    let dr = keybind_single_char(keys.right, 'E');
    let cu = keybind_single_char(keys.circle_up, 'W');
    let cl = keybind_single_char(keys.circle_left, 'A');
    let cd = keybind_single_char(keys.circle_down, 'S');
    let cr = keybind_single_char(keys.circle_right, 'D');

    let ud_label = PromptLabel::from_text(&format!("{du}/{dd}"));
    let lr_label = PromptLabel::from_text(&format!("{dl}/{dr}"));

    PromptGlyphSet {
        device: PromptDevice::KeyboardMouse,
        a: keybind_to_glyph(keys.a, PromptLabel::new("ENT")),
        b: keybind_to_glyph(keys.b, PromptLabel::new("ESC")),
        x: keybind_to_glyph(keys.x, PromptLabel::new("X")),
        y: keybind_to_glyph(keys.y, PromptLabel::new("T")),
        l: keybind_to_glyph(keys.l, PromptLabel::new("LMB")),
        r: keybind_to_glyph(keys.r, PromptLabel::new("R")),
        zl: keybind_to_glyph(keys.zl, PromptLabel::new("SPC")),
        zr: keybind_to_glyph(keys.zr, PromptLabel::new("B")),
        dpad: PromptGlyph::WasdCluster([du, dl, dd, dr]),
        dpad_up: keybind_to_glyph(keys.up, PromptLabel::new("C")),
        dpad_down: keybind_to_glyph(keys.down, PromptLabel::new("F")),
        dpad_left: keybind_to_glyph(keys.left, PromptLabel::new("Q")),
        dpad_right: keybind_to_glyph(keys.right, PromptLabel::new("E")),
        dpad_ud: PromptGlyph::Keycap(ud_label),
        dpad_lr: PromptGlyph::Keycap(lr_label),
        circle_pad: PromptGlyph::WasdCluster([cu, cl, cd, cr]),
    }
}

fn build_pad_glyph_set(device: PromptDevice, pad: &PadButtons) -> PromptGlyphSet {
    let stick = match device {
        PromptDevice::Xbox => PromptGlyph::AnalogStick(PromptLabel::new("LS")),
        PromptDevice::PlayStation | PromptDevice::Nintendo => {
            PromptGlyph::AnalogStick(PromptLabel::new("L"))
        }
        _ => PromptGlyph::CirclePad,
    };
    let map = |btn: Button, fallback: PromptGlyph| pad_button_to_glyph(device, btn).unwrap_or(fallback);
    let defaults = match device {
        PromptDevice::Xbox => PromptGlyphSet::xbox_default(),
        PromptDevice::PlayStation => PromptGlyphSet::playstation_default(),
        PromptDevice::Nintendo => PromptGlyphSet::nintendo_default(),
        _ => PromptGlyphSet::original_3ds(),
    };
    PromptGlyphSet {
        device,
        a: map(pad.a, defaults.a),
        b: map(pad.b, defaults.b),
        x: map(pad.x, defaults.x),
        y: map(pad.y, defaults.y),
        l: map(pad.l, defaults.l),
        r: map(pad.r, defaults.r),
        zl: map(pad.zl, defaults.zl),
        zr: map(pad.zr, defaults.zr),
        dpad: PromptGlyph::Dpad(DpadHighlight::All),
        dpad_up: map(pad.up, PromptGlyph::Dpad(DpadHighlight::Up)),
        dpad_down: map(pad.down, PromptGlyph::Dpad(DpadHighlight::Down)),
        dpad_left: map(pad.left, PromptGlyph::Dpad(DpadHighlight::Left)),
        dpad_right: map(pad.right, PromptGlyph::Dpad(DpadHighlight::Right)),
        dpad_ud: PromptGlyph::Dpad(DpadHighlight::UpDown),
        dpad_lr: PromptGlyph::Dpad(DpadHighlight::LeftRight),
        circle_pad: stick,
    }
}

fn pad_button_to_glyph(device: PromptDevice, button: Button) -> Option<PromptGlyph> {
    match (device, button) {
        (_, Button::Unknown) => None,
        (_, Button::DPadUp) => Some(PromptGlyph::Dpad(DpadHighlight::Up)),
        (_, Button::DPadDown) => Some(PromptGlyph::Dpad(DpadHighlight::Down)),
        (_, Button::DPadLeft) => Some(PromptGlyph::Dpad(DpadHighlight::Left)),
        (_, Button::DPadRight) => Some(PromptGlyph::Dpad(DpadHighlight::Right)),

        (PromptDevice::Xbox, Button::South) => Some(PromptGlyph::CircleText(PromptLabel::new("A"))),
        (PromptDevice::Xbox, Button::East) => Some(PromptGlyph::CircleText(PromptLabel::new("B"))),
        (PromptDevice::Xbox, Button::West) => Some(PromptGlyph::CircleText(PromptLabel::new("X"))),
        (PromptDevice::Xbox, Button::North) => Some(PromptGlyph::CircleText(PromptLabel::new("Y"))),
        (PromptDevice::Xbox, Button::LeftTrigger) => Some(PromptGlyph::Bumper(PromptLabel::new("LB"))),
        (PromptDevice::Xbox, Button::RightTrigger) => Some(PromptGlyph::Bumper(PromptLabel::new("RB"))),
        (PromptDevice::Xbox, Button::LeftTrigger2) => Some(PromptGlyph::Trigger(PromptLabel::new("LT"))),
        (PromptDevice::Xbox, Button::RightTrigger2) => Some(PromptGlyph::Trigger(PromptLabel::new("RT"))),
        (PromptDevice::Xbox, Button::LeftThumb) => Some(PromptGlyph::AnalogStick(PromptLabel::new("LS"))),
        (PromptDevice::Xbox, Button::RightThumb) => Some(PromptGlyph::AnalogStick(PromptLabel::new("RS"))),

        (PromptDevice::PlayStation, Button::South) => Some(PromptGlyph::PsShape(PsSymbol::Cross)),
        (PromptDevice::PlayStation, Button::East) => Some(PromptGlyph::PsShape(PsSymbol::Circle)),
        (PromptDevice::PlayStation, Button::West) => Some(PromptGlyph::PsShape(PsSymbol::Square)),
        (PromptDevice::PlayStation, Button::North) => Some(PromptGlyph::PsShape(PsSymbol::Triangle)),
        (PromptDevice::PlayStation, Button::LeftTrigger) => Some(PromptGlyph::Bumper(PromptLabel::new("L1"))),
        (PromptDevice::PlayStation, Button::RightTrigger) => Some(PromptGlyph::Bumper(PromptLabel::new("R1"))),
        (PromptDevice::PlayStation, Button::LeftTrigger2) => Some(PromptGlyph::Trigger(PromptLabel::new("L2"))),
        (PromptDevice::PlayStation, Button::RightTrigger2) => Some(PromptGlyph::Trigger(PromptLabel::new("R2"))),
        (PromptDevice::PlayStation, Button::LeftThumb) => Some(PromptGlyph::AnalogStick(PromptLabel::new("L3"))),
        (PromptDevice::PlayStation, Button::RightThumb) => Some(PromptGlyph::AnalogStick(PromptLabel::new("R3"))),

        (PromptDevice::Nintendo, Button::East) => Some(PromptGlyph::CircleText(PromptLabel::new("A"))),
        (PromptDevice::Nintendo, Button::South) => Some(PromptGlyph::CircleText(PromptLabel::new("B"))),
        (PromptDevice::Nintendo, Button::North) => Some(PromptGlyph::CircleText(PromptLabel::new("X"))),
        (PromptDevice::Nintendo, Button::West) => Some(PromptGlyph::CircleText(PromptLabel::new("Y"))),
        (PromptDevice::Nintendo, Button::LeftTrigger) => Some(PromptGlyph::Bumper(PromptLabel::new("L"))),
        (PromptDevice::Nintendo, Button::RightTrigger) => Some(PromptGlyph::Bumper(PromptLabel::new("R"))),
        (PromptDevice::Nintendo, Button::LeftTrigger2) => Some(PromptGlyph::Trigger(PromptLabel::new("ZL"))),
        (PromptDevice::Nintendo, Button::RightTrigger2) => Some(PromptGlyph::Trigger(PromptLabel::new("ZR"))),
        (PromptDevice::Nintendo, Button::LeftThumb) => Some(PromptGlyph::AnalogStick(PromptLabel::new("L"))),
        (PromptDevice::Nintendo, Button::RightThumb) => Some(PromptGlyph::AnalogStick(PromptLabel::new("R"))),

        (_, Button::Start) => Some(PromptGlyph::Bumper(PromptLabel::new("+"))),
        (_, Button::Select) => Some(PromptGlyph::Bumper(PromptLabel::new("-"))),
        _ => None,
    }
}

fn pad_button_token(device: PromptDevice, button: Button) -> &'static str {
    match (device, button) {
        (_, Button::DPadUp) => "DPadUp",
        (_, Button::DPadDown) => "DPadDown",
        (_, Button::DPadLeft) => "DPadLeft",
        (_, Button::DPadRight) => "DPadRight",
        (PromptDevice::Xbox, Button::South) => "A",
        (PromptDevice::Xbox, Button::East) => "B",
        (PromptDevice::Xbox, Button::West) => "X",
        (PromptDevice::Xbox, Button::North) => "Y",
        (PromptDevice::Xbox, Button::LeftTrigger) => "LB",
        (PromptDevice::Xbox, Button::RightTrigger) => "RB",
        (PromptDevice::Xbox, Button::LeftTrigger2) => "LT",
        (PromptDevice::Xbox, Button::RightTrigger2) => "RT",
        (PromptDevice::Xbox, Button::LeftThumb) => "LS",
        (PromptDevice::Xbox, Button::RightThumb) => "RS",
        (PromptDevice::Xbox, Button::Start) => "Menu",
        (PromptDevice::Xbox, Button::Select) => "View",

        (PromptDevice::PlayStation, Button::South) => "Cross",
        (PromptDevice::PlayStation, Button::East) => "Circle",
        (PromptDevice::PlayStation, Button::West) => "Square",
        (PromptDevice::PlayStation, Button::North) => "Triangle",
        (PromptDevice::PlayStation, Button::LeftTrigger) => "L1",
        (PromptDevice::PlayStation, Button::RightTrigger) => "R1",
        (PromptDevice::PlayStation, Button::LeftTrigger2) => "L2",
        (PromptDevice::PlayStation, Button::RightTrigger2) => "R2",
        (PromptDevice::PlayStation, Button::LeftThumb) => "L3",
        (PromptDevice::PlayStation, Button::RightThumb) => "R3",
        (PromptDevice::PlayStation, Button::Start) => "Options",
        (PromptDevice::PlayStation, Button::Select) => "Share",

        (PromptDevice::Nintendo, Button::East) => "A",
        (PromptDevice::Nintendo, Button::South) => "B",
        (PromptDevice::Nintendo, Button::North) => "X",
        (PromptDevice::Nintendo, Button::West) => "Y",
        (PromptDevice::Nintendo, Button::LeftTrigger) => "L",
        (PromptDevice::Nintendo, Button::RightTrigger) => "R",
        (PromptDevice::Nintendo, Button::LeftTrigger2) => "ZL",
        (PromptDevice::Nintendo, Button::RightTrigger2) => "ZR",
        (PromptDevice::Nintendo, Button::LeftThumb) => "LStick",
        (PromptDevice::Nintendo, Button::RightThumb) => "RStick",
        (PromptDevice::Nintendo, Button::Start) => "Plus",
        (PromptDevice::Nintendo, Button::Select) => "Minus",

        _ => "Unbound",
    }
}

fn mouse_to_glyph(mb: MouseBind) -> PromptGlyph {
    match mb {
        MouseBind::Left => PromptGlyph::Mouse(MouseIcon::Left),
        MouseBind::Right => PromptGlyph::Mouse(MouseIcon::Right),
        MouseBind::Middle => PromptGlyph::Mouse(MouseIcon::Middle),
        MouseBind::WheelUp => PromptGlyph::Mouse(MouseIcon::WheelUp),
        MouseBind::WheelDown => PromptGlyph::Mouse(MouseIcon::WheelDown),
        MouseBind::Back => PromptGlyph::Mouse(MouseIcon::Side4),
        MouseBind::Forward => PromptGlyph::Mouse(MouseIcon::Side5),
        MouseBind::Other(n) => PromptGlyph::Keycap(PromptLabel::from_text(&format!("M{}", n.min(99)))),
    }
}

fn keybind_to_glyph(bind: KeyBind, fallback: PromptLabel) -> PromptGlyph {
    match bind {
        KeyBind::Unbound => PromptGlyph::Keycap(fallback),
        KeyBind::Mouse(mb) => mouse_to_glyph(mb),
        KeyBind::Key(KeyCode::Space) => PromptGlyph::Spacebar,
        KeyBind::Key(code) => PromptGlyph::Keycap(keycode_label(code)),
        KeyBind::Combo { parts, len } => {
            // Prefer the primary non-modifier atom so a combo like Ctrl+E displays crisp `[E]` or mouse icon.
            let slice = &parts[..len as usize];
            let primary = slice
                .iter()
                .rev()
                .find(|a| !a.is_modifier())
                .or_else(|| slice.last());
            match primary {
                Some(InputAtom::Mouse(mb)) => mouse_to_glyph(*mb),
                Some(InputAtom::Key(KeyCode::Space)) => PromptGlyph::Spacebar,
                Some(InputAtom::Key(code)) => PromptGlyph::Keycap(keycode_label(*code)),
                Some(InputAtom::Mod(m)) => PromptGlyph::Keycap(modifier_label(*m)),
                None => PromptGlyph::Keycap(fallback),
            }
        }
    }
}

fn modifier_label(m: ModifierKey) -> PromptLabel {
    match m {
        ModifierKey::Ctrl => PromptLabel::new("CTL"),
        ModifierKey::Shift => PromptLabel::new("SHF"),
        ModifierKey::Alt => PromptLabel::new("ALT"),
        ModifierKey::Super => PromptLabel::new("WIN"),
    }
}

fn keycode_label(code: KeyCode) -> PromptLabel {
    let text = match code {
        KeyCode::KeyA => "A",
        KeyCode::KeyB => "B",
        KeyCode::KeyC => "C",
        KeyCode::KeyD => "D",
        KeyCode::KeyE => "E",
        KeyCode::KeyF => "F",
        KeyCode::KeyG => "G",
        KeyCode::KeyH => "H",
        KeyCode::KeyI => "I",
        KeyCode::KeyJ => "J",
        KeyCode::KeyK => "K",
        KeyCode::KeyL => "L",
        KeyCode::KeyM => "M",
        KeyCode::KeyN => "N",
        KeyCode::KeyO => "O",
        KeyCode::KeyP => "P",
        KeyCode::KeyQ => "Q",
        KeyCode::KeyR => "R",
        KeyCode::KeyS => "S",
        KeyCode::KeyT => "T",
        KeyCode::KeyU => "U",
        KeyCode::KeyV => "V",
        KeyCode::KeyW => "W",
        KeyCode::KeyX => "X",
        KeyCode::KeyY => "Y",
        KeyCode::KeyZ => "Z",
        KeyCode::Digit0 | KeyCode::Numpad0 => "0",
        KeyCode::Digit1 | KeyCode::Numpad1 => "1",
        KeyCode::Digit2 | KeyCode::Numpad2 => "2",
        KeyCode::Digit3 | KeyCode::Numpad3 => "3",
        KeyCode::Digit4 | KeyCode::Numpad4 => "4",
        KeyCode::Digit5 | KeyCode::Numpad5 => "5",
        KeyCode::Digit6 | KeyCode::Numpad6 => "6",
        KeyCode::Digit7 | KeyCode::Numpad7 => "7",
        KeyCode::Digit8 | KeyCode::Numpad8 => "8",
        KeyCode::Digit9 | KeyCode::Numpad9 => "9",
        KeyCode::F1 => "F1",
        KeyCode::F2 => "F2",
        KeyCode::F3 => "F3",
        KeyCode::F4 => "F4",
        KeyCode::F5 => "F5",
        KeyCode::F6 => "F6",
        KeyCode::F7 => "F7",
        KeyCode::F8 => "F8",
        KeyCode::F9 => "F9",
        KeyCode::F10 => "F10",
        KeyCode::F11 => "F11",
        KeyCode::F12 => "F12",
        KeyCode::Enter | KeyCode::NumpadEnter => "ENT",
        KeyCode::Escape => "ESC",
        KeyCode::Backspace => "BS",
        KeyCode::Tab => "TAB",
        KeyCode::Space => "SPC",
        KeyCode::ShiftLeft | KeyCode::ShiftRight => "SHF",
        KeyCode::ControlLeft | KeyCode::ControlRight => "CTL",
        KeyCode::AltLeft | KeyCode::AltRight => "ALT",
        KeyCode::SuperLeft | KeyCode::SuperRight => "WIN",
        KeyCode::ArrowUp => "\u{2191}",
        KeyCode::ArrowDown => "\u{2193}",
        KeyCode::ArrowLeft => "\u{2190}",
        KeyCode::ArrowRight => "\u{2192}",
        KeyCode::Delete => "DEL",
        KeyCode::Insert => "INS",
        KeyCode::Home => "HOM",
        KeyCode::End => "END",
        KeyCode::PageUp => "PGU",
        KeyCode::PageDown => "PGD",
        KeyCode::Minus | KeyCode::NumpadSubtract => "-",
        KeyCode::Equal | KeyCode::NumpadAdd => "+",
        KeyCode::Slash | KeyCode::NumpadDivide => "/",
        KeyCode::Period | KeyCode::NumpadDecimal => ".",
        _ => "?",
    };
    PromptLabel::from_text(text)
}

fn keybind_single_char(bind: KeyBind, fallback: char) -> char {
    match bind {
        KeyBind::Key(code) => {
            let label = keycode_label(code);
            label.as_slice().first().copied().unwrap_or(fallback)
        }
        _ => fallback,
    }
}

fn keybind_token(bind: KeyBind) -> String {
    match bind {
        KeyBind::Unbound => "Unbound".to_owned(),
        KeyBind::Mouse(MouseBind::Left) => "LMB".to_owned(),
        KeyBind::Mouse(MouseBind::Right) => "RMB".to_owned(),
        KeyBind::Mouse(MouseBind::Middle) => "MMB".to_owned(),
        KeyBind::Mouse(MouseBind::WheelUp) => "MWU".to_owned(),
        KeyBind::Mouse(MouseBind::WheelDown) => "MWD".to_owned(),
        KeyBind::Mouse(MouseBind::Back) => "MB4".to_owned(),
        KeyBind::Mouse(MouseBind::Forward) => "MB5".to_owned(),
        KeyBind::Mouse(MouseBind::Other(n)) => format!("MB{n}"),
        KeyBind::Key(KeyCode::Space) => "Space".to_owned(),
        KeyBind::Key(KeyCode::Enter | KeyCode::NumpadEnter) => "Enter".to_owned(),
        KeyBind::Key(KeyCode::Escape) => "Esc".to_owned(),
        KeyBind::Key(KeyCode::Backspace) => "Backspace".to_owned(),
        KeyBind::Key(KeyCode::ShiftLeft | KeyCode::ShiftRight) => "Shift".to_owned(),
        KeyBind::Key(KeyCode::ControlLeft | KeyCode::ControlRight) => "Ctrl".to_owned(),
        KeyBind::Key(KeyCode::AltLeft | KeyCode::AltRight) => "Alt".to_owned(),
        KeyBind::Key(KeyCode::Tab) => "Tab".to_owned(),
        KeyBind::Key(KeyCode::ArrowUp) => "Up".to_owned(),
        KeyBind::Key(KeyCode::ArrowDown) => "Down".to_owned(),
        KeyBind::Key(KeyCode::ArrowLeft) => "Left".to_owned(),
        KeyBind::Key(KeyCode::ArrowRight) => "Right".to_owned(),
        KeyBind::Key(code) => keycode_label(code).as_slice().iter().collect(),
        KeyBind::Combo { parts, len } => {
            let slice = &parts[..len as usize];
            let primary = slice.iter().rev().find(|a| !a.is_modifier()).or_else(|| slice.last());
            match primary {
                Some(InputAtom::Mouse(mb)) => keybind_token(KeyBind::Mouse(*mb)),
                Some(InputAtom::Key(code)) => keybind_token(KeyBind::Key(*code)),
                Some(InputAtom::Mod(m)) => m.as_token().to_owned(),
                None => "Unbound".to_owned(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_detect_switches_between_kbm_and_controllers() {
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::Auto, false, ButtonLabels::Auto, ButtonLabels::PlayStation),
            PromptDevice::KeyboardMouse
        );
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::Auto, true, ButtonLabels::Auto, ButtonLabels::PlayStation),
            PromptDevice::PlayStation
        );
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::Auto, true, ButtonLabels::Auto, ButtonLabels::Nintendo),
            PromptDevice::Nintendo
        );
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::Auto, true, ButtonLabels::Auto, ButtonLabels::Xbox),
            PromptDevice::Xbox
        );
        // Explicit pad_labels overrides detected controller style in Auto mode.
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::Auto, true, ButtonLabels::PlayStation, ButtonLabels::Xbox),
            PromptDevice::PlayStation
        );
        // Explicit ButtonPromptStyle overrides auto-detection regardless of last input device.
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::Original3ds, true, ButtonLabels::Auto, ButtonLabels::Xbox),
            PromptDevice::Original3ds
        );
        assert_eq!(
            resolve_prompt_device(ButtonPromptStyle::KeyboardMouse, true, ButtonLabels::Auto, ButtonLabels::Xbox),
            PromptDevice::KeyboardMouse
        );
    }

    #[test]
    fn kbm_prompt_glyphs_reflect_live_rebindings() {
        let mut keys = Keys::default();
        let pad = PadButtons::default();
        let def = build_prompt_glyph_set(PromptDevice::KeyboardMouse, &keys, &pad);
        assert_eq!(def.l, PromptGlyph::Mouse(MouseIcon::Left));
        assert_eq!(def.zl, PromptGlyph::Spacebar);
        assert_eq!(def.dpad_left, PromptGlyph::Keycap(PromptLabel::new("Q")));
        assert_eq!(def.dpad_right, PromptGlyph::Keycap(PromptLabel::new("E")));
        assert_eq!(def.circle_pad, PromptGlyph::WasdCluster(['W', 'A', 'S', 'D']));

        // Rebind A -> E, B -> Escape, R -> Right Mouse, Circle Pad -> Arrow keys
        keys.a = KeyBind::Key(KeyCode::KeyE);
        keys.b = KeyBind::Key(KeyCode::Escape);
        keys.r = KeyBind::Mouse(MouseBind::Right);
        keys.circle_up = KeyBind::Key(KeyCode::ArrowUp);
        keys.circle_down = KeyBind::Key(KeyCode::ArrowDown);
        keys.circle_left = KeyBind::Key(KeyCode::ArrowLeft);
        keys.circle_right = KeyBind::Key(KeyCode::ArrowRight);
        let custom = build_prompt_glyph_set(PromptDevice::KeyboardMouse, &keys, &pad);
        assert_eq!(custom.a, PromptGlyph::Keycap(PromptLabel::new("E")));
        assert_eq!(custom.b, PromptGlyph::Keycap(PromptLabel::new("ESC")));
        assert_eq!(custom.r, PromptGlyph::Mouse(MouseIcon::Right));
        assert_eq!(custom.circle_pad, PromptGlyph::WasdCluster(['↑', '←', '↓', '→']));

        let dyn_state = build_dynamic_input_state(PromptDevice::KeyboardMouse, &keys, &pad);
        assert_eq!(dyn_state.device, "keyboard");
        assert_eq!(dyn_state.bindings.get("L").map(String::as_str), Some("LMB"));
        assert_eq!(dyn_state.bindings.get("R").map(String::as_str), Some("RMB"));
        assert_eq!(dyn_state.bindings.get("ZL").map(String::as_str), Some("Space"));
        assert_eq!(dyn_state.bindings.get("A").map(String::as_str), Some("E"));
    }

    #[test]
    fn gamepad_prompt_glyphs_follow_rebindings_for_xbox_ps_nintendo() {
        let keys = Keys::default();
        let mut pad = PadButtons::default();
        // Default: A=East, B=South, L=LeftTrigger, R=RightTrigger
        let ps = build_prompt_glyph_set(PromptDevice::PlayStation, &keys, &pad);
        assert_eq!(ps.a, PromptGlyph::PsShape(PsSymbol::Circle));
        assert_eq!(ps.b, PromptGlyph::PsShape(PsSymbol::Cross));
        assert_eq!(ps.l, PromptGlyph::Bumper(PromptLabel::new("L1")));
        assert_eq!(ps.r, PromptGlyph::Bumper(PromptLabel::new("R1")));

        // Swap A/B (Western confirm on South) + swap R/ZR
        pad.a = Button::South;
        pad.b = Button::East;
        pad.r = Button::RightTrigger2;
        let ps_swapped = build_prompt_glyph_set(PromptDevice::PlayStation, &keys, &pad);
        assert_eq!(ps_swapped.a, PromptGlyph::PsShape(PsSymbol::Cross));
        assert_eq!(ps_swapped.b, PromptGlyph::PsShape(PsSymbol::Circle));
        assert_eq!(ps_swapped.r, PromptGlyph::Trigger(PromptLabel::new("R2")));

        let xbox = build_prompt_glyph_set(PromptDevice::Xbox, &keys, &pad);
        assert_eq!(xbox.a, PromptGlyph::CircleText(PromptLabel::new("A")));
        assert_eq!(xbox.b, PromptGlyph::CircleText(PromptLabel::new("B")));
        assert_eq!(xbox.l, PromptGlyph::Bumper(PromptLabel::new("LB")));
        assert_eq!(xbox.r, PromptGlyph::Trigger(PromptLabel::new("RT")));

        let nintendo = build_prompt_glyph_set(PromptDevice::Nintendo, &keys, &pad);
        assert_eq!(nintendo.a, PromptGlyph::CircleText(PromptLabel::new("B")));
        assert_eq!(nintendo.b, PromptGlyph::CircleText(PromptLabel::new("A")));
        assert_eq!(nintendo.l, PromptGlyph::Bumper(PromptLabel::new("L")));
        assert_eq!(nintendo.r, PromptGlyph::Trigger(PromptLabel::new("ZR")));
    }
}
