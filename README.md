# Minecraft Local World Viewer & Xaero Map Combiner

A fast, local browser viewer and combiner for Minecraft **Java Edition** save folders and **Xaero's World Map** data. It runs a lightweight localhost Python server, opens your browser, renders `.mca` Anvil region files and Xaero map tiles directly, and allows merging multiple server sessions, multi-worlds, or backups into a unified map.

> **Rust Edition Available:** Prefer a fast, zero-Python native binary? Check out the [`rust` branch](https://github.com/ScotsGamez/minecraft-world-viewer/tree/rust) or download the matching `v1.1.0-rust` build from [Releases](https://github.com/ScotsGamez/minecraft-world-viewer/releases).

---

## Features

- **Standard Minecraft Java Worlds:** Reads and renders `.mca` region files directly for Overworld, Nether, and The End.
- **Xaero's World Map Support:** Native support for Xaero World Map folders, `.zip` archives (`region.xaero`), `.xwmc` cache files (`cache.xaero`), and rendered PNGs.
- **Map Combiner & Multi-World Merging:**
  - Merge multiple Xaero map folders, multi-worlds (`mw$...`), and server exports without coordinate shifting.
  - Multi-layer alpha compositing (chronological stacking from oldest to newest discovered layers).
  - Live source layer toggles in the sidebar to enable/disable specific map sources on the fly.
  - Coordinate grid alignment across dimensions.
- **Exporting Tools:**
  - **Export Combined PNG:** Render high-resolution stitched map images (1x, 2x, 4x supersampling).
  - **Export Merged Xaero (.zip):** Bundle all active map sources into a standardized Xaero directory structure (`null/mw$combined`, `DIM-1/mw$combined`, `DIM1/mw$combined`) ready to drop into `.minecraft/xaeroworldmap/`.
- **Interactive Controls:** Smooth pan & zoom (wheel + slider), fit-to-view, dimension switcher, region/chunk grid overlays, and chunk cache overlay.

---

## Quick Start

### 1. Installation

```bash
# Clone the repository
git clone https://github.com/ScotsGamez/minecraft-world-viewer.git
cd minecraft-world-viewer

# Install dependencies
python -m pip install -r requirements.txt
```

### 2. Run Single World or Map

```bash
python app.py "PATH_TO_YOUR_SAVE_OR_XAERO_FOLDER"
```

Examples:
```bash
# Standard Minecraft save folder
python app.py "%APPDATA%\.minecraft\saves\My World"

# Modrinth / Prism profile Xaero map folder
python app.py "/home/user/.var/app/com.modrinth.ModrinthApp/data/ModrinthApp/profiles/MyProfile/xaero/world-map/Multiplayer_server"
```

### 3. Combining Multiple Xaero Maps

You can combine multiple maps in two ways:

#### Option A: Via Browser UI
1. Launch `python app.py`
2. Click the **"Combine"** button in the top bar.
3. Paste folder or file paths (separated by newlines or semicolons `;`) and click **"Combine & View"**.
4. Use the **Active Map Sources** sidebar to toggle individual sub-maps or click **"Export Merged Xaero (.zip)"**.

#### Option B: Via Command Line
Pass multiple paths separated by semicolons:
```bash
python app.py "C:\path\to\xaero_server1;C:\path\to\xaero_server2"
```
Or point directly to the parent `xaero/world-map` folder to automatically discover and merge all multi-worlds and servers:
```bash
python app.py "/path/to/xaero/world-map"
```

---

## Configuration & CLI Options

```bash
python app.py [PATHS] [--host HOST] [--port PORT] [--workers WORKERS] [--no-browser]
```

- `PATHS`: Folder path, file path, or semicolon-separated list of paths.
- `--workers <N>`: Number of parallel CPU worker threads for first-time region rendering (default: auto).
- `--port <PORT>`: HTTP port for local server (default: `8000`).
- `--no-browser`: Start the server without automatically launching a web browser window.

---

## License & Notes

- **Java Edition only:** Designed for Minecraft Java Edition Anvil saves and Xaero's World Map format.
- **Cache Management:** Rendered tiles are cached locally in `.tile_cache` for fast reload times. Use the "Clear cache" button in the options panel to flush and re-render.

