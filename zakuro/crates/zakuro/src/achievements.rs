//! Canonical 77-achievement catalog, local `{data}/achievements.json` persistence,
//! RecompLauncher Format 1 JSON exporter, and non-interactive top-right toast queue.
//!
//! Compiled out on Nintendo Switch (`#[cfg(not(target_os = "horizon"))]`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::discord::KIU_CHAPTER_TITLES;
use crate::recomp_ach::{is_th_legit_unlocked, KiuSaveSnapshot};
use crate::settings::AchievementPopupMode;

/// Category grouping for the Settings -> Achievements tab and filter pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AchievementCategory {
    Story,
    Intensity9,
    TreasureHunt,
    Collection,
}

impl AchievementCategory {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            AchievementCategory::Story => "Story",
            AchievementCategory::Intensity9 => "9.0",
            AchievementCategory::TreasureHunt => "Treasure Hunt",
            AchievementCategory::Collection => "Collection",
        }
    }
}

/// Runtime-extracted pastel duotone portrait badge keys generated deterministically from
/// the user's own loaded Kid Icarus: Uprising ROM into `{data}/cache/ach_icons/v3/`.
/// Zero copyrighted assets are ever committed to git; when no ROM/cache is present,
/// achievements fall back seamlessly to [`AchievementIcon`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortraitBadge {
    Pit,
    Palutena,
    Magnus,
    Hewdraw,
    Pandora,
    DarkPit,
    Poseidon,
    Thanatos,
    Medusa,
    Viridi,
    Arlon,
    Phosphora,
    Pyrrhon,
    ChariotMaster,
    Hades,
    AmazonPandora,
    Dyntos,
}

impl PortraitBadge {
    pub const ALL: [PortraitBadge; 17] = [
        PortraitBadge::Pit,
        PortraitBadge::Palutena,
        PortraitBadge::Magnus,
        PortraitBadge::Hewdraw,
        PortraitBadge::Pandora,
        PortraitBadge::DarkPit,
        PortraitBadge::Poseidon,
        PortraitBadge::Thanatos,
        PortraitBadge::Medusa,
        PortraitBadge::Viridi,
        PortraitBadge::Arlon,
        PortraitBadge::Phosphora,
        PortraitBadge::Pyrrhon,
        PortraitBadge::ChariotMaster,
        PortraitBadge::Hades,
        PortraitBadge::AmazonPandora,
        PortraitBadge::Dyntos,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            PortraitBadge::Pit => "pit",
            PortraitBadge::Palutena => "palutena",
            PortraitBadge::Magnus => "magnus",
            PortraitBadge::Hewdraw => "hewdraw",
            PortraitBadge::Pandora => "pandora",
            PortraitBadge::DarkPit => "dark_pit",
            PortraitBadge::Poseidon => "poseidon",
            PortraitBadge::Thanatos => "thanatos",
            PortraitBadge::Medusa => "medusa",
            PortraitBadge::Viridi => "viridi",
            PortraitBadge::Arlon => "arlon",
            PortraitBadge::Phosphora => "phosphora",
            PortraitBadge::Pyrrhon => "pyrrhon",
            PortraitBadge::ChariotMaster => "chariot_master",
            PortraitBadge::Hades => "hades",
            PortraitBadge::AmazonPandora => "amazon_pandora",
            PortraitBadge::Dyntos => "dyntos",
        }
    }

    pub fn filename(self, unlocked: bool) -> String {
        let suffix = if unlocked { "unlocked" } else { "locked" };
        format!("{}_{suffix}.png", self.key())
    }
}

/// Distinct storybook-inked vector icon rendered on achievement cards and slide-out toasts
/// (used for non-character achievements and as fallback before ROM portrait stamps are cached).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AchievementIcon {
    Wings,
    Medusa,
    Hades,
    Lightning,
    ChaosRing,
    Alien,
    Cauldron,
    Crown,
    Chest,
    Zodiac,
    Sword,
    Idol,
    Heart,
}

/// Static definition of a single Kid Icarus: Uprising Recompiled achievement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AchievementDef {
    pub id: u32,
    pub event: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub points: u16,
    pub category: AchievementCategory,
    pub icon: AchievementIcon,
    pub portrait: Option<PortraitBadge>,
    pub is_win: bool,
}

impl AchievementDef {
    /// Returns `true` if this achievement spoils Kid Icarus: Uprising's post-Chapter-9
    /// story twist (Chapters 10–25, Viridi's Offering, or Chapters 23–25 Treasure Hunt panels).
    pub const fn is_post_ch9_spoiler(&self) -> bool {
        matches!(self.id, 10..=25 | 35..=51 | 60..=64 | 77)
    }

    /// Returns the display title for this achievement, keeping Chapter 9 (`ch09_clear`)
    /// innocently titled `"The Final Battle"` until Chapter 9 has been finished, then
    /// renaming it to `"The Credits Are a Lie"`.
    pub const fn display_title(&self, post_ch9_revealed: bool) -> &'static str {
        if self.id == 9 && !post_ch9_revealed {
            "The Final Battle"
        } else {
            self.title
        }
    }
}

const fn story(
    id: u32,
    event: &'static str,
    title: &'static str,
    description: &'static str,
    points: u16,
    icon: AchievementIcon,
    portrait: Option<PortraitBadge>,
    is_win: bool,
) -> AchievementDef {
    AchievementDef {
        id,
        event,
        title,
        description,
        points,
        category: AchievementCategory::Story,
        icon,
        portrait,
        is_win,
    }
}

const fn intensity9(
    id: u32,
    event: &'static str,
    title: &'static str,
    description: &'static str,
    points: u16,
    icon: AchievementIcon,
    portrait: Option<PortraitBadge>,
) -> AchievementDef {
    AchievementDef {
        id,
        event,
        title,
        description,
        points,
        category: AchievementCategory::Intensity9,
        icon,
        portrait,
        is_win: false,
    }
}

const fn treasure_hunt(
    id: u32,
    event: &'static str,
    title: &'static str,
    description: &'static str,
    points: u16,
    icon: AchievementIcon,
    portrait: Option<PortraitBadge>,
) -> AchievementDef {
    AchievementDef {
        id,
        event,
        title,
        description,
        points,
        category: AchievementCategory::TreasureHunt,
        icon,
        portrait,
        is_win: false,
    }
}

const fn collection(
    id: u32,
    event: &'static str,
    title: &'static str,
    description: &'static str,
    points: u16,
    icon: AchievementIcon,
    portrait: Option<PortraitBadge>,
) -> AchievementDef {
    AchievementDef {
        id,
        event,
        title,
        description,
        points,
        category: AchievementCategory::Collection,
        icon,
        portrait,
        is_win: false,
    }
}

/// Canonical 77-achievement registry for Kid Icarus: Uprising Recompiled.
/// Drives both the standalone in-app UI/store and [`export_recomp_launcher_json`].
pub const CATALOG: [AchievementDef; 77] = [
    // A. Story Progression (25 achievements)
    story(1, "ch01_clear", "Bad Dog, Two Heads", "Clear Chapter 1: That Burning Town", 5, AchievementIcon::Wings, Some(PortraitBadge::Pit), false),
    story(2, "ch02_clear", "Muscle Over Magic", "Clear Chapter 2: Magnus and the Dark Lord", 5, AchievementIcon::Sword, Some(PortraitBadge::Magnus), false),
    story(3, "ch03_clear", "Three's a Crowd", "Clear Chapter 3: Heads of the Hewdraw", 5, AchievementIcon::Sword, Some(PortraitBadge::Hewdraw), false),
    story(4, "ch04_clear", "Don't Look Back", "Clear Chapter 4: The Reaper's Line of Sight", 5, AchievementIcon::Wings, Some(PortraitBadge::Pit), false),
    story(5, "ch05_clear", "Mirror, Mirror", "Clear Chapter 5: Pandora's Labyrinth of Deceit", 10, AchievementIcon::Wings, Some(PortraitBadge::Pandora), false),
    story(6, "ch06_clear", "Pittoo, You Too?", "Clear Chapter 6: Dark Pit", 10, AchievementIcon::Wings, Some(PortraitBadge::DarkPit), false),
    story(7, "ch07_clear", "Poseidon's Plumbing", "Clear Chapter 7: The Seafloor Palace", 10, AchievementIcon::Wings, Some(PortraitBadge::Poseidon), false),
    story(8, "ch08_clear", "Space Booty", "Clear Chapter 8: The Space Pirate Ship", 10, AchievementIcon::Chest, Some(PortraitBadge::Pit), false),
    story(9, "ch09_clear", "The Credits Are a Lie", "Clear Chapter 9: Medusa's Final Battle", 25, AchievementIcon::Medusa, Some(PortraitBadge::Medusa), false),
    story(10, "ch10_clear", "Careful What You Wish For", "Clear Chapter 10: The Wish Seed", 10, AchievementIcon::Wings, Some(PortraitBadge::Palutena), false),
    story(11, "ch11_clear", "Nature Strikes Back", "Clear Chapter 11: Viridi, Goddess of Nature", 10, AchievementIcon::Wings, Some(PortraitBadge::Viridi), false),
    story(12, "ch12_clear", "Factory Reset", "Clear Chapter 12: Wrath of the Reset Bomb", 10, AchievementIcon::Wings, Some(PortraitBadge::Viridi), false),
    story(13, "ch13_clear", "A New Hope", "Clear Chapter 13: The Lunar Sanctum", 10, AchievementIcon::Alien, Some(PortraitBadge::Arlon), false),
    story(14, "ch14_clear", "Seeing Thunder", "Clear Chapter 14: Lightning Battle", 15, AchievementIcon::Lightning, Some(PortraitBadge::Phosphora), false),
    story(15, "ch15_clear", "Uninvited Guests", "Clear Chapter 15: Mysterious Invaders", 10, AchievementIcon::Alien, Some(PortraitBadge::Pyrrhon), false),
    story(16, "ch16_clear", "Alien Squasher", "Clear Chapter 16: The Aurum Hive", 10, AchievementIcon::Alien, Some(PortraitBadge::Pyrrhon), false),
    story(17, "ch17_clear", "Brain Drain", "Clear Chapter 17: The Aurum Brain", 10, AchievementIcon::Alien, Some(PortraitBadge::Pyrrhon), false),
    story(18, "ch18_clear", "One Ring to Rule Them All", "Clear Chapter 18: The Ring of Chaos", 15, AchievementIcon::ChaosRing, Some(PortraitBadge::Magnus), false),
    story(19, "ch19_clear", "Speeding Ticket", "Clear Chapter 19: The Lightning Chariot", 10, AchievementIcon::Lightning, Some(PortraitBadge::ChariotMaster), false),
    story(20, "ch20_clear", "Home Invasion", "Clear Chapter 20: Palutena's Temple", 10, AchievementIcon::Wings, Some(PortraitBadge::Palutena), false),
    story(21, "ch21_clear", "Mind over Matter", "Clear Chapter 21: The Chaos Vortex", 15, AchievementIcon::ChaosRing, None, false),
    story(22, "ch22_clear", "Role Reversal", "Clear Chapter 22: Scorched Feathers", 15, AchievementIcon::Wings, Some(PortraitBadge::AmazonPandora), false),
    story(23, "ch23_clear", "Heartburn", "Clear Chapter 23: Lord of the Underworld", 10, AchievementIcon::Hades, Some(PortraitBadge::Hades), false),
    story(24, "ch24_clear", "Proven Worthy", "Clear Chapter 24: The Three Trials", 15, AchievementIcon::Crown, Some(PortraitBadge::Dyntos), false),
    story(25, "ch25_clear", "See You in 25 Years", "Defeat Hades and clear Chapter 25: The War's End", 50, AchievementIcon::Hades, Some(PortraitBadge::Hades), true),

    // B. Intensity 9.0 Mastery (26 achievements)
    intensity9(26, "ch01_intensity_9", "Trial by Fire (9.0)", "Clear Chapter 1 at Intensity 9.0", 10, AchievementIcon::Cauldron, Some(PortraitBadge::Pit)),
    intensity9(27, "ch02_intensity_9", "Darkest Lord (9.0)", "Clear Chapter 2 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Magnus)),
    intensity9(28, "ch03_intensity_9", "Hydra Slayer (9.0)", "Clear Chapter 3 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Hewdraw)),
    intensity9(29, "ch04_intensity_9", "Death's Stare (9.0)", "Clear Chapter 4 at Intensity 9.0", 15, AchievementIcon::Cauldron, None),
    intensity9(30, "ch05_intensity_9", "Labyrinth Runner (9.0)", "Clear Chapter 5 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Pandora)),
    intensity9(31, "ch06_intensity_9", "Shadow Boxing (9.0)", "Clear Chapter 6 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::DarkPit)),
    intensity9(32, "ch07_intensity_9", "Abyssal Dive (9.0)", "Clear Chapter 7 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Thanatos)),
    intensity9(33, "ch08_intensity_9", "Galactic Raid (9.0)", "Clear Chapter 8 at Intensity 9.0", 15, AchievementIcon::Cauldron, None),
    intensity9(34, "ch09_intensity_9", "Gaze of the Underworld (9.0)", "Clear Chapter 9 at Intensity 9.0", 25, AchievementIcon::Medusa, Some(PortraitBadge::Medusa)),
    intensity9(35, "ch10_intensity_9", "Phoenix Down (9.0)", "Clear Chapter 10 at Intensity 9.0", 15, AchievementIcon::Cauldron, None),
    intensity9(36, "ch11_intensity_9", "Thorn in Her Side (9.0)", "Clear Chapter 11 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Viridi)),
    intensity9(37, "ch12_intensity_9", "Bomb Disposal (9.0)", "Clear Chapter 12 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Viridi)),
    intensity9(38, "ch13_intensity_9", "Lunar Eclipse (9.0)", "Clear Chapter 13 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Arlon)),
    intensity9(39, "ch14_intensity_9", "Lightning Rod (9.0)", "Clear Chapter 14 at Intensity 9.0", 25, AchievementIcon::Lightning, Some(PortraitBadge::Phosphora)),
    intensity9(40, "ch15_intensity_9", "Close Encounter (9.0)", "Clear Chapter 15 at Intensity 9.0", 15, AchievementIcon::Alien, Some(PortraitBadge::Pyrrhon)),
    intensity9(41, "ch16_intensity_9", "Hive Minded (9.0)", "Clear Chapter 16 at Intensity 9.0", 15, AchievementIcon::Alien, Some(PortraitBadge::Pyrrhon)),
    intensity9(42, "ch17_intensity_9", "Overclocked (9.0)", "Clear Chapter 17 at Intensity 9.0", 15, AchievementIcon::Alien, Some(PortraitBadge::Pyrrhon)),
    intensity9(43, "ch18_intensity_9", "Ring Bearer (9.0)", "Clear Chapter 18 at Intensity 9.0", 25, AchievementIcon::ChaosRing, Some(PortraitBadge::Magnus)),
    intensity9(44, "ch19_intensity_9", "Full Throttle (9.0)", "Clear Chapter 19 at Intensity 9.0", 15, AchievementIcon::Lightning, Some(PortraitBadge::ChariotMaster)),
    intensity9(45, "ch20_intensity_9", "Fallen Sanctuary (9.0)", "Clear Chapter 20 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::Palutena)),
    intensity9(46, "ch21_intensity_9", "Eye of the Storm (9.0)", "Clear Chapter 21 at Intensity 9.0", 15, AchievementIcon::ChaosRing, None),
    intensity9(47, "ch22_intensity_9", "Burned to a Crisp (9.0)", "Clear Chapter 22 at Intensity 9.0", 15, AchievementIcon::Cauldron, Some(PortraitBadge::AmazonPandora)),
    intensity9(48, "ch23_intensity_9", "Open-Heart Surgery (9.0)", "Clear Chapter 23 at Intensity 9.0", 15, AchievementIcon::Hades, Some(PortraitBadge::Hades)),
    intensity9(49, "ch24_intensity_9", "Trial of the Gods (9.0)", "Clear Chapter 24 at Intensity 9.0", 25, AchievementIcon::Crown, Some(PortraitBadge::Dyntos)),
    intensity9(50, "ch25_intensity_9", "God Slayer (9.0)", "Clear Chapter 25 at Intensity 9.0", 25, AchievementIcon::Hades, Some(PortraitBadge::Hades)),
    intensity9(51, "all_chapters_9_0", "Master of the Fiend's Cauldron", "Clear all 25 chapters at Intensity 9.0", 50, AchievementIcon::Cauldron, None),

    // C. Curated Offline Treasure Hunt (19 achievements — no Feathers)
    treasure_hunt(52, "th_total_50", "Window Shopper", "Earn 50 legitimate Treasure Hunt panels (no Feathers)", 10, AchievementIcon::Chest, None),
    treasure_hunt(53, "th_total_100", "Relic Seeker", "Earn 100 legitimate Treasure Hunt panels (no Feathers)", 15, AchievementIcon::Chest, None),
    treasure_hunt(54, "th_total_200", "Grand Treasure Hunter", "Earn 200 legitimate Treasure Hunt panels (no Feathers)", 25, AchievementIcon::Chest, None),
    treasure_hunt(55, "th_total_300", "Skyworld Completionist", "Earn 300 legitimate Treasure Hunt panels (no Feathers)", 50, AchievementIcon::Crown, None),
    treasure_hunt(56, "th_007", "Credits Sharpshooter", "Score 100 or more hits during the game credits", 10, AchievementIcon::Chest, None),
    treasure_hunt(57, "th_008", "Muzzled", "Chapter 1: Defeat Twinbellows before it can roar once", 10, AchievementIcon::Sword, None),
    treasure_hunt(58, "th_049", "Disarmed", "Chapter 9: Destroy the Underworld Gatekeeper's guns and clear", 15, AchievementIcon::Sword, None),
    treasure_hunt(59, "th_051", "Who Needs Hand-Me-Downs?", "Chapter 9: Clear the chapter without using the Three Sacred Treasures", 25, AchievementIcon::Medusa, Some(PortraitBadge::Medusa)),
    treasure_hunt(60, "th_122", "Straight to the Heart", "Chapter 23: Defeat Hades's Heart with a dash melee attack", 15, AchievementIcon::Hades, Some(PortraitBadge::Hades)),
    treasure_hunt(61, "th_127", "Untouchable", "Chapter 24: Beat the Great Sacred Treasure without taking any damage", 25, AchievementIcon::Sword, Some(PortraitBadge::Dyntos)),
    treasure_hunt(62, "th_128", "Friendly Fire Off", "Chapter 24: Beat Gaol before Magnus, without hitting Magnus (5.0+)", 15, AchievementIcon::Sword, Some(PortraitBadge::Magnus)),
    treasure_hunt(63, "th_129", "Not a Scratch", "Chapter 24: Clear this stage with full health", 15, AchievementIcon::Heart, None),
    treasure_hunt(64, "th_133", "Quick on the Trigger", "Chapter 25: Fully charge the gauge that causes Medusa to appear within 25s", 15, AchievementIcon::Medusa, Some(PortraitBadge::Medusa)),
    treasure_hunt(65, "th_154", "Written in the Stars", "Collect all Zodiac Chamber weapons", 25, AchievementIcon::Zodiac, None),
    treasure_hunt(66, "th_155", "Astral Arsenal", "Collect all Zodiac Chamber powers", 25, AchievementIcon::Zodiac, None),
    treasure_hunt(67, "th_210", "Warm-Up Round", "Clear Boss Battle mode on EASY", 10, AchievementIcon::Sword, None),
    treasure_hunt(68, "th_211", "Boss Rush Veteran", "Clear Boss Battle mode on NORMAL", 25, AchievementIcon::Sword, None),
    treasure_hunt(69, "th_212", "Pantheon Conqueror", "Clear Boss Battle mode on HARD", 50, AchievementIcon::Crown, None),
    treasure_hunt(70, "th_297", "Over 300!", "Acquire a weapon valued at over 300", 15, AchievementIcon::Sword, None),

    // D. Collection & Offerings (7 achievements)
    collection(71, "idols_50", "Budding Collector", "Collect 50 Idols", 10, AchievementIcon::Idol, None),
    collection(72, "idols_100", "Idol Curator", "Collect 100 Idols", 15, AchievementIcon::Idol, None),
    collection(73, "idols_200", "Skyworld Museum", "Collect 200 Idols", 25, AchievementIcon::Idol, None),
    collection(74, "idols_300", "Pantheon Archivist", "Collect 300 Idols", 25, AchievementIcon::Idol, None),
    collection(75, "hearts_100k", "Heart Hoarder", "Hold 100,000 Hearts at once", 15, AchievementIcon::Heart, None),
    collection(76, "palutena_offering_100k", "Devoted to Light", "Offer 100,000 Hearts to Palutena", 15, AchievementIcon::Heart, Some(PortraitBadge::Palutena)),
    collection(77, "viridi_offering_100k", "Devoted to Nature", "Offer 100,000 Hearts to Viridi", 20, AchievementIcon::Heart, Some(PortraitBadge::Viridi)),
];

/// Looks up a catalog achievement by its wire event name (e.g. `"ch01_clear"`, `"th_297"`).
pub fn by_event(event: &str) -> Option<&'static AchievementDef> {
    CATALOG.iter().find(|a| a.event == event)
}

/// Looks up a catalog achievement by its 1-based canonical ID (`1..=77`).
#[allow(dead_code)]
pub fn by_id(id: u32) -> Option<&'static AchievementDef> {
    CATALOG.iter().find(|a| a.id == id)
}

/// Total available points across all 77 catalog achievements.
#[allow(dead_code)]
pub fn total_points() -> u32 {
    CATALOG.iter().map(|a| u32::from(a.points)).sum()
}

/// Exports the canonical RecompLauncher Format 1 `uprisingrecompiled.json` directly
/// from [`CATALOG`] and [`KIU_CHAPTER_TITLES`] so the in-app UI and `recompstore.com/hub`
/// can never drift.
#[allow(dead_code)]
pub fn export_recomp_launcher_json() -> String {
    #[derive(Serialize)]
    struct ExportAchievement<'a> {
        id: u32,
        event: &'a str,
        title: &'a str,
        description: &'a str,
        points: u16,
        #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
        kind: Option<&'static str>,
    }

    #[derive(Serialize)]
    struct ExportLeaderboard {
        id: u32,
        title: String,
        description: String,
        format: &'static str,
        lower_is_better: bool,
    }

    #[derive(Serialize)]
    struct ExportRoot<'a> {
        format: u32,
        game: &'static str,
        title: &'static str,
        console: &'static str,
        source: &'static str,
        achievements: Vec<ExportAchievement<'a>>,
        leaderboards: Vec<ExportLeaderboard>,
    }

    let achievements = CATALOG
        .iter()
        .map(|a| ExportAchievement {
            id: a.id,
            event: a.event,
            title: a.title,
            description: a.description,
            points: a.points,
            kind: if a.is_win {
                Some("win")
            } else if a.category == AchievementCategory::Story {
                Some("progression")
            } else {
                None
            },
        })
        .collect();

    let leaderboards = KIU_CHAPTER_TITLES
        .iter()
        .enumerate()
        .map(|(idx, ch_title)| {
            let num = (idx + 1) as u32;
            ExportLeaderboard {
                id: num,
                title: format!("Chapter {num}: {ch_title}"),
                description: format!("Highest score in Chapter {num}: {ch_title}"),
                format: "score",
                lower_is_better: false,
            }
        })
        .collect();

    let root = ExportRoot {
        format: 1,
        game: "uprisingrecompiled",
        title: "Kid Icarus: Uprising Recompiled",
        console: "3ds",
        source: "events",
        achievements,
        leaderboards,
    };

    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_owned())
}

/// Record persisted for a single live-unlocked achievement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlockedRecord {
    pub unlocked_at_unix: u64,
    pub ranked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub casual_reason: Option<String>,
}

fn default_chapter_scores() -> [i32; 25] {
    [0; 25]
}

fn default_chapter_intensities() -> [f32; 25] {
    [0.0; 25]
}

/// Read-only live progress metrics & chapter personal bests displayed in the
/// Settings -> Achievements tab (updated on `ReadSlot` and `CommittedSlot`,
/// NEVER used to retroactively unlock achievements).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveProgressStats {
    #[serde(default)]
    pub idols_owned: u32,
    #[serde(default)]
    pub th_legit_count: u32,
    #[serde(default)]
    pub hearts: i32,
    #[serde(default)]
    pub palutena_offering: i32,
    #[serde(default)]
    pub viridi_offering: i32,
    #[serde(default)]
    pub chapters_cleared: u32,
    #[serde(default)]
    pub chapters_9_0: u32,
    #[serde(default = "default_chapter_scores")]
    pub chapter_scores: [i32; 25],
    #[serde(default = "default_chapter_intensities")]
    pub chapter_intensities: [f32; 25],
}

impl Default for LiveProgressStats {
    fn default() -> Self {
        Self {
            idols_owned: 0,
            th_legit_count: 0,
            hearts: 0,
            palutena_offering: 0,
            viridi_offering: 0,
            chapters_cleared: 0,
            chapters_9_0: 0,
            chapter_scores: default_chapter_scores(),
            chapter_intensities: default_chapter_intensities(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedAchievements {
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default)]
    unlocked: BTreeMap<u32, UnlockedRecord>,
    #[serde(default)]
    progress: LiveProgressStats,
}

fn default_schema_version() -> u32 {
    1
}

/// Standalone local achievement store persisted atomically to `{data}/achievements.json`.
#[derive(Debug, Default)]
pub struct AchievementStore {
    path: Option<PathBuf>,
    unlocked: BTreeMap<u32, UnlockedRecord>,
    progress: LiveProgressStats,
    session_casual: Option<String>,
    /// True when any local `01.SAV`–`03.SAV` file on disk has cleared Chapter 9+ (read-only
    /// spoiler-reveal flag; NEVER unlocks any achievement retroactively).
    save_has_post_ch9: bool,
}

impl AchievementStore {
    /// Creates an in-memory store without a backing file (e.g. before `data_dir` is resolved or in tests).
    #[allow(dead_code)]
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Loads an existing `{data}/achievements.json` or initializes an empty store bound to `path`.
    pub fn load(path: PathBuf) -> Self {
        let mut store = Self {
            path: Some(path.clone()),
            unlocked: BTreeMap::new(),
            progress: LiveProgressStats::default(),
            session_casual: None,
            save_has_post_ch9: false,
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<PersistedAchievements>(&text) {
                Ok(data) => {
                    store.unlocked = data.unlocked;
                    store.progress = data.progress;
                }
                Err(err) => {
                    log::warn!("achievements: ignoring corrupt {}: {err}", path.display());
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                log::warn!("achievements: could not read {}: {err}", path.display());
            }
        }
        if let Some(data_dir) = path.parent() {
            store.scan_savedata_for_post_ch9(data_dir);
        }
        store
    }

    /// Scans `{data_dir}/user/savedata/**/0[123].SAV` read-only to check whether any
    /// save file has cleared Chapter 9 (or any later chapter). Strictly NEVER unlocks
    /// any achievement — only reveals post-Chapter-9 entries in the UI.
    pub fn scan_savedata_for_post_ch9(&mut self, data_dir: &Path) {
        if self.save_has_post_ch9 {
            return;
        }
        let savedata_root = data_dir.join("user").join("savedata");
        let Ok(title_dirs) = std::fs::read_dir(&savedata_root) else {
            return;
        };
        for entry in title_dirs.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            for slot in ["01.SAV", "02.SAV", "03.SAV"] {
                let path = dir.join(slot);
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if let Some(snap) = KiuSaveSnapshot::parse(&bytes) {
                    if snap.chapter_intensities[8..25]
                        .iter()
                        .any(|&v| v.is_finite() && v > 0.0)
                    {
                        self.save_has_post_ch9 = true;
                        return;
                    }
                }
            }
        }
    }

    /// Returns `true` when post-Chapter-9 achievements & Chapter 9's post-clear title
    /// (`"The Credits Are a Lie"`) should be revealed — either because a save file has
    /// cleared Chapter 9+ or because Chapter 9 (or any post-Ch 9 achievement) is unlocked.
    pub fn post_ch9_revealed(&self) -> bool {
        if self.save_has_post_ch9 {
            return true;
        }
        if self.progress.chapter_intensities[8..25]
            .iter()
            .any(|&v| v.is_finite() && v > 0.0)
        {
            return true;
        }
        if self.unlocked.contains_key(&9) {
            return true;
        }
        self.unlocked
            .keys()
            .any(|&id| by_id(id).is_some_and(|d| d.is_post_ch9_spoiler()))
    }

    /// Total number of achievements currently visible (38 pre-Ch 9, 77 once Ch 9 is cleared).
    pub fn visible_total_count(&self) -> usize {
        let revealed = self.post_ch9_revealed();
        CATALOG
            .iter()
            .filter(|a| revealed || !a.is_post_ch9_spoiler())
            .count()
    }

    /// Total available points across currently visible achievements.
    pub fn visible_total_points(&self) -> u32 {
        let revealed = self.post_ch9_revealed();
        CATALOG
            .iter()
            .filter(|a| revealed || !a.is_post_ch9_spoiler())
            .map(|a| u32::from(a.points))
            .sum()
    }

    /// Binds or reloads the store at a new `data_dir` (e.g. after storage mode migration).
    pub fn reload_from_data_dir(&mut self, data_dir: &Path) {
        let session_casual = self.session_casual.clone();
        *self = Self::load(data_dir.join("achievements.json"));
        self.session_casual = session_casual;
    }

    /// Resets session casual status to Ranked when starting a new game session.
    pub fn reset_session_casual(&mut self) {
        self.session_casual = None;
    }

    /// Marks the active session Casual for the given reason (e.g. `"cheats"`, `"save_state"`).
    /// Keeps the first reason that triggered Casual in this session.
    pub fn mark_session_casual(&mut self, reason: &str) {
        if self.session_casual.is_none() && !reason.is_empty() {
            self.session_casual = Some(reason.to_owned());
        }
    }

    /// Returns the active session's casual reason, or `None` if Ranked.
    pub fn session_casual(&self) -> Option<&str> {
        self.session_casual.as_deref()
    }

    pub fn unlocked_record(&self, id: u32) -> Option<&UnlockedRecord> {
        self.unlocked.get(&id)
    }

    /// Returns `true` when all 25 per-chapter Intensity 9.0 achievements have been
    /// earned live in this store (allows `all_chapters_9_0` to unlock even when replaying
    /// chapters on an already-completed save file).
    pub fn all_25_intensity_9_unlocked(&self) -> bool {
        (1u32..=25).all(|ch| {
            let ev = format!("ch{ch:02}_intensity_9");
            by_event(&ev).is_some_and(|def| self.unlocked.contains_key(&def.id))
        })
    }

    pub fn unlocked_count(&self) -> usize {
        CATALOG
            .iter()
            .filter(|a| self.unlocked.contains_key(&a.id))
            .count()
    }

    pub fn unlocked_points(&self) -> u32 {
        CATALOG
            .iter()
            .filter(|a| self.unlocked.contains_key(&a.id))
            .map(|a| u32::from(a.points))
            .sum()
    }

    pub fn progress(&self) -> &LiveProgressStats {
        &self.progress
    }

    /// Updates read-only display metrics & personal bests from a parsed `01.SAV`–`03.SAV`
    /// snapshot. Strictly NEVER unlocks achievements retroactively!
    pub fn update_progress_from_snapshot(&mut self, snap: &KiuSaveSnapshot) {
        let idols = snap.idols_owned as u32;
        let th_legit = snap
            .th_panels
            .iter()
            .filter(|&&b| is_th_legit_unlocked(b))
            .count() as u32;
        let cleared = snap
            .chapter_intensities
            .iter()
            .filter(|&&v| v.is_finite() && v > 0.0)
            .count() as u32;
        let c9 = snap
            .chapter_intensities
            .iter()
            .filter(|&&v| v.is_finite() && v >= 8.99)
            .count() as u32;

        fn bump<T: PartialOrd>(dst: &mut T, val: T, changed: &mut bool) {
            if val > *dst {
                *dst = val;
                *changed = true;
            }
        }

        let mut changed = false;
        bump(&mut self.progress.idols_owned, idols, &mut changed);
        bump(&mut self.progress.th_legit_count, th_legit, &mut changed);
        bump(&mut self.progress.hearts, snap.hearts, &mut changed);
        bump(
            &mut self.progress.palutena_offering,
            snap.palutena_offering,
            &mut changed,
        );
        bump(
            &mut self.progress.viridi_offering,
            snap.viridi_offering,
            &mut changed,
        );
        bump(&mut self.progress.chapters_cleared, cleared, &mut changed);
        bump(&mut self.progress.chapters_9_0, c9, &mut changed);

        for ch in 0..25 {
            if snap.chapter_scores[ch] > self.progress.chapter_scores[ch] {
                self.progress.chapter_scores[ch] = snap.chapter_scores[ch];
                changed = true;
            }
            let inten = snap.chapter_intensities[ch];
            if inten.is_finite() && inten > self.progress.chapter_intensities[ch] {
                self.progress.chapter_intensities[ch] = inten;
                changed = true;
            }
        }

        if changed {
            self.save_atomic();
        }
    }

    /// Records a live unlock event from `KiuSaveTracker`.
    ///
    /// Returns `Some((def, ranked))` when the achievement was newly unlocked OR upgraded
    /// from Casual to Ranked (so the caller should enqueue a toast). Returns `None` if
    /// the event is not in the 77-achievement catalog, is already Ranked, or is already
    /// unlocked as Casual in a Casual session.
    pub fn record_live_event(&mut self, event: &str) -> Option<(&'static AchievementDef, bool)> {
        let def = by_event(event)?;
        let ranked = self.session_casual.is_none();
        let now = now_unix_secs();

        match self.unlocked.get_mut(&def.id) {
            None => {
                self.unlocked.insert(
                    def.id,
                    UnlockedRecord {
                        unlocked_at_unix: now,
                        ranked,
                        casual_reason: self.session_casual.clone(),
                    },
                );
                self.save_atomic();
                Some((def, ranked))
            }
            Some(existing) if !existing.ranked && ranked => {
                existing.ranked = true;
                existing.casual_reason = None;
                existing.unlocked_at_unix = now;
                self.save_atomic();
                Some((def, true))
            }
            Some(_) => None,
        }
    }

    /// Returns `(current, target, unit)` for cumulative achievements to power
    /// locked-card progress bars in the Achievements tab.
    pub fn progress_for(&self, def: &AchievementDef) -> Option<(u64, u64, &'static str)> {
        let p = &self.progress;
        match def.event {
            "all_chapters_9_0" => Some((u64::from(p.chapters_9_0), 25, "Chapters")),
            "th_total_50" => Some((u64::from(p.th_legit_count), 50, "Panels")),
            "th_total_100" => Some((u64::from(p.th_legit_count), 100, "Panels")),
            "th_total_200" => Some((u64::from(p.th_legit_count), 200, "Panels")),
            "th_total_300" => Some((u64::from(p.th_legit_count), 300, "Panels")),
            "idols_50" => Some((u64::from(p.idols_owned), 50, "Idols")),
            "idols_100" => Some((u64::from(p.idols_owned), 100, "Idols")),
            "idols_200" => Some((u64::from(p.idols_owned), 200, "Idols")),
            "idols_300" => Some((u64::from(p.idols_owned), 300, "Idols")),
            "hearts_100k" => Some((p.hearts.max(0) as u64, 100_000, "Hearts")),
            "palutena_offering_100k" => {
                Some((p.palutena_offering.max(0) as u64, 100_000, "Hearts"))
            }
            "viridi_offering_100k" => Some((p.viridi_offering.max(0) as u64, 100_000, "Hearts")),
            _ => None,
        }
    }

    fn save_atomic(&self) {
        let Some(path) = &self.path else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let payload = PersistedAchievements {
            version: 1,
            unlocked: self.unlocked.clone(),
            progress: self.progress.clone(),
        };
        let Ok(json) = serde_json::to_string_pretty(&payload) else {
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(err) = std::fs::write(&tmp, &json) {
            log::warn!("achievements: failed writing {}: {err}", tmp.display());
            return;
        }
        if let Err(err) = std::fs::rename(&tmp, path) {
            // Windows does not atomically overwrite an existing target with `rename`;
            // remove-then-rename falls back cleanly.
            let _ = std::fs::remove_file(path);
            if let Err(err2) = std::fs::rename(&tmp, path) {
                log::warn!(
                    "achievements: failed committing {}: {err} / {err2}",
                    path.display()
                );
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }

    /// Seeds sample unlocked records and progress in-memory for headless UI QA rendering tests.
    #[cfg(test)]
    pub fn seed_for_ui_preview(&mut self) {
        self.unlocked.insert(
            1,
            UnlockedRecord {
                unlocked_at_unix: 1_765_000_000,
                ranked: true,
                casual_reason: None,
            },
        );
        self.unlocked.insert(
            2,
            UnlockedRecord {
                unlocked_at_unix: 1_765_020_000,
                ranked: true,
                casual_reason: None,
            },
        );
        self.unlocked.insert(
            3,
            UnlockedRecord {
                unlocked_at_unix: 1_765_040_000,
                ranked: false,
                casual_reason: Some("save_state".to_owned()),
            },
        );
        self.unlocked.insert(
            9,
            UnlockedRecord {
                unlocked_at_unix: 1_765_086_400,
                ranked: true,
                casual_reason: None,
            },
        );
        self.unlocked.insert(
            26,
            UnlockedRecord {
                unlocked_at_unix: 1_765_172_800,
                ranked: false,
                casual_reason: Some("save_state".to_owned()),
            },
        );
        self.unlocked.insert(
            52,
            UnlockedRecord {
                unlocked_at_unix: 1_765_200_000,
                ranked: true,
                casual_reason: None,
            },
        );
        self.unlocked.insert(
            57,
            UnlockedRecord {
                unlocked_at_unix: 1_765_220_000,
                ranked: true,
                casual_reason: None,
            },
        );
        self.unlocked.insert(
            71,
            UnlockedRecord {
                unlocked_at_unix: 1_765_240_000,
                ranked: true,
                casual_reason: None,
            },
        );
        self.progress.idols_owned = 142;
        self.progress.th_legit_count = 78;
        self.progress.hearts = 64_500;
        self.progress.palutena_offering = 42_000;
        self.progress.viridi_offering = 18_500;
        self.progress.chapters_cleared = 14;
        self.progress.chapters_9_0 = 6;
        self.progress.chapter_scores[0] = 204_860;
        self.progress.chapter_intensities[0] = 9.0;
        self.progress.chapter_scores[1] = 237_940;
        self.progress.chapter_intensities[1] = 7.5;
        self.progress.chapter_scores[8] = 404_381;
        self.progress.chapter_intensities[8] = 9.0;
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Formats a Unix timestamp in seconds as `YYYY-MM-DD` (UTC).
pub fn format_unix_date(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}")
}

/// Formats an integer with ASCII thousands commas (e.g. `250000` -> `"250,000"`).
pub fn format_commas(value: u64) -> String {
    let s = value.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Duration constants for the top-right slide-out toast animation.
pub const TOAST_SLIDE_IN_SECS: f32 = 0.38;
pub const TOAST_HOLD_SECS: f32 = 3.80;
pub const TOAST_SLIDE_OUT_SECS: f32 = 0.42;
pub const TOAST_GAP_SECS: f32 = 0.25;
pub const TOAST_TOTAL_SECS: f32 = TOAST_SLIDE_IN_SECS + TOAST_HOLD_SECS + TOAST_SLIDE_OUT_SECS;

/// A queued achievement toast payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastEntry {
    pub def: &'static AchievementDef,
    pub ranked: bool,
}

/// Evaluated visual state for the currently animating toast on this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveToastFrame {
    pub entry: ToastEntry,
    /// `0.0` = fully off-screen to the right, `1.0` = fully visible in top-right resting position.
    pub slide: f32,
    /// Opacity multiplier in `0.0..=1.0`.
    pub alpha: f32,
}

/// FIFO queue and animation timer for top-right KIU parchment achievement popups.
#[derive(Debug, Default)]
pub struct AchievementToastQueue {
    queue: VecDeque<ToastEntry>,
    active: Option<(ToastEntry, Instant)>,
    gap_until: Option<Instant>,
}

impl AchievementToastQueue {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues a toast if permitted by `mode` and current `rl_connected` state.
    pub fn enqueue(
        &mut self,
        def: &'static AchievementDef,
        ranked: bool,
        mode: AchievementPopupMode,
        rl_connected: bool,
    ) {
        if !mode.should_show_toast(rl_connected) {
            return;
        }
        self.queue.push_back(ToastEntry { def, ranked });
    }

    /// Enqueues a preview toast unconditionally (used by the Settings -> Achievements **Test Popup** button).
    pub fn enqueue_preview(&mut self, def: &'static AchievementDef, ranked: bool) {
        self.queue.push_back(ToastEntry { def, ranked });
    }

    /// Returns `true` while any toast is visible, queued, or in the inter-toast gap.
    pub fn is_active(&self) -> bool {
        self.active.is_some() || !self.queue.is_empty() || self.gap_until.is_some()
    }

    /// Returns the wall-clock instant the currently animating achievement toast began.
    pub fn active_started(&self) -> Option<Instant> {
        self.active.map(|(_, started)| started)
    }

    /// Advances the toast state machine to the current wall-clock instant.
    #[allow(dead_code)]
    pub fn tick(&mut self) -> Option<ActiveToastFrame> {
        self.tick_at(Instant::now())
    }

    /// Advances the toast state machine to `now` and returns the current visual frame, if visible.
    pub fn tick_at(&mut self, now: Instant) -> Option<ActiveToastFrame> {
        if let Some((entry, started)) = self.active {
            let elapsed = now.saturating_duration_since(started).as_secs_f32();
            if elapsed < TOAST_TOTAL_SECS {
                let slide = toast_slide_curve(elapsed);
                return Some(ActiveToastFrame {
                    entry,
                    slide,
                    alpha: 1.0,
                });
            }
            self.active = None;
            if !self.queue.is_empty() {
                self.gap_until = Some(now + Duration::from_secs_f32(TOAST_GAP_SECS));
            }
        }

        if let Some(until) = self.gap_until {
            if now < until {
                return None;
            }
            self.gap_until = None;
        }

        if let Some(next) = self.queue.pop_front() {
            self.active = Some((next, now));
            return Some(ActiveToastFrame {
                entry: next,
                slide: 0.0,
                alpha: 0.0,
            });
        }

        None
    }
}

/// Evaluates the cubic ease-out slide-in (`0.35s`) -> hold (`3.80s`) -> cubic ease-in slide-out (`0.35s`)
/// curve in `0.0..=1.0`.
pub fn toast_slide_curve(elapsed_secs: f32) -> f32 {
    if elapsed_secs <= 0.0 || elapsed_secs >= TOAST_TOTAL_SECS {
        return 0.0;
    }
    if elapsed_secs < TOAST_SLIDE_IN_SECS {
        let u = (elapsed_secs / TOAST_SLIDE_IN_SECS).clamp(0.0, 1.0);
        return 1.0 - (1.0 - u).powi(3);
    }
    let hold_end = TOAST_SLIDE_IN_SECS + TOAST_HOLD_SECS;
    if elapsed_secs <= hold_end {
        return 1.0;
    }
    let u = ((elapsed_secs - hold_end) / TOAST_SLIDE_OUT_SECS).clamp(0.0, 1.0);
    (1.0 - u.powi(3)).clamp(0.0, 1.0)
}

/// Filter selection for the Settings -> Achievements tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AchievementFilter {
    #[default]
    All,
    Story,
    Intensity9,
    TreasureHunt,
    Collection,
    HighScores,
}

impl AchievementFilter {
    pub const ALL: [AchievementFilter; 6] = [
        AchievementFilter::All,
        AchievementFilter::Story,
        AchievementFilter::Intensity9,
        AchievementFilter::TreasureHunt,
        AchievementFilter::Collection,
        AchievementFilter::HighScores,
    ];

    pub fn label_for(self, post_ch9_revealed: bool) -> &'static str {
        if post_ch9_revealed {
            match self {
                AchievementFilter::All => "All (77)",
                AchievementFilter::Story => "Story (25)",
                AchievementFilter::Intensity9 => "9.0 (26)",
                AchievementFilter::TreasureHunt => "Treasure Hunt (19)",
                AchievementFilter::Collection => "Collection (7)",
                AchievementFilter::HighScores => "High Scores (25)",
            }
        } else {
            match self {
                AchievementFilter::All => "All (38)",
                AchievementFilter::Story => "Story (9)",
                AchievementFilter::Intensity9 => "9.0 (9)",
                AchievementFilter::TreasureHunt => "Treasure Hunt (14)",
                AchievementFilter::Collection => "Collection (6)",
                AchievementFilter::HighScores => "High Scores (9)",
            }
        }
    }

    pub fn matches(self, def: &AchievementDef) -> bool {
        match self {
            AchievementFilter::All => true,
            AchievementFilter::Story => def.category == AchievementCategory::Story,
            AchievementFilter::Intensity9 => def.category == AchievementCategory::Intensity9,
            AchievementFilter::TreasureHunt => def.category == AchievementCategory::TreasureHunt,
            AchievementFilter::Collection => def.category == AchievementCategory::Collection,
            AchievementFilter::HighScores => false,
        }
    }
}

/// Lazy GPU texture cache for runtime-extracted pastel duotone achievement portrait badges
/// stored in `{data}/cache/ach_icons/v3/`.
#[derive(Default)]
pub struct AchievementIconCache {
    cache_dir: Option<PathBuf>,
    textures: HashMap<(PortraitBadge, bool), Option<egui::TextureHandle>>,
}

impl AchievementIconCache {
    /// Points the cache at `<cache_dir>` and drops any previously uploaded textures if the path changed.
    pub fn set_cache_dir(&mut self, dir: Option<PathBuf>) {
        if self.cache_dir != dir {
            self.cache_dir = dir;
            self.textures.clear();
        }
    }

    /// Clears cached texture lookups (called once background ROM stamp extraction finishes).
    pub fn invalidate(&mut self) {
        self.textures.clear();
    }

    /// Lazily loads `<key>_{unlocked,locked}.png` from `cache_dir` into an `egui::TextureHandle`
    /// and returns its `TextureId`, or `None` if no ROM stamp cache is available yet.
    pub fn texture_for(
        &mut self,
        ctx: &egui::Context,
        badge: PortraitBadge,
        unlocked: bool,
    ) -> Option<egui::TextureId> {
        let key = (badge, unlocked);
        if let Some(entry) = self.textures.get(&key) {
            return entry.as_ref().map(|h| h.id());
        }
        let dir = self.cache_dir.as_deref()?;
        let path = dir.join(badge.filename(unlocked));
        let handle = image::open(&path).ok().map(|img| {
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [w as usize, h as usize],
                rgba.as_raw(),
            );
            let suffix = if unlocked { "u" } else { "l" };
            ctx.load_texture(
                format!("kiu_ach_stamp_{}_{suffix}", badge.key()),
                color_image,
                egui::TextureOptions::LINEAR,
            )
        });
        let id = handle.as_ref().map(|h| h.id());
        self.textures.insert(key, handle);
        id
    }
}

/// Live UI & persistence state owned by [`crate::menus::Menus`] for the Achievements modal and toast overlay.
#[derive(Default)]
pub struct AchievementsUiState {
    pub store: AchievementStore,
    pub toasts: AchievementToastQueue,
    pub filter: AchievementFilter,
    pub rl_connected: bool,
    pub icons: AchievementIconCache,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_has_77_unique_ids_events_and_valid_export() {
        assert_eq!(CATALOG.len(), 77);
        let mut ids = HashSet::new();
        let mut events = HashSet::new();
        let mut wins = 0usize;
        let mut by_cat = [0usize; 4];

        for (i, def) in CATALOG.iter().enumerate() {
            assert_eq!(def.id, (i + 1) as u32, "IDs must be sequential 1..=77");
            assert!(ids.insert(def.id), "duplicate id {}", def.id);
            assert!(events.insert(def.event), "duplicate event {}", def.event);
            assert!(!def.title.is_empty());
            assert!(!def.description.is_empty());
            assert!(def.points > 0);
            if def.is_win {
                wins += 1;
            }
            match def.category {
                AchievementCategory::Story => by_cat[0] += 1,
                AchievementCategory::Intensity9 => by_cat[1] += 1,
                AchievementCategory::TreasureHunt => by_cat[2] += 1,
                AchievementCategory::Collection => by_cat[3] += 1,
            }
        }

        assert_eq!(by_cat, [25, 26, 19, 7]);
        assert_eq!(wins, 1);
        assert_eq!(by_event("ch25_clear").unwrap().is_win, true);
        assert_eq!(by_event("ch01_clear").unwrap().title, "Bad Dog, Two Heads");
        assert_eq!(by_event("ch09_clear").unwrap().title, "The Credits Are a Lie");
        assert_eq!(by_event("ch25_clear").unwrap().title, "See You in 25 Years");
        assert_eq!(by_event("th_297").unwrap().title, "Over 300!");

        // Sum of exact verbatim per-row point values in the finalized 77-achievement tables:
        // Story (310) + Intensity 9.0 (470) + Treasure Hunt (395) + Collection (125) = 1,300.
        assert_eq!(total_points(), 1300);

        let exported = export_recomp_launcher_json();
        if let Ok(path) = std::env::var("ZAKURO_EXPORT_RECOMP_ACH_JSON") {
            std::fs::write(&path, &exported).expect("write exported RecompLauncher JSON");
        }
        let json: serde_json::Value = serde_json::from_str(&exported).expect("valid JSON");
        assert_eq!(json["format"], 1);
        assert_eq!(json["game"], "uprisingrecompiled");
        assert_eq!(json["console"], "3ds");
        assert_eq!(json["source"], "events");
        assert_eq!(json["achievements"].as_array().unwrap().len(), 77);
        assert_eq!(json["leaderboards"].as_array().unwrap().len(), 25);
        assert_eq!(json["achievements"][24]["type"], "win");
        assert_eq!(json["achievements"][0]["type"], "progression");
        assert_eq!(json["leaderboards"][0]["id"], 1);
        assert_eq!(json["leaderboards"][24]["id"], 25);
        assert_eq!(json["leaderboards"][0]["format"], "score");
    }

    #[test]
    fn store_atomic_roundtrip_live_only_and_ranked_upgrade() {
        let dir = std::env::temp_dir().join(format!(
            "zakuro_ach_store_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("achievements.json");

        let mut store = AchievementStore::load(path.clone());
        assert_eq!(store.unlocked_count(), 0);
        assert_eq!(store.unlocked_points(), 0);

        // Updating progress from a completed save snapshot NEVER unlocks achievements retroactively.
        let mut snap_bytes = vec![0u8; crate::recomp_ach::KIU_SAVE_SIZE];
        snap_bytes[0x000C..0x000C + 100].fill(2);
        snap_bytes[0x046C..0x046C + 120].fill(1);
        snap_bytes[0x10068..0x1006C].copy_from_slice(&321_000i32.to_le_bytes());
        snap_bytes[0x100EC..0x100F0].copy_from_slice(&9.0f32.to_le_bytes());
        let snap = KiuSaveSnapshot::parse(&snap_bytes).unwrap();
        store.update_progress_from_snapshot(&snap);
        assert_eq!(store.unlocked_count(), 0);
        assert_eq!(store.progress().idols_owned, 120);
        assert_eq!(store.progress().th_legit_count, 100);
        assert_eq!(store.progress().chapter_scores[0], 321_000);

        // Unlock in Casual session -> saved as Casual.
        store.mark_session_casual("cheats");
        let (def, ranked) = store.record_live_event("ch01_clear").expect("should unlock");
        assert_eq!(def.id, 1);
        assert!(!ranked);
        assert_eq!(store.unlocked_record(1).unwrap().casual_reason.as_deref(), Some("cheats"));

        // Re-earning while still Casual does not re-pop.
        assert!(store.record_live_event("ch01_clear").is_none());

        // Clean Ranked relaunch upgrades Casual -> Ranked and re-pops!
        store.reset_session_casual();
        let (def2, ranked2) = store
            .record_live_event("ch01_clear")
            .expect("should upgrade Casual -> Ranked");
        assert_eq!(def2.id, 1);
        assert!(ranked2);
        assert!(store.unlocked_record(1).unwrap().ranked);
        assert_eq!(store.unlocked_record(1).unwrap().casual_reason, None);

        // Already Ranked: never downgrades or re-pops in a later Casual session!
        store.mark_session_casual("save_state");
        assert!(store.record_live_event("ch01_clear").is_none());
        assert!(store.unlocked_record(1).unwrap().ranked);

        // Unknown / uncurated Treasure Hunt event is ignored cleanly.
        assert!(store.record_live_event("th_001").is_none());

        // Reload from disk verifies atomic persistence.
        let reloaded = AchievementStore::load(path);
        assert_eq!(reloaded.unlocked_count(), 1);
        assert_eq!(reloaded.unlocked_points(), 5);
        assert!(reloaded.unlocked_record(1).unwrap().ranked);
        assert_eq!(reloaded.progress().idols_owned, 120);
        assert_eq!(reloaded.progress().chapter_scores[0], 321_000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toast_queue_timing_fifo_and_auto_suppression() {
        let mut q = AchievementToastQueue::new();
        let ch1 = by_event("ch01_clear").unwrap();
        let ch2 = by_event("ch02_clear").unwrap();

        // Auto suppresses when RL_SESSION is connected; Off always suppresses.
        q.enqueue(ch1, true, AchievementPopupMode::Auto, true);
        assert!(!q.is_active());
        q.enqueue(ch1, true, AchievementPopupMode::Off, false);
        assert!(!q.is_active());

        // Auto allows standalone; Always allows even when RL is connected.
        q.enqueue(ch1, true, AchievementPopupMode::Auto, false);
        q.enqueue(ch2, false, AchievementPopupMode::Always, true);
        assert!(q.is_active());

        let t0 = Instant::now();
        let f0 = q.tick_at(t0).unwrap();
        assert_eq!(f0.entry.def.id, 1);
        assert_eq!(f0.slide, 0.0);

        // Mid slide-in (cubic ease-out > linear 0.5)
        let f_in = q
            .tick_at(t0 + Duration::from_secs_f32(TOAST_SLIDE_IN_SECS * 0.5))
            .unwrap();
        assert!(f_in.slide > 0.8 && f_in.slide < 0.95, "slide={}", f_in.slide);

        // Full hold
        let f_hold = q.tick_at(t0 + Duration::from_secs_f32(1.5)).unwrap();
        assert_eq!(f_hold.slide, 1.0);
        assert_eq!(f_hold.alpha, 1.0);

        // Mid slide-out
        let f_out = q
            .tick_at(t0 + Duration::from_secs_f32(TOAST_SLIDE_IN_SECS + TOAST_HOLD_SECS + 0.175))
            .unwrap();
        assert!(f_out.slide > 0.5 && f_out.slide < 1.0, "slide={}", f_out.slide);

        // First toast finishes -> enters 0.25s gap
        let t_end1 = t0 + Duration::from_secs_f32(TOAST_TOTAL_SECS + 0.01);
        assert!(q.tick_at(t_end1).is_none());
        assert!(q.is_active());

        // Still in gap at +0.10s
        assert!(q.tick_at(t_end1 + Duration::from_secs_f32(0.10)).is_none());

        // After 0.25s gap, second toast pops FIFO!
        let t_start2 = t_end1 + Duration::from_secs_f32(TOAST_GAP_SECS + 0.01);
        let f2 = q.tick_at(t_start2).unwrap();
        assert_eq!(f2.entry.def.id, 2);
        assert!(!f2.entry.ranked);

        // After second toast completes, queue becomes idle.
        let t_done = t_start2 + Duration::from_secs_f32(TOAST_TOTAL_SECS + 0.05);
        assert!(q.tick_at(t_done).is_none());
        assert!(!q.is_active());
    }

    #[test]
    fn date_and_comma_formatting() {
        assert_eq!(format_unix_date(0), "1970-01-01");
        assert_eq!(format_unix_date(1_700_000_000), "2023-11-14");
        assert_eq!(format_commas(0), "0");
        assert_eq!(format_commas(999), "999");
        assert_eq!(format_commas(1_240), "1,240");
        assert_eq!(format_commas(404_381), "404,381");
    }

    #[test]
    fn post_ch9_spoilers_hidden_and_medusa_renames_on_clear() {
        let mut store = AchievementStore::in_memory();
        let ch9 = by_event("ch09_clear").unwrap();
        let ch10 = by_event("ch10_clear").unwrap();
        let viridi = by_event("viridi_offering_100k").unwrap();

        // Fresh player with no save past Chapter 9: spoilers hidden, Medusa titled "The Final Battle".
        assert!(!store.post_ch9_revealed());
        assert_eq!(store.visible_total_count(), 38);
        assert_eq!(ch9.display_title(false), "The Final Battle");
        assert!(ch10.is_post_ch9_spoiler());
        assert!(viridi.is_post_ch9_spoiler());
        assert_eq!(AchievementFilter::Story.label_for(false), "Story (9)");
        assert_eq!(AchievementFilter::HighScores.label_for(false), "High Scores (9)");

        // Finishing Chapter 9 reveals all 77 achievements and renames Ch 9 to "The Credits Are a Lie"!
        assert!(store.record_live_event("ch09_clear").is_some());
        assert!(store.post_ch9_revealed());
        assert_eq!(store.visible_total_count(), 77);
        assert_eq!(ch9.display_title(true), "The Credits Are a Lie");
        assert_eq!(AchievementFilter::Story.label_for(true), "Story (25)");
        assert_eq!(AchievementFilter::HighScores.label_for(true), "High Scores (25)");

        // Read-only savedata scan reveals post-Ch 9 without unlocking any achievement retroactively.
        let dir = std::env::temp_dir().join(format!(
            "zakuro_ach_post_ch9_scan_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        let save_dir = dir.join("user").join("savedata").join("0004000000030100");
        std::fs::create_dir_all(&save_dir).unwrap();
        let mut raw = vec![0u8; crate::recomp_ach::KIU_SAVE_SIZE];
        raw[0x100EC + 8 * 4..0x100EC + 9 * 4].copy_from_slice(&5.0f32.to_le_bytes());
        std::fs::write(save_dir.join("01.SAV"), &raw).unwrap();

        let scanned = AchievementStore::load(dir.join("achievements.json"));
        assert!(scanned.post_ch9_revealed());
        assert_eq!(scanned.unlocked_count(), 0, "save scan must never retroactively unlock");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
