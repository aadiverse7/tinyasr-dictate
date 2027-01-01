# Contributing to tinyasr-dictate

Thanks for taking an interest in improving `tinyasr-dictate`!

## Development Setup

1. Install Rust (`x86_64-pc-windows-msvc`) and Visual Studio 2022 C++ Build Tools.
2. Fetch model files:
   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\download-models.ps1
   ```
3. Run tests before opening a pull request:
   ```powershell
   cargo test --release
   ```

## Guidelines

- Keep the binary **minimal, low-RAM, and zero-console** in release builds.
- Keep `WH_KEYBOARD_LL` callbacks strictly **non-blocking** (no mutexes, disk I/O, or allocations inside the hook proc).
- Do not commit model binaries (`models/`, `*.tzf`, `*.onnx`) or build outputs (`target/`).
- Avoid `-C target-cpu=native` in CI/release configs so distributed binaries stay portable across x64 Windows CPUs.
- Keep commits focused and explain any Win32/audio timing trade-offs in your PR description.

## Reporting Bugs

Please open an issue with your Windows version, CPU, microphone sample format/rate (if known), and clear steps to reproduce.
