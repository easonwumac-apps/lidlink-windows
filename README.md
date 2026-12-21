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

1. Run `lidlink.exe`. A window shows a QR code.
2. When Windows asks whether to allow Lidlink on networks, allow it on private networks.
3. In the Lidlink app, add a computer and scan the code.

The code changes every three minutes; **New Code** makes a new one at once. Phones paired before stay paired until you
remove them in the window.

## Build

Requirements: Windows 10 or 11 (x64), Visual Studio 2022 with the C++ workload (it includes vcpkg), and Rust.

From a Developer PowerShell for Visual Studio, in this folder:

```powershell
vcpkg install --triplet x64-windows-static-md
cargo build --release
```

The program is `target\release\lidlink.exe`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
