# Minecraft Local World Viewer & Xaero Map Combiner (Rust Edition)

A fast, native Rust local browser viewer and combiner for Minecraft **Java Edition** save folders and **Xaero's World Map** data. Compiled into a single standalone executable with multi-threaded Rayon region rendering, embedded UI assets, and zero Python runtime requirements.

> **Python Edition Available:** Looking for the original Python version? Check out the [`main` branch](https://github.com/ScotsGamez/minecraft-world-viewer/tree/main) or download the matching `v1.1.0` Python release from [Releases](https://github.com/ScotsGamez/minecraft-world-viewer/releases).

---

## Features

- **Native Multi-Threaded Performance:** Built in Rust using Rayon parallel region rendering, direct binary NBT / Anvil `.mca` parsing, and fast PNG encoding.
- **Single-Binary Portable Executable:** Frontend UI assets (`static/`) are embedded directly into the binary as fallback (while still honoring a local `static/` folder if present).
- **Standard Minecraft Java Worlds:** Reads and renders `.mca` region files directly for Overworld, Nether, and The End (supporting both modern paletted sections and legacy block-ID sections, plus `dimensions/minecraft/...` layouts).
- **Xaero's World Map Support:** Native binary parser for Xaero `.zip` region files (`region.xaero`), `.xwmc` cache files (`cache.xaero`), and rendered PNG/image tiles.
- **Map Combiner & Multi-World Merging:**
  - Merge multiple Xaero map folders, multi-worlds (`mw$...`), and server exports without coordinate shifting.
  - Chronological multi-layer alpha compositing (oldest to newest).
  - Live **Active Map Sources** sidebar toggles.
- **Exporting Tools:**
  - **Streaming Parallel Rust Photo Combiner (`Export Combined PNG` & `--export`):** Row-strip streaming multi-core PNG encoder (`zlib-rs` parallel deflate + `Sub`/`Up` zero-diff upscaling) exports massive 1x–4x combined maps up to **70× faster** with a fraction of the RAM.
  - **Export Merged Xaero (`.zip`):** Ready-to-drop Xaero world map structure (`null/mw$combined`, `DIM-1/mw$combined`, `DIM1/mw$combined`).

---

## Quick Start

### Option 1: Download Prebuilt Binary (Windows)
1. Download `minecraft-world-viewer-v1.1.0-windows-x86_64.exe` from the `v1.1.0-rust` [GitHub Release](https://github.com/ScotsGamez/minecraft-world-viewer/releases).
2. Double-click it or run from terminal:
```powershell
.\minecraft-world-viewer-v1.1.0-windows-x86_64.exe "%APPDATA%\.minecraft\saves\My World"
```

### Option 2: Build from Source
Requires [Rust](https://rustup.rs/) (1.75+):
```bash
git clone -b rust https://github.com/ScotsGamez/minecraft-world-viewer.git
cd minecraft-world-viewer
cargo build --release
./target/release/minecraft-world-viewer "PATH_TO_YOUR_SAVE_OR_XAERO_FOLDER"
```

Or on Windows, double-click `run_windows.bat`.

---

## CLI Options

```bash
minecraft-world-viewer [WORLD] [--host HOST] [--port PORT] [--workers WORKERS] [--no-browser] [--export OUTPUT.png --dimension DIM --scale 1..4]
```

- `WORLD`: Folder path, file path, or semicolon-separated list of paths (Minecraft save, Xaero map folders, or coordinate-named PNG tiles).
- `--host <HOST>`: Host interface to bind (default: `127.0.0.1`).
- `--port <PORT>`: Preferred localhost port (default: `8765`, auto-increments if busy).
- `--workers <N>`: Parallel CPU worker threads for region rendering & photo combining (default: auto, clamped 2–16).
- `--no-browser`: Start the server without automatically launching a browser window.
- `--export <OUTPUT.png>`: Run the streaming parallel Rust photo combiner directly from the terminal without opening the browser.
- `--dimension <DIM>`: Dimension for `--export` (`overworld`, `nether`, or `end`; default: `overworld`).
- `--scale <1..4>`: Nearest-neighbor scale factor for `--export` (default: `2`).

Example headless photo combine:
```powershell
.\minecraft-world-viewer-v1.1.0-windows-x86_64.exe "C:\path\to\world_or_xaero" --export combined-map.png --dimension overworld --scale 2
```

---

## Notes

- **Java Edition only:** Designed for Minecraft Java Edition Anvil saves and Xaero's World Map format.
- **Cache Management:** Rendered tiles are cached locally in `.tile_cache` for instant reload times. Use **Clear cache** in the Options panel to flush and re-render.
