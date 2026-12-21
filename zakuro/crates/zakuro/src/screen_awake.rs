//! Keeps the display awake while a controller is being played.
//!
//! Keyboard and mouse input reset the OS idle timer, but controllers are read straight from
//! HID / evdev / XInput / SDL (with only `SDL_INIT_GAMEPAD`, so SDL never inhibits the
//! screensaver), and the OS never sees them. Without this, the screen blanks mid-game.
//!
//! The inhibit is held while the window is focused and a controller was used within
//! [`IDLE_RELEASE`], so a game left alone still lets the display sleep. The OS calls run on a
//! worker thread so a slow D-Bus never stalls a frame.

use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

/// How long after the last controller input the display may sleep again.
const IDLE_RELEASE: Duration = Duration::from_secs(10 * 60);

/// Whether the display should be kept awake now.
fn wants_awake(focused: bool, last_input: Option<Instant>, now: Instant) -> bool {
    focused && last_input.is_some_and(|t| now.saturating_duration_since(t) < IDLE_RELEASE)
}

pub struct ScreenAwake {
    app_name: &'static str,
    worker: Option<Sender<bool>>,
    held: bool,
    last_input: Option<Instant>,
}

impl ScreenAwake {
    pub fn new(app_name: &'static str) -> Self {
        Self { app_name, worker: None, held: false, last_input: None }
    }

    /// Call once per frame with whether a controller was used this frame.
    pub fn update(&mut self, focused: bool, pad_input: bool, now: Instant) {
        if pad_input && focused {
            self.last_input = Some(now);
        }
        let want = wants_awake(focused, self.last_input, now);
        if want == self.held {
            return;
        }
        self.held = want;
        if self.worker.is_none() {
            self.worker = spawn_worker(self.app_name);
        }
        if let Some(worker) = &self.worker {
            let _ = worker.send(want);
        }
    }
}

fn spawn_worker(app_name: &'static str) -> Option<Sender<bool>> {
    let (tx, rx) = channel::<bool>();
    let spawned = std::thread::Builder::new().name("zakuro-screen-awake".into()).spawn(move || {
        let mut inhibit: Option<sys::Inhibit> = None;
        let mut warned = false;
        // Exits, dropping (releasing) any inhibit, once `ScreenAwake` is dropped.
        while let Ok(want) = rx.recv() {
            if !want {
                inhibit = None;
            } else if inhibit.is_none() {
                match sys::Inhibit::acquire(app_name) {
                    Ok(held) => inhibit = Some(held),
                    Err(err) => {
                        if !std::mem::replace(&mut warned, true) {
                            log::warn!("screen_awake: could not keep the display awake: {err}");
                        }
                    }
                }
            }
        }
    });
    match spawned {
        Ok(_) => Some(tx),
        Err(err) => {
            log::warn!("screen_awake: worker thread failed to start: {err}");
            None
        }
    }
}

#[cfg(windows)]
mod sys {
    const ES_CONTINUOUS: u32 = 0x8000_0000;
    const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }

    /// Per-thread on Windows: acquired and dropped on the worker thread.
    pub struct Inhibit;

    impl Inhibit {
        pub fn acquire(_app_name: &str) -> Result<Self, String> {
            let prev = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
            if prev == 0 {
                Err("SetThreadExecutionState failed".into())
            } else {
                Ok(Self)
            }
        }
    }

    impl Drop for Inhibit {
        fn drop(&mut self) {
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

/// An `NSProcessInfo` activity with `NSActivityIdleDisplaySleepDisabled`, sent the same way as
/// `MacOsPerfGuard`'s.
#[cfg(target_os = "macos")]
mod sys {
    use crate::macos_objc;
    use std::ffi::{c_char, c_void, CString};

    /// NSActivityIdleDisplaySleepDisabled
    const ACTIVITY_OPTIONS: u64 = 1 << 40;

    pub struct Inhibit {
        process_info: *mut c_void,
        activity: *mut c_void,
    }

    impl Inhibit {
        pub fn acquire(app_name: &str) -> Result<Self, String> {
            type MsgSend0 = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
            type MsgSend1Ptr = unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void;
            type MsgSendU64Ptr = unsafe extern "C" fn(*mut c_void, *mut c_void, u64, *mut c_void) -> *mut c_void;

            let reason = CString::new(format!("{app_name}: playing with a controller")).unwrap_or_default();
            // SAFETY: as in `MacOsPerfGuard::acquire`, non-variadic `objc_msgSend` casts inside an
            // explicit autorelease pool.
            unsafe {
                let pool = macos_objc::objc_autoreleasePoolPush();
                let msg_send = macos_objc::objc_msgSend as *const c_void;
                let send0: MsgSend0 = std::mem::transmute(msg_send);
                let send_cstr: MsgSend1Ptr = std::mem::transmute(msg_send);
                let send_begin: MsgSendU64Ptr = std::mem::transmute(msg_send);
                let mut activity = std::ptr::null_mut();
                let process_info = send0(
                    macos_objc::objc_getClass(c"NSProcessInfo".as_ptr()),
                    macos_objc::sel_registerName(c"processInfo".as_ptr()),
                );
                let reason = send_cstr(
                    macos_objc::objc_getClass(c"NSString".as_ptr()),
                    macos_objc::sel_registerName(c"stringWithUTF8String:".as_ptr()),
                    reason.as_ptr(),
                );
                if !process_info.is_null() && !reason.is_null() {
                    let sel_begin = macos_objc::sel_registerName(c"beginActivityWithOptions:reason:".as_ptr());
                    let tok = send_begin(process_info, sel_begin, ACTIVITY_OPTIONS, reason);
                    if !tok.is_null() {
                        activity = send0(tok, macos_objc::sel_registerName(c"retain".as_ptr()));
                    }
                }
                macos_objc::objc_autoreleasePoolPop(pool);
                if activity.is_null() {
                    Err("beginActivityWithOptions:reason: failed".into())
                } else {
                    Ok(Self { process_info, activity })
                }
            }
        }
    }

    impl Drop for Inhibit {
        fn drop(&mut self) {
            type MsgSendVoid = unsafe extern "C" fn(*mut c_void, *mut c_void);
            type MsgSendVoidPtr = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

            // SAFETY: matches the retained activity token from `beginActivityWithOptions:reason:`.
            unsafe {
                let pool = macos_objc::objc_autoreleasePoolPush();
                let msg_send = macos_objc::objc_msgSend as *const c_void;
                let send_end: MsgSendVoidPtr = std::mem::transmute(msg_send);
                let send_release: MsgSendVoid = std::mem::transmute(msg_send);
                send_end(self.process_info, macos_objc::sel_registerName(c"endActivity:".as_ptr()), self.activity);
                send_release(self.activity, macos_objc::sel_registerName(c"release".as_ptr()));
                macos_objc::objc_autoreleasePoolPop(pool);
            }
        }
    }
}

/// `org.freedesktop.ScreenSaver.Inhibit` on the session bus (GNOME, KDE, Xfce, ...), through
/// `libdbus-1` opened at runtime so the build needs no D-Bus headers or crate.
#[cfg(target_os = "linux")]
mod sys {
    use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
    use std::ptr::null_mut;

    const DBUS_BUS_SESSION: c_int = 0;
    const DBUS_TYPE_INVALID: c_int = 0;
    const DBUS_TYPE_STRING: c_int = b's' as c_int;
    const DBUS_TYPE_UINT32: c_int = b'u' as c_int;
    const TIMEOUT_MS: c_int = 5000;
    const SERVICE: &CStr = c"org.freedesktop.ScreenSaver";
    const PATH: &CStr = c"/org/freedesktop/ScreenSaver";

    #[repr(C)]
    struct DBusError {
        name: *const c_char,
        message: *const c_char,
        dummy: c_uint,
        padding: *mut c_void,
    }

    type ErrorFn = unsafe extern "C" fn(*mut DBusError);
    type ErrorIsSetFn = unsafe extern "C" fn(*const DBusError) -> c_uint;
    type BusGetFn = unsafe extern "C" fn(c_int, *mut DBusError) -> *mut c_void;
    type UnrefFn = unsafe extern "C" fn(*mut c_void);
    type NewMethodCallFn =
        unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char) -> *mut c_void;
    type AppendArgsFn = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_uint;
    type GetArgsFn = unsafe extern "C" fn(*mut c_void, *mut DBusError, c_int, ...) -> c_uint;
    type SendFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut DBusError) -> *mut c_void;

    struct Api {
        error_init: ErrorFn,
        error_is_set: ErrorIsSetFn,
        error_free: ErrorFn,
        bus_get_private: BusGetFn,
        connection_close: UnrefFn,
        connection_unref: UnrefFn,
        message_new_method_call: NewMethodCallFn,
        message_append_args: AppendArgsFn,
        message_get_args: GetArgsFn,
        message_unref: UnrefFn,
        send_with_reply_and_block: SendFn,
    }

    impl Api {
        fn load() -> Result<Self, String> {
            let lib = unsafe { libc::dlopen(c"libdbus-1.so.3".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if lib.is_null() {
                return Err("libdbus-1.so.3 not found".into());
            }
            // The library stays loaded for the life of the process.
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let p = unsafe { libc::dlsym(lib, concat!($name, "\0").as_ptr().cast()) };
                    if p.is_null() {
                        return Err(concat!("libdbus-1 lacks ", $name).into());
                    }
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
                }};
            }
            Ok(Self {
                error_init: sym!("dbus_error_init", ErrorFn),
                error_is_set: sym!("dbus_error_is_set", ErrorIsSetFn),
                error_free: sym!("dbus_error_free", ErrorFn),
                bus_get_private: sym!("dbus_bus_get_private", BusGetFn),
                connection_close: sym!("dbus_connection_close", UnrefFn),
                connection_unref: sym!("dbus_connection_unref", UnrefFn),
                message_new_method_call: sym!("dbus_message_new_method_call", NewMethodCallFn),
                message_append_args: sym!("dbus_message_append_args", AppendArgsFn),
                message_get_args: sym!("dbus_message_get_args", GetArgsFn),
                message_unref: sym!("dbus_message_unref", UnrefFn),
                send_with_reply_and_block: sym!("dbus_connection_send_with_reply_and_block", SendFn),
            })
        }

        fn new_error(&self) -> DBusError {
            let mut err = DBusError { name: null_mut(), message: null_mut(), dummy: 0, padding: null_mut() };
            unsafe { (self.error_init)(&mut err) };
            err
        }

        /// Takes the error's message (if set) and frees it.
        fn take_error(&self, err: &mut DBusError, what: &str) -> String {
            let msg = if unsafe { (self.error_is_set)(err) } != 0 && !err.message.is_null() {
                format!("{what}: {}", unsafe { CStr::from_ptr(err.message) }.to_string_lossy())
            } else {
                what.to_owned()
            };
            unsafe { (self.error_free)(err) };
            msg
        }

        /// Sends `msg` (consumed) and returns the reply, which the caller must unref.
        fn call(&self, conn: *mut c_void, msg: *mut c_void, what: &str) -> Result<*mut c_void, String> {
            let mut err = self.new_error();
            let reply = unsafe { (self.send_with_reply_and_block)(conn, msg, TIMEOUT_MS, &mut err) };
            unsafe { (self.message_unref)(msg) };
            if reply.is_null() {
                return Err(self.take_error(&mut err, what));
            }
            Ok(reply)
        }

        fn close(&self, conn: *mut c_void) {
            unsafe {
                (self.connection_close)(conn);
                (self.connection_unref)(conn);
            }
        }

        fn method(&self, method: &CStr) -> Result<*mut c_void, String> {
            let msg = unsafe {
                (self.message_new_method_call)(SERVICE.as_ptr(), PATH.as_ptr(), SERVICE.as_ptr(), method.as_ptr())
            };
            if msg.is_null() {
                Err("dbus_message_new_method_call failed".into())
            } else {
                Ok(msg)
            }
        }
    }

    pub struct Inhibit {
        api: Api,
        conn: *mut c_void,
        cookie: u32,
    }

    impl Inhibit {
        pub fn acquire(app_name: &str) -> Result<Self, String> {
            let api = Api::load()?;
            let mut err = api.new_error();
            let conn = unsafe { (api.bus_get_private)(DBUS_BUS_SESSION, &mut err) };
            if conn.is_null() {
                return Err(api.take_error(&mut err, "no D-Bus session bus"));
            }
            match Self::inhibit(&api, conn, app_name) {
                Ok(cookie) => Ok(Self { api, conn, cookie }),
                Err(e) => {
                    api.close(conn);
                    Err(e)
                }
            }
        }

        fn inhibit(api: &Api, conn: *mut c_void, app_name: &str) -> Result<u32, String> {
            let app = CString::new(app_name).unwrap_or_default();
            let reason = c"Playing with a controller";
            let (app_ptr, reason_ptr) = (app.as_ptr(), reason.as_ptr());
            let msg = api.method(c"Inhibit")?;
            unsafe {
                (api.message_append_args)(
                    msg,
                    DBUS_TYPE_STRING,
                    &app_ptr as *const *const c_char,
                    DBUS_TYPE_STRING,
                    &reason_ptr as *const *const c_char,
                    DBUS_TYPE_INVALID,
                )
            };
            let reply = api.call(conn, msg, "ScreenSaver.Inhibit failed")?;
            let mut cookie: u32 = 0;
            let mut err = api.new_error();
            let ok = unsafe {
                (api.message_get_args)(reply, &mut err, DBUS_TYPE_UINT32, &mut cookie as *mut u32, DBUS_TYPE_INVALID)
            };
            unsafe { (api.message_unref)(reply) };
            if ok == 0 {
                return Err(api.take_error(&mut err, "ScreenSaver.Inhibit gave no cookie"));
            }
            Ok(cookie)
        }
    }

    impl Drop for Inhibit {
        fn drop(&mut self) {
            // Closing the connection also lifts the inhibit, so failures here are harmless.
            if let Ok(msg) = self.api.method(c"UnInhibit") {
                unsafe {
                    (self.api.message_append_args)(msg, DBUS_TYPE_UINT32, &self.cookie as *const u32, DBUS_TYPE_INVALID)
                };
                if let Ok(reply) = self.api.call(self.conn, msg, "ScreenSaver.UnInhibit failed") {
                    unsafe { (self.api.message_unref)(reply) };
                }
            }
            self.api.close(self.conn);
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod sys {
    pub struct Inhibit;

    impl Inhibit {
        pub fn acquire(_app_name: &str) -> Result<Self, String> {
            Err("not supported on this platform".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn awake_only_while_focused_and_recently_used() {
        let t0 = Instant::now();
        assert!(!wants_awake(true, None, t0));
        assert!(wants_awake(true, Some(t0), t0));
        assert!(wants_awake(true, Some(t0), t0 + IDLE_RELEASE - Duration::from_secs(1)));
        assert!(!wants_awake(true, Some(t0), t0 + IDLE_RELEASE));
        assert!(!wants_awake(false, Some(t0), t0));
    }

    #[test]
    fn unfocused_input_does_not_count() {
        let t0 = Instant::now();
        let mut awake = ScreenAwake::new("test");
        awake.update(false, true, t0);
        assert!(awake.last_input.is_none());
        assert!(!awake.held);
    }
}
