//! ac:u / ac:i, Wi-Fi and infrastructure internet connection state.
//!
//! Tracks whether the console is online (`Config::online_mode`) and drives the
//! asynchronous connection/close/disconnect kernel events titles wait on before
//! reaching `frd:u` and `soc:U`.

use serde::{Deserialize, Serialize};
use zakuro_common::result::errors;

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, ObjectId};
use crate::System;

/// Size of the 3DS `ACConfig` structure passed in IPC static buffers.
pub const AC_CONFIG_SIZE: usize = 0x200;

/// Infrastructure status reported by `ac:u GetStatus` (`0x000C`).
const STATUS_DISCONNECTED: u32 = 0;
const STATUS_INTERNET: u32 = 3;

/// Wi-Fi slot status reported by `ac:u GetWifiStatus` (`0x000D`).
const WIFI_DISCONNECTED: u32 = 0;
const WIFI_CONNECTED_SLOT1: u32 = 1;

#[derive(Default, Serialize, Deserialize)]
pub struct AcState {
    pub connected: bool,
    pub last_connect_result: u32,
    pub last_error_code: u32,
    pub client_version: u32,
    pub connect_event: Option<ObjectId>,
    pub close_event: Option<ObjectId>,
    pub disconnect_event: Option<ObjectId>,
    pub nzone_beacon_event: Option<ObjectId>,
    pub default_config: Vec<u8>,
}

/// Disconnects an active AC session cleanly and signals any registered
/// disconnect event (for example when the user toggles Online Mode to Offline).
pub fn disconnect(system: &mut System) {
    if system.services.ac.connected {
        system.services.ac.connected = false;
        system.services.ac.last_connect_result = errors::NOT_CONNECTED.0;
        if let Some(event) = system.services.ac.disconnect_event {
            system.kernel.signal_event(event);
        }
    }
}

fn replace_event(system: &mut System, handle: u32, current: &mut Option<ObjectId>) -> Option<ObjectId> {
    let resolved = system.kernel.resolve(handle).filter(|&id| {
        matches!(system.kernel.objects.get(id), Some(KObject::Event(_)))
    });
    if let Some(old) = current.take() {
        system.kernel.objects.release(old);
    }
    if let Some(id) = resolved {
        system.kernel.objects.add_ref(id);
        *current = Some(id);
    }
    resolved
}

fn read_static_config(system: &mut System, buffer: &CommandBuffer, desc_index: u32) -> Vec<u8> {
    let raw_len = match Descriptor::parse(buffer.get(&mut system.memory, desc_index)) {
        Descriptor::StaticBuffer { size, .. } => (size as usize).min(AC_CONFIG_SIZE),
        _ => 0,
    };
    let ptr = buffer.get(&mut system.memory, desc_index + 1);
    let mut out = vec![0u8; AC_CONFIG_SIZE];
    if raw_len > 0 && ptr != 0 {
        system.memory.read_bytes(ptr, &mut out[..raw_len]);
    }
    out
}

fn write_ac_config_reply(
    system: &mut System,
    buffer: &CommandBuffer,
    command: u16,
    data: &[u8],
) {
    let tls = system.kernel.current().map_or(0, |t| t.tls);
    let (out_ptr, out_cap) = buffer.static_buffer(&mut system.memory, tls, 0);
    let written = (AC_CONFIG_SIZE as u32).min(out_cap) as usize;
    let mut padded = vec![0u8; written];
    let copy_len = data.len().min(written);
    padded[..copy_len].copy_from_slice(&data[..copy_len]);
    if !padded.is_empty() && out_ptr != 0 {
        system.memory.write_bytes(out_ptr, &padded);
    }
    buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
    buffer.set(&mut system.memory, 1, 0);
    buffer.set(
        &mut system.memory,
        2,
        Descriptor::static_buffer(written as u32, 0),
    );
    buffer.set(&mut system.memory, 3, out_ptr);
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    let online = system.config.online_mode.is_online();
    match command {
        // CreateDefaultConfig -> StaticBuffer(0x200 ACConfig, id=0)
        0x0001 => {
            let mut cfg = system.services.ac.default_config.clone();
            cfg.resize(AC_CONFIG_SIZE, 0);
            write_ac_config_reply(system, buffer, command, &cfg);
            true
        }
        // ConnectAsync(ProcessId, CopyHandle(event), StaticBuffer(ACConfig))
        0x0004 => {
            let event_handle = buffer.get(&mut system.memory, 4);
            let mut current = system.services.ac.connect_event.take();
            let event = replace_event(system, event_handle, &mut current);
            system.services.ac.connect_event = current;

            if online {
                system.services.ac.connected = true;
                system.services.ac.last_connect_result = 0;
                system.services.ac.last_error_code = 0;
            } else {
                system.services.ac.connected = false;
                system.services.ac.last_connect_result = errors::NOT_CONNECTED.0;
                system.services.ac.last_error_code = 0;
            }
            if let Some(id) = event {
                system.kernel.signal_event(id);
            }
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetConnectResult(ProcessId)
        0x0005 => {
            let result = system.services.ac.last_connect_result;
            if result == 0 {
                buffer.reply(&mut system.memory, command, &[]);
            } else {
                buffer.reply_error(&mut system.memory, command, result);
            }
            true
        }
        // CancelConnectAsync(ProcessId)
        0x0007 => {
            let code = if system.services.ac.connected {
                errors::AC_ALREADY_CONNECTED.0
            } else {
                errors::AC_NOT_CONNECTING.0
            };
            buffer.reply_error(&mut system.memory, command, code);
            true
        }
        // CloseAsync(ProcessId, CopyHandle(event))
        0x0008 => {
            let event_handle = buffer.get(&mut system.memory, 4);
            let mut current = system.services.ac.close_event.take();
            let close_ev = replace_event(system, event_handle, &mut current);
            system.services.ac.close_event = current;

            let was_connected = system.services.ac.connected;
            system.services.ac.connected = false;
            if was_connected {
                if let Some(disconn_ev) = system.services.ac.disconnect_event {
                    system.kernel.signal_event(disconn_ev);
                }
            }
            if let Some(id) = close_ev {
                system.kernel.signal_event(id);
            }
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetCloseResult(ProcessId)
        0x0009 => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetLastErrorCode()
        0x000A => {
            let err = system.services.ac.last_error_code;
            buffer.reply(&mut system.memory, command, &[err]);
            true
        }
        // GetLastDetailErrorCode()
        0x000B => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // GetStatus()
        0x000C => {
            let status = if online { STATUS_INTERNET } else { STATUS_DISCONNECTED };
            buffer.reply(&mut system.memory, command, &[status]);
            true
        }
        // GetWifiStatus()
        0x000D => {
            let wifi = if online {
                WIFI_CONNECTED_SLOT1
            } else {
                WIFI_DISCONNECTED
            };
            buffer.reply(&mut system.memory, command, &[wifi]);
            true
        }
        // GetCurrentAPInfo()
        0x000E => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // AddDenyApType(ap_type, StaticBuffer(ACConfig in)) -> StaticBuffer(ACConfig out)
        0x0024 => {
            let cfg = read_static_config(system, buffer, 2);
            write_ac_config_reply(system, buffer, command, &cfg);
            true
        }
        // GetInfraPriority(StaticBuffer(ACConfig))
        0x0027 => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // SetRequestEulaVersion(major, minor, StaticBuffer(ACConfig in)) -> StaticBuffer(ACConfig out)
        0x002D => {
            let cfg = read_static_config(system, buffer, 3);
            write_ac_config_reply(system, buffer, command, &cfg);
            true
        }
        // GetNZoneBeaconNotFoundEvent(ProcessId, CopyHandle(event))
        0x002F => {
            let event_handle = buffer.get(&mut system.memory, 4);
            let mut current = system.services.ac.nzone_beacon_event.take();
            let event = replace_event(system, event_handle, &mut current);
            system.services.ac.nzone_beacon_event = current;
            if let Some(id) = event {
                system.kernel.signal_event(id);
            }
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // RegisterDisconnectEvent(ProcessId, CopyHandle(event))
        0x0030 => {
            let event_handle = buffer.get(&mut system.memory, 4);
            let mut current = system.services.ac.disconnect_event.take();
            let _ = replace_event(system, event_handle, &mut current);
            system.services.ac.disconnect_event = current;
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetConnectingProxyEnable()
        0x0036 => {
            buffer.reply(&mut system.memory, command, &[0]);
            true
        }
        // IsConnected(unk)
        0x003E => {
            let is_conn = u32::from(system.services.ac.connected && online);
            buffer.reply(&mut system.memory, command, &[is_conn]);
            true
        }
        // SetClientVersion(version, ProcessId)
        0x0040 => {
            system.services.ac.client_version = buffer.get(&mut system.memory, 1);
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::sync::{Event, ResetType};
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};
    use crate::OnlineMode;
    use zakuro_common::memory_map::TLS_IPC_STATIC_BUFFERS;

    fn call_ac(system: &mut System, buffer: &CommandBuffer, words: &[u32]) -> u32 {
        for (i, &w) in words.iter().enumerate() {
            buffer.set(&mut system.memory, i as u32, w);
        }
        handle_request(system, Target::service("ac:u".into(), 0));
        buffer.get(&mut system.memory, 1)
    }

    fn setup_test_mem(system: &mut System) -> u32 {
        let page = system.memory.phys.allocate(MemoryRegion::Application, 0x2000).unwrap();
        system
            .memory
            .map(0x0800_0000, page.addr, 0x2000, Permission::RW, MemoryState::Private);
        0x0800_0000
    }

    fn make_event(system: &mut System) -> (u32, ObjectId) {
        let obj = system
            .kernel
            .objects
            .insert(KObject::Event(Event::new(ResetType::OneShot, "ac_test")));
        let handle = system
            .kernel
            .handles
            .create(&mut system.kernel.objects, obj, "ac_test");
        (handle, obj)
    }

    #[test]
    fn offline_mode_connect_async_signals_and_fails_cleanly() {
        let (mut sys, buf) = system_with_thread();
        assert_eq!(sys.config.online_mode, OnlineMode::Offline);
        let (ev_h, ev_obj) = make_event(&mut sys);

        // ConnectAsync succeeds synchronously and signals event, while GetConnectResult reports NOT_CONNECTED.
        assert_eq!(
            call_ac(&mut sys, &buf, &[0x0004_0006, 0x20, 0, Descriptor::handles(1), ev_h, 0x0080_0402, 0]),
            0
        );
        assert!(matches!(sys.kernel.objects.get(ev_obj), Some(KObject::Event(ev)) if ev.signaled));
        assert_eq!(call_ac(&mut sys, &buf, &[0x0005_0000, 0x20, 0]), errors::NOT_CONNECTED.0);
        assert_eq!(call_ac(&mut sys, &buf, &[0x003E_0042, 0, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);
        assert_eq!(call_ac(&mut sys, &buf, &[0x000D_0000]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);
        assert_eq!(call_ac(&mut sys, &buf, &[0x000C_0000]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);
    }

    #[test]
    fn online_mode_connect_close_and_config_roundtrip() {
        let (mut sys, buf) = system_with_thread();
        sys.config.online_mode = OnlineMode::Pretendo;
        let base = setup_test_mem(&mut sys);
        let tls = sys.kernel.current().unwrap().tls;
        sys.memory.write_bytes(
            tls + TLS_IPC_STATIC_BUFFERS,
            &Descriptor::static_buffer(AC_CONFIG_SIZE as u32, 0).to_le_bytes(),
        );
        sys.memory
            .write_bytes(tls + TLS_IPC_STATIC_BUFFERS + 4, &(base + 0x1000).to_le_bytes());

        // CreateDefaultConfig writes 0x200 bytes to static buffer slot 0.
        assert_eq!(call_ac(&mut sys, &buf, &[0x0001_0000]), 0);
        assert_eq!(buf.get(&mut sys.memory, 0), Header::new(0x0001, 1, 2).0);
        assert_eq!(
            buf.get(&mut sys.memory, 2),
            Descriptor::static_buffer(AC_CONFIG_SIZE as u32, 0)
        );
        assert_eq!(buf.get(&mut sys.memory, 3), base + 0x1000);

        // AddDenyApType & SetRequestEulaVersion preserve input ACConfig bytes in static buffer 0.
        let mut sentinel = [0u8; AC_CONFIG_SIZE];
        sentinel[0] = 0x5A;
        sentinel[AC_CONFIG_SIZE - 1] = 0xC3;
        sys.memory.write_bytes(base, &sentinel);
        assert_eq!(
            call_ac(
                &mut sys,
                &buf,
                &[0x0024_0042, 0x80, Descriptor::static_buffer(AC_CONFIG_SIZE as u32, 0), base]
            ),
            0
        );
        let mut out = [0u8; AC_CONFIG_SIZE];
        sys.memory.read_bytes(base + 0x1000, &mut out);
        assert_eq!(out[0], 0x5A);
        assert_eq!(out[AC_CONFIG_SIZE - 1], 0xC3);

        sys.memory.write_bytes(base + 0x1000, &[0u8; AC_CONFIG_SIZE]);
        assert_eq!(
            call_ac(
                &mut sys,
                &buf,
                &[0x002D_0082, 1, 2, Descriptor::static_buffer(AC_CONFIG_SIZE as u32, 0), base]
            ),
            0
        );
        sys.memory.read_bytes(base + 0x1000, &mut out);
        assert_eq!(out[0], 0x5A);

        // RegisterDisconnectEvent + ConnectAsync + IsConnected + CancelConnectAsync.
        let (conn_h, conn_obj) = make_event(&mut sys);
        let (disc_h, disc_obj) = make_event(&mut sys);
        let (close_h, close_obj) = make_event(&mut sys);
        assert_eq!(
            call_ac(&mut sys, &buf, &[0x0030_0004, 0x20, 0, Descriptor::handles(1), disc_h]),
            0
        );
        assert_eq!(
            call_ac(&mut sys, &buf, &[0x0007_0000, 0x20, 0]),
            errors::AC_NOT_CONNECTING.0
        );
        assert_eq!(
            call_ac(&mut sys, &buf, &[0x0004_0006, 0x20, 0, Descriptor::handles(1), conn_h, 0x0080_0402, base]),
            0
        );
        assert!(matches!(sys.kernel.objects.get(conn_obj), Some(KObject::Event(ev)) if ev.signaled));
        assert_eq!(call_ac(&mut sys, &buf, &[0x0005_0000, 0x20, 0]), 0);
        assert_eq!(call_ac(&mut sys, &buf, &[0x003E_0042, 0, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 1);
        assert_eq!(call_ac(&mut sys, &buf, &[0x000C_0000]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), STATUS_INTERNET);
        assert_eq!(call_ac(&mut sys, &buf, &[0x000D_0000]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), WIFI_CONNECTED_SLOT1);
        assert_eq!(
            call_ac(&mut sys, &buf, &[0x0007_0000, 0x20, 0]),
            errors::AC_ALREADY_CONNECTED.0
        );

        // CloseAsync signals both disconnect_event and close_event and disconnects cleanly.
        assert_eq!(
            call_ac(&mut sys, &buf, &[0x0008_0004, 0x20, 0, Descriptor::handles(1), close_h]),
            0
        );
        assert!(matches!(sys.kernel.objects.get(disc_obj), Some(KObject::Event(ev)) if ev.signaled));
        assert!(matches!(sys.kernel.objects.get(close_obj), Some(KObject::Event(ev)) if ev.signaled));
        assert_eq!(call_ac(&mut sys, &buf, &[0x003E_0042, 0, 0x20, 0]), 0);
        assert_eq!(buf.get(&mut sys.memory, 2), 0);
    }
}
