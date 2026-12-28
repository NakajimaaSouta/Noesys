//! noesys-desktop.exe: opens the Noesys desktop app (`noesys app`) without a
//! console window. Point Start Menu and desktop shortcuts at this file.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::Command;

fn main() {
    let me = std::env::current_exe().expect("current_exe");
    let noesys = me.with_file_name(if cfg!(windows) { "noesys.exe" } else { "noesys" });
    let mut cmd = Command::new(&noesys);
    cmd.arg("app").args(std::env::args_os().skip(1));
    // Chats choose their own folders; start in the home folder, not System32.
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        cmd.current_dir(home);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    if let Err(e) = cmd.spawn() {
        fail(&format!("Could not start {}: {e}", noesys.display()));
    }
}

#[cfg(windows)]
fn fail(msg: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    unsafe { MessageBoxW(0, w(msg).as_ptr(), w("Noesys").as_ptr(), 0x10) };
}

#[cfg(not(windows))]
fn fail(msg: &str) {
    eprintln!("{msg}");
}
