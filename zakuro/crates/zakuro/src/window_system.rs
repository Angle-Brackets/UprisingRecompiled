//! Linux: whether the window opens on Wayland or on X11 (XWayland in a Wayland session).
//!
//! `winit` picks Wayland whenever `WAYLAND_DISPLAY` (or `WAYLAND_SOCKET`) is set and not empty,
//! and X11 otherwise; `WINIT_UNIX_BACKEND` is gone since 0.29. Steam's overlay
//! (`gameoverlayrenderer.so`, preloaded into the games it launches) only hooks X11 windows, and
//! Steam only switches a controller to the game's Steam Input config while it sees the game's
//! X11 window focused. A game launched by Steam on native Wayland gets neither: Steam Input
//! stays on the Desktop config, so the Steam Virtual Gamepad the game is handed sends nothing.
//! So when Steam launched us in a Wayland session that has XWayland, Automatic takes X11.
//!
//! Precedence, first that applies:
//! 1. `ZAKURO_X11` (`1` X11, `0` Wayland) for one launch, e.g. in Steam's launch options;
//! 2. the setting, when not Automatic;
//! 3. `SDL_VIDEODRIVER=x11`, the usual way games are told to use X11 (`wayland` there is
//!    left alone: Hyprland's wiki sets it for the whole session);
//! 4. launched by Steam, with both a Wayland and an X11 display: X11;
//! 5. what `winit` picks on its own.
//!
//! A choice the session has no display for is dropped, so the window still opens.

use crate::settings::WindowSystem;

/// what the window opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Wayland,
    X11,
}

impl Platform {
    pub fn name(self) -> &'static str {
        match self {
            Platform::Wayland => "Wayland",
            Platform::X11 => "X11",
        }
    }
}

/// what the choice is made from, read from the environment once at launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnv {
    /// `WAYLAND_DISPLAY` or `WAYLAND_SOCKET` set and not empty, as `winit` reads them.
    pub wayland: bool,
    /// `DISPLAY` set and not empty.
    pub x11: bool,
    /// `ZAKURO_X11`.
    pub zakuro_x11: Option<String>,
    /// `SDL_VIDEODRIVER`.
    pub sdl_videodriver: Option<String>,
    /// the variable that shows Steam launched us, when one does.
    pub steam: Option<&'static str>,
}

/// variables Steam sets for what it launches, non-Steam shortcuts included.
const STEAM_VARS: [&str; 3] = ["SteamGameId", "SteamOverlayGameId", "SteamAppId"];

impl SessionEnv {
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| get(name).filter(|value| !value.trim().is_empty());
        let steam = STEAM_VARS.into_iter().find(|name| set(name).is_some()).or_else(|| {
            set("LD_PRELOAD")
                .is_some_and(|preload| preload.contains("gameoverlayrenderer"))
                .then_some("LD_PRELOAD")
        });
        SessionEnv {
            wayland: set("WAYLAND_DISPLAY").or_else(|| set("WAYLAND_SOCKET")).is_some(),
            x11: set("DISPLAY").is_some(),
            zakuro_x11: set("ZAKURO_X11"),
            sdl_videodriver: set("SDL_VIDEODRIVER"),
            steam,
        }
    }

    /// what `winit` opens on when not told.
    fn native(&self) -> Option<Platform> {
        if self.wayland {
            Some(Platform::Wayland)
        } else if self.x11 {
            Some(Platform::X11)
        } else {
            None
        }
    }

    fn has(&self, platform: Platform) -> bool {
        match platform {
            Platform::Wayland => self.wayland,
            Platform::X11 => self.x11,
        }
    }
}

/// what the window opens on, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// tell `winit` to use this, rather than leave it to pick.
    pub force: Option<Platform>,
    /// what it opens on, none without any display.
    pub platform: Option<Platform>,
    pub reason: String,
}

fn parse_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "x11" | "xwayland" => Some(true),
        "0" | "false" | "no" | "off" | "wayland" => Some(false),
        _ => None,
    }
}

pub fn decide(setting: WindowSystem, env: &SessionEnv) -> Decision {
    let native = env.native();
    let mut dropped = String::new();
    let mut wanted: Option<(Platform, String)> = None;

    if let Some(value) = &env.zakuro_x11 {
        match parse_flag(value) {
            Some(x11) => {
                let platform = if x11 { Platform::X11 } else { Platform::Wayland };
                wanted = Some((platform, format!("ZAKURO_X11={value}")));
            }
            None => dropped = format!("ZAKURO_X11={value} is not 1 or 0; "),
        }
    }
    if wanted.is_none() {
        wanted = match setting {
            WindowSystem::X11 => Some((Platform::X11, "the Window system setting".to_owned())),
            WindowSystem::Wayland => Some((Platform::Wayland, "the Window system setting".to_owned())),
            WindowSystem::Auto => None,
        };
    }
    if wanted.is_none() {
        let first = env.sdl_videodriver.as_deref().and_then(|list| list.split(',').next());
        if first.is_some_and(|driver| driver.trim().eq_ignore_ascii_case("x11")) {
            wanted = Some((Platform::X11, "SDL_VIDEODRIVER=x11".to_owned()));
        }
    }
    if let Some((platform, why)) = wanted {
        if env.has(platform) {
            return Decision { force: Some(platform), platform: Some(platform), reason: format!("{dropped}asked for by {why}") };
        }
        let var = if platform == Platform::X11 { "DISPLAY" } else { "WAYLAND_DISPLAY" };
        dropped = format!("{dropped}{why} asks for {}, but {var} is not set; ", platform.name());
    }

    if let Some(var) = env.steam {
        if env.wayland && env.x11 {
            return Decision {
                force: Some(Platform::X11),
                platform: Some(Platform::X11),
                reason: format!(
                    "{dropped}launched by Steam ({var} is set) in a Wayland session: Steam's overlay \
                     and Steam Input only find X11 windows (Window system setting or ZAKURO_X11=0 for Wayland)"
                ),
            };
        }
    }

    let reason = match native {
        Some(Platform::Wayland) => "the session's default (WAYLAND_DISPLAY is set)",
        Some(Platform::X11) => "the session's default (no Wayland display)",
        None => "no display set",
    };
    Decision { force: None, platform: native, reason: format!("{dropped}{reason}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &[(&str, &str)]) -> SessionEnv {
        SessionEnv::from_lookup(|name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned()))
    }

    const WAYLAND: [(&str, &str); 2] = [("WAYLAND_DISPLAY", "wayland-1"), ("DISPLAY", ":0")];

    fn with(extra: &[(&'static str, &'static str)]) -> SessionEnv {
        let mut vars = WAYLAND.to_vec();
        vars.extend_from_slice(extra);
        env(&vars)
    }

    #[test]
    fn reads_the_session_like_winit() {
        let session = env(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", ":1")]);
        assert!(!session.wayland, "an empty WAYLAND_DISPLAY is no Wayland, as in winit");
        assert!(session.x11);
        assert!(env(&[("WAYLAND_SOCKET", "5")]).wayland);
        assert_eq!(env(&[]), SessionEnv::default());
    }

    #[test]
    fn a_plain_wayland_session_stays_on_wayland() {
        let decision = decide(WindowSystem::Auto, &with(&[]));
        assert_eq!((decision.force, decision.platform), (None, Some(Platform::Wayland)));
        let x11_only = decide(WindowSystem::Auto, &env(&[("DISPLAY", ":0")]));
        assert_eq!((x11_only.force, x11_only.platform), (None, Some(Platform::X11)));
        assert_eq!(decide(WindowSystem::Auto, &env(&[])).platform, None);
    }

    #[test]
    fn steam_under_wayland_takes_x11() {
        for var in ["SteamGameId", "SteamOverlayGameId", "SteamAppId"] {
            let decision = decide(WindowSystem::Auto, &with(&[(var, "0")]));
            assert_eq!(decision.force, Some(Platform::X11), "{var}");
            assert!(decision.reason.contains(var), "{}", decision.reason);
        }
        let preload = with(&[("LD_PRELOAD", "/x/ubuntu12_64/gameoverlayrenderer.so:/x/ubuntu12_32/gameoverlayrenderer.so")]);
        assert_eq!(decide(WindowSystem::Auto, &preload).force, Some(Platform::X11));
        // other preloads and empty Steam variables are not Steam
        assert_eq!(decide(WindowSystem::Auto, &with(&[("LD_PRELOAD", "libmangohud.so"), ("SteamGameId", "")])).force, None);
    }

    #[test]
    fn steam_without_xwayland_or_wayland_is_left_alone() {
        let no_xwayland = decide(WindowSystem::Auto, &env(&[("WAYLAND_DISPLAY", "wayland-0"), ("SteamGameId", "1")]));
        assert_eq!((no_xwayland.force, no_xwayland.platform), (None, Some(Platform::Wayland)));
        // gamescope / an X11 desktop: already X11
        let x11 = decide(WindowSystem::Auto, &env(&[("DISPLAY", ":0"), ("SteamGameId", "1")]));
        assert_eq!((x11.force, x11.platform), (None, Some(Platform::X11)));
    }

    #[test]
    fn an_explicit_wayland_choice_beats_steam() {
        let steam = [("SteamGameId", "123")];
        let setting = decide(WindowSystem::Wayland, &with(&steam));
        assert_eq!(setting.force, Some(Platform::Wayland));
        let variable = decide(WindowSystem::Auto, &with(&[("SteamGameId", "123"), ("ZAKURO_X11", "0")]));
        assert_eq!(variable.force, Some(Platform::Wayland));
        // the session-wide SDL_VIDEODRIVER=wayland Hyprland's wiki suggests is not a choice
        let sdl = decide(WindowSystem::Auto, &with(&[("SteamGameId", "123"), ("SDL_VIDEODRIVER", "wayland")]));
        assert_eq!(sdl.force, Some(Platform::X11));
    }

    #[test]
    fn x11_can_be_asked_for_without_steam() {
        assert_eq!(decide(WindowSystem::X11, &with(&[])).force, Some(Platform::X11));
        for value in ["1", "true", "x11", "YES"] {
            assert_eq!(decide(WindowSystem::Auto, &with(&[("ZAKURO_X11", value)])).force, Some(Platform::X11), "{value}");
        }
        assert_eq!(decide(WindowSystem::Auto, &with(&[("SDL_VIDEODRIVER", "x11,wayland")])).force, Some(Platform::X11));
        assert_eq!(decide(WindowSystem::Auto, &with(&[("SDL_VIDEODRIVER", "wayland,x11")])).force, None);
    }

    #[test]
    fn the_variable_beats_the_setting() {
        let decision = decide(WindowSystem::Wayland, &with(&[("ZAKURO_X11", "1")]));
        assert_eq!(decision.force, Some(Platform::X11));
        assert!(decision.reason.contains("ZAKURO_X11=1"), "{}", decision.reason);
        let decision = decide(WindowSystem::X11, &with(&[("ZAKURO_X11", "0")]));
        assert_eq!(decision.force, Some(Platform::Wayland));
        // a value that means nothing falls through to the setting, and says so
        let decision = decide(WindowSystem::X11, &with(&[("ZAKURO_X11", "maybe")]));
        assert_eq!(decision.force, Some(Platform::X11));
        assert!(decision.reason.contains("ZAKURO_X11=maybe"), "{}", decision.reason);
    }

    #[test]
    fn a_choice_without_its_display_still_opens_a_window() {
        let wayland_only = env(&[("WAYLAND_DISPLAY", "wayland-0")]);
        let decision = decide(WindowSystem::X11, &wayland_only);
        assert_eq!((decision.force, decision.platform), (None, Some(Platform::Wayland)));
        assert!(decision.reason.contains("DISPLAY is not set"), "{}", decision.reason);
        let x11_only = env(&[("DISPLAY", ":0"), ("ZAKURO_X11", "0")]);
        let decision = decide(WindowSystem::Auto, &x11_only);
        assert_eq!((decision.force, decision.platform), (None, Some(Platform::X11)));
        assert!(decision.reason.contains("WAYLAND_DISPLAY is not set"), "{}", decision.reason);
    }
}
