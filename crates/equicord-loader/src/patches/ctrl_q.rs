use std::ffi::c_void;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use crate::api::settings_model::{self, CTRL_Q};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(wnd: *mut c_void, pid: *mut u32) -> u32;
    fn PostThreadMessageW(thread: u32, message: u32, wparam: usize, lparam: isize) -> i32;
}

pub fn install() {
    settings_model::on_change(sync);
    sync(CTRL_Q.key);
}

fn sync(key: &str) {
    static WORKER: OnceLock<thread::Thread> = OnceLock::new();
    if key == CTRL_Q.key && settings_model::get(key) {
        WORKER.get_or_init(|| thread::spawn(watch).thread().clone()).unpark();
    }
}

fn ctrl_only(down: impl Fn(i32) -> bool) -> bool {
    const CONTROL: i32 = 0x11;
    const OTHER_MODIFIERS: [i32; 4] = [0x10, 0x12, 0x5b, 0x5c]; // Shift, Alt, left Win, right Win
    down(CONTROL) && !OTHER_MODIFIERS.into_iter().any(down)
}

// Quit the same way the relaunch button does, by posting WM_QUIT to Phoenix's UI thread.
fn watch() {
    const WM_QUIT: u32 = 0x0012;
    const Q: i32 = 0x51;
    // SAFETY: all callers pass a Windows virtual key code.
    let down = |k| unsafe { GetAsyncKeyState(k) as u16 & 0x8000 != 0 };
    let mut prev = down(Q);
    loop {
        if !settings_model::get(CTRL_Q.key) {
            thread::park();
            prev = down(Q);
            continue;
        }
        thread::sleep(Duration::from_millis(40));
        let q = down(Q);
        let pressed = q && !prev;
        prev = q;
        if !pressed || !ctrl_only(down) || !settings_model::get(CTRL_Q.key) {
            continue;
        }
        let mut pid = 0u32;
        // SAFETY: GetForegroundWindow may return null; GetWindowThreadProcessId tolerates it.
        let thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
        // SAFETY: WM_QUIT is a thread message and carries no pointers.
        if pid == unsafe { GetCurrentProcessId() } && unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) } == 0 {
            crate::log(&format!("ctrl+q: {}", std::io::Error::last_os_error()));
        }
    }
}

#[test]
fn quit_keybind_rejects_all_extra_modifiers() {
    assert!(ctrl_only(|key| key == 0x11));
    assert!(!ctrl_only(|_| false));
    for extra in [0x10, 0x12, 0x5b, 0x5c] {
        assert!(!ctrl_only(|key| key == 0x11 || key == extra));
    }
}
