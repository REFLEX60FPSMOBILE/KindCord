//! Native keyboard bridge for KindCord (Linux, optional).
//!
//! Build with `cargo build --release` (`target/release/libkindcord_inject.so`).
//! `kindcord run` preloads the library into Discord with `LD_PRELOAD` and
//! points it at the proxy's Unix datagram socket
//! (`KINDCORD_INJECT_SOCKET`).
//!
//! On load, a background thread queries the X11 keyboard map and sends
//! `SHIFT 1` / `SHIFT 0` every 50 ms. Xlib is opened with `dlopen`, so the
//! library has no build-time dependency on X11. On Wayland or without
//! `DISPLAY`, `XOpenDisplay` fails and the thread exits silently: the library
//! never blocks or crashes its host process.
//!
//! Environment:
//! - `KINDCORD_INJECT_SOCKET`: socket path (same rules as
//!   `kindcord_core::paths::inject_socket_path`; the logic is duplicated here so
//!   the preloaded library stays dependency-free);
//! - `KINDCORD_INJECT_DISABLE=1`: do nothing even when preloaded.
//!
//! Wayland has no global key query for unprivileged processes. On a native
//! Wayland session without XWayland focus, no Shift reports are sent and
//! NoReplyMention falls back to its non-Shift behaviour.

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{c_char, c_int, c_uchar, c_ulong, c_void, CString};
    use std::path::PathBuf;
    use std::sync::Once;
    use std::time::Duration;

    const RTLD_LAZY: c_int = 1;
    const XK_SHIFT_L: c_ulong = 0xffe1;
    const XK_SHIFT_R: c_ulong = 0xffe2;

    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type XOpenDisplay = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type XQueryKeymap = unsafe extern "C" fn(*mut c_void, *mut c_char) -> c_int;
    type XKeysymToKeycode = unsafe extern "C" fn(*mut c_void, c_ulong) -> c_uchar;
    type XCloseDisplay = unsafe extern "C" fn(*mut c_void) -> c_int;

    struct X11 {
        open: XOpenDisplay,
        query: XQueryKeymap,
        keycode: XKeysymToKeycode,
        close: XCloseDisplay,
    }

    unsafe fn symbol<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
        let name = CString::new(name).ok()?;
        let pointer = dlsym(handle, name.as_ptr());
        if pointer.is_null() {
            return None;
        }
        Some(std::mem::transmute_copy::<*mut c_void, T>(&pointer))
    }

    unsafe fn load_x11() -> Option<X11> {
        let mut handle = dlopen(b"libX11.so.6\0".as_ptr().cast(), RTLD_LAZY);
        if handle.is_null() {
            handle = dlopen(b"libX11.so\0".as_ptr().cast(), RTLD_LAZY);
        }
        if handle.is_null() {
            return None;
        }
        Some(X11 {
            open: symbol(handle, "XOpenDisplay")?,
            query: symbol(handle, "XQueryKeymap")?,
            keycode: symbol(handle, "XKeysymToKeycode")?,
            close: symbol(handle, "XCloseDisplay")?,
        })
    }

    fn socket_path() -> PathBuf {
        if let Some(path) = std::env::var_os("KINDCORD_INJECT_SOCKET") {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
            if !runtime.is_empty() {
                return PathBuf::from(runtime).join("kindcord.sock");
            }
        }
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "user".to_string());
        let user: String = user
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        std::env::temp_dir().join(format!("kindcord-{user}.sock"))
    }

    pub fn init() {
        if std::env::var_os("KINDCORD_INJECT_DISABLE").is_some() {
            return;
        }
        // Electron/Chromium helper processes (renderer, GPU, ...) inherit
        // LD_PRELOAD; only the main process polls the keyboard. The X11 key
        // map is global, so the main process sees Shift no matter where the
        // focus is.
        if std::env::args().skip(1).any(|arg| arg.starts_with("--type=")) {
            return;
        }
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("kindcord-inject".into())
                .stack_size(128 * 1024)
                .spawn(|| {
                    let _ = std::panic::catch_unwind(run);
                });
        });
    }

    fn run() {
        let Some(x11) = (unsafe { load_x11() }) else {
            return;
        };
        let display = unsafe { (x11.open)(std::ptr::null()) };
        if display.is_null() {
            return;
        }
        let shift_l = unsafe { (x11.keycode)(display, XK_SHIFT_L) };
        let shift_r = unsafe { (x11.keycode)(display, XK_SHIFT_R) };
        if shift_l == 0 && shift_r == 0 {
            unsafe { (x11.close)(display) };
            return;
        }
        let path = socket_path();
        let Ok(socket) = std::os::unix::net::UnixDatagram::unbound() else {
            unsafe { (x11.close)(display) };
            return;
        };
        loop {
            let mut keys = [0 as c_char; 32];
            let ok = unsafe { (x11.query)(display, keys.as_mut_ptr()) };
            if ok == 0 {
                break;
            }
            let is_down = |keycode: c_uchar| -> bool {
                if keycode == 0 {
                    return false;
                }
                let index = (keycode / 8) as usize;
                let bit = keycode % 8;
                index < keys.len() && ((keys[index] as u8) & (1u8 << bit)) != 0
            };
            let held = is_down(shift_l) || is_down(shift_r);
            let message: &[u8] = if held { b"SHIFT 1\n" } else { b"SHIFT 0\n" };
            let _ = socket.send_to(message, &path);
            std::thread::sleep(Duration::from_millis(50));
        }
        unsafe { (x11.close)(display) };
    }
}

#[cfg(target_os = "linux")]
extern "C" fn kindcord_inject_init() {
    imp::init();
}

// Runs when the dynamic loader maps the library into the process.
#[cfg(target_os = "linux")]
#[used]
#[link_section = ".init_array"]
static KINDCORD_INJECT_INIT: extern "C" fn() = kindcord_inject_init;
