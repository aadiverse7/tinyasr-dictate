# tinyasr-dictate

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6.svg)](https://github.com/aadiverse7/tinyasr-dictate/releases)
[![Release](https://img.shields.io/github/v/release/aadiverse7/tinyasr-dictate)](https://github.com/aadiverse7/tinyasr-dictate/releases)

A lightweight, **100% offline** Windows dictation background app powered by Telegram's [TinyASR](https://github.com/dkaraush/tinyasr) pure-Rust library. No Python, no Node.js, no cloud API, no Electron — just a single `~1.4 MB` native executable that sits in your system tray and pastes transcribed text into whatever window is focused.

## Measured Footprint (Windows 11, Intel Core Ultra 7 155H)

| Metric | Value |
|---|---|
| Executable size | `~1.4 MB` (statically linked CRT) |
| Idle RAM (models loaded) | `~64 MB` Working Set (`~54 MB` Private) |
| Peak RAM (during dictation) | `~110 MB` |
| Idle CPU | `0.0%` (`0 ms` over 2s) |
| Toggle-on latency | Instant (persistent paused WASAPI stream) |
| Transcription (`5.38s` speech, `beam=4`) | `~58–64 ms` |

## Features

- **Pure Rust, zero runtime deps:** Links directly to vendored [`tinyasr`](https://github.com/dkaraush/tinyasr) (API v10, commit `82df8aaa`, Apache-2.0) with runtime AVX-512 / AVX2 / AVX / SSE2 dispatch — vendored source-only (`~800 KB`) so clones and CI don't download 1+ GB of model archives from upstream git. *(The `tinyasr 0.1.0` crate on crates.io currently predates API v10.)*
- **Two modes (switchable from the system tray):**
  - **Toggle *(default)*:** Press **`Left Alt + H`** once to start recording, press again to stop and paste.
  - **Push-to-Talk:** Hold **`Left Alt + H`** to speak, release either key to stop and paste.
- **Surgical `WH_KEYBOARD_LL` hotkey hook:**
  - Only intercepts bare **`Left Alt + H`** (swallows `H` down/repeat/up and masks `Left Alt` release so the menu bar never steals focus).
  - Leaves **`AltGr + <letter>`**, **`Ctrl + Alt + H`**, **`Shift + Alt + H`**, **`Alt + Tab`**, **`Alt + F4`**, and **`Alt + D`** completely untouched.
- **Safe auto-paste:** Saves existing plain-text clipboard (`CF_UNICODETEXT`), clears lingering modifiers, sends `Ctrl + V`, flips the tray back to idle immediately, and restores your previous clipboard text `150 ms` later.
- **Any Windows microphone:** Captures via WASAPI (`F32`, `I16`, `U16`, `I32`, mono or multi-channel, any sample rate) with built-in boxcar downsampling to `16 kHz` mono `f32`.
- **Single-instance & zero console:** GUI subsystem binary with a named mutex so duplicate launches exit cleanly.

## Quick Start (Pre-built Release)

1. Download **`tinyasr-dictate-v0.1.0-windows-x64.zip`** from the [Releases](https://github.com/aadiverse7/tinyasr-dictate/releases) page.
2. Extract it anywhere (the `models/` folder must sit right next to `tinyasr-dictate.exe`).
3. Double-click `tinyasr-dictate.exe`.
   - *Note:* Because release binaries are unsigned, Windows SmartScreen may show **"Windows protected your PC"** — click **More info → Run anyway** (you can verify integrity against `SHA256SUMS.txt` on the release page).
4. Press **`Left Alt + H`** in any text field, speak, and press **`Left Alt + H`** again to paste.

### Tray Icon Status

| Icon Color | State |
|---|---|
| Blue | Idle — ready for `Left Alt + H` |
| Red | Recording |
| Amber | Transcribing |

Right-click the tray icon to switch between **Toggle** and **Push-to-Talk** modes or click **Quit**.

## Start Automatically on Login (`shell:startup`)

Run in PowerShell (replace the path with where you extracted the app):

```powershell
$exe = "C:\path\to\tinyasr-dictate.exe"
$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut("$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup\TinyASR Dictate.lnk")
$lnk.TargetPath = $exe
$lnk.WorkingDirectory = Split-Path $exe
$lnk.Save()
```

## Build from Source

### Prerequisites
- Windows 10/11 x64
- [Rust](https://rustup.rs/) (`x86_64-pc-windows-msvc`, edition 2024 / Rust 1.85+)
- Visual Studio 2022 Build Tools (**Desktop development with C++** workload)

### Steps

```powershell
git clone https://github.com/aadiverse7/tinyasr-dictate.git
cd tinyasr-dictate

# Download & decompress en-ru-uk.tzf + silero_vad.onnx into ./models/
powershell -ExecutionPolicy Bypass -File scripts\download-models.ps1

# Portable baseline x64 build (works on all Windows x64 CPUs; static CRT)
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo build --release

# Stage models next to the executable
Copy-Item models target\release\models -Recurse -Force
```

*(Optional: for your own machine only, adding `-C target-cpu=native` tailors codegen to your local CPU; do not distribute `native` binaries to other PCs.)*

### Run Tests

```powershell
cargo test --release
```

## Known Limitations & Notes

- **Windows only:** Uses Win32 `WH_KEYBOARD_LL`, `SendInput`, clipboard APIs, and `Shell_NotifyIcon`.
- **Elevated windows (UIPI):** Windows blocks `SendInput` `Ctrl + V` into Administrator windows unless `tinyasr-dictate.exe` is also run elevated.
- **Clipboard restore:** Only preserves plain Unicode text (`CF_UNICODETEXT`); images, files, and rich HTML formats are not backed up.
- **Paused mic indicator:** To keep toggle-on instant instead of waiting ~1 second to reopen WASAPI, the capture client stays initialized and paused (`IAudioClient::Stop()`) when idle. Depending on your audio driver, Windows 11 may keep the taskbar microphone indicator visible while the app is running.
- **Language:** Currently configured for English (`en`) using `en-ru-uk.tzf`. Changing `LANG` (or swapping models from [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR)) lets you target other languages supported by TinyASR.
- **Privacy:** Everything runs locally on your CPU. No audio, transcripts, or telemetry ever leave your machine.

## Contributing

Issues and pull requests are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines.

## Credits & License

- Code in this repository is licensed under the **[Apache License 2.0](LICENSE)**.
- Built on **[dkaraush/tinyasr](https://github.com/dkaraush/tinyasr)** (Apache-2.0) and **[TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR)** models (Apache-2.0, trained primarily on YODAS v3 / CC BY 3.0).
- Voice activity detection uses **[Silero VAD](https://github.com/snakers4/silero-vad)** (MIT).

See [NOTICE](NOTICE) for full attribution details.
