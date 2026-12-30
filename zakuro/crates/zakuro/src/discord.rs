//! Discord Rich Presence: what the game is doing, shown on the player's
//! Discord profile. It talks to the Discord app on this computer through its
//! local IPC pipe; with no Discord app running here, nothing happens.

use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use zakuro_gpu::ScreenLayout;

/// the Discord application the presence shows as, its name the "Playing"
/// line, made at https://discord.com/developers/applications
const APP_ID: &str = "1564029962808463410";
const REPO_URL: &str = "https://github.com/Angle-Brackets/UprisingRecompiled";

/// Official Kid Icarus: Uprising Solo Mode chapter titles (Chapters 1–25).
pub const KIU_CHAPTER_TITLES: [&str; 25] = [
    "That Burning Town",
    "Magnus and the Dark Lord",
    "Heads of the Hewdraw",
    "The Reaper's Line of Sight",
    "Pandora's Labyrinth of Deceit",
    "Dark Pit",
    "The Seafloor Palace",
    "The Space-Pirate Ship",
    "Medusa's Final Battle",
    "The Wish Seed",
    "Viridi, Goddess of Nature",
    "Wrath of the Reset Bomb",
    "The Lunar Sanctum",
    "Lightning Battle",
    "Mysterious Invaders",
    "The Aurum Hive",
    "The Aurum Brain",
    "The Ring of Chaos",
    "The Lightning Chariot",
    "Palutena's Temple",
    "The Chaos Vortex",
    "Scorched Feathers",
    "Lord of the Underworld",
    "The Three Trials",
    "The War's End",
];

/// Stage/chapter detected from guest RomFS reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedStage {
    Chapter(u8),
    Multiplayer,
}

/// Maps RomFS-relative byte ranges of KIU chapter & multiplayer archives so we can
/// identify the exact active chapter (1–25) across USA/EUR/JPN ROMs with zero RAM hacks.
#[derive(Debug, Default, Clone)]
pub struct RomChapterIndex {
    ranges: Vec<(u64, u64, DetectedStage)>,
}

impl RomChapterIndex {
    pub fn from_title(title: &zakuro_fs::Title) -> Self {
        let Some(romfs) = title.romfs.as_ref() else {
            return Self::default();
        };
        let region = ["us", "eu_en", "eu", "jp", "us_en"]
            .into_iter()
            .find(|cand| romfs.lookup(&format!("{cand}/info/common.zrc")).is_ok());
        let Some(region) = region else {
            return Self::default();
        };
        let mut ranges = Vec::new();
        let mut push_path = |path: &str, stage: DetectedStage| {
            if let Ok(entry) = romfs.lookup(path) {
                let start = romfs.file_data_offset(&entry).saturating_sub(romfs.base);
                let end = start.saturating_add(entry.data_size);
                if end > start {
                    ranges.push((start, end, stage));
                }
            }
        };
        for ch in 1u8..=25 {
            // Chapter dialogue portraits & air/land stage archives (`aXX0.zrc`, `aXX01.zrc`, `aXX02.zrc`, `lXX01.zrc`).
            push_path(&format!("{region}/info/a{ch:02}0.zrc"), DetectedStage::Chapter(ch));
            for sub in ["us_fr", "us_es", "eu_de", "eu_es", "eu_fr", "eu_it"] {
                push_path(&format!("{sub}/info/a{ch:02}0.zrc"), DetectedStage::Chapter(ch));
            }
            push_path(&format!("{region}/stage/a{ch:02}01.zrc"), DetectedStage::Chapter(ch));
            push_path(&format!("{region}/stage/a{ch:02}02.zrc"), DetectedStage::Chapter(ch));
            push_path(&format!("{region}/stage/l{ch:02}01.zrc"), DetectedStage::Chapter(ch));
        }
        for mp in 1u8..=10 {
            push_path(&format!("{region}/stage/m{mp:02}01.zrc"), DetectedStage::Multiplayer);
            push_path(&format!("{region}/stage/b{mp:02}01.zrc"), DetectedStage::Multiplayer);
        }
        Self { ranges }
    }

    pub fn detect_from_offsets(&self, offsets: &[u64]) -> Option<DetectedStage> {
        let mut found = None;
        for &off in offsets {
            for &(start, end, stage) in &self.ranges {
                if off >= start && off < end {
                    found = Some(stage);
                    break;
                }
            }
        }
        found
    }

    #[cfg(test)]
    pub fn chapter_count(&self) -> usize {
        let mut seen = [false; 25];
        for &(_, _, stage) in &self.ranges {
            if let DetectedStage::Chapter(n) = stage {
                if (1..=25).contains(&n) {
                    seen[(n - 1) as usize] = true;
                }
            }
        }
        seen.into_iter().filter(|&b| b).count()
    }
}

/// Builds a rich Discord Rich Presence activity for Kid Icarus: Uprising from live UI & battle state.
#[allow(clippy::too_many_arguments)]
pub fn build_kiu_activity(
    on_title: bool,
    layout: ScreenLayout,
    in_play: bool,
    paused: bool,
    game_mode: u32,
    stage: Option<DetectedStage>,
    in_room: bool,
    since: u64,
) -> Activity {
    let (details, state) = if on_title {
        ("Title Screen".to_owned(), Some("Kid Icarus: Uprising Recompiled".to_owned()))
    } else if in_play || layout == ScreenLayout::Pause {
        let details = match stage {
            Some(DetectedStage::Chapter(n)) if (1..=25).contains(&n) => {
                format!("Chapter {n}: {}", KIU_CHAPTER_TITLES[(n - 1) as usize])
            }
            Some(DetectedStage::Multiplayer) => "Together — Multiplayer Battle".to_owned(),
            _ if in_room => "Together — Online Room".to_owned(),
            _ => "Solo Battle".to_owned(),
        };
        let phase = if paused || layout == ScreenLayout::Pause {
            "Paused"
        } else {
            match game_mode {
                kiu_common::GAME_FLYING => "Air Battle",
                kiu_common::GAME_VEHICLE => "Piloting a Vehicle",
                _ => "Land Battle",
            }
        };
        let state = if in_room {
            format!("{phase} · Online Room")
        } else {
            phase.to_owned()
        };
        (details, Some(state))
    } else {
        let details = match layout {
            ScreenLayout::FileSelect => "Selecting Save File",
            ScreenLayout::NewFileProfile => "Creating Profile",
            ScreenLayout::ModeSelect => "Main Menu",
            ScreenLayout::SoloHub => "Solo Mode",
            ScreenLayout::ChapterSelect => "Choosing a Chapter",
            ScreenLayout::FiendsCauldron => "Betting at Fiend's Cauldron",
            ScreenLayout::IdolToss => "Tossing Eggs at Idol Toss",
            ScreenLayout::MidstageProgress => "Loading Next Stage",
            ScreenLayout::Continue => "Continue?",
            ScreenLayout::Restart => "Returning to Battle",
            ScreenLayout::MenuBoard => "In the Menus",
            ScreenLayout::WeaponSelect => "Equipping Weapons & Powers",
            ScreenLayout::FuseSplitDeck => "Fusing Weapons",
            ScreenLayout::Together => "Together — Multiplayer",
            _ => "In the Menus",
        };
        let state = if in_room || layout == ScreenLayout::Together {
            "Together — Online Room"
        } else if matches!(
            layout,
            ScreenLayout::FileSelect | ScreenLayout::NewFileProfile | ScreenLayout::ModeSelect
        ) {
            "In the Menus"
        } else {
            "Solo Mode"
        };
        (details.to_owned(), Some(state.to_owned()))
    };
    Activity { details, state, since }
}

/// how often a Discord that is closed or not there yet is tried again.
const RETRY: Duration = Duration::from_secs(20);

/// the IPC frames' kinds.
const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub details: String,
    pub state: Option<String>,
    /// when the game started, in seconds since 1970, for the time played.
    pub since: u64,
}

/// the presence shown, kept up to date by a thread of its own so a slow or
/// missing Discord never holds up a frame.
pub struct Presence {
    shown: Option<Activity>,
    to: Sender<Option<Activity>>,
}

impl Presence {
    pub fn new() -> Presence {
        let (to, from) = mpsc::channel();
        // ponytail: the thread sleeps for the program's life even with the presence off
        if let Err(error) = std::thread::Builder::new().name("discord".into()).spawn(move || run(&from)) {
            log::warn!("no Discord presence, {error}");
        }
        Presence { shown: None, to }
    }

    /// shows what the game is doing, or nothing, when it has changed.
    pub fn show(&mut self, activity: Option<Activity>) {
        if activity != self.shown {
            self.shown = activity.clone();
            let _ = self.to.send(activity);
        }
    }
}

fn run(from: &Receiver<Option<Activity>>) {
    let mut wanted: Option<Activity> = None;
    let mut pending = false;
    let mut pipe: Option<Box<dyn Pipe>> = None;
    loop {
        match from.recv_timeout(RETRY) {
            Ok(activity) => {
                wanted = activity;
                pending = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // ponytail: a Discord closed while nothing changes is only noticed at the next change
        if !pending {
            continue;
        }
        if pipe.is_none() {
            if wanted.is_none() {
                // nothing shown, nothing to clear
                pending = false;
                continue;
            }
            pipe = connect().ok();
        }
        let Some(open) = &mut pipe else { continue };
        match set_activity(open, wanted.as_ref(), std::process::id()) {
            Ok(()) => pending = false,
            Err(error) => {
                log::info!("lost Discord, {error}");
                pipe = None;
            }
        }
    }
}

trait Pipe: Read + Write + Send {}
impl<T: Read + Write + Send> Pipe for T {}

/// the first Discord pipe there is, shaken hands with.
fn connect() -> io::Result<Box<dyn Pipe>> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for n in 0..10 {
        match open(n) {
            Ok(mut pipe) => {
                send(&mut pipe, HANDSHAKE, &format!(r#"{{"v":1,"client_id":"{APP_ID}"}}"#))?;
                log::info!("showing the game on Discord");
                return Ok(pipe);
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

#[cfg(windows)]
fn open(n: u32) -> io::Result<Box<dyn Pipe>> {
    let pipe = std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\discord-ipc-{n}"))?;
    Ok(Box::new(pipe))
}

#[cfg(unix)]
fn unix_ipc_candidates(n: u32) -> Vec<std::path::PathBuf> {
    let base = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(std::env::var_os)
        .unwrap_or_else(|| "/tmp".into());
    let base = std::path::PathBuf::from(base);
    let sock = format!("discord-ipc-{n}");
    vec![
        base.join(&sock),
        // Flatpak Discord (common on Linux desktops and SteamOS)
        base.join("app/com.discordapp.Discord").join(&sock),
        // Snap Discord (Ubuntu)
        base.join("snap.discord").join(&sock),
    ]
}

#[cfg(unix)]
fn open(n: u32) -> io::Result<Box<dyn Pipe>> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for path in unix_ipc_candidates(n) {
        match std::os::unix::net::UnixStream::connect(&path) {
            Ok(socket) => return Ok(Box::new(socket)),
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn set_activity(pipe: &mut impl Pipe, activity: Option<&Activity>, pid: u32) -> io::Result<()> {
    let activity = match activity {
        Some(activity) => {
            let details = escape_json(&activity.details);
            let buttons = format!(r#""buttons":[{{"label":"View on GitHub","url":"{REPO_URL}"}}]"#);
            match &activity.state {
                Some(state) if !state.is_empty() => {
                    let state = escape_json(state);
                    format!(
                        r#"{{"details":"{details}","state":"{state}","timestamps":{{"start":{}}},{buttons}}}"#,
                        activity.since
                    )
                }
                _ => format!(
                    r#"{{"details":"{details}","timestamps":{{"start":{}}},{buttons}}}"#,
                    activity.since
                ),
            }
        }
        None => "null".to_owned(),
    };
    send(pipe, FRAME, &format!(r#"{{"cmd":"SET_ACTIVITY","args":{{"pid":{pid},"activity":{activity}}},"nonce":"{pid}"}}"#))
}

/// one frame out, then Discord's answer, an error when it closed the pipe.
fn send(pipe: &mut impl Pipe, op: u32, json: &str) -> io::Result<()> {
    pipe.write_all(&frame(op, json))?;
    let mut header = [0; 8];
    pipe.read_exact(&mut header)?;
    let [op, len] = [0, 4].map(|at| u32::from_le_bytes(header[at..at + 4].try_into().unwrap()));
    let mut answer = vec![0; len as usize];
    pipe.read_exact(&mut answer)?;
    let answer = String::from_utf8_lossy(&answer);
    if op == CLOSE {
        return Err(io::Error::new(io::ErrorKind::ConnectionAborted, answer.into_owned()));
    }
    if answer.contains(r#""evt":"ERROR""#) {
        log::warn!("Discord did not take the presence: {answer}");
    }
    Ok(())
}

fn frame(op: u32, json: &str) -> Vec<u8> {
    let mut frame = op.to_le_bytes().to_vec();
    frame.extend((json.len() as u32).to_le_bytes());
    frame.extend(json.as_bytes());
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Discord's end: answers read from, frames written to.
    struct Fake {
        answers: io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Read for Fake {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.answers.read(buf)
        }
    }

    impl Write for Fake {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_activity_goes_out_framed_and_a_close_is_an_error() {
        let flying = build_kiu_activity(
            false,
            ScreenLayout::TopOnly,
            true,
            false,
            kiu_common::GAME_FLYING,
            Some(DetectedStage::Chapter(9)),
            false,
            1_700_000_000,
        );
        let mut pipe = Fake { answers: io::Cursor::new(frame(FRAME, r#"{"evt":null}"#)), written: Vec::new() };
        set_activity(&mut pipe, Some(&flying), 42).unwrap();
        let json = r#"{"cmd":"SET_ACTIVITY","args":{"pid":42,"activity":{"details":"Chapter 9: Medusa's Final Battle","state":"Air Battle","timestamps":{"start":1700000000},"buttons":[{"label":"View on GitHub","url":"https://github.com/Angle-Brackets/UprisingRecompiled"}]}},"nonce":"42"}"#;
        assert_eq!(pipe.written, frame(FRAME, json));
        let len_bytes = (json.len() as u32).to_le_bytes();
        assert_eq!(&pipe.written[..8], &[1, 0, 0, 0, len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]);

        let cauldron = build_kiu_activity(
            false,
            ScreenLayout::FiendsCauldron,
            false,
            false,
            0,
            None,
            false,
            1_700_000_000,
        );
        assert_eq!(cauldron.details, "Betting at Fiend's Cauldron");
        assert_eq!(cauldron.state.as_deref(), Some("Solo Mode"));

        let vehicle = build_kiu_activity(
            false,
            ScreenLayout::TopOnly,
            true,
            false,
            kiu_common::GAME_VEHICLE,
            Some(DetectedStage::Chapter(25)),
            true,
            1_700_000_000,
        );
        assert_eq!(vehicle.details, "Chapter 25: The War's End");
        assert_eq!(vehicle.state.as_deref(), Some("Piloting a Vehicle · Online Room"));

        let mut pipe = Fake { answers: io::Cursor::new(frame(CLOSE, r#"{"code":4000}"#)), written: Vec::new() };
        assert!(set_activity(&mut pipe, None, 42).is_err());
        assert!(String::from_utf8_lossy(&pipe.written).contains(r#""activity":null"#));
    }

    #[test]
    #[ignore = "requires local KIU ROM to verify all 25 RomFS chapter offsets"]
    fn rom_chapter_index_maps_all_25_chapters_in_real_rom() {
        let rom_path = std::env::var("KIU_VERIFY_ROM").expect("set KIU_VERIFY_ROM");
        let title = zakuro_fs::Title::load(std::path::Path::new(&rom_path)).expect("load ROM");
        let idx = RomChapterIndex::from_title(&title);
        assert_eq!(idx.chapter_count(), 25, "expected all 25 KIU chapters indexed");
    }

    #[cfg(unix)]
    #[test]
    fn unix_ipc_candidates_cover_native_flatpak_and_snap() {
        let paths: Vec<String> = unix_ipc_candidates(0)
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(paths.len(), 3);
        assert!(paths[0].ends_with("/discord-ipc-0"));
        assert!(paths[1].ends_with("/app/com.discordapp.Discord/discord-ipc-0"));
        assert!(paths[2].ends_with("/snap.discord/discord-ipc-0"));
    }
}
