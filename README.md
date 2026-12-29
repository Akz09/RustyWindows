# Ferro

A Windows 11 shell written in Rust and drawn on the GPU (Direct3D 11, Direct2D, DirectComposition).
It runs *instead of* Explorer's desktop and taskbar, not on top of them.

**Status:** the shell runs on the GPU as a full Explorer replacement — verified in a Windows 11
VM with a real GPU (RTX 4060 passed through with Hyper-V GPU-P). Still experimental: run it in a
throwaway VM, not your main PC.

## Screenshots

Ferro running live in a Windows 11 VM on a real GPU (RTX 4060 via Hyper-V GPU-P) — its own dock
and tray, no Explorer in sight:

![Ferro running live on the GPU](preview/live-vm.png)

The launcher (Start replacement) and the quick panel, both drawn on the GPU:

![Ferro launcher](preview/launcher.png)

![Ferro quick panel](preview/panel.png)

| Program | Job |
|---|---|
| `ferro-setup` | Installs for the current user, and removes it again. The only file you copy to another PC. |
| `ferro-launch` | Started by Windows at sign-in. Restarts the shell if it crashes; after 3 crashes in a minute it starts Explorer. |
| `ferro-shell` | Desktop, taskbar, tray, launcher, quick panel, notifications, window overview, hotkeys, startup apps. |
| `ferro-files` | File manager. |

## Getting back to Explorer

- Once: hold **Shift** while signing in, or choose *Explorer* in the launcher.
- If the screen is empty: Ctrl+Alt+Del > Task Manager > Run new task >
  `%LOCALAPPDATA%\Programs\Ferro\ferro-launch.exe --explorer`
- For good: Settings > Apps > Ferro shell > Uninstall.

Setup changes one Windows setting, the per-user `Shell` value under
`HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon`. No Windows files are changed or removed.

## Keys

Win launcher · Win+Tab overview · Win+E files · Win+D or Win+M show desktop · Win+R run · Win+I settings ·
Win+S search · Win+A quick panel · Win+1..9 taskbar apps · Win+arrows snap · Win+Shift+S screenshot

## Not there yet

Windows notifications from Store apps (tray balloons work), virtual desktops, a Wi-Fi picker (the tile opens
Settings), clipboard history and emoji panels, taskbars on extra monitors, dragging files in or out of Files,
startup entries of Store apps.

## Experimental: a Rust DWM

`ferro-dwm` and `ferro-compose` (in `dwm/` and `compose/`) are an early attempt to replace the
Desktop Window Manager (`dwm.exe`) itself in Rust, so the whole compositing path is Ferro's rather
than Windows'. This is **work in progress** and separate from the shell above — Ferro runs on
Microsoft's real DWM today and does not need this.

So far `ferro-dwm` installs in place of `dwm.exe`, starts under the DWM account, and gets past
Windows' composition port (`dwmredir`) into the real compositor (`uDWM`), where it still crashes
during init. See `compose/DWM-NOTES.md` for the reverse-engineering notes and the current blocker.
VM-only, and expect a black screen when it fails.

## Building

Install rustup with the `x86_64-pc-windows-gnu` toolchain, then run `build.ps1`. Tests: dot-source
`tools\env.ps1`, then `cargo test -p ui -p ferro-shell -p ferro-files -p ferro-launch`. The setup tests also
need `FERRO_BIN`, as set in `build.ps1`.

`ferro-shell --render <folder>` draws the interface to PNG files without opening a window.
Log: `%LOCALAPPDATA%\Ferro\ferro.log`
