# How dwm.exe starts

Read from the import table and code of `C:\Windows\System32\dwm.exe` on Windows 11 build 26200 (126,976 bytes).
None of this is documented by Microsoft and any update can change it. Check it against the build in use.
"Seen" means read directly from the code; "guess" means inferred and not yet tried.

## Who does what

| File | Job |
|---|---|
| `dwminit.dll` (in Winlogon) | Creates the DWM account's token and starts dwm.exe with `CreateProcessAsUserW` (import seen, use is a guess) |
| `dwm.exe` | Starter: registers with Windows, loads the engine, then sits in a message loop |
| `dwmredir.dll` | Receives the apps' window pictures (guess, from its imports) |
| `uDWM.dll` | Frames, shadows, animations (guess) |
| `dwmcore.dll` | Draws the picture (guess, from `MilCompositionEngine_Initialize`) |

## Startup order (seen)

1. High priority class; `NtSetInformationProcess(-1, 0x36, &1, 4)`; `ImmDisableIME(-1)`; `SetErrorMode(0xC001)`;
   `HeapSetInformation(NULL, 1)`; `DXGIDeclareAdapterRemovalSupport()`.
2. Creates a popup window titled "DWM Notification Window", never shown, and lets messages 0x1A, 0x15, 0x31A and
   0x31B through from less trusted programs.
3. `DwmInitializePort(&manager, callback, &port, &flag)` -> HRESULT.
4. If `flag == 0`: `RegisterSessionPort(port)` -> BOOL. This is where Windows accepts the process as its DWM.
5. If `flag == 0`: `MilCompositionEngine_Initialize(0x0F, &out)` -> HRESULT.
6. `D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), 5)`.
7. If `flag == 0`: window manager ordinal 101 `(&manager)` -> HRESULT.
8. If a port exists: ALPC message `0x40000025`, then `DwmKernelStartup()` -> BOOL, then ALPC message `0x40000026`.
   The message is a 0x30-byte port message with 8 bytes of data; the first 4 are the message number (at offset 0x28).
9. `GetMessage` loop until quit.

`flag` looks like "composition is already owned by something else" (guess).

## Callback (seen)

`callback(message, _, *handled, *stop) -> HRESULT`. The virtual method at +0x10 of `message` returns the port message,
the one at +0x18 replies with a status. Numbers seen: `0x20000001`, `0x20000003` (both stop the port), `0x20000002`,
`0x20000034`.

---

# Full drop-in surface (RE'd 2026-12-29, build 26100.9949 / 26200.10075)

For third-party compatibility the goal is a faithful `dwm.exe`: the client-facing surface is implemented by the
real DLLs we load, so it comes "for free" once we initialise them the way `dwm.exe` does.

## Who implements the public surface
- `dwmredir.dll` creates the client port `\Sessions\%d\Windows\DwmApiPort` ("DWM LPC Port Thread") and the window
  manager. `DwmInitializePort` (dwmredir ord 5, RVA 0xB230) is what sets this up — get it right and apps can connect.
- `uDWM.dll` is the compositor (compositor.cpp, accent/acrylic, thumbnails, live preview, ghost, capture). Pulled in
  via the `composition-windowmanager` apiset (ordinal 101), not a static import of dwm.exe.
- `dwmcore.dll` is the render engine (`MilCompositionEngine_Initialize`).
- `RegisterSessionPort` / `DwmKernelStartup` are win32k syscalls (win32u `NtUserRegisterSessionPort` 0xB550 /
  `NtUserDwmKernelStartup`). dwm.exe is **not** a protected process, so no PPL is required to call them.

## dwm.exe main() — complete call order (authoritative)
1. `_set_error_mode`; `SetPriorityClass(HIGH_PRIORITY_CLASS)`; `NtSetInformationProcess(-1, 0x36, &1, 4)`.
2. `ImmDisableIME(-1)` (delay-load, imm apiset).
3. `SetErrorMode(0xC001)`; `WerSetFlags`; `WerSetMaxProcessHoldMilliseconds`; `HeapSetInformation(NULL,1)`.
4. `DXGIDeclareAdapterRemovalSupport()`.
5. `HeapAlloc` + `NtAlpcSendWaitReceivePort` + `HeapFree` — an early ALPC round-trip BEFORE DwmInitializePort.
6. `GetCurrentThreadId`.
7. `DwmInitializePort(&manager, callbackObj, &port, &flag)` — **manager and callbackObj are COM objects with
   vtables**, NOT a zeroed array + bare fn ptr (that is the 0xC0000005 @ dwmredir+0xB719 crash). vtable slots used by
   dwmredir: `+0x08` (AddRef-like), `+0x10` (Release-like), `+0x28` (a method on both objects).
8. `RegisterSessionPort(port)`.
9. `DWMGhostInitialize()` (ghost/"Not Responding" windows for hung apps; ghost apiset). Cleanup paths:
   `DWMGhostSetInShutdown`, `DWMGhostCleanup`, then `ExitProcess`.
10. `RtlGetDeviceFamilyInfoEnum` (desktop vs other SKU gate).
11. `RegisterHotKey` (DWM-owned hotkeys; keyboard apiset).
12. `OpenProcessToken` + `AdjustTokenPrivileges` (enable a privilege) + `CloseHandle`.
13. `RtlAllocateAndInitializeSid` + `CheckTokenMembership` + `RtlFreeSid` (group/SID gate for the port's security
    descriptor; see `DwmpAllocateSecurityDescriptor`).
14. Message loop: `GetMessageW`/`TranslateMessage`/`DispatchMessageW`.
The heavy composition bring-up (`MilCompositionEngine_Initialize`, win32k `#101` window manager, `DwmKernelStartup`,
`CoreMessaging!CoreUICreate`, `RtlPublishWnfStateData`, `D3DKMTOpenAdapterFromLuid`, `NtUserGetDwmCursorShape`) runs
**event-driven via the port callback object / window procs**, not linearly in main — so the callback object is central.

## Public API apps call (dwmapi.dll, 44 exports; delegated to the port)
Composition: DwmEnableComposition, DwmIsCompositionEnabled, DwmFlush, DwmGetCompositionTimingInfo.
Window attrs (modern apps rely on these — dark title bar, rounded corners, backdrop): DwmSetWindowAttribute,
DwmGetWindowAttribute, DwmExtendFrameIntoClientArea, DwmDefWindowProc. Color: DwmGetColorizationColor,
Dwmp{Get,Set}ColorizationParameters. Thumbnails/preview: DwmRegisterThumbnail, DwmUpdateThumbnailProperties,
DwmUnregisterThumbnail, DwmQueryThumbnailSourceSize, DwmSetIconicThumbnail, DwmSetIconicLivePreviewBitmap,
DwmInvalidateIconicBitmaps. Effects: DwmEnableBlurBehindWindow. Mil interop: DwmAttachMilContent,
DwmDetachMilContent, DwmGetGraphicsStreamClient. Transport/timing: DwmGetTransportAttributes, Start/StopDWMTransport,
DwmSetPresentParameters, DwmModifyPreviousDxFrameDuration, DwmSetDxFrameDuration, DwmEnableMMCSS. Misc: DwmShowContact,
DwmTetherContact, DwmRenderGesture, DwmTransitionOwnedWindow, DwmGetUnmetTabRequirements, plus Dwmp* internals and
COM (DllGetClassObject/DllCanUnloadNow).

## Named objects apps/components open (publish these)
- `\Sessions\%d\Windows\DwmApiPort` — the ALPC port apps connect to (created by dwmredir on our behalf).
- `\Sessions\%d\Windows\DwmCatastrophicShutdown` — event (the "black screen" signal).
- `DwmComposedEvent_<luid>` — signalled each composed frame; `DwmFlush` waits on it.
- `DwmDxBltEvent_<...>` — DX blt timing event.
- ALPC port sections + `NtCreateSection`/`MapViewOfSection` shared memory for the port protocol.
- Registry: `HKLM/HKCU Software\Microsoft\Windows\DWM`, `Software\Policies\Microsoft\Windows\DWM`,
  `Software\Microsoft\Windows\Dwm\ExtendedComposition` (colorization + policy; apps read ColorizationColor from HKCU).

## What ferro-dwm omits today (the gap to close for full compat)
1. Pass real COM objects to DwmInitializePort (manager + callback with the vtable above) — fixes the crash.
2. The early pre-port `NtAlpcSendWaitReceivePort` round-trip (step 5).
3. `ImmDisableIME`, `SetErrorMode(0xC001)`, WER config.
4. `DWMGhostInitialize` (ghost windows) + its shutdown/cleanup path.
5. `RegisterHotKey` for DWM's hotkeys.
6. Token privilege enable + `CheckTokenMembership` + the port security descriptor (`DwmpAllocateSecurityDescriptor`).
7. `RtlPublishWnfStateData` — publish "DWM is up" WNF state other components subscribe to.
8. Drive composition bring-up from the callback object (event-driven), not a fixed linear sequence.
