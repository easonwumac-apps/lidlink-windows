# Lidlink for Windows

[![Latest release](https://img.shields.io/github/v/release/easonwumac-apps/lidlink-windows)](https://github.com/easonwumac-apps/lidlink-windows/releases/latest)
[![CI](https://github.com/easonwumac-apps/lidlink-windows/actions/workflows/ci.yml/badge.svg)](https://github.com/easonwumac-apps/lidlink-windows/actions/workflows/ci.yml)

Control a Windows PC from the Lidlink app on iPhone and iPad: see its screens, use the mouse and keyboard, hear its
sound, share the clipboard and send files either way, at home or away.

**[Download the latest version for Windows 11, and Windows 10 version 2004 or later (64-bit)](https://github.com/easonwumac-apps/lidlink-windows/releases/latest/download/Lidlink-Setup.exe)**

## What works

- Every connected display, streamed with the GPU's hardware encoder (HEVC, or H.264 where HEVC is not available; on a
  PC or virtual machine without one, H.264 on the processor)
- One app's window by itself instead of the whole desktop
- Adaptive resolution: the desktop, or the one app's window, takes the shape of your screen or a size you pick, and goes
  back when you leave
- Mouse, trackpad scrolling and zoom, keyboard, typed text, Apple Pencil; the phone's keyboard comes up when a text
  field on the PC has focus
- The PC's sound
- Clipboard in both directions: text and pictures, and files copied in File Explorer (large ones only if you say yes
  on the phone)
- Files: send from the phone (they land in Downloads), send files from the PC with **Send Files to Phone…** in the
  tray menu, and browse the PC's Desktop, Documents, Downloads, Pictures, Music and Videos from the Files app
- Pictures of the PC's screens on the phone's home screen, and sharp screenshots
- The lock screen and administrator prompts: type your PIN or password, or click **Yes**, from the phone
- Darkening the PC's own screens while you work on it from the phone
- Keeping the screen on while a phone shows it. **Don't lock automatically while connected** in the tray menu (off at first)
  also holds back the screen saver and the automatic lock; anyone at the PC can then use it
- Lock, sleep, restart and shut down from the phone, and waking other computers on the same network
- Adding the PC from a phone nearby without the code: both show the same six digits and you allow it on the PC
- Connecting from outside the home network, without a VPN or opening ports

Not available on Windows: using the iPad as an extra display for the PC, the phone's microphone or camera in PC apps,
the menus of the app in front, the assistant, and the sign-in screen after the PC starts, before anyone has signed in
(Lidlink starts when you sign in).

## Keyboard

| On the iPhone keyboard | On the PC |
| ---------------------- | --------- |
| Command (⌘)            | Ctrl      |
| Control (⌃)            | Windows   |
| Option (⌥)             | Alt       |

So ⌘C copies and ⌘V pastes, as on a Mac. With a real keyboard, ⌃ is Ctrl too, and ⌘ can be the Windows
key instead: choose it in the computer's settings in the app.

## Use it

1. [Download Lidlink-Setup.exe](https://github.com/easonwumac-apps/lidlink-windows/releases/latest/download/Lidlink-Setup.exe)
   and run it. Until the app is signed, Windows SmartScreen may say "Windows protected your PC": click **More info**,
   then **Run anyway**.
2. Leave "Launch Lidlink" checked at the end. A window shows a QR code.
3. In the Lidlink app, add a computer and scan the code.

Lidlink keeps running in the notification area, also after you close its window, and starts when you sign in, so your
phone can reach the PC whenever it is on. Click the tray icon to show the code again; right-click it to send files, to
lift the darkened screens, to quit, or to turn off **Open at login**.

The code changes every three minutes. Phones paired before stay paired until you remove them with **×** in the window.

Windows shows the lock screen and administrator prompts on a separate, protected screen that apps cannot see. To
reach it, the installer adds a Windows service, **Lidlink Desktop**, which runs as SYSTEM and starts a small helper in
your session for the screen picture and input; it takes requests only from Lidlink running in that session. As with
other remote-control apps, this means a program already running as you could go through Lidlink to click **Yes** on
an administrator prompt.

When a newer version is out, the tray menu offers to download it; installing it over the old one keeps your paired
phones. The [changelog](CHANGELOG.md) says what each version changed.

## Privacy

Lidlink sends the picture, sound, input and files only between this PC and the phones you pair with it, encrypted.

To be reachable when your phone is away from home, Lidlink uses two kinds of servers:

- A small service run by Lidlink's author (`lidlink-ai.easonwumac.workers.dev`). For each paired phone it keeps this
  PC's latest address, sealed with that pairing's key so the service cannot read it, and passes the phone's sealed call
  to the PC. Nothing else goes through it.
- Public STUN servers from Google and Cloudflare, which tell the PC its public address.

These servers see the PC's IP address. Once a day Lidlink also asks GitHub whether a newer version is out, sending only
its version number.

Turn either off from the tray icon: **Connect from away** and **Check for updates**. With **Connect from away** off,
phones reach the PC only on the same network.

## Build

Requirements: Windows 10 or 11 (x64), Visual Studio 2022 with the C++ workload (it includes vcpkg), and Rust.

From a Developer PowerShell for Visual Studio, in this folder:

```powershell
vcpkg install --triplet x64-windows-static
cargo build --release
```

The program is `target\release\lidlink.exe`.

To build the installer, install [Inno Setup 6](https://jrsoftware.org/isdl.php) and
[cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install cargo-about --locked`), then run, after the
release build:

```powershell
.\installer\notices.ps1
iscc /DAppVersion=0.1.11 installer\lidlink.iss
```

The installer is `target\installer\Lidlink-Setup-0.1.11.exe`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
