# Changelog

All notable changes to `tinyasr-dictate` will be documented in this file.

## [0.1.0] - 2027-01-02

### Added
- Native zero-console Windows x64 dictation app linked directly to vendored `tinyasr` (`82df8aaa`, API v10).
- Global non-blocking `WH_KEYBOARD_LL` hook on bare `Left Alt + H` with `0xE8` menu-bar masking (leaves `AltGr + <letter>`, `Ctrl+Alt+H`, `Shift+Alt+H`, and `Alt+Tab`/`Alt+F4` untouched).
- Dual dictation modes switchable from the system tray: **Toggle** *(default)* and **Push-to-Talk (hold)**.
- Persistent paused WASAPI `AudioEngine` (`IAudioClient::Start`/`Stop`) with stateful downmixing/resampling supporting `F32`, `I16`, `U16`, and `I32` microphones.
- Safe clipboard `CF_UNICODETEXT` backup, modifier cleanup, `Ctrl+V` paste, immediate tray Idle reset, and `150 ms` clipboard restore.
- Single-instance mutex (`Local\TinyASRDictateSingleton`), procedural 32x32 status tray icons, `scripts/download-models.ps1`, and GitHub Actions portable release workflow.
