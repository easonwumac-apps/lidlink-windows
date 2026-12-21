# Lidlink for Windows

Control a Windows PC from the Lidlink app on iPhone and iPad: see its screens, use the mouse and keyboard, hear its
sound, share the clipboard and send files either way, at home or away.

## What works

- Every connected display, streamed with the GPU's hardware encoder (HEVC, or H.264 where HEVC is not available)
- Mouse, trackpad scrolling and zoom, keyboard, typed text, Apple Pencil
- The PC's sound
- Text clipboard in both directions
- Files: send from the phone (they land in Downloads), pick files on the PC to send to the phone, and browse the PC's
  Desktop, Documents, Downloads, Pictures, Music and Videos from the Files app
- Connecting from outside the home network, without a VPN or opening ports

Not available on Windows: using the PC as an extra display, the phone's microphone or camera on the PC, and the lock
screen or administrator prompts.

## Keyboard

| On the iPhone keyboard | On the PC |
| ---------------------- | --------- |
| Command (⌘)            | Ctrl      |
| Control (⌃)            | Windows   |
| Option (⌥)             | Alt       |

So ⌘C copies and ⌘V pastes, as on a Mac.

## Use it

1. Download `Lidlink-Setup-<version>.exe` from [Releases](https://github.com/easonwumac-apps/lidlink-windows/releases)
   and run it. Until the app is signed, Windows SmartScreen may say "Windows protected your PC": click **More info**,
   then **Run anyway**.
2. Leave "Launch Lidlink" checked at the end. A window shows a QR code.
3. In the Lidlink app, add a computer and scan the code.

Lidlink keeps running in the notification area, also after you close its window, and starts when you sign in, so your
phone can reach the PC whenever it is on. Click the tray icon to show the code again; right-click it to quit or to turn
off **Start with Windows**.

The code changes every three minutes; **New Code** makes a new one at once. Phones paired before stay paired until you
remove them in the window.

## Build

Requirements: Windows 10 or 11 (x64), Visual Studio 2022 with the C++ workload (it includes vcpkg), and Rust.

From a Developer PowerShell for Visual Studio, in this folder:

```powershell
vcpkg install --triplet x64-windows-static
cargo build --release
```

The program is `target\release\lidlink.exe`.

To build the installer, install [Inno Setup 6](https://jrsoftware.org/isdl.php) and run, after the release build:

```powershell
iscc /DAppVersion=0.1.0 installer\lidlink.iss
```

The installer is `target\installer\Lidlink-Setup-0.1.0.exe`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
