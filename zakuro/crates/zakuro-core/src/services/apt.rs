//! APT:U, the applet manager.

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, ObjectId, SharedMemory};
use crate::kernel::sync::ResetType;
use crate::System;

/// signals a parameter can carry. Wakeup is the one that starts a title.
pub const SIGNAL_NONE: u32 = 0;
pub const SIGNAL_WAKEUP: u32 = 1;
/// a title asking a library applet to get ready, and the applet's answer.
pub const SIGNAL_REQUEST: u32 = 2;
pub const SIGNAL_RESPONSE: u32 = 3;
/// what a library applet leaves its caller when it closes.
pub const SIGNAL_WAKEUP_BY_EXIT: u32 = 10;

/// the running title's own applet id.
pub(crate) const APPLICATION: u32 = 0x300;
/// the id a title asks IsRegistered about for whatever library applet it
/// may have running.
const ANY_LIBRARY_APPLET: u32 = 0x400;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Parameter {
    pub sender: u32,
    pub destination: u32,
    pub signal: u32,
    pub buffer: Vec<u8>,
    /// an object handed over along with it, the receiver gets a handle.
    pub object: Option<ObjectId>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct AptState {
    pub lock: Option<u32>,
    pub notification_event: Option<u32>,
    pub parameter_event: Option<u32>,
    pub parameter: Option<Parameter>,
    pub cpu_time_limit: u32,
    pub initialized: bool,
    /// address and handle of the shared font block, once mapped.
    pub shared_font: Option<(u32, u32)>,
    /// the library applet a title is starting. there is no applet to run,
    /// so APT answers for it the way it would answer.
    pub library_applet: Option<u32>,
    /// the block a library applet hands its caller for the screen capture,
    /// and its size, kept for the next applet.
    pub capture_block: Option<(ObjectId, u32)>,
    /// how the title laid out its last screen capture, as it sent it.
    pub capture_info: Vec<u8>,
    /// the software keyboard, while a title waits on it.
    pub keyboard: Option<super::keyboard::Pending>,
}

/// the value the status word at the start of the shared font block takes once
/// the system has finished loading it.
const FONT_STATUS_LOADED: u32 = 2;

/// where a dumped shared font is looked for, relative to the working
/// directory and then to the user's data directory.
const SHARED_FONT_PATHS: &[&str] = &[
    "sysdata/shared_font.bin",
    "shared_font.bin",
];

/// absolute places too, for the Switch's SD card: next to the data
/// directory, and in the sysdata folder a Dekopon/Azahar install keeps
/// (a guess at Dekopon's layout).
const SHARED_FONT_ABSOLUTE: &[&str] = &[
    "sdmc:/switch/uprisingnx/shared_font.bin",
    "sdmc:/switch/uprisingnx/sysdata/shared_font.bin",
    "sdmc:/switch/dekopon/sysdata/shared_font.bin",
];

/// maps the system's shared font, if the user has dumped it.
fn shared_font(system: &mut System) -> Option<(u32, u32)> {
    if let Some(cached) = system.services.apt.shared_font {
        return Some(cached);
    }

    let data_dir = system.config.data_dir.clone();
    let dump = SHARED_FONT_PATHS
        .iter()
        .map(std::path::PathBuf::from)
        .chain(SHARED_FONT_PATHS.iter().filter_map(|path| Some(data_dir.as_ref()?.join(path))))
        .chain(SHARED_FONT_ABSOLUTE.iter().map(std::path::PathBuf::from))
        .find_map(|path| {
            let data = std::fs::read(&path).ok()?;
            log::info!("shared font dump found at {}", path.display());
            Some(data)
        });

    let data = match dump {
        Some(mut data) if data.len() > 0x84 && matches!(&data[0x80..0x84], b"CFNU" | b"CFNT") => {
            // a dump taken from a console may have been captured before the
            // system finished loading it, make sure it reads as loaded.
            data[0..4].copy_from_slice(&FONT_STATUS_LOADED.to_le_bytes());
            data
        }
        Some(_) => {
            log::warn!("the shared font dump does not contain a CFNT structure, ignoring it");
            return None;
        }
        None => {
            // a title does not just use the font, it parses it, an empty block
            // fails that parse and the title never gets going. it is built
            // again for its address once there is one.
            log::info!(
                "no shared font dump found (shared_font.bin under {:?}, or {:?}); using the generated stand-in",
                data_dir, SHARED_FONT_ABSOLUTE
            );
            Vec::new()
        }
    };
    let generated = data.is_empty();
    let length = if generated { crate::services::shared_font::build(0).len() } else { data.len() };

    let size = zakuro_common::bits::align_up(length as u32, 0x1000);
    let block = system
        .memory
        .phys
        .allocate(crate::memory::MemoryRegion::Base, size)?;
    // the font sits where the linear mapping puts its memory, among the
    // system's, a title's own linear heap can reach far and never there
    let address = system.kernel.linear_base + (block.addr - zakuro_common::memory_map::FCRAM_PADDR);
    let data = if generated { crate::services::shared_font::build(address) } else { data };

    let object = system
        .kernel
        .objects
        .insert(crate::kernel::object::KObject::SharedMemory(
            crate::kernel::object::SharedMemory {
                name: "SharedFont".into(),
                address,
                size,
                paddr: block.addr,
                mapped_at: None,
                owns_physical: false,
            },
        ));
    let handle = system
        .kernel
        .handles
        .create(&mut system.kernel.objects, object, "SharedFont");

    // map it where the guest can see it, then copy the font in.
    system.memory.map(
        address,
        block.addr,
        size,
        crate::memory::Permission::READ,
        crate::memory::MemoryState::Shared,
    );
    system.memory.write_physical(block.addr, &data);

    log::info!("mapped the shared font at 0x{address:08X} ({} KiB)", data.len() / 1024);
    system.services.apt.shared_font = Some((address, handle));
    system.shared_font_generated = generated;
    system.prompt_backup = None;
    if system.active_prompts != super::shared_font::PromptGlyphSet::original_3ds() {
        system.apply_active_prompts_to_shared_font();
    }
    Some((address, handle))
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    match command {
        // GetLockHandle(flags) -> result, applet attributes, power state, lock
        0x0001 => {
            let attributes = buffer.get(&mut system.memory, 1);
            let lock = match system.services.apt.lock {
                Some(handle) => handle,
                None => {
                    let object = system
                        .kernel
                        .objects
                        .insert(crate::kernel::object::KObject::Mutex(
                            crate::kernel::sync::Mutex::new("APT:lock"),
                        ));
                    let handle = system.kernel.handles.create(
                        &mut system.kernel.objects,
                        object,
                        "APT:lock",
                    );
                    system.services.apt.lock = Some(handle);
                    handle
                }
            };
            buffer.set(&mut system.memory, 0, Header::new(0x0001, 3, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, attributes);
            buffer.set(&mut system.memory, 3, 0); // power button not pressed
            buffer.set(&mut system.memory, 4, Descriptor::handles(1));
            buffer.set(&mut system.memory, 5, lock);
            true
        }

        // initialize(app id, attributes) -> result + notification and
        // parameter events.
        0x0002 => {
            let (_, notification) = system
                .kernel
                .create_event(ResetType::OneShot, "APT:notification");
            let (parameter_object, parameter) = system
                .kernel
                .create_event(ResetType::OneShot, "APT:parameter");
            system.services.apt.notification_event = Some(notification);
            system.services.apt.parameter_event = Some(parameter);
            system.services.apt.initialized = true;

            // the application is started by being handed a Wakeup parameter,
            // so queue it now and signal the event that says one is waiting.
            system.services.apt.parameter = Some(Parameter {
                sender: 0,
                destination: buffer.get(&mut system.memory, 1),
                signal: SIGNAL_WAKEUP,
                buffer: Vec::new(),
                object: None,
            });
            system.kernel.signal_event(parameter_object);

            buffer.set(&mut system.memory, 0, Header::new(0x0002, 1, 3).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::handles(2));
            buffer.set(&mut system.memory, 3, notification);
            buffer.set(&mut system.memory, 4, parameter);
            true
        }

        // enable / Finalize / GetAppletManInfo / IsRegistered and friends.
        0x0003 | 0x0004 => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // GetAppletManInfo -> active applet position, requested id, menu id,
        // active id.
        0x0005 => {
            buffer.reply(&mut system.memory, 0x0005, &[0, 0, 0x101, 0x300]);
            true
        }
        // GetAppletInfo -> title id (u64), media type, registered, loaded,
        // attributes.
        0x0006 => {
            let title = system.kernel.program_id;
            buffer.reply(
                &mut system.memory,
                0x0006,
                &[title as u32, (title >> 32) as u32, 0, 1, 1, 0],
            );
            true
        }
        // IsRegistered(app id) -> true for system applets, and for library
        // applets (0x400..=0x4FF) only once prepared or running. Titles like
        // Kid Icarus: Uprising check IsRegistered(0x402) before calling
        // PrepareToStartLibraryApplet(0x402), and Yo-kai Watch 2 checks 0x400
        // at startup and cancels any library applet reported as registered.
        0x0009 => {
            let applet = buffer.get(&mut system.memory, 1);
            let apt = &system.services.apt;
            let registered = match applet {
                ANY_LIBRARY_APPLET => apt.library_applet.is_some() || apt.keyboard.is_some(),
                0x401..=0x4FF => {
                    apt.library_applet == Some(applet)
                        || (applet == super::keyboard::APPLET_ID && apt.keyboard.is_some())
                }
                _ => true,
            };
            buffer.reply(&mut system.memory, 0x0009, &[registered as u32]);
            true
        }
        // InquireNotification -> no pending notification.
        0x000B => {
            buffer.reply(&mut system.memory, 0x000B, &[0]);
            true
        }
        // SendParameter(sender, destination, signal, size, handle, buffer)
        0x000C => {
            let destination = buffer.get(&mut system.memory, 2);
            let signal = buffer.get(&mut system.memory, 3);
            let size = buffer.get(&mut system.memory, 4);
            let data = read_static(system, buffer, 7, size);
            let is_library_applet = (0x400..=0x4FF).contains(&destination)
                || super::mii_selector::APPLET_IDS.contains(&destination);
            if (system.services.apt.library_applet == Some(destination) || is_library_applet)
                && signal == SIGNAL_REQUEST
            {
                // the applet answers with a block to capture the screens into,
                // as big as the capture info that came with the request says.
                let capture_size = data.get(..4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
                let block = capture_block(system, capture_size);
                send_parameter(
                    system,
                    Parameter {
                        sender: destination,
                        destination: APPLICATION,
                        signal: SIGNAL_RESPONSE,
                        buffer: Vec::new(),
                        object: block,
                    },
                );
            }
            buffer.reply(&mut system.memory, 0x000C, &[]);
            true
        }
        // ReceiveParameter / GlanceParameter
        0x000D | 0x000E => {
            let glance = command == 0x000E;
            let parameter = if glance {
                system.services.apt.parameter.clone()
            } else {
                system.services.apt.parameter.take()
            };

            match parameter {
                Some(parameter) => {
                    let (ptr, capacity) = {
                        let tls = system.kernel.current().map_or(0, |t| t.tls);
                        buffer.static_buffer(&mut system.memory, tls, 0)
                    };
                    let size = (parameter.buffer.len() as u32).min(capacity);
                    // the receiver gets its own handle to whatever came along.
                    let handle = parameter.object.map_or(0, |object| {
                        system.kernel.handles.create(&mut system.kernel.objects, object, "APT:parameter object")
                    });
                    buffer.set(&mut system.memory, 0, Header::new(command, 4, 4).0);
                    buffer.set(&mut system.memory, 1, 0);
                    buffer.set(&mut system.memory, 2, parameter.sender);
                    buffer.set(&mut system.memory, 3, parameter.signal);
                    buffer.set(&mut system.memory, 4, size);
                    buffer.set(&mut system.memory, 5, Descriptor::move_handles(1));
                    buffer.set(&mut system.memory, 6, handle);
                    buffer.set(&mut system.memory, 7, Descriptor::static_buffer(size, 0));
                    buffer.set(&mut system.memory, 8, ptr);
                    if size > 0 && ptr != 0 {
                        system.memory.write_bytes(ptr, &parameter.buffer[..size as usize]);
                    }
                }
                None => {
                    // 0xC8A0CFFC, "no parameter is waiting".
                    buffer.reply_error(&mut system.memory, command, 0xC8A0_CFFC);
                }
            }
            true
        }
        // CancelParameter -> succeeded
        0x000F => {
            system.services.apt.parameter = None;
            buffer.reply(&mut system.memory, 0x000F, &[1]);
            true
        }
        // PreloadLibraryApplet / PrepareToStartLibraryApplet(applet id), the
        // applet counts as there from now on.
        0x0016 | 0x0018 => {
            system.services.apt.library_applet = Some(buffer.get(&mut system.memory, 1));
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // StartLibraryApplet(applet id, size, handle, buffer). the keyboard
        // stays open until the frontend answers for it, the Mii selector
        // picks the console's Mii and any other applet closes as soon as it
        // starts and hands back a blank result the size of what it was
        // given, which is what Citra's applets do.
        0x001E => {
            let applet = buffer.get(&mut system.memory, 1);
            let size = buffer.get(&mut system.memory, 2);
            let data = read_static(system, buffer, 5, size);
            if applet == super::keyboard::APPLET_ID {
                let handle = buffer.get(&mut system.memory, 4);
                let memory = system.kernel.resolve(handle);
                system.services.apt.library_applet = None;
                super::keyboard::start(system, data, memory);
                buffer.reply(&mut system.memory, command, &[]);
                return true;
            }
            let result = if super::mii_selector::APPLET_IDS.contains(&applet) {
                log::info!("apt: the Mii selector picks the console's Mii");
                super::mii_selector::result_for(&system.config.username, system.config.console_id)
            } else {
                log::info!(
                    "apt: library applet 0x{applet:03X} started with {} bytes, closing it right away",
                    data.len()
                );
                vec![0; data.len()]
            };
            system.services.apt.library_applet = None;
            send_parameter(
                system,
                Parameter {
                    sender: applet,
                    destination: APPLICATION,
                    signal: SIGNAL_WAKEUP_BY_EXIT,
                    buffer: result,
                    object: None,
                },
            );
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // PrepareToStartApplication / StartApplication and the rest of the
        // launching machinery, nothing to do while only one title runs.
        0x0015 | 0x0017 | 0x0019 | 0x001B | 0x001F => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // ReplySleepQuery(app id, reply) / ReplySleepNotificationComplete(app
        // id). nothing here ever puts the console to sleep, so there is no
        // query to settle and the answer is just acknowledged.
        0x003E | 0x003F => {
            buffer.reply(&mut system.memory, command, &[]);
            true
        }
        // SendCaptureBufferInfo(size, buffer)
        0x0040 => {
            let size = buffer.get(&mut system.memory, 1);
            system.services.apt.capture_info = read_static(system, buffer, 2, size);
            buffer.reply(&mut system.memory, 0x0040, &[]);
            true
        }
        // ReceiveCaptureBufferInfo(size) -> the size given back and the info.
        0x0041 => {
            let (ptr, capacity) = {
                let tls = system.kernel.current().map_or(0, |t| t.tls);
                buffer.static_buffer(&mut system.memory, tls, 0)
            };
            let info = system.services.apt.capture_info.clone();
            let size = (info.len() as u32).min(buffer.get(&mut system.memory, 1)).min(capacity);
            if size > 0 && ptr != 0 {
                system.memory.write_bytes(ptr, &info[..size as usize]);
            }
            buffer.set(&mut system.memory, 0, Header::new(0x0041, 2, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, size);
            buffer.set(&mut system.memory, 3, Descriptor::static_buffer(size, 0));
            buffer.set(&mut system.memory, 4, ptr);
            true
        }
        // NotifyToWait
        0x0043 => {
            buffer.reply(&mut system.memory, 0x0043, &[]);
            true
        }
        // GetSharedFont -> the address the font was mapped at, plus its block.
        0x0044 => {
            match shared_font(system) {
                Some((address, handle)) => {
                    buffer.set(&mut system.memory, 0, Header::new(0x0044, 2, 2).0);
                    buffer.set(&mut system.memory, 1, 0);
                    buffer.set(&mut system.memory, 2, address);
                    buffer.set(&mut system.memory, 3, Descriptor::handles(1));
                    buffer.set(&mut system.memory, 4, handle);
                }
                None => {
                    // this is what hardware-less emulation has to say, there is
                    // no system font to hand over.
                    buffer.reply_error(&mut system.memory, 0x0044, 0xFFFF_FFFF);
                }
            }
            true
        }
        // GetWirelessRebootInfo(size), the host's address and passphrase a
        // Download Play child connects with, into its static buffer
        0x0045 => {
            let info = system.config.wireless_reboot.unwrap_or([0; 16]);
            let size = (buffer.get(&mut system.memory, 1) as usize).min(info.len());
            let tls = system.kernel.current().map_or(0, |t| t.tls);
            let (destination, capacity) = buffer.static_buffer(&mut system.memory, tls, 0);
            let size = size.min(capacity as usize);
            system.memory.write_bytes(destination, &info[..size]);
            buffer.set(&mut system.memory, 0, Header::new(0x0045, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::static_buffer(size as u32, 0));
            buffer.set(&mut system.memory, 3, destination);
            true
        }
        // ReceiveDeliverArg / SetWirelessRebootInfo.
        0x0035 => {
            buffer.reply(&mut system.memory, command, &[0, 0]);
            true
        }
        // APT:Wrap (0x0046) and APT:Unwrap (0x0047).
        // KIU's CFL Mii library wraps/unwraps 96-byte CFLStoreData <-> 112-byte blob
        // with nonce_offset=12, nonce_size=10 (verified at 0x0034BD04 / 0x003D3578 / 0x003744BC).
        0x0046 | 0x0047 => {
            let out_size = buffer.get(&mut system.memory, 1);
            let in_size = buffer.get(&mut system.memory, 2);
            let nonce_offset = buffer.get(&mut system.memory, 3);
            let nonce_size = buffer.get(&mut system.memory, 4);
            let in_desc = buffer.get(&mut system.memory, 5);
            let in_ptr = buffer.get(&mut system.memory, 6);
            let out_desc = buffer.get(&mut system.memory, 7);
            let out_ptr = buffer.get(&mut system.memory, 8);
            const MAX_WRAP_SIZE: u32 = 0x1_0000;
            const TAG_LEN: usize = 16;
            const APT_UNWRAP_FAILED: u32 = 0xC880_07FA;

            let in_ok = matches!(
                Descriptor::parse(in_desc),
                Descriptor::MappedBuffer { size, permission } if size >= in_size && (permission == 0xA || permission == 0xE)
            );
            let out_ok = matches!(
                Descriptor::parse(out_desc),
                Descriptor::MappedBuffer { size, permission } if size >= out_size && (permission == 0xC || permission == 0xE)
            );
            let result = if !in_ok || !out_ok || in_ptr == 0 || out_ptr == 0 {
                APT_UNWRAP_FAILED
            } else if command == 0x0046 {
                if in_size > MAX_WRAP_SIZE || out_size != in_size.saturating_add(TAG_LEN as u32) {
                    APT_UNWRAP_FAILED
                } else {
                    let mut plain = vec![0u8; in_size as usize];
                    system.memory.read_bytes(in_ptr, &mut plain);
                    let tag = apt_wrap_tag(nonce_offset, nonce_size, &plain);
                    plain.extend_from_slice(&tag);
                    system.write_from_service(out_ptr, &plain);
                    0
                }
            } else if out_size > MAX_WRAP_SIZE || in_size != out_size.saturating_add(TAG_LEN as u32) {
                APT_UNWRAP_FAILED
            } else {
                let mut wrapped = vec![0u8; in_size as usize];
                system.memory.read_bytes(in_ptr, &mut wrapped);
                let plain = &wrapped[..out_size as usize];
                let expected = apt_wrap_tag(nonce_offset, nonce_size, plain);
                if crate::services::cecd::eq_ct(&wrapped[out_size as usize..], &expected) {
                    system.write_from_service(out_ptr, plain);
                    0
                } else {
                    APT_UNWRAP_FAILED
                }
            };
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 4).0);
            buffer.set(&mut system.memory, 1, result);
            buffer.set(&mut system.memory, 2, in_desc);
            buffer.set(&mut system.memory, 3, in_ptr);
            buffer.set(&mut system.memory, 4, out_desc);
            buffer.set(&mut system.memory, 5, out_ptr);
            true
        }
        // AppletUtility -> result plus one output word.
        0x004B => {
            buffer.reply(&mut system.memory, 0x004B, &[0]);
            true
        }
        // SetAppCpuTimeLimit / GetAppCpuTimeLimit
        0x004F => {
            system.services.apt.cpu_time_limit = buffer.get(&mut system.memory, 2);
            buffer.reply(&mut system.memory, 0x004F, &[]);
            true
        }
        0x0050 => {
            let limit = system.services.apt.cpu_time_limit;
            buffer.reply(&mut system.memory, 0x0050, &[limit]);
            true
        }
        // SetScreenCapPostPermission / GetScreenCapPostPermission
        0x0055 => {
            buffer.reply(&mut system.memory, 0x0055, &[]);
            true
        }
        0x0056 => {
            buffer.reply(&mut system.memory, 0x0056, &[1]);
            true
        }
        // GetProgramId(process id), of the only process there is
        0x0058 => {
            let id = system.kernel.program_id;
            buffer.reply(&mut system.memory, command, &[id as u32, (id >> 32) as u32]);
            true
        }
        // CheckNew3DSApp and CheckNew3DS
        0x0101 | 0x0102 => {
            let new3ds = system.config.new3ds as u32;
            buffer.reply(&mut system.memory, command, &[new3ds]);
            true
        }
        // the platform the title runs on, 1 a 3DS, 2 a New 3DS
        0x0103 => {
            let platform = if system.config.new3ds { 2 } else { 1 };
            buffer.reply(&mut system.memory, command, &[platform]);
            true
        }
        _ => false,
    }
}

/// queues a parameter for the title and signals the event it waits on.
pub(crate) fn send_parameter(system: &mut System, parameter: Parameter) {
    system.services.apt.parameter = Some(parameter);
    let event = system.services.apt.parameter_event.and_then(|handle| system.kernel.resolve(handle));
    if let Some(event) = event {
        system.kernel.signal_event(event);
    }
}

/// the bytes a request carries in the static buffer whose descriptor sits at
/// word index, at most size of them.
fn read_static(system: &mut System, buffer: &CommandBuffer, index: u32, size: u32) -> Vec<u8> {
    let descriptor = buffer.get(&mut system.memory, index);
    let pointer = buffer.get(&mut system.memory, index + 1);
    let length = size.min((descriptor >> 14) & 0x3FFFF);
    let mut data = vec![0; length as usize];
    if pointer != 0 {
        system.memory.read_bytes(pointer, &mut data);
    }
    data
}

/// a block of at least size bytes for a library applet to hand over for the
/// screen capture, made once and reused while it is big enough.
fn capture_block(system: &mut System, size: u32) -> Option<ObjectId> {
    if let Some((object, capacity)) = system.services.apt.capture_block {
        if capacity >= size {
            return Some(object);
        }
    }
    let size = zakuro_common::bits::align_up(size.max(0x1000), 0x1000);
    let block = system.memory.phys.allocate(crate::memory::MemoryRegion::Base, size)?;
    let object = system.kernel.objects.insert(KObject::SharedMemory(SharedMemory {
        name: "APT:capture".into(),
        address: 0,
        size,
        paddr: block.addr,
        mapped_at: None,
        owns_physical: true,
    }));
    // APT holds on to it, a title closing every handle it was given must not
    // take it away from the next applet.
    system.kernel.objects.add_ref(object);
    if let Some((old, _)) = system.services.apt.capture_block.replace((object, size)) {
        if let Some(KObject::SharedMemory(old_block)) = system.kernel.objects.release(old) {
            if old_block.owns_physical {
                if let Some(mapped) = old_block.mapped_at {
                    system.memory.unmap(mapped, old_block.size);
                }
                system.memory.phys.free(crate::memory::PhysicalBlock {
                    addr: old_block.paddr,
                    size: old_block.size,
                });
            }
        }
    }
    Some(object)
}

/// Deterministic 16-byte integrity tag used by HLE `APT:Wrap` / `APT:Unwrap` so wrapped
/// `CFLStoreData` Mii blobs round-trip cleanly across UprisingNX clients while rejecting
/// corrupt or tampered payloads.
pub fn apt_wrap_tag(nonce_offset: u32, nonce_size: u32, plaintext: &[u8]) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"UNX_APT_WRAP_V1");
    h.update(nonce_offset.to_le_bytes());
    h.update(nonce_size.to_le_bytes());
    h.update(plaintext);
    let digest = h.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryRegion, MemoryState, Permission};
    use crate::services::{handle_request, Target};

    #[test]
    fn apt_wrap_and_unwrap_round_trip_and_reject_tampering() {
        let (mut system, buffer) = crate::services::tests::system_with_thread();
        let p = system.memory.phys.allocate(MemoryRegion::Base, 0x1000).unwrap();
        system.memory.map(0x0800_0000, p.addr, 0x1000, Permission::READ | Permission::WRITE, MemoryState::Private);
        let plain_addr = 0x0800_0000u32;
        let wrap_addr = 0x0800_0100u32;
        let out_addr = 0x0800_0200u32;
        let sample: Vec<u8> = (0u8..96).map(|i| i.wrapping_mul(3).wrapping_add(7)).collect();
        system.memory.write_bytes(plain_addr, &sample);

        // Wrap (0x0046): 96 -> 112 bytes with nonce_offset=12, nonce_size=10.
        buffer.set(&mut system.memory, 0, Header::new(0x0046, 4, 4).0);
        buffer.set(&mut system.memory, 1, 112);
        buffer.set(&mut system.memory, 2, 96);
        buffer.set(&mut system.memory, 3, 12);
        buffer.set(&mut system.memory, 4, 10);
        buffer.set(&mut system.memory, 5, (96 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, plain_addr);
        buffer.set(&mut system.memory, 7, (112 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, wrap_addr);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);

        // Unwrap (0x0047): 112 -> 96 bytes recovers exact plaintext.
        buffer.set(&mut system.memory, 0, Header::new(0x0047, 4, 4).0);
        buffer.set(&mut system.memory, 1, 96);
        buffer.set(&mut system.memory, 2, 112);
        buffer.set(&mut system.memory, 3, 12);
        buffer.set(&mut system.memory, 4, 10);
        buffer.set(&mut system.memory, 5, (112 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, wrap_addr);
        buffer.set(&mut system.memory, 7, (96 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, out_addr);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        let mut recovered = vec![0u8; 96];
        system.memory.read_bytes(out_addr, &mut recovered);
        assert_eq!(recovered, sample);

        // Tamper 1 bit of ciphertext -> rejected, out_addr untouched.
        let mut bad = vec![0u8; 112];
        system.memory.read_bytes(wrap_addr, &mut bad);
        bad[20] ^= 0x01;
        system.memory.write_bytes(wrap_addr, &bad);
        system.memory.write_bytes(out_addr, &[0xAAu8; 96]);
        buffer.set(&mut system.memory, 0, Header::new(0x0047, 4, 4).0);
        buffer.set(&mut system.memory, 1, 96);
        buffer.set(&mut system.memory, 2, 112);
        buffer.set(&mut system.memory, 3, 12);
        buffer.set(&mut system.memory, 4, 10);
        buffer.set(&mut system.memory, 5, (112 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, wrap_addr);
        buffer.set(&mut system.memory, 7, (96 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, out_addr);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_ne!(buffer.get(&mut system.memory, 1), 0);
        let mut still_aa = vec![0u8; 96];
        system.memory.read_bytes(out_addr, &mut still_aa);
        assert!(still_aa.iter().all(|&b| b == 0xAA));

        // Bad sizes rejected cleanly.
        buffer.set(&mut system.memory, 0, Header::new(0x0046, 4, 4).0);
        buffer.set(&mut system.memory, 1, 96);
        buffer.set(&mut system.memory, 2, 96);
        buffer.set(&mut system.memory, 5, (96 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, plain_addr);
        buffer.set(&mut system.memory, 7, (96 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, wrap_addr);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_ne!(buffer.get(&mut system.memory, 1), 0);

        // Wrong nonce_offset on unwrap rejected cleanly.
        bad[20] ^= 0x01; // restore
        system.memory.write_bytes(wrap_addr, &bad);
        buffer.set(&mut system.memory, 0, Header::new(0x0047, 4, 4).0);
        buffer.set(&mut system.memory, 1, 96);
        buffer.set(&mut system.memory, 2, 112);
        buffer.set(&mut system.memory, 3, 13);
        buffer.set(&mut system.memory, 4, 10);
        buffer.set(&mut system.memory, 5, (112 << 4) | 0xA);
        buffer.set(&mut system.memory, 6, wrap_addr);
        buffer.set(&mut system.memory, 7, (96 << 4) | 0xC);
        buffer.set(&mut system.memory, 8, out_addr);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_ne!(buffer.get(&mut system.memory, 1), 0);
    }
}
