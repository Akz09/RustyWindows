//! Ferro's drop-in replacement for C:\Windows\explorer.exe.
//!
//! It takes Explorer's exact name and place, so everything that runs "explorer.exe" reaches Ferro:
//!   explorer.exe                  at sign-in, become the shell; if the shell is already up, open a Files window
//!   explorer.exe <folder>         open that folder in Ferro Files
//!   explorer.exe /select,<path>   open the item's folder with it selected
//!   explorer.exe /n,<folder>      the path after the last comma of a /n, /e, /root switch is opened
//!
//! Unlike ferro-launch there is NO fall-back to Explorer: this file *is* explorer.exe, so a fall-back
//! would only re-run us. If the shell cannot stay up we exit and let Winlogon start it again.
#![windows_subsystem = "windows"]
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use ui::os::{launch, log, sibling};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::System::Threading::*;

/// ferro-shell exits with this when the user picks "Explorer" in the launcher. There is no Explorer to
/// go to any more, so we treat it like a clean exit.
const SWITCH_TO_EXPLORER: i32 = 10;

/// Whether a named mutex already exists, i.e. its owner is running. Probing with CreateMutex (as the
/// rest of Ferro does) both tests for it and, if we had to create it, cleans up after itself.
fn running(name: PCWSTR) -> bool {
    unsafe {
        let h = CreateMutexW(None, false, name);
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        if let Ok(h) = h {
            let _ = CloseHandle(h);
        }
        exists
    }
}

fn open_files(args: &[String]) {
    let mut c = Command::new(sibling("ferro-files.exe"));
    c.args(args);
    if let Err(e) = c.spawn() {
        log(&format!("explorer: could not open Files: {e}"));
    }
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

/// The thing an Explorer-style command line asks to open: a plain path, or the path after the last
/// comma of a `/n,` `/e,` `/root,` switch. `/select,` is handled before this.
fn target_of(args: &[String]) -> Option<String> {
    for a in args.iter().rev() {
        if a.starts_with('/') {
            if let Some(i) = a.rfind(',') {
                let rest = unquote(&a[i + 1..]);
                if !rest.is_empty() {
                    return Some(rest);
                }
            }
            continue;
        }
        let u = unquote(a);
        if !u.is_empty() {
            return Some(u);
        }
    }
    None
}

/// Opens whatever an "explorer.exe <args>" line asks for, in Ferro.
fn dispatch(args: &[String]) {
    // "Show in folder": open the parent with the item selected.
    for a in args {
        if a.len() >= 8 && a[..8].eq_ignore_ascii_case("/select,") {
            return open_files(&["--select".to_string(), unquote(&a[8..])]);
        }
    }
    match target_of(args) {
        Some(t) => {
            let path = PathBuf::from(&t);
            if path.is_dir() {
                open_files(&[t]);
            } else if path.is_file() {
                // A file path means "open it", as a double click would.
                launch(&t, "");
            } else {
                // A shell: folder, a ::{CLSID}, or a path that is gone: fall back to Home.
                open_files(&[]);
            }
        }
        None => open_files(&[]),
    }
}

/// Three crashes inside a minute: restarting is not helping.
fn give_up(crashes: &mut Vec<Instant>, now: Instant) -> bool {
    crashes.push(now);
    crashes.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
    crashes.len() >= 3
}

/// Runs and keeps ferro-shell alive. Held by a HOST mutex so a second explorer.exe started during boot
/// opens a window instead of fighting to be the shell as well.
fn be_shell() {
    let host = unsafe { CreateMutexW(None, true, w!("Local\\FerroExplorerHost")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if let Ok(h) = host {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        return open_files(&[]);
    }
    log("explorer: starting Ferro as the shell");
    let mut crashes = vec![];
    loop {
        let code = match Command::new(sibling("ferro-shell.exe")).arg("--shell").spawn() {
            Ok(mut c) => c.wait().ok().and_then(|s| s.code()).unwrap_or(-1),
            Err(e) => {
                log(&format!("explorer: could not start ferro-shell: {e}"));
                -1
            }
        };
        match code {
            0 | SWITCH_TO_EXPLORER => break,
            _ => log(&format!("explorer: ferro-shell stopped with code {code}")),
        }
        if give_up(&mut crashes, Instant::now()) {
            log("explorer: ferro-shell crashed repeatedly; leaving it to Winlogon to restart");
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Ok(h) = host {
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        return dispatch(&args);
    }
    // No arguments: open a Files window if the shell is already up (Win+E, "explorer" in Run); otherwise
    // we were started as the shell.
    if running(w!("Local\\FerroShell")) {
        return open_files(&[]);
    }
    be_shell();
}
