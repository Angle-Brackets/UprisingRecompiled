//! Host-side StreetPass Weapon Gem manager (PC & Android).
//!
//! Coordinates:
//! - Persistent random per-install `sender_token`, dedup `exclude_hashes`, and
//!   durable `pending_gems` journal under `<user_dir>/streetpass_state.json`.
//! - Background HTTPS exchange against `/v1/streetpass/exchange` (Cloudflare
//!   Worker or local override) off the emulation thread.
//! - Zero-trust client re-validation of EVERY received gem (HTTP, WebSocket, or
//!   direct P2P / LAN sideband).
//! - Safe `00.SAV` staging-cap check (50 max) + `cecCecSystem` readiness-gated
//!   injection into `cecd:u` Inbox + `InfoEvent` wakeup.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kiu_common::streetpass::{
    activate_guest_streetpass_file,
    base64_decode, base64_encode, build_synthetic_cec_gem, inspect_00_sav, is_safe_utf16_unit,
    read_guest_cec_ready_state, read_guest_ram_staging_count, read_saved_player_gem,
    validate_and_canonicalize_cec_gem, ValidatedGem, GIFT_SENDER, GIFT_SKILLS, GIFT_STARS, GIFT_WEAPON_ID, KIU_CEC_HMAC_KEY, KIU_CEC_PRIVATE_ID,
    KIU_CEC_PROGRAM_ID, KIU_GEM_BODY_SIZE, KIU_SAVE00_INBOX_CAP,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zakuro_core::services::cecd;
use zakuro_core::System;
use zakuro_gpu::ScreenLayout;

const STATE_FILE_NAME: &str = "streetpass_state.json";
const MAX_EXCLUDE_HASHES: usize = 64;
const MAX_PENDING_GEMS: usize = 32;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const EXCHANGE_TIMEOUT_SECS: u64 = 12;
const RESIGNAL_COOLDOWN_SECS: u64 = 15;
/// At most this many gems per window, one for each chapter clear or Together match.
/// The relay enforces the same limit on the gems it hands out.
const GEM_LIMIT: usize = 2;
const GEM_WINDOW_SECS: u64 = 15 * 60;
/// How long a finished match waits for a room player's gem before asking the relay.
const ROOM_GEM_WAIT: Duration = Duration::from_secs(5);
const ROOM_GEM_MAX_AGE: Duration = Duration::from_secs(60);
const MAX_ROOM_GEMS: usize = 8;
const MAX_TOAST_QUEUE: usize = 16;
/// How often an open menu may ask the relay for the global total again.
const TOTAL_REFRESH: Duration = Duration::from_secs(600);
/// The same, while the relay can't be reached.
const TOTAL_RETRY: Duration = Duration::from_secs(30);
/// How often to look for a gem that is not in the pool yet.
const SHARE_CHECK: Duration = Duration::from_secs(1);
/// Pause before trying again to put the player's gem into the pool, or take it out.
const POOL_RETRY: Duration = Duration::from_secs(300);

/// The only release that hands out the thank-you gem. Later releases no longer grant it,
/// but still deliver one that was granted here and not collected yet.
const GIFT_RELEASE: &str = "0.4.4";

/// The [`GIFT_RELEASE`] gem as a signed message.
fn release_gift_gem() -> Vec<u8> {
    let mut msg =
        build_synthetic_cec_gem(GIFT_SENDER, GIFT_WEAPON_ID, &GIFT_STARS, &GIFT_SKILLS, 100.0);
    // The builder's average intensity (12.5) is above the game's 9.0 maximum.
    let body_start = cecd::MSG_HEADER_SIZE;
    let body_end = body_start + KIU_GEM_BODY_SIZE;
    msg[body_start + 0xB8..body_start + 0xBC].copy_from_slice(&9.0f32.to_le_bytes());
    let mac = cecd::hmac_sha256(&KIU_CEC_HMAC_KEY, &msg[body_start..body_end]);
    msg[body_end..].copy_from_slice(&mac);
    msg
}

/// Toast message prefix matched by `Menus::draw_toast` for the green `STREETPASS` badge.
pub const STREETPASS_TOAST_PREFIX: &str = "StreetPass: ";

/// Payload for a top-right KIU parchment StreetPass Weapon Gem slide-out notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreetPassToastEntry {
    pub weapon_name: String,
    pub weapon_value: i32,
    pub sender_name: String,
    pub kind: StreetPassToastKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreetPassToastKind {
    /// A gem from the relay, or the built-in gift.
    Relay,
    /// A gem from a player in the same Together room.
    Together,
    /// The player's own gem is now in the pool.
    Shared,
}

/// Active animating StreetPass toast card managed by [`StreetPassToastQueue`].
#[derive(Debug, Clone)]
pub struct ActiveStreetPassToast {
    pub id: u64,
    pub entry: StreetPassToastEntry,
    pub started: Instant,
    pub slide: f32,
    pub alpha: f32,
    pub display_y: Option<f32>,
}

/// Bounded multi-slot FIFO queue for top-right KIU parchment StreetPass gem popups.
#[derive(Debug, Default)]
pub struct StreetPassToastQueue {
    next_id: u64,
    queue: VecDeque<StreetPassToastEntry>,
    active: Vec<ActiveStreetPassToast>,
}

impl StreetPassToastQueue {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues a StreetPass gem toast (capped at `MAX_TOAST_QUEUE` waiting entries).
    pub fn enqueue(&mut self, entry: StreetPassToastEntry) {
        if self.queue.len() >= MAX_TOAST_QUEUE {
            self.queue.pop_front();
        }
        self.queue.push_back(entry);
    }

    /// Returns `true` while any StreetPass toast is animating or waiting in the queue.
    pub fn is_active(&self) -> bool {
        !self.active.is_empty() || !self.queue.is_empty()
    }

    /// Advances active timers, drops expired cards, promotes queued cards up to `max_active`,
    /// and returns the currently active cards.
    pub fn tick_at(&mut self, now: Instant, max_active: usize) -> &mut [ActiveStreetPassToast] {
        self.active.retain_mut(|item| {
            let elapsed = now.saturating_duration_since(item.started).as_secs_f32();
            if elapsed >= crate::achievements::TOAST_TOTAL_SECS {
                return false;
            }
            item.slide = crate::achievements::toast_slide_curve(elapsed);
            item.alpha = 1.0;
            true
        });
        while self.active.len() < max_active {
            let Some(entry) = self.queue.pop_front() else {
                break;
            };
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
            self.active.push(ActiveStreetPassToast {
                id,
                entry,
                started: now,
                slide: 0.0,
                alpha: 0.0,
                display_y: None,
            });
        }
        &mut self.active
    }

    /// Returns the currently active StreetPass toast cards in insertion order.
    pub fn active_items(&self) -> &[ActiveStreetPassToast] {
        &self.active
    }

    #[cfg(test)]
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }
}

/// Output produced by [`StreetPassManager::tick`] each frame.
#[derive(Debug, Default)]
pub struct StreetPassTickOutput {
    pub notice: Option<String>,
    pub received_toasts: Vec<StreetPassToastEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingGem {
    pub gem_hash: String,
    pub cec_b64: String,
    pub weapon_name: String,
    pub weapon_value: i32,
    pub sender_name: String,
    pub source: String,
    #[serde(default)]
    pub injected_at_unix: Option<u64>,
    #[serde(default)]
    pub injected_msg_id: Option<String>,
    #[serde(default)]
    pub last_signal_unix: Option<u64>,
    /// Built-in gift: delivered even while the relay is off.
    #[serde(default)]
    pub gift: bool,
    pub received_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    sender_token: String,
    #[serde(default)]
    exclude_hashes: VecDeque<String>,
    #[serde(default)]
    pending_gems: VecDeque<PendingGem>,
    #[serde(default)]
    next_allowed_unix: u64,
    #[serde(default)]
    last_sync_unix: u64,
    #[serde(skip)]
    last_status: String,
    /// Set once the [`GIFT_RELEASE`] gem has been queued, so it is never granted twice.
    #[serde(default)]
    release_gift_granted: bool,
    /// The gift, once the game has taken it into memory but not yet written it to `00.SAV`.
    /// Quitting before then loses it, so the next launch delivers it again.
    #[serde(default)]
    unsaved_gift: Option<PendingGem>,
    /// When the last [`GEM_LIMIT`] gems were received, oldest first.
    #[serde(default)]
    recent_gems_unix: VecDeque<u64>,
    /// URL of the relay that may hold our gem, until it has been withdrawn.
    #[serde(default)]
    gem_shared_at: Option<String>,
    /// The gem that relay has, so it is sent again only after the player made another one.
    #[serde(default)]
    gem_shared_hash: Option<String>,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            sender_token: generate_sender_token(),
            exclude_hashes: VecDeque::new(),
            pending_gems: VecDeque::new(),
            next_allowed_unix: 0,
            last_sync_unix: 0,
            last_status: String::new(),
            release_gift_granted: false,
            unsaved_gift: None,
            recent_gems_unix: VecDeque::new(),
            gem_shared_at: None,
            gem_shared_hash: None,
        }
    }
}

/// UI snapshot rendered inside Parchment `Settings -> System` and the Pause menu.
#[derive(Debug, Clone, Default)]
pub struct StreetPassUiState {
    pub enabled: bool,
    pub box_ready: bool,
    pub outbox_summary: String,
    pub staging_count: usize,
    pub pending_count: usize,
    pub cooldown_secs: u64,
    pub last_status: String,
    pub endpoint_drawer_open: bool,
    /// All-time gems traded by everyone on the relay. `None` while the relay is unreachable.
    pub gems_traded: Option<u64>,
}

impl StreetPassUiState {
    /// "1,234 gems traded globally!", once there is something to show.
    pub fn gems_traded_text(&self) -> Option<String> {
        let n = self.gems_traded.filter(|&n| n > 0)?;
        let digits = n.to_string();
        let mut grouped = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                grouped.push(',');
            }
            grouped.push(c);
        }
        Some(format!("{grouped} gem{} traded globally!", if n == 1 { "" } else { "s" }))
    }
}

#[derive(Debug, Serialize)]
struct ExchangeRequest {
    v: u8,
    sender_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outbox_b64: Option<String>,
    want: u8,
    exclude_hashes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ExchangeGem {
    #[allow(dead_code)]
    gem_hash: String,
    cec_b64: String,
}

#[derive(Debug, Deserialize)]
struct ExchangeResponse {
    #[serde(default)]
    gems: Vec<ExchangeGem>,
    /// Whether our own gem is new to the pool. Missing from older relays.
    #[serde(default)]
    gem_added: Option<bool>,
    #[serde(default)]
    pool_size: usize,
    /// Missing from relays that predate the counter.
    #[serde(default)]
    gems_traded: Option<u64>,
    #[serde(default)]
    next_allowed_sec: u64,
}

#[derive(Debug, Deserialize)]
struct StatsResponse {
    gems_traded: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ExchangeError {
    #[serde(default)]
    error: String,
    #[serde(default)]
    reject_reason: String,
    #[serde(default)]
    next_allowed_sec: Option<u64>,
}

enum ExchangeOutcome {
    Ok {
        gems: Vec<(String, Vec<u8>, String, i32, String)>,
        gem_added: Option<bool>,
        pool_size: usize,
        gems_traded: Option<u64>,
        next_allowed_sec: u64,
    },
    Cooldown {
        retry_after_sec: u64,
    },
    Err(String),
}

/// The exchange under way.
struct Sending {
    gem: Option<ValidatedGem>,
    want: u8,
}

struct RoomGem {
    /// Tells players apart; `source` is the name to show if the gem has none.
    sender: String,
    source: String,
    raw: Vec<u8>,
    at: Instant,
}

pub struct StreetPassManager {
    user_dir: PathBuf,
    program_id: u64,
    state: PersistedState,
    result_slot: Arc<Mutex<Option<ExchangeOutcome>>>,
    /// The finished total request; the inner `None` means it failed.
    total_slot: Arc<Mutex<Option<Option<u64>>>>,
    /// Not before this may the total be requested again.
    total_next: Option<Instant>,
    gems_traded: Option<u64>,
    syncing: bool,
    sending: Option<Sending>,
    /// A gem was earned while only our own gem was being sent.
    exchange_queued: bool,
    /// Not before this to look for a gem to share.
    share_next: Option<Instant>,
    toasts: Vec<StreetPassToastEntry>,
    full_toast_shown: bool,
    last_outbox_summary: String,
    last_staging_count: usize,
    last_box_ready: bool,
    last_meta_refresh: u64,
    prev_together_sub: Option<u8>,
    together_match_synced: bool,
    room_gems: VecDeque<RoomGem>,
    match_gem_deadline: Option<Instant>,
    /// The finished withdrawal; `true` once there is nothing left to withdraw.
    withdraw_slot: Arc<Mutex<Option<bool>>>,
    withdrawing: bool,
    withdraw_next: Option<Instant>,
}

impl StreetPassManager {
    pub fn new(user_dir: PathBuf, program_id: u64) -> Self {
        let mut state = load_state(&user_dir);
        if !is_hex_64(&state.sender_token) {
            state.sender_token = generate_sender_token();
            save_state(&user_dir, &state);
        }
        if let Some(mut gift) = state.unsaved_gift.take() {
            if !inspect_00_sav(&user_dir, program_id).staging_hashes.contains(&gift.gem_hash) {
                gift.injected_at_unix = None;
                gift.injected_msg_id = None;
                gift.last_signal_unix = None;
                state.pending_gems.push_front(gift);
            }
            save_state(&user_dir, &state);
        }
        Self {
            user_dir,
            program_id,
            state,
            result_slot: Arc::new(Mutex::new(None)),
            total_slot: Arc::new(Mutex::new(None)),
            total_next: None,
            gems_traded: None,
            syncing: false,
            sending: None,
            exchange_queued: false,
            share_next: None,
            toasts: Vec::new(),
            full_toast_shown: false,
            last_outbox_summary: "None".to_owned(),
            last_staging_count: 0,
            last_box_ready: false,
            last_meta_refresh: 0,
            prev_together_sub: None,
            together_match_synced: false,
            room_gems: VecDeque::new(),
            match_gem_deadline: None,
            withdraw_slot: Arc::new(Mutex::new(None)),
            withdrawing: false,
            withdraw_next: None,
        }
    }

    pub fn set_user_dir(&mut self, user_dir: PathBuf) {
        if self.user_dir != user_dir {
            self.user_dir = user_dir;
            self.state = load_state(&self.user_dir);
            if !is_hex_64(&self.state.sender_token) {
                self.state.sender_token = generate_sender_token();
                save_state(&self.user_dir, &self.state);
            }
            self.last_meta_refresh = 0;
        }
    }

    pub fn ui_state(&self, drawer_open: bool, enabled: bool) -> StreetPassUiState {
        let now = now_unix();
        StreetPassUiState {
            enabled,
            box_ready: self.last_box_ready,
            outbox_summary: self.last_outbox_summary.clone(),
            staging_count: self.last_staging_count,
            pending_count: self.state.pending_gems.len(),
            cooldown_secs: self.state.next_allowed_unix.saturating_sub(now).max(self.gem_wait_secs(now)),
            last_status: self.state.last_status.clone(),
            endpoint_drawer_open: drawer_open,
            gems_traded: self.gems_traded,
        }
    }

    /// Tracks `TOGETHER_SUB_MATCH_HUD -> PODIUM | BONUS` edge without double-firing.
    pub fn observe_together_sub(&mut self, sub: Option<u8>) -> bool {
        let prev = self.prev_together_sub;
        self.prev_together_sub = sub;
        match (prev, sub) {
            (Some(kiu_common::TOGETHER_SUB_MATCH_HUD), Some(s))
                if s == kiu_common::TOGETHER_SUB_PODIUM
                    || s == kiu_common::TOGETHER_SUB_BONUS =>
            {
                if !self.together_match_synced {
                    self.together_match_synced = true;
                    return true;
                }
            }
            (_, Some(kiu_common::TOGETHER_SUB_MATCH_HUD)) | (_, None) => {
                self.together_match_synced = false;
            }
            _ => {}
        }
        false
    }

    /// Seconds until another gem may be received: [`GEM_LIMIT`] per [`GEM_WINDOW_SECS`], from
    /// the relay and room players together.
    fn gem_wait_secs(&self, now: u64) -> u64 {
        match self.state.recent_gems_unix.front() {
            // A time in the future means the system clock was changed; don't wait on it.
            Some(&at) if self.state.recent_gems_unix.len() >= GEM_LIMIT && at <= now => {
                (at + GEM_WINDOW_SECS).saturating_sub(now)
            }
            _ => 0,
        }
    }

    fn note_gem_received(&mut self, now: u64) {
        self.state.recent_gems_unix.push_back(now);
        while self.state.recent_gems_unix.len() > GEM_LIMIT {
            self.state.recent_gems_unix.pop_front();
        }
    }

    /// Holds the newest gem each room player sent, for [`Self::poll_match_gem`] to choose from.
    pub fn stash_room_gem(&mut self, sender: String, source: String, raw: Vec<u8>) {
        self.room_gems.retain(|g| g.sender != sender);
        if self.room_gems.len() >= MAX_ROOM_GEMS {
            self.room_gems.pop_front();
        }
        self.room_gems.push_back(RoomGem { sender, source, raw, at: Instant::now() });
    }

    /// A Together match ended: one gem is due, unless the limit has been reached.
    pub fn begin_match_gem(&mut self, in_room: bool) {
        if self.gem_wait_secs(now_unix()) == 0 {
            let wait = if in_room { ROOM_GEM_WAIT } else { Duration::ZERO };
            self.match_gem_deadline = Some(Instant::now() + wait);
        }
    }

    /// Settles the gem due for the last match: one from a player in the room if they have a new
    /// one, otherwise one from the relay. Called every frame and never waits.
    pub fn poll_match_gem(
        &mut self,
        endpoint_override: &str,
        default_lobby_url: &str,
    ) -> Option<StreetPassToastEntry> {
        let deadline = self.match_gem_deadline?;
        // Players reach the results a few seconds apart, so some gems arrive before ours is due.
        self.room_gems.retain(|g| g.at.elapsed() < ROOM_GEM_MAX_AGE);
        while let Some(gem) = self.room_gems.pop_front() {
            if let Some(entry) = self.enqueue_peer_gem(&gem.raw, &gem.source) {
                self.match_gem_deadline = None;
                self.room_gems.clear();
                return Some(entry);
            }
        }
        if Instant::now() >= deadline {
            self.match_gem_deadline = None;
            self.trigger_exchange(endpoint_override, default_lobby_url);
        }
        None
    }

    /// Queues the built-in thank-you gem once per install, only on [`GIFT_RELEASE`].
    /// Purely local: no network access, and independent of the relay setting.
    fn grant_release_gift(&mut self, version: &str) {
        if self.state.release_gift_granted || version != GIFT_RELEASE {
            return;
        }
        let checked = match validate_and_canonicalize_cec_gem(&release_gift_gem()) {
            Ok(v) => v,
            Err(reason) => {
                log::warn!("streetpass: built-in gift gem failed validation: {reason}");
                return;
            }
        };
        if !self.is_duplicate_hash(&checked.gem_hash) {
            let queued = self.push_pending(
                checked.gem_hash.clone(),
                base64_encode(&checked.canonical_cec),
                checked.weapon_name().to_owned(),
                checked.weapon_value,
                checked.sender_name.clone(),
                "Gift".to_owned(),
            );
            if !queued {
                return; // Queue full: try again once it has room.
            }
            if let Some(gem) = self.state.pending_gems.back_mut() {
                gem.gift = true;
            }
            log::info!("streetpass: queued the v{GIFT_RELEASE} gift gem");
        }
        self.state.release_gift_granted = true;
        save_state(&self.user_dir, &self.state);
    }

    /// Whether the front of the queue may be delivered now. With the relay off only the
    /// built-in gift may be, so it is moved ahead of any relay gems still waiting.
    fn front_deliverable(&mut self, enabled: bool) -> bool {
        let Some(front) = self.state.pending_gems.front() else {
            return false;
        };
        if enabled || front.gift {
            return true;
        }
        if front.injected_msg_id.is_some() {
            return false; // Still in the Inbox; keep it at the front until the game takes it.
        }
        let Some(pos) = self.state.pending_gems.iter().position(|g| g.gift) else {
            return false;
        };
        if let Some(gem) = self.state.pending_gems.remove(pos) {
            self.state.pending_gems.push_front(gem);
        }
        true
    }

    #[cfg(test)]
    fn flush_state(&self) {
        save_state(&self.user_dir, &self.state);
    }

    /// Validates and enqueues a gem from a Together room player (WS or P2P/LAN).
    fn enqueue_peer_gem(&mut self, raw: &[u8], source: &str) -> Option<StreetPassToastEntry> {
        let checked = match validate_and_canonicalize_cec_gem(raw) {
            Ok(v) => v,
            Err(reason) => {
                log::warn!("streetpass: rejected peer gem from {source}: {reason}");
                return None;
            }
        };
        if self.is_duplicate_hash(&checked.gem_hash) {
            return None;
        }
        let weapon_name = checked.weapon_name().to_owned();
        let weapon_value = checked.weapon_value;
        let cec_b64 = base64_encode(&checked.canonical_cec);
        let safe_source = sanitize_display_text(source, 32);
        let safe_sender = sanitize_display_text(&checked.sender_name, 32);
        let from_label = if !safe_sender.is_empty() {
            safe_sender.clone()
        } else if !safe_source.is_empty() {
            safe_source.clone()
        } else {
            "Together Peer".to_owned()
        };
        if !self.push_pending(
            checked.gem_hash,
            cec_b64,
            weapon_name.clone(),
            weapon_value,
            safe_sender,
            safe_source,
        ) {
            self.state.last_status = "StreetPass queue full. Unbox gems first.".to_owned();
            return None;
        }
        let body_desc = format!("{weapon_name} ({weapon_value} Val) from {from_label}");
        self.state.last_status = format!("Received {body_desc}");
        self.note_gem_received(now_unix());
        save_state(&self.user_dir, &self.state);
        Some(StreetPassToastEntry {
            weapon_name,
            weapon_value,
            sender_name: from_label,
            kind: StreetPassToastKind::Together,
        })
    }

    /// Keeps the global total current while a menu showing it is open, and returns it.
    /// Runs with the relay off too: it is a plain read that sends no gem and no token.
    pub fn refresh_gems_traded(
        &mut self,
        endpoint_override: &str,
        default_lobby_url: &str,
    ) -> Option<u64> {
        let fetched = self.total_slot.lock().ok().and_then(|mut slot| slot.take());
        if let Some(total) = fetched {
            self.gems_traded = total;
            self.total_next = Some(Instant::now() + if total.is_some() { TOTAL_REFRESH } else { TOTAL_RETRY });
        }
        if self.total_next.is_none_or(|at| Instant::now() >= at) {
            self.total_next = Some(Instant::now() + TOTAL_RETRY);
            if let Ok(base_url) = relay_base_url(endpoint_override, default_lobby_url) {
                let url = format!("{base_url}/v1/streetpass/stats");
                let slot = self.total_slot.clone();
                crate::p2p::spawn_p2p(async move {
                    let total = fetch_gems_traded(&url).await;
                    if let Ok(mut guard) = slot.lock() {
                        *guard = Some(total);
                    }
                });
            }
        }
        self.gems_traded
    }

    /// With the relay off, takes the player's gem back out of the pool. What is left to do is saved, so it still happens if the switch was flipped
    /// offline or without a game running.
    fn withdraw_gem_when_off(&mut self, enabled: bool) {
        let finished = self.withdraw_slot.lock().ok().and_then(|mut slot| slot.take());
        if let Some(done) = finished {
            self.withdrawing = false;
            if done {
                self.state.gem_shared_at = None;
                save_state(&self.user_dir, &self.state);
            }
        }
        // An exchange still under way could put the gem back, so let it finish first.
        if enabled || self.syncing || self.withdrawing {
            return;
        }
        let Some(base_url) = self.state.gem_shared_at.as_ref() else {
            return;
        };
        if self.withdraw_next.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let url = format!("{base_url}/v1/streetpass/withdraw");
        let body = serde_json::json!({ "v": 1, "sender_token": self.state.sender_token }).to_string();
        let slot = self.withdraw_slot.clone();
        self.withdrawing = true;
        self.withdraw_next = Some(Instant::now() + POOL_RETRY);
        // Should the answer get lost, the gem is sent again if the relay is turned back on.
        if self.state.gem_shared_hash.take().is_some() {
            save_state(&self.user_dir, &self.state);
        }
        crate::p2p::spawn_p2p(async move {
            let done = withdraw_gem(&url, body).await;
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(done);
            }
        });
    }

    /// Keeps the pool in step with the relay switch: the player's gem is in it while the relay is
    /// on, and taken out when it is off. Called every frame, also while paused.
    pub fn sync_gem(&mut self, enabled: bool, endpoint_override: &str, default_lobby_url: &str) {
        self.finish_exchange();
        self.withdraw_gem_when_off(enabled);
        if !enabled {
            self.share_next = None;
            self.exchange_queued = false;
            self.state.last_status.clear();
            return;
        }
        if self.syncing || self.withdrawing {
            return;
        }
        if std::mem::take(&mut self.exchange_queued) {
            self.trigger_exchange(endpoint_override, default_lobby_url);
            return;
        }
        if self.share_next.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.share_next = Some(Instant::now() + SHARE_CHECK);
        let Ok(base_url) = relay_base_url(endpoint_override, default_lobby_url) else {
            return;
        };
        let Some(gem) = self.player_gem() else {
            return;
        };
        if self.state.gem_shared_hash.as_ref() != Some(&gem.gem_hash)
            || self.state.gem_shared_at.as_ref() != Some(&base_url)
        {
            self.send_exchange(base_url, Some(gem), 0);
        }
    }

    /// The gem the player has set for exchange. The save has the one the game shows them; the
    /// Outbox is only needed until the game has saved.
    pub fn player_gem(&self) -> Option<ValidatedGem> {
        read_saved_player_gem(&self.user_dir, self.program_id).or_else(|| {
            let raw = cecd::read_outbox_message(&self.user_dir, KIU_CEC_PROGRAM_ID)?;
            validate_and_canonicalize_cec_gem(&raw).ok()
        })
    }

    /// Asks the relay for a gem in the background, unless the gem limit has been reached. The
    /// player's own gem goes along, which restarts its 30 days. The caller checks that the relay
    /// is enabled.
    pub fn trigger_exchange(
        &mut self,
        endpoint_override: &str,
        default_lobby_url: &str,
    ) {
        if self.syncing || self.withdrawing {
            // Only the player's gem is on its way; ask for the one they earned right after.
            self.exchange_queued = self.withdrawing || self.sending.as_ref().is_some_and(|s| s.want == 0);
            return;
        }
        let now = now_unix();
        if self.gem_wait_secs(now) > 0 || now < self.state.next_allowed_unix {
            return;
        }

        let base_url = match relay_base_url(endpoint_override, default_lobby_url) {
            Ok(u) => u,
            Err(e) => {
                log::warn!("streetpass: invalid relay URL: {e}");
                return;
            }
        };

        let sav = inspect_00_sav(&self.user_dir, self.program_id);
        let gem = self.player_gem();

        // If staging is full (50/50) or pending queue is full, send want=0 (upload-only)
        // when we have a gem of our own; otherwise skip requesting gems we cannot deliver.
        let want = if sav.occupied_slots.max(self.last_staging_count) >= KIU_SAVE00_INBOX_CAP
            || self.state.pending_gems.len() >= MAX_PENDING_GEMS
        {
            if gem.is_some() {
                0
            } else {
                self.state.last_status = "Gem box full (50/50). Unbox gems to receive more.".to_owned();
                return;
            }
        } else {
            1
        };
        self.send_exchange(base_url, gem, want);
    }

    fn send_exchange(&mut self, base_url: String, gem: Option<ValidatedGem>, want: u8) {
        let req = ExchangeRequest {
            v: 1,
            sender_token: self.state.sender_token.clone(),
            outbox_b64: gem.as_ref().map(|g| base64_encode(&g.canonical_cec)),
            want,
            exclude_hashes: self.state.exclude_hashes.iter().cloned().collect(),
        };
        let body = match serde_json::to_string(&req) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("streetpass: could not encode exchange: {e}");
                return;
            }
        };
        let url = format!("{base_url}/v1/streetpass/exchange");
        let slot = self.result_slot.clone();
        if gem.is_some() {
            self.state.gem_shared_at = Some(base_url);
            save_state(&self.user_dir, &self.state);
        }
        self.sending = Some(Sending { gem, want });
        self.syncing = true;

        crate::p2p::spawn_p2p(async move {
            let outcome = run_exchange_http(&url, body).await;
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(outcome);
            }
        });
    }

    /// Takes in the result of a finished exchange. Popups wait in `toasts` for the next tick.
    fn finish_exchange(&mut self) {
        let Some(outcome) = self.result_slot.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        let now = now_unix();
        let sent = self.sending.take();
        self.syncing = false;
        self.state.last_sync_unix = now;
        match outcome {
            ExchangeOutcome::Ok {
                gems,
                gem_added,
                pool_size,
                gems_traded,
                next_allowed_sec,
            } => {
                self.gems_traded = gems_traded;
                self.total_next = Some(Instant::now() + TOTAL_REFRESH);
                self.state.next_allowed_unix = now.saturating_add(next_allowed_sec);
                let asked = sent.as_ref().is_none_or(|s| s.want > 0);
                let mut shared = false;
                if let Some(gem) = sent.and_then(|s| s.gem) {
                    // Relays that don't say whether it is new: go by what was sent before.
                    shared = gem_added
                        .unwrap_or_else(|| self.state.gem_shared_hash.as_ref() != Some(&gem.gem_hash));
                    if shared {
                        log::info!("streetpass: {} gem added to the pool", gem.weapon_name());
                        self.toasts.push(StreetPassToastEntry {
                            weapon_name: gem.weapon_name().to_owned(),
                            weapon_value: gem.weapon_value,
                            sender_name: sanitize_display_text(&gem.sender_name, 32),
                            kind: StreetPassToastKind::Shared,
                        });
                    }
                    self.state.gem_shared_hash = Some(gem.gem_hash);
                }
                let mut added = 0usize;
                for (hash, canonical_cec, weapon_name, weapon_value, sender_name) in gems {
                    if self.is_duplicate_hash(&hash) {
                        continue;
                    }
                    let safe_sender = sanitize_display_text(&sender_name, 32);
                    let display_sender = if safe_sender.is_empty() {
                        "Stranger".to_owned()
                    } else {
                        safe_sender.clone()
                    };
                    if !self.push_pending(
                        hash,
                        base64_encode(&canonical_cec),
                        weapon_name.clone(),
                        weapon_value,
                        safe_sender,
                        "StreetPass".to_owned(),
                    ) {
                        break;
                    }
                    self.toasts.push(StreetPassToastEntry {
                        weapon_name,
                        weapon_value,
                        sender_name: display_sender,
                        kind: StreetPassToastKind::Relay,
                    });
                    added += 1;
                }
                if added > 0 {
                    self.note_gem_received(now);
                    self.state.last_status = format!("Received {added} gem(s) (pool: {pool_size}).");
                } else if shared {
                    self.state.last_status = format!("Your gem is in the pool ({pool_size} total).");
                } else if asked {
                    self.state.last_status = format!("No new gems (pool: {pool_size}).");
                }
            }
            ExchangeOutcome::Cooldown { retry_after_sec } => {
                self.state.next_allowed_unix = now.saturating_add(retry_after_sec);
                self.share_next = Some(Instant::now() + Duration::from_secs(retry_after_sec.min(GEM_WINDOW_SECS)));
                self.state.last_status.clear();
            }
            ExchangeOutcome::Err(err) => {
                // Being offline is not worth telling the player about: log it, show nothing,
                // and back off briefly without shortening an existing longer cooldown.
                log::info!("streetpass: exchange failed: {err}");
                self.state.last_status.clear();
                self.gems_traded = None;
                self.total_next = None;
                self.share_next = Some(Instant::now() + POOL_RETRY);
                self.state.next_allowed_unix =
                    self.state.next_allowed_unix.max(now.saturating_add(30));
            }
        }
        save_state(&self.user_dir, &self.state);
    }

    /// Polls finished HTTP exchanges, refreshes metadata, reconciles `00.SAV` staging,
    /// and safely injects at most 1 pending gem when `cecCecSystem` is idle & waiting.
    /// Returns any newly received gem popup entries plus optional status notice text.
    pub fn tick(
        &mut self,
        system: &mut System,
        layout: ScreenLayout,
        enabled: bool,
    ) -> StreetPassTickOutput {
        let now = now_unix();
        let mut out = StreetPassTickOutput::default();

        // 1. Popups from finished exchanges.
        self.finish_exchange();
        out.received_toasts.append(&mut self.toasts);

        // 2. Periodically refresh UI snapshot (Outbox summary + live RAM/disk 00.SAV count).
        let mut disk_sav = None;
        if now != self.last_meta_refresh {
            self.last_meta_refresh = now;
            self.grant_release_gift(&crate::updater::current_version());
            if self.state.pending_gems.iter().any(|g| g.gift) {
                // StreetPass inside the game is local; only the relay is opt-in.
                if let Err(e) =
                    cecd::create_box(&self.user_dir, KIU_CEC_PROGRAM_ID, KIU_CEC_PRIVATE_ID, &KIU_CEC_HMAC_KEY)
                {
                    log::warn!("streetpass: {e}");
                }
            }
            self.last_box_ready = cecd::has_box(&self.user_dir, KIU_CEC_PROGRAM_ID);
            self.last_outbox_summary = self
                .player_gem()
                .map_or_else(|| "None set".to_owned(), |g| format!("{} (Val {})", g.weapon_name(), g.weapon_value));
            let sav = inspect_00_sav(&self.user_dir, self.program_id);
            let ram_count = read_guest_ram_staging_count(&mut system.memory).unwrap_or(0);
            self.last_staging_count = sav.occupied_slots.max(ram_count);

            // Reconcile previously injected gems already observed inside on-disk `00.SAV`.
            if sav.exists && !self.state.pending_gems.is_empty() {
                let before = self.state.pending_gems.len();
                self.state
                    .pending_gems
                    .retain(|g| !(g.injected_at_unix.is_some() && sav.staging_hashes.contains(&g.gem_hash)));
                if self.state.pending_gems.len() != before {
                    save_state(&self.user_dir, &self.state);
                }
            }
            if self.state.unsaved_gift.as_ref().is_some_and(|g| sav.staging_hashes.contains(&g.gem_hash)) {
                self.state.unsaved_gift = None;
                save_state(&self.user_dir, &self.state);
            }
            disk_sav = Some(sav);
        }

        // 3. Reconcile MessageId-tracked delivery: once KIU deletes an injected MessageId
        //    from cecd:u Inbox, it has already been consumed into RAM (never re-inject!).
        if !self.state.pending_gems.is_empty() {
            let consumed = self.state.pending_gems.front().and_then(|g| {
                let id_hex = g.injected_msg_id.as_deref()?;
                let msg_id = parse_hex_8(id_hex)?;
                (!cecd::inbox_has_message(&self.user_dir, KIU_CEC_PROGRAM_ID, msg_id))
                    .then_some(())
            });
            if consumed.is_some() {
                self.state.unsaved_gift = self
                    .state
                    .pending_gems
                    .pop_front()
                    .filter(|g| g.gift)
                    .or(self.state.unsaved_gift.take());
                save_state(&self.user_dir, &self.state);
            }
        }

        // 4. Safe Inbox injection / idempotent InfoEvent re-signal.
        if !self.front_deliverable(enabled) {
            return out;
        }
        if matches!(
            layout,
            ScreenLayout::FileSelect | ScreenLayout::TopOnly | ScreenLayout::Pause
        ) {
            return out;
        }
        let flow = kiu_common::read_guest_flow_kind(&mut system.memory);
        if !matches!(flow, Some(kiu_common::GuestFlowKind::Menu)) {
            return out;
        }
        let menu_id = kiu_common::read_active_menu_id(&mut system.memory).map(|(_, id)| id);
        if !menu_id.is_some_and(|id| id >= 4 && id != 50) {
            return out;
        }
        if kiu_common::read_guest_movie_active(&mut system.memory) {
            return out;
        }
        if !self.last_box_ready {
            return out;
        }
        let Some(ready) = read_guest_cec_ready_state(&mut system.memory) else {
            return out;
        };
        if !ready.safe_to_inject {
            return out;
        }

        // If the front gem was already injected and is still sitting unconsumed in Inbox,
        // re-signal InfoEvent periodically without writing a second copy.
        if let Some(front) = self.state.pending_gems.front_mut() {
            if let Some(id_hex) = front.injected_msg_id.clone() {
                if let Some(msg_id) = parse_hex_8(&id_hex) {
                    if cecd::inbox_has_message(&self.user_dir, KIU_CEC_PROGRAM_ID, msg_id)
                        && front
                            .last_signal_unix
                            .is_none_or(|ts| now.saturating_sub(ts) >= RESIGNAL_COOLDOWN_SECS)
                    {
                        cecd::signal_info_event(system);
                        front.last_signal_unix = Some(now);
                        save_state(&self.user_dir, &self.state);
                    }
                }
                return out;
            }
        }

        // Check live RAM + on-disk 50-slot staging cap right before injecting.
        let ram_count = read_guest_ram_staging_count(&mut system.memory).unwrap_or(0);
        let sav = disk_sav.unwrap_or_else(|| inspect_00_sav(&self.user_dir, self.program_id));
        self.last_staging_count = sav.occupied_slots.max(ram_count);
        if self.last_staging_count >= KIU_SAVE00_INBOX_CAP {
            if enabled && !self.full_toast_shown {
                self.full_toast_shown = true;
                out.notice = Some(format!(
                    "{STREETPASS_TOAST_PREFIX}Gem box full (50/50). Unbox gems to receive more."
                ));
            }
            return out;
        }
        self.full_toast_shown = false;

        if cecd::inbox_count(&self.user_dir, KIU_CEC_PROGRAM_ID) > 0 {
            return out;
        }

        // Drop corrupt head-of-queue gems immediately so they never deadlock the queue.
        let front_snapshot = self
            .state
            .pending_gems
            .front()
            .map(|g| (g.gem_hash.clone(), g.cec_b64.clone()));
        let Some((gem_hash, cec_b64)) = front_snapshot else {
            return out;
        };
        if sav.exists && sav.staging_hashes.contains(&gem_hash) {
            self.state.pending_gems.pop_front();
            save_state(&self.user_dir, &self.state);
            return out;
        }
        let Ok(raw) = base64_decode(&cec_b64) else {
            log::warn!("streetpass: dropping corrupt base64 pending gem {gem_hash}");
            self.state.pending_gems.pop_front();
            save_state(&self.user_dir, &self.state);
            return out;
        };
        let Ok(checked) = validate_and_canonicalize_cec_gem(&raw) else {
            log::warn!("streetpass: dropping invalid pending gem {gem_hash}");
            self.state.pending_gems.pop_front();
            save_state(&self.user_dir, &self.state);
            return out;
        };
        match cecd::inject_inbox_message(
            &self.user_dir,
            KIU_CEC_PROGRAM_ID,
            &checked.canonical_cec,
            &KIU_CEC_HMAC_KEY,
        ) {
            Ok(msg_id) => {
                if self.state.pending_gems.front().is_some_and(|g| g.gift) {
                    activate_guest_streetpass_file(&mut system.memory);
                    out.received_toasts.push(StreetPassToastEntry {
                        weapon_name: checked.weapon_name().to_owned(),
                        weapon_value: checked.weapon_value,
                        sender_name: checked.sender_name.clone(),
                        kind: StreetPassToastKind::Relay,
                    });
                }
                cecd::signal_info_event(system);
                if let Some(front) = self.state.pending_gems.front_mut() {
                    front.injected_msg_id = Some(hex_8(msg_id));
                    front.injected_at_unix = Some(now);
                    front.last_signal_unix = Some(now);
                }
                save_state(&self.user_dir, &self.state);
            }
            Err(e) => {
                log::warn!("streetpass: inbox inject failed: {e}");
            }
        }
        out
    }

    fn is_duplicate_hash(&self, hash: &str) -> bool {
        self.state.exclude_hashes.iter().any(|h| h == hash)
            || self.state.pending_gems.iter().any(|g| g.gem_hash == hash)
    }

    fn push_pending(
        &mut self,
        gem_hash: String,
        cec_b64: String,
        weapon_name: String,
        weapon_value: i32,
        sender_name: String,
        source: String,
    ) -> bool {
        if self.state.pending_gems.len() >= MAX_PENDING_GEMS {
            return false;
        }
        if self.state.exclude_hashes.len() >= MAX_EXCLUDE_HASHES {
            self.state.exclude_hashes.pop_front();
        }
        self.state.exclude_hashes.push_back(gem_hash.clone());
        self.state.pending_gems.push_back(PendingGem {
            gem_hash,
            cec_b64,
            weapon_name,
            weapon_value,
            sender_name,
            source,
            injected_at_unix: None,
            injected_msg_id: None,
            last_signal_unix: None,
            gift: false,
            received_at_unix: now_unix(),
        });
        true
    }
}

fn relay_base_url(endpoint_override: &str, default_lobby_url: &str) -> Result<String, String> {
    let custom = endpoint_override.trim();
    crate::ws_room::normalize_base_url(if custom.is_empty() { default_lobby_url.trim() } else { custom })
}

/// Whether the gem is out of the pool, or the relay will never take it out.
async fn withdraw_gem(url: &str, json_body: String) -> bool {
    let Ok(client) = crate::ws_room::shared_http_client() else {
        return false;
    };
    let sent = client
        .post(url)
        .header("Content-Type", "application/json")
        .timeout(Duration::from_secs(EXCHANGE_TIMEOUT_SECS))
        .body(json_body)
        .send()
        .await;
    match sent.map(|resp| resp.status()) {
        Ok(status) if status.is_success() => {
            log::info!("streetpass: gem withdrawn from the relay");
            true
        }
        // A relay without this request would refuse it every time.
        Ok(status) => status.is_client_error() && status.as_u16() != 429,
        Err(_) => false,
    }
}

async fn fetch_gems_traded(url: &str) -> Option<u64> {
    let resp = crate::ws_room::shared_http_client()
        .ok()?
        .get(url)
        .timeout(Duration::from_secs(EXCHANGE_TIMEOUT_SECS))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = crate::ws_room::read_bounded_http_text(resp, MAX_RESPONSE_BYTES).await.ok()?;
    serde_json::from_str::<StatsResponse>(&text).ok()?.gems_traded
}

async fn run_exchange_http(url: &str, json_body: String) -> ExchangeOutcome {
    let client = match crate::ws_room::shared_http_client() {
        Ok(c) => c,
        Err(e) => return ExchangeOutcome::Err(e),
    };
    let resp = match client
        .post(url)
        .header("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(EXCHANGE_TIMEOUT_SECS))
        .body(json_body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return ExchangeOutcome::Err("Could not reach relay".to_owned()),
    };
    let status = resp.status();
    let text = match crate::ws_room::read_bounded_http_text(resp, MAX_RESPONSE_BYTES).await {
        Ok(t) => t,
        Err(e) => return ExchangeOutcome::Err(e),
    };
    if status.as_u16() == 429 {
        let retry = serde_json::from_str::<ExchangeError>(&text)
            .ok()
            .and_then(|e| e.next_allowed_sec)
            .unwrap_or(60);
        return ExchangeOutcome::Cooldown {
            retry_after_sec: retry,
        };
    }
    if !status.is_success() {
        let msg = serde_json::from_str::<ExchangeError>(&text)
            .ok()
            .map(|e| {
                if !e.reject_reason.is_empty() {
                    format!("{} ({})", e.error, e.reject_reason)
                } else {
                    e.error
                }
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("HTTP {status}"));
        return ExchangeOutcome::Err(msg);
    }
    let parsed: ExchangeResponse = match serde_json::from_str(&text) {
        Ok(p) => p,
        Err(_) => return ExchangeOutcome::Err("Invalid relay JSON".to_owned()),
    };
    // Zero-trust client re-validation of every returned gem!
    let mut validated = Vec::new();
    for item in parsed.gems.into_iter().take(4) {
        let Ok(raw) = base64_decode(&item.cec_b64) else {
            continue;
        };
        match validate_and_canonicalize_cec_gem(&raw) {
            Ok(v) => {
                validated.push((
                    v.gem_hash.clone(),
                    v.canonical_cec.clone(),
                    v.weapon_name().to_owned(),
                    v.weapon_value,
                    v.sender_name,
                ));
            }
            Err(reason) => {
                log::warn!("streetpass: relay returned invalid gem (rejected): {reason}");
            }
        }
    }
    ExchangeOutcome::Ok {
        gems: validated,
        gem_added: parsed.gem_added,
        pool_size: parsed.pool_size,
        gems_traded: parsed.gems_traded,
        next_allowed_sec: parsed.next_allowed_sec.min(86_400),
    }
}

fn state_path(user_dir: &Path) -> PathBuf {
    user_dir.join(STATE_FILE_NAME)
}

fn load_state(user_dir: &Path) -> PersistedState {
    fs::read_to_string(state_path(user_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(user_dir: &Path, state: &PersistedState) {
    let path = state_path(user_dir);
    let _ = fs::create_dir_all(user_dir);
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn sanitize_display_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|&c| {
            let u = c as u32;
            if u <= 0xFFFF {
                is_safe_utf16_unit(u as u16)
            } else {
                !c.is_control()
            }
        })
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn hex_8(bytes: [u8; 8]) -> String {
    let mut out = String::with_capacity(16);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn parse_hex_8(s: &str) -> Option<[u8; 8]> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 8];
    for i in 0..8 {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn generate_sender_token() -> String {
    let mut raw = [0u8; 32];
    if rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut raw)
        .is_ok()
    {
        let mut out = String::with_capacity(64);
        for b in raw {
            out.push_str(&format!("{b:02x}"));
        }
        return out;
    }
    let mut h = Sha256::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    let local = 0u64;
    let addr = &local as *const u64 as usize;
    h.update(addr.to_le_bytes());
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiu_common::streetpass::build_synthetic_cec_gem;

    #[test]
    fn together_sub_edge_fires_once_per_match() {
        let mut mgr = StreetPassManager::new(std::env::temp_dir().join("unx_sp_unit_1"), 0x0004_0000_0003_0100);
        assert!(!mgr.observe_together_sub(Some(kiu_common::TOGETHER_SUB_MATCH_HUD)));
        assert!(mgr.observe_together_sub(Some(kiu_common::TOGETHER_SUB_PODIUM)));
        // PODIUM -> BONUS must NOT double-fire.
        assert!(!mgr.observe_together_sub(Some(kiu_common::TOGETHER_SUB_BONUS)));
        // Next match resets latch.
        assert!(!mgr.observe_together_sub(Some(kiu_common::TOGETHER_SUB_MATCH_HUD)));
        assert!(mgr.observe_together_sub(Some(kiu_common::TOGETHER_SUB_BONUS)));
    }

    #[test]
    fn peer_gem_rejects_exploits_and_deduplicates_valid() {
        let dir = std::env::temp_dir().join(format!("unx_sp_peer_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);

        let evil = build_synthetic_cec_gem("\u{000E}Evil", 0, &[1], &[221], 1e30);
        assert!(mgr.enqueue_peer_gem(&evil, "Mallory").is_none());
        assert_eq!(mgr.state.pending_gems.len(), 0);

        let valid = build_synthetic_cec_gem("Palutena", 0, &[6, 20], &[4, 86, 130], 75.0);
        let entry = mgr.enqueue_peer_gem(&valid, "Alpha").expect("valid gem toast");
        assert_eq!(entry.weapon_name, "First Blade");
        assert_eq!(entry.sender_name, "Palutena");
        assert_eq!(entry.kind, StreetPassToastKind::Together);
        assert_eq!(mgr.state.pending_gems.len(), 1);
        // Duplicate ignored.
        assert!(mgr.enqueue_peer_gem(&valid, "Alpha").is_none());
        assert_eq!(mgr.state.pending_gems.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn streetpass_toast_queue_stacks_and_caps_fifo() {
        let mut q = StreetPassToastQueue::new();
        for i in 0..4 {
            q.enqueue(StreetPassToastEntry {
                weapon_name: format!("Gem {i}"),
                weapon_value: 200 + i,
                sender_name: format!("P{i}"),
                kind: if i % 2 == 1 { StreetPassToastKind::Together } else { StreetPassToastKind::Relay },
            });
        }
        let t0 = Instant::now();
        let active = q.tick_at(t0, 2);
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].entry.weapon_name, "Gem 0");
        assert_eq!(active[1].entry.weapon_name, "Gem 1");
        assert_eq!(q.queued_len(), 2);

        // Mid-hold: still 2 active, curves at 1.0.
        let t_hold = t0 + Duration::from_secs_f32(1.5);
        let active = q.tick_at(t_hold, 2);
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].slide, 1.0);
        assert_eq!(active[1].slide, 1.0);

        // After first pair expires, FIFO promotes Gem 2 and Gem 3.
        let t_next = t0 + Duration::from_secs_f32(crate::achievements::TOAST_TOTAL_SECS + 0.05);
        let active = q.tick_at(t_next, 2);
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].entry.weapon_name, "Gem 2");
        assert_eq!(active[1].entry.weapon_name, "Gem 3");
        assert_eq!(q.queued_len(), 0);

        // After second pair expires, queue becomes completely idle.
        let t_done = t_next + Duration::from_secs_f32(crate::achievements::TOAST_TOTAL_SECS + 0.05);
        let active = q.tick_at(t_done, 2);
        assert!(active.is_empty());
        assert!(!q.is_active());
    }

    #[test]
    fn full_queue_keeps_undelivered_gems() {
        let dir = std::env::temp_dir().join(format!("unx_sp_hard_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        for (name, weapon) in [("Alice", 0), ("Bob", 12)] {
            let gem = build_synthetic_cec_gem(name, weapon, &[6, 20], &[4, 86, 130], 75.0);
            assert!(mgr.enqueue_peer_gem(&gem, name).is_some());
        }
        // Sender token is valid 64 lowercase hex.
        assert!(is_hex_64(&mgr.state.sender_token));
        // Pending queue refuses to silently evict undelivered gems when full.
        for i in 0..MAX_PENDING_GEMS {
            let ok = mgr.push_pending(
                format!("{i:064x}"),
                "AAAA".to_owned(),
                "First Blade".to_owned(),
                100,
                "Test".to_owned(),
                "Test".to_owned(),
            );
            if i + 2 >= MAX_PENDING_GEMS {
                assert!(!ok);
            }
        }
        assert_eq!(mgr.state.pending_gems.len(), MAX_PENDING_GEMS);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_gems_per_fifteen_minutes() {
        let dir = std::env::temp_dir().join(format!("unx_sp_limit_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        let t = 1_000_000;
        mgr.note_gem_received(t);
        assert_eq!(mgr.gem_wait_secs(t), 0);
        mgr.note_gem_received(t + 300);
        assert_eq!(mgr.gem_wait_secs(t + 300), 600);
        assert_eq!(mgr.gem_wait_secs(t + 900), 0);
        // Rolling: the third gem now waits on the second, not on the first.
        mgr.note_gem_received(t + 900);
        assert_eq!(mgr.gem_wait_secs(t + 900), 300);
        // A clock set back must not lock the player out.
        assert_eq!(mgr.gem_wait_secs(t - 5_000), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_match_gives_one_gem_from_the_room() {
        let dir = std::env::temp_dir().join(format!("unx_sp_match_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        let stash_all = |mgr: &mut StreetPassManager| {
            for (name, weapon) in [("Ana", 0), ("Ben", 12), ("Cat", 24)] {
                let gem = build_synthetic_cec_gem(name, weapon, &[6, 20], &[4, 86, 130], 75.0);
                mgr.stash_room_gem(name.to_owned(), name.to_owned(), gem);
            }
        };
        let poll = |mgr: &mut StreetPassManager| mgr.poll_match_gem("http://127.0.0.1:9", "").map(|e| e.sender_name);

        // Gems alone give nothing; a finished match gives exactly one of them.
        stash_all(&mut mgr);
        assert_eq!(poll(&mut mgr), None);
        mgr.begin_match_gem(true);
        assert_eq!(poll(&mut mgr).as_deref(), Some("Ana"));
        assert_eq!(poll(&mut mgr), None);

        // The next match skips the gem already received, and then the limit is reached.
        stash_all(&mut mgr);
        mgr.begin_match_gem(true);
        assert_eq!(poll(&mut mgr).as_deref(), Some("Ben"));
        stash_all(&mut mgr);
        mgr.begin_match_gem(true);
        assert_eq!(poll(&mut mgr), None);
        assert_eq!(mgr.state.pending_gems.len(), 2);
        assert!(!mgr.syncing);

        // With nothing new in the room, the relay is asked once the short wait is over.
        mgr.state.recent_gems_unix.clear();
        mgr.room_gems.clear();
        mgr.begin_match_gem(true);
        assert_eq!(poll(&mut mgr), None);
        assert!(!mgr.syncing);
        mgr.match_gem_deadline = Some(Instant::now());
        assert_eq!(poll(&mut mgr), None);
        assert!(mgr.syncing);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_the_relay_off_withdraws_the_gem() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("unx_sp_withdraw_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let program = 0x0004_0000_0003_0100;
        let mut mgr = StreetPassManager::new(dir.clone(), program);
        let wait = |mgr: &mut StreetPassManager| {
            let started = Instant::now();
            mgr.withdraw_gem_when_off(false);
            assert!(started.elapsed() < Duration::from_millis(500), "blocked for {:?}", started.elapsed());
            while mgr.withdrawing && started.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(10));
                mgr.withdraw_gem_when_off(false);
            }
        };

        // Never sent a gem: nothing to ask for.
        mgr.withdraw_gem_when_off(false);
        assert!(!mgr.withdrawing);

        // Offline: the gem is remembered, also by the next launch.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        mgr.state.gem_shared_at = Some(url);
        mgr.flush_state();
        mgr.withdraw_gem_when_off(true);
        assert!(!mgr.withdrawing, "only while the relay is off");
        wait(&mut mgr);
        assert!(mgr.state.gem_shared_at.is_some());
        let mut mgr = StreetPassManager::new(dir.clone(), program);
        assert!(mgr.state.gem_shared_at.is_some());

        // Back online: withdrawn once, with our token.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        mgr.state.gem_shared_at = Some(format!("http://{}", listener.local_addr().unwrap()));
        let relay = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (mut request, mut buf) = (String::new(), [0u8; 2048]);
            while !request.contains('}') {
                let n = conn.read(&mut buf).unwrap();
                assert!(n > 0);
                request.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").unwrap();
            request
        });
        wait(&mut mgr);
        let request = relay.join().unwrap();
        assert!(request.starts_with("POST /v1/streetpass/withdraw "));
        assert!(request.contains(&mgr.state.sender_token));
        assert!(mgr.state.gem_shared_at.is_none());
        assert!(StreetPassManager::new(dir.clone(), program).state.gem_shared_at.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Sets the gem in the player's save, as the game does when they create one.
    fn save_player_gem(dir: &Path, program: u64, weapon: u8) {
        let msg = build_synthetic_cec_gem("Pit", weapon, &[6, 20], &[4, 86, 130], 50.0);
        let mut save = vec![0u8; 0x620C];
        save[0x4B0..0x4B0 + KIU_GEM_BODY_SIZE]
            .copy_from_slice(&msg[cecd::MSG_HEADER_SIZE..cecd::MSG_HEADER_SIZE + KIU_GEM_BODY_SIZE]);
        save[0x5D4] = 0x1D;
        let folder = dir.join("savedata").join(format!("{program:016X}"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("00.SAV"), save).unwrap();
    }

    /// Answers one request per reply, and hands back the requests.
    fn fake_relay(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let relay = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for reply in replies {
                let (mut conn, _) = listener.accept().unwrap();
                let (mut request, mut buf) = (String::new(), [0u8; 4096]);
                while !request.ends_with('}') {
                    let n = conn.read(&mut buf).unwrap();
                    assert!(n > 0);
                    request.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
                let len = reply.len();
                write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{reply}").unwrap();
                requests.push(request);
            }
            requests
        });
        (url, relay)
    }

    #[test]
    fn a_new_gem_is_shared_once() {
        let dir = std::env::temp_dir().join(format!("unx_sp_share_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let program = 0x0004_0000_0003_0100;
        let other = validate_and_canonicalize_cec_gem(&release_gift_gem()).unwrap();
        let received = serde_json::json!({
            "gems": [{ "gem_hash": other.gem_hash, "cec_b64": base64_encode(&other.canonical_cec) }],
            "gem_added": false,
        });
        let added = |new: bool| format!("{{\"gems\":[],\"gem_added\":{new}}}");
        let (url, relay) =
            fake_relay(vec![added(true), added(true), received.to_string(), added(false), added(false)]);
        let settle = |mgr: &mut StreetPassManager, on: bool| {
            mgr.share_next = None;
            mgr.sync_gem(on, &url, "");
            let started = Instant::now();
            while (mgr.syncing || mgr.withdrawing) && started.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(5));
                mgr.sync_gem(on, &url, "");
            }
            mgr.toasts.drain(..).map(|t| (t.kind, t.weapon_name)).collect::<Vec<_>>()
        };
        let shared = |name: &str| vec![(StreetPassToastKind::Shared, name.to_owned())];

        // Nothing to share, or not allowed to.
        let mut mgr = StreetPassManager::new(dir.clone(), program);
        assert!(settle(&mut mgr, true).is_empty());
        save_player_gem(&dir, program, 0);
        assert!(settle(&mut mgr, false).is_empty());

        // A gem already in the save is picked up, once, also after a restart.
        assert_eq!(settle(&mut mgr, true), shared("First Blade"));
        assert!(settle(&mut mgr, true).is_empty());
        let mut mgr = StreetPassManager::new(dir.clone(), program);
        assert!(settle(&mut mgr, true).is_empty());

        // Another gem is sent too. A chapter cleared meanwhile still earns its gem.
        save_player_gem(&dir, program, 12);
        mgr.share_next = None;
        mgr.sync_gem(true, &url, "");
        assert!(mgr.syncing);
        mgr.trigger_exchange(&url, "");
        let mut expected = shared("Insight Staff");
        expected.push((StreetPassToastKind::Relay, other.weapon_name().to_owned()));
        assert_eq!(settle(&mut mgr, true), expected);

        // Off and on again sends it again. The relay had it all along here: no popup.
        assert!(settle(&mut mgr, false).is_empty());
        assert!(mgr.state.gem_shared_at.is_none() && mgr.state.gem_shared_hash.is_none());
        assert!(settle(&mut mgr, true).is_empty());

        let requests = relay.join().unwrap();
        let kinds: Vec<_> = requests
            .iter()
            .map(|r| (r.contains("/withdraw "), r.contains("\"outbox_b64\""), r.contains("\"want\":1")))
            .collect();
        let share = (false, true, false);
        assert_eq!(kinds, [share, share, (false, true, true), (true, false, false), share]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A relay that accepts the connection and then says nothing is the slowest way to fail.
    #[test]
    fn unresponsive_relay_never_blocks_and_hides_the_total() {
        let dir = std::env::temp_dir().join(format!("unx_sp_dead_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        mgr.gems_traded = Some(5);

        let started = Instant::now();
        mgr.trigger_exchange(&url, "");
        assert!(mgr.syncing);
        for _ in 0..100 {
            mgr.refresh_gems_traded(&url, "");
        }
        assert!(started.elapsed() < Duration::from_millis(500), "blocked for {:?}", started.elapsed());

        // Closing the relay fails the request; the total then disappears.
        drop(listener);
        while mgr.gems_traded.is_some() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
            mgr.refresh_gems_traded(&url, "");
        }
        assert_eq!(mgr.gems_traded, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gems_traded_text_needs_a_total() {
        let text = |gems_traded| {
            StreetPassUiState { gems_traded, ..Default::default() }.gems_traded_text()
        };
        assert_eq!(text(None), None);
        assert_eq!(text(Some(0)), None);
        assert_eq!(text(Some(1)).as_deref(), Some("1 gem traded globally!"));
        assert_eq!(text(Some(999)).as_deref(), Some("999 gems traded globally!"));
        assert_eq!(text(Some(1_234_567)).as_deref(), Some("1,234,567 gems traded globally!"));
        let old_relay: ExchangeResponse = serde_json::from_str(r#"{"gems":[],"pool_size":3}"#).unwrap();
        assert_eq!(old_relay.gems_traded, None);
    }

    #[test]
    fn release_gift_is_the_intended_legal_gem() {
        let gem = validate_and_canonicalize_cec_gem(&release_gift_gem()).expect("legal gift");
        assert_eq!(gem.weapon_name(), "Beam Claws");
        assert_eq!(gem.weapon_value, 245);
        assert_eq!(gem.sender_name, "Soupa");
    }

    #[test]
    fn release_gift_is_granted_once_and_only_on_its_release() {
        let dir = std::env::temp_dir().join(format!("unx_sp_gift_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        mgr.grant_release_gift("0.4.3");
        mgr.grant_release_gift("0.4.5");
        assert!(mgr.state.pending_gems.is_empty());
        mgr.grant_release_gift(GIFT_RELEASE);
        mgr.grant_release_gift(GIFT_RELEASE);
        assert_eq!(mgr.state.pending_gems.len(), 1);

        // A later release keeps an uncollected gift and still delivers it with the relay off.
        let mut later = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        later.grant_release_gift("0.4.5");
        assert_eq!(later.state.pending_gems.len(), 1);
        assert!(later.front_deliverable(false));

        // Collected, and its hash long gone from the dedup list: still not granted again.
        later.state.pending_gems.clear();
        later.state.exclude_hashes.clear();
        later.flush_state();
        let mut again = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        again.grant_release_gift(GIFT_RELEASE);
        assert!(again.state.pending_gems.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gift_the_game_never_saved_is_delivered_again() {
        let dir = std::env::temp_dir().join(format!("unx_sp_gift_lost_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let program = 0x0004_0000_0003_0100;
        let mut mgr = StreetPassManager::new(dir.clone(), program);
        mgr.grant_release_gift(GIFT_RELEASE);
        // The game took the gem from its Inbox, then quit before saving.
        let mut gift = mgr.state.pending_gems.pop_front().unwrap();
        gift.injected_msg_id = Some("0102030405060708".to_owned());
        gift.injected_at_unix = Some(1);
        mgr.state.unsaved_gift = Some(gift.clone());
        mgr.flush_state();
        let again = StreetPassManager::new(dir.clone(), program);
        assert!(again.state.unsaved_gift.is_none());
        assert_eq!(again.state.pending_gems.len(), 1);
        assert!(again.state.pending_gems[0].gift);
        assert!(again.state.pending_gems[0].injected_msg_id.is_none());

        // Same again, but this time `00.SAV` has it.
        mgr.state.pending_gems.clear();
        mgr.state.unsaved_gift = Some(gift);
        mgr.flush_state();
        let gem = validate_and_canonicalize_cec_gem(&release_gift_gem()).unwrap();
        let body = &gem.canonical_cec[gem.canonical_cec.len() - 0x20 - KIU_GEM_BODY_SIZE..];
        let mut sav = vec![0u8; kiu_common::streetpass::KIU_SAVE00_SIZE];
        let slot = kiu_common::streetpass::KIU_SAVE00_INBOX_OFF;
        sav[slot + 4..slot + 0xED].copy_from_slice(&body[4..0xED]);
        let sav_dir = dir.join("savedata").join(format!("{program:016X}"));
        fs::create_dir_all(&sav_dir).unwrap();
        fs::write(sav_dir.join("00.SAV"), sav).unwrap();
        let saved = StreetPassManager::new(dir.clone(), program);
        assert!(saved.state.unsaved_gift.is_none());
        assert!(saved.state.pending_gems.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relay_off_delivers_only_the_gift() {
        let dir = std::env::temp_dir().join(format!("unx_sp_gift_off_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut mgr = StreetPassManager::new(dir.clone(), 0x0004_0000_0003_0100);
        let peer = build_synthetic_cec_gem("Alice", 0, &[6, 20], &[4, 86, 130], 75.0);
        assert!(mgr.enqueue_peer_gem(&peer, "Alice").is_some());
        assert!(!mgr.front_deliverable(false));
        mgr.grant_release_gift(GIFT_RELEASE);

        // A relay gem already in the Inbox must stay at the front.
        mgr.state.pending_gems[0].injected_msg_id = Some("0102030405060708".to_owned());
        assert!(!mgr.front_deliverable(false));
        assert!(!mgr.state.pending_gems[0].gift);
        mgr.state.pending_gems[0].injected_msg_id = None;

        assert!(mgr.front_deliverable(false));
        assert!(mgr.state.pending_gems[0].gift);
        mgr.state.pending_gems.pop_front();
        assert!(!mgr.front_deliverable(false));
        assert!(mgr.front_deliverable(true));
        let _ = fs::remove_dir_all(&dir);
    }
}
