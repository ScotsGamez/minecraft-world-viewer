# Minecraft Local World Viewer

A fast local browser viewer for Minecraft **Java Edition** save folders. It runs a localhost Python server, opens your browser, reads `.mca` region files directly, and caches rendered map tiles.

## Run

```bash
python -m pip install -r requirements.txt
python app.py "PATH_TO_YOUR_SAVE_FOLDER"
```

Examples:

```bash
python app.py "%APPDATA%\.minecraft\saves\My World"
python app.py "$HOME/Library/Application Support/minecraft/saves/My World"
python app.py "$HOME/.minecraft/saves/My World"
```

You can also run `python app.py` and paste the save folder path in the browser UI.

Use more or fewer CPU workers for first-time region rendering:

```bash
python app.py "PATH_TO_YOUR_SAVE_FOLDER" --workers 8
```

## Features

- Local-only web app at `127.0.0.1`
- Overworld, Nether, and End selector
- Lazy-loaded 512×512 region tiles
- Disk tile cache for quick reloads
- Proper scaling controls: zoom slider, mouse-wheel zoom, fit-to-view, tile display sizes
- Region and chunk grid overlays
- Works with modern Anvil chunk sections and older block-ID sections

## Notes

- This reads Java Edition save folders, not Bedrock worlds.
- First render of a large world may take time because it has to parse region files. After that, tiles load from `.tile_cache`.
- The renderer creates a top-down surface map with approximate colors rather than a full 3D renderer.
