# Prompter

Prompter is a Windows desktop teleprompter for live presentations. It combines a React control window with a Tauri/Rust backend for local audio input, offline speech recognition, script import, and a separate caption window for stage or confidence-monitor output.

## Features

- Offline speech-assisted script following.
- Two ASR backends: sherpa-onnx streaming and Vosk.
- Audio input selection and input-level diagnostics.
- Script import from TXT, Markdown, PPTX speaker notes, and DOCX.
- Separate caption output window with display selection, mirroring, flipping, reverse scroll, font size, line height, and content width controls.
- Local-first operation: audio recognition runs on the user's machine after the required model files are installed.

## Tech Stack

- Tauri 2
- Rust 2021
- React 18
- TypeScript
- Vite

## Requirements

- Windows 10 or later.
- Node.js 20 or later.
- Rust stable toolchain with the `x86_64-pc-windows-msvc` target.
- Microsoft Visual Studio Build Tools or Visual Studio with the C++ desktop workload.
- Git.

The application expects local ASR model files under `models/`. These files are large and are intentionally not included in the repository.

## Setup

Install JavaScript dependencies:

```powershell
npm install
```

Install the sherpa-onnx streaming ASR model:

```powershell
.\scripts\download-asr-model.ps1
```

Install the Vosk Windows runtime:

```powershell
.\scripts\install-vosk-runtime.ps1
```

For Vosk recognition, also place a Vosk model directory under:

```text
models/vosk/model/
```

For example, after downloading and extracting a compatible Vosk model, the final layout can be:

```text
models/vosk/model/vosk-model-small-cn-0.22/
models/vosk/lib/libvosk.dll
models/vosk/lib/libvosk.lib
```

## Development

Start the Tauri development app:

```powershell
npm run tauri:dev
```

Run the frontend type check and production web build:

```powershell
npm run build
```

Run Rust checks and tests:

```powershell
cargo test --manifest-path src-tauri\Cargo.toml
```

## Production Build

Build the desktop app:

```powershell
npm run tauri:build
```

Generated installers, executables, debug symbols, downloaded models, and local logs are ignored by git.

## Repository Layout

```text
src/                 React application
src-tauri/           Tauri/Rust desktop backend
scripts/             Helper scripts for local ASR assets
samples/             Sample script content
```

## Notes on Speech Assets

The source code is open, but speech models and native ASR runtime binaries are not vendored in this repository because of size and upstream licensing considerations. Use the scripts and upstream model/runtime distributions to populate `models/` locally.

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE).
