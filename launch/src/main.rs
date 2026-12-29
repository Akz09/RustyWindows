//! What Winlogon starts at sign-in: keeps ferro-shell running, and falls back to Explorer.
//!
//!   ferro-launch               run the shell; hold Shift while signing in to get Explorer instead
//!   ferro-launch --explorer    start Explorer as the shell for this session
#![windows_subsystem = "windows"]
use std::process::Command;
use std::time::{Duration, Instant};
use ui::os::{log, sibling};
use ui::registry::CURRENT_USER;
use ui::windows::core::*;
use ui::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

const WINLOGON: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon";
/// ferro-shell exits with this when the user picks "Explorer" in the launcher.
const SWITCH_TO_EXPLORER: i32 = 10;

/// Three failures inside a minute mean restarting is not going to help.
fn give_up(crashes: &mut Vec<Instant>, now: Instant) -> bool {
    crashes.push(now);
    crashes.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
    crashes.len() >= 3
}

/// Explorer only draws a desktop and taskbar when the `Shell` value points to it; otherwise it opens a
/// folder window. So the value is lifted while Explorer starts. If this program dies midway, the
/// account is left on Explorer, which is the safe side.
fn start_explorer() {
    log("starting Explorer as the shell");
    let key = CURRENT_USER.create(WINLOGON);
    let saved = key.as_ref().ok().and_then(|k| k.get_string("Shell").ok());
    if let (Ok(k), Some(_)) = (&key, &saved) {
        if let Err(e) = k.remove_value("Shell") {
            log(&format!("could not lift the Shell value: {e}"));
        }
    }
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    if let Err(e) = Command::new(format!(r"{windir}\explorer.exe")).spawn() {
        log(&format!("could not start Explorer: {e}"));
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(250));
        if unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.is_ok() {
            std::thread::sleep(Duration::from_secs(2));
            break;
        }
    }
    if let (Ok(k), Some(s)) = (&key, &saved) {
        if let Err(e) = k.set_string("Shell", s) {
            log(&format!("could not put the Shell value back: {e}"));
        }
    }
}

fn main() {
    let shift = unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0;
    if shift || std::env::args().any(|a| a == "--explorer") {
        start_explorer();
        return;
    }
    let mut crashes = vec![];
    loop {
        let code = match Command::new(sibling("ferro-shell.exe")).arg("--shell").spawn() {
            Ok(mut c) => c.wait().ok().and_then(|s| s.code()).unwrap_or(-1),
            Err(e) => {
                log(&format!("could not start ferro-shell: {e}"));
                -1
            }
        };
        match code {
            0 => return,
            SWITCH_TO_EXPLORER => return start_explorer(),
            _ => log(&format!("ferro-shell stopped with code {code}")),
        }
        if give_up(&mut crashes, Instant::now()) {
            start_explorer();
            let text = "Ferro stopped three times in a row, so Explorer was started for this session.\n\n\
                        Ferro will be tried again at your next sign-in. To avoid that, remove it in \
                        Settings > Apps, or hold Shift while signing in.\n\n\
                        Details: %LOCALAPPDATA%\\Ferro\\ferro.log";
            unsafe {
                MessageBoxW(None, &HSTRING::from(text), w!("Ferro"), MB_OK | MB_ICONWARNING);
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_up_only_on_rapid_crashes() {
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let mut c = vec![];
        assert!(!give_up(&mut c, at(0)));
        assert!(!give_up(&mut c, at(5)));
        assert!(give_up(&mut c, at(10)));
        let mut c = vec![];
        for i in 0..20 {
            assert!(!give_up(&mut c, at(i * 40)), "slow crashes must keep restarting");
        }
    }
}
