//! frd:u, the friend list and this console's own friend details. the
//! console keeps them itself and answers offline too, as one that never
//! logged in and has no friends. what needs the servers is left to the
//! offline reply.

use zakuro_common::result::errors;

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::services::cfg::REGION_USA;
use crate::System;

/// the platform a profile names, the 3DS.
const PLATFORM_CTR: u32 = 2;

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    let (region, language) = (system.config.region, system.config.language);
    match command {
        // HasLoggedIn and IsOnline, neither
        0x0001 | 0x0002 => buffer.reply(&mut system.memory, command, &[0]),
        // Logout, AttachToEventNotification, SetNotificationMask and
        // SetClientSdkVersion
        0x0004 | 0x0020 | 0x0021 | 0x0032 => buffer.reply(&mut system.memory, command, &[]),
        // GetMyFriendKey, principal_id (0), padding (0), and per-console local_friend_code
        0x0005 => {
            let lfc = super::cfg::local_friend_code(system.config.console_id);
            buffer.reply(&mut system.memory, command, &[0, 0, lfc as u32, (lfc >> 32) as u32]);
        }
        // GetMyPreference, private, showing neither game
        0x0006 => buffer.reply(&mut system.memory, command, &[0; 3]),
        // GetMyProfile, region, country, area and language, then platform
        0x0007 => {
            let country: u32 = if region == REGION_USA { 49 } else { 110 };
            let first = region as u32 | country << 8 | (language as u32) << 24;
            buffer.reply(&mut system.memory, command, &[first, PLATFORM_CTR]);
        }
        // GetMyPresence, into a static buffer that stays as it is
        0x0008 => buffer.reply(&mut system.memory, command, &[]),
        // GetMyScreenName, the user's name in eleven UTF-16 units
        0x0009 => {
            let mut name = [0u8; 24];
            let display = match system.config.username.trim() {
                "" => "Player",
                n => n,
            };
            for (i, unit) in display.encode_utf16().take(10).enumerate() {
                name[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
            let words: Vec<u32> = name.as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect();
            buffer.reply(&mut system.memory, command, &words);
        }
        // GetMyMii
        0x000A => {
            let mii = super::mii_selector::console_mii_named(&system.config.username, system.config.console_id);
            let words: Vec<u32> = mii.as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect();
            buffer.reply(&mut system.memory, command, &words);
        }
        // GetMyLocalAccountId
        0x000B => buffer.reply(&mut system.memory, command, &[1]),
        // GetMyPlayingGame and GetMyFavoriteGame, a title id, its version
        // and a word more
        0x000C | 0x000D => buffer.reply(&mut system.memory, command, &[0; 4]),
        // GetMyNcPrincipalId
        0x000E => buffer.reply(&mut system.memory, command, &[0]),
        // GetMyComment
        0x000F => buffer.reply(&mut system.memory, command, &[0; 9]),
        // GetFriendKeyList and GetEventNotification, none
        0x0011 | 0x0022 => buffer.reply(&mut system.memory, command, &[0]),
        // lookups on friends the title names, of which it has none to name
        0x0012..=0x001A => buffer.reply(&mut system.memory, command, &[]),
        // IsIncludedInFriendList
        0x001B => buffer.reply(&mut system.memory, command, &[0]),
        // UnscrambleLocalFriendCode(count, StaticBuffer(count * 12, id=1)) -> StaticBuffer(count * 8, id=0)
        0x001C => {
            let raw_count = buffer.get(&mut system.memory, 1) as usize;
            let in_desc = Descriptor::parse(buffer.get(&mut system.memory, 2));
            let in_ptr = buffer.get(&mut system.memory, 3);
            let in_capacity = match in_desc {
                Descriptor::StaticBuffer { size, .. } => size as usize,
                _ => raw_count.saturating_mul(12),
            };
            let tls = system.kernel.current().map_or(0, |thread| thread.tls);
            let (destination, out_capacity) = buffer.static_buffer(&mut system.memory, tls, 0);
            let count = raw_count
                .min(256)
                .min(in_capacity / 12)
                .min((out_capacity as usize) / 8);
            let mut in_bytes = vec![0u8; count * 12];
            if !in_bytes.is_empty() {
                system.memory.read_bytes(in_ptr, &mut in_bytes);
            }
            let mut out_bytes = vec![0u8; count * 8];
            for i in 0..count {
                let entry = &in_bytes[i * 12..(i + 1) * 12];
                out_bytes[i * 8..(i + 1) * 8].copy_from_slice(&entry[0..8]);
            }
            if !out_bytes.is_empty() {
                system.memory.write_bytes(destination, &out_bytes);
            }
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::static_buffer(out_bytes.len() as u32, 0));
            buffer.set(&mut system.memory, 3, destination);
        }
        // UpdateGameModeDescription(description static buffer)
        0x001D => buffer.reply(&mut system.memory, command, &[]),
        // GetLastResponseResult, what the last request to the servers got
        0x0023 => buffer.reply(&mut system.memory, command, &[errors::NOT_CONNECTED.0]),
        // ResultToErrorCode, no code to show
        0x0027 => buffer.reply(&mut system.memory, command, &[0]),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};

    fn frd_request(system: &mut System, buffer: &CommandBuffer, words: &[u32]) -> u32 {
        for (i, &w) in words.iter().enumerate() {
            buffer.set(&mut system.memory, i as u32, w);
        }
        handle_request(system, Target::service("frd:u".into(), 0));
        buffer.get(&mut system.memory, 1)
    }

    #[test]
    fn get_my_friend_key_is_unique_and_nonzero_per_console() {
        let (mut a, buf_a) = system_with_thread();
        let (mut b, buf_b) = system_with_thread();
        a.config.console_id = 101;
        b.config.console_id = 202;

        assert_eq!(frd_request(&mut a, &buf_a, &[0x0005_0000]), 0);
        assert_eq!(frd_request(&mut b, &buf_b, &[0x0005_0000]), 0);

        let lfc_a = buf_a.get(&mut a.memory, 4) as u64 | ((buf_a.get(&mut a.memory, 5) as u64) << 32);
        let lfc_b = buf_b.get(&mut b.memory, 4) as u64 | ((buf_b.get(&mut b.memory, 5) as u64) << 32);
        assert_ne!(lfc_a, 0);
        assert_ne!(lfc_b, 0);
        assert_ne!(lfc_a, lfc_b);
        assert_eq!(lfc_a, crate::services::cfg::local_friend_code(101));
        assert_eq!(lfc_b, crate::services::cfg::local_friend_code(202));
    }

    #[test]
    fn unscramble_local_friend_code_and_update_game_mode_description() {
        let (mut system, buffer) = system_with_thread();
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        system.memory.map(0x0800_0000, page.addr, 0x2000, Permission::RW, MemoryState::Private);
        let tls = system.kernel.current().unwrap().tls;
        system.memory.write_bytes(tls + 0x180, &Descriptor::static_buffer(16, 0).to_le_bytes());
        system.memory.write_bytes(tls + 0x184, &0x0800_1000u32.to_le_bytes());

        // Write 2 12-byte ScrambledLocalFriendCode entries at 0x0800_0000.
        let mut input = [0u8; 24];
        input[0..8].copy_from_slice(&0x0011_2233_4455_6677u64.to_le_bytes());
        input[12..20].copy_from_slice(&0x00AA_BBCC_DDEE_FF01u64.to_le_bytes());
        system.memory.write_bytes(0x0800_0000, &input);

        assert_eq!(
            frd_request(
                &mut system,
                &buffer,
                &[0x001C_0042, 2, Descriptor::static_buffer(24, 1), 0x0800_0000]
            ),
            0
        );
        assert_eq!(buffer.get(&mut system.memory, 0), Header::new(0x001C, 1, 2).0);
        assert_eq!(buffer.get(&mut system.memory, 2), Descriptor::static_buffer(16, 0));
        assert_eq!(buffer.get(&mut system.memory, 3), 0x0800_1000);

        let mut out = [0u8; 16];
        system.memory.read_bytes(0x0800_1000, &mut out);
        assert_eq!(u64::from_le_bytes(out[0..8].try_into().unwrap()), 0x0011_2233_4455_6677);
        assert_eq!(u64::from_le_bytes(out[8..16].try_into().unwrap()), 0x00AA_BBCC_DDEE_FF01);

        // UpdateGameModeDescription (0x001D0002) succeeds cleanly.
        assert_eq!(
            frd_request(
                &mut system,
                &buffer,
                &[0x001D_0002, Descriptor::static_buffer(0x100, 2), 0x0800_0100]
            ),
            0
        );
    }
}
