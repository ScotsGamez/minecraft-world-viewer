#!/usr/bin/env python3
"""
Minecraft Local World Viewer
- Launches a localhost browser app.
- Reads a Minecraft Java save folder directly from disk.
- Renders region tiles from .mca files with caching.
"""
from __future__ import annotations

import argparse
import atexit
import gzip
import hashlib
import io
import json
import math
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.parse
import webbrowser
import zipfile
import zlib
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

try:
    from PIL import Image
except Exception as exc:
    print("Pillow is required. Install it with: python -m pip install pillow", file=sys.stderr)
    raise

APP_DIR = Path(__file__).resolve().parent
STATIC_DIR = APP_DIR / "static"
CACHE_ROOT = APP_DIR / ".tile_cache"
CACHE_VERSION = "v9"

WORLD_PATH: Optional[Path] = None
WORLD_SOURCE = "world"
XAERO_PATH: Optional[Path] = None
XAERO_PATHS: List[Path] = []
XAERO_TILES: List[Dict[str, Any]] = []
XAERO_TILES_MAP: Dict[Tuple[str, int, int], List[Dict[str, Any]]] = {}
XAERO_SOURCES: List[Dict[str, Any]] = []
XAERO_ENABLED_SOURCES: set[str] = set()
WORLD_LOCK = threading.RLock()
TILE_LOCKS: Dict[str, threading.Lock] = {}
TILE_LOCKS_LOCK = threading.Lock()
PREFETCH_THREADS: Dict[str, threading.Thread] = {}
PREFETCH_LOCK = threading.Lock()
RESTART_LOCK = threading.Lock()
RESTARTING = False
RENDER_POOL: Optional[ProcessPoolExecutor] = None
RENDER_POOL_LOCK = threading.Lock()
RENDER_WORKERS = max(2, min(max(1, os.cpu_count() or 4), 16))
PREFETCH_WORKERS = RENDER_WORKERS

AIR_BLOCKS = {
    "minecraft:air", "minecraft:cave_air", "minecraft:void_air", "air", "cave_air", "void_air"
}
SKIP_TOP_BLOCKS = AIR_BLOCKS | {
    "minecraft:barrier", "minecraft:structure_void", "minecraft:light", "minecraft:moving_piston",
    "barrier", "structure_void", "light", "moving_piston"
}

COLOR_RULES: List[Tuple[str, Tuple[int, int, int]]] = [
    ("grass_block", (93, 148, 68)), ("short_grass", (93, 148, 68)), ("grass", (93, 148, 68)), ("podzol", (93, 66, 36)), ("mycelium", (111, 99, 113)),
    ("dirt_path", (148, 121, 72)), ("farmland", (94, 58, 33)), ("dirt", (120, 85, 58)),
    ("coarse_dirt", (111, 78, 55)), ("rooted_dirt", (117, 84, 59)), ("mud", (64, 58, 61)),
    ("stone", (124, 124, 124)), ("cobblestone", (105, 105, 105)), ("andesite", (136, 136, 136)),
    ("diorite", (188, 188, 188)), ("granite", (149, 103, 85)), ("deepslate", (75, 75, 82)),
    ("tuff", (111, 109, 103)), ("calcite", (223, 220, 211)), ("dripstone", (128, 103, 82)),
    ("sandstone", (214, 201, 140)), ("red_sandstone", (181, 96, 34)), ("sand", (219, 207, 163)),
    ("red_sand", (190, 101, 33)), ("gravel", (134, 128, 127)), ("clay", (159, 166, 178)),
    ("snow_block", (240, 252, 252)), ("powder_snow", (238, 250, 250)), ("snow", (245, 253, 253)),
    ("ice", (138, 176, 255)), ("packed_ice", (112, 158, 255)), ("blue_ice", (92, 142, 255)),
    ("water", (51, 95, 212)), ("lava", (238, 101, 27)),
    ("oak_leaves", (66, 118, 41)), ("birch_leaves", (88, 139, 52)), ("spruce_leaves", (45, 87, 45)),
    ("jungle_leaves", (54, 126, 43)), ("acacia_leaves", (69, 124, 40)), ("dark_oak_leaves", (45, 91, 36)),
    ("mangrove_leaves", (57, 119, 59)), ("azalea_leaves", (74, 135, 70)), ("leaves", (63, 120, 45)),
    ("oak_log", (109, 84, 50)), ("spruce_log", (78, 55, 34)), ("birch_log", (199, 185, 126)),
    ("jungle_log", (91, 68, 34)), ("acacia_log", (154, 87, 55)), ("dark_oak_log", (61, 42, 24)),
    ("mangrove_log", (107, 47, 40)), ("cherry_log", (222, 155, 170)), ("log", (105, 75, 43)),
    ("oak_planks", (162, 130, 78)), ("spruce_planks", (114, 83, 48)), ("birch_planks", (192, 175, 121)),
    ("jungle_planks", (160, 112, 77)), ("acacia_planks", (169, 91, 51)), ("dark_oak_planks", (66, 43, 20)),
    ("mangrove_planks", (117, 54, 48)), ("cherry_planks", (226, 177, 186)), ("planks", (150, 110, 65)),
    ("wool", (221, 221, 221)), ("concrete", (140, 140, 140)), ("terracotta", (152, 94, 67)),
    ("white_", (230, 232, 232)), ("orange_", (240, 118, 19)), ("magenta_", (190, 68, 201)),
    ("light_blue_", (58, 175, 217)), ("yellow_", (248, 197, 39)), ("lime_", (112, 185, 25)),
    ("pink_", (237, 141, 172)), ("gray_", (62, 68, 71)), ("light_gray_", (142, 142, 134)),
    ("cyan_", (21, 137, 145)), ("purple_", (121, 42, 172)), ("blue_", (53, 57, 157)),
    ("brown_", (114, 71, 40)), ("green_", (84, 109, 27)), ("red_", (161, 39, 34)), ("black_", (20, 21, 25)),
    ("glass", (150, 190, 210)), ("bedrock", (84, 84, 84)), ("obsidian", (24, 20, 37)),
    ("netherrack", (112, 54, 55)), ("crimson", (118, 38, 60)), ("warped", (43, 107, 101)),
    ("soul_sand", (81, 62, 50)), ("soul_soil", (75, 58, 47)), ("basalt", (73, 72, 78)),
    ("blackstone", (43, 38, 45)), ("end_stone", (220, 223, 158)), ("purpur", (169, 122, 169)),
    ("prismarine", (92, 169, 152)), ("sea_lantern", (172, 199, 190)),
]

OLD_ID_COLORS: Dict[int, Tuple[int, int, int]] = {
    1: (124, 124, 124), 2: (93, 148, 68), 3: (120, 85, 58), 4: (105, 105, 105), 5: (150, 110, 65),
    7: (84, 84, 84), 8: (51, 95, 212), 9: (51, 95, 212), 10: (238, 101, 27), 11: (238, 101, 27),
    12: (219, 207, 163), 13: (134, 128, 127), 17: (105, 75, 43), 18: (63, 120, 45),
    20: (150, 190, 210), 24: (214, 201, 140), 35: (221, 221, 221), 78: (245, 253, 253),
    79: (138, 176, 255), 80: (240, 252, 252), 82: (159, 166, 178), 87: (112, 54, 55),
    88: (81, 62, 50), 89: (172, 199, 190), 121: (220, 223, 158), 159: (152, 94, 67),
    172: (152, 94, 67), 174: (112, 158, 255), 179: (181, 96, 34),
}

BIOME_GRASS_COLORS: List[Tuple[str, Tuple[int, int, int]]] = [
    ("swamp", (106, 112, 58)), ("mangrove_swamp", (106, 112, 58)),
    ("jungle", (89, 168, 48)), ("bamboo_jungle", (89, 168, 48)),
    ("dark_forest", (80, 114, 31)), ("forest", (121, 192, 90)),
    ("birch_forest", (137, 199, 90)), ("taiga", (134, 169, 102)),
    ("old_growth", (129, 160, 95)), ("savanna", (189, 178, 95)),
    ("badlands", (144, 129, 77)), ("desert", (181, 169, 92)),
    ("snow", (128, 180, 151)), ("frozen", (128, 180, 151)), ("ice_spikes", (128, 180, 151)),
    ("meadow", (132, 204, 94)), ("cherry_grove", (181, 210, 119)),
    ("lush_caves", (107, 191, 69)), ("plains", (145, 189, 89)),
]

BIOME_FOLIAGE_COLORS: List[Tuple[str, Tuple[int, int, int]]] = [
    ("swamp", (96, 123, 67)), ("mangrove_swamp", (96, 123, 67)),
    ("jungle", (48, 116, 33)), ("bamboo_jungle", (48, 116, 33)),
    ("dark_forest", (59, 81, 26)), ("forest", (89, 160, 49)),
    ("birch_forest", (128, 167, 85)), ("taiga", (104, 143, 89)),
    ("old_growth", (96, 128, 80)), ("savanna", (172, 156, 68)),
    ("badlands", (121, 105, 53)), ("desert", (151, 139, 70)),
    ("snow", (96, 145, 117)), ("frozen", (96, 145, 117)), ("ice_spikes", (96, 145, 117)),
    ("meadow", (92, 169, 57)), ("cherry_grove", (184, 126, 141)),
    ("lush_caves", (82, 165, 54)), ("plains", (119, 171, 47)),
]

BIOME_WATER_COLORS: List[Tuple[str, Tuple[int, int, int]]] = [
    ("swamp", (97, 123, 100)), ("mangrove_swamp", (58, 91, 71)),
    ("warm_ocean", (67, 213, 238)), ("lukewarm_ocean", (69, 173, 242)),
    ("cold_ocean", (61, 87, 214)), ("frozen_ocean", (57, 56, 201)),
    ("river", (62, 118, 216)), ("frozen_river", (57, 56, 201)),
    ("ocean", (63, 118, 228)),
]


def shade(color: Tuple[int, int, int], y: int, relief: float = 0.0) -> Tuple[int, int, int]:
    # Height plus hillshade relief. The relief term is calculated from neighbor elevations.
    factor = 0.82 + max(0, min(320, y + 64)) / 1300.0 + relief
    factor = max(0.55, min(1.35, factor))
    return tuple(max(0, min(255, int(c * factor))) for c in color)


def block_color(name: str) -> Tuple[int, int, int]:
    n = name.split(":", 1)[-1]
    for needle, color in COLOR_RULES:
        if needle in n:
            return color
    h = hashlib.blake2b(n.encode("utf-8"), digest_size=3).digest()
    return (80 + h[0] // 3, 80 + h[1] // 3, 80 + h[2] // 3)


def biome_match_color(biome: str, rules: List[Tuple[str, Tuple[int, int, int]]], fallback: Tuple[int, int, int]) -> Tuple[int, int, int]:
    b = biome.split(":", 1)[-1]
    for needle, color in rules:
        if needle in b:
            return color
    return fallback


def blend_color(a: Tuple[int, int, int], b: Tuple[int, int, int], amount: float) -> Tuple[int, int, int]:
    return tuple(max(0, min(255, int(a[i] * (1.0 - amount) + b[i] * amount))) for i in range(3))


def biome_tinted_color(block_name: str, base: Tuple[int, int, int], biome: str) -> Tuple[int, int, int]:
    n = block_name.split(":", 1)[-1]
    if not biome:
        return base
    if "water" in n:
        tint = biome_match_color(biome, BIOME_WATER_COLORS, base)
        return blend_color(base, tint, 0.42)
    if "grass_block" in n or n in {"grass", "short_grass", "fern", "tall_grass", "large_fern", "vine"}:
        tint = biome_match_color(biome, BIOME_GRASS_COLORS, (145, 189, 89))
        return blend_color(base, tint, 0.48)
    if "leaves" in n:
        if "spruce" in n or "birch" in n:
            return base
        tint = biome_match_color(biome, BIOME_FOLIAGE_COLORS, (119, 171, 47))
        return blend_color(base, tint, 0.45)
    return base


def block_alpha(block_name: str) -> int:
    n = block_name.split(":", 1)[-1]
    if "water" in n:
        return 175
    if "glass" in n or "ice" in n:
        return 210
    return 255


class NBTReader:
    def __init__(self, data: bytes):
        self.data = data
        self.i = 0

    def read(self, n: int) -> bytes:
        out = self.data[self.i:self.i + n]
        if len(out) != n:
            raise EOFError("Unexpected end of NBT data")
        self.i += n
        return out

    def u8(self) -> int: return self.read(1)[0]
    def i8(self) -> int: return struct.unpack(">b", self.read(1))[0]
    def i16(self) -> int: return struct.unpack(">h", self.read(2))[0]
    def i32(self) -> int: return struct.unpack(">i", self.read(4))[0]
    def i64(self) -> int: return struct.unpack(">q", self.read(8))[0]
    def f32(self) -> float: return struct.unpack(">f", self.read(4))[0]
    def f64(self) -> float: return struct.unpack(">d", self.read(8))[0]

    def string(self) -> str:
        n = self.i16()
        return self.read(n).decode("utf-8", errors="replace")

    def parse(self) -> Any:
        tag = self.u8()
        if tag == 0:
            return None
        _name = self.string()
        return self.payload(tag)

    def payload(self, tag: int) -> Any:
        if tag == 0: return None
        if tag == 1: return self.i8()
        if tag == 2: return self.i16()
        if tag == 3: return self.i32()
        if tag == 4: return self.i64()
        if tag == 5: return self.f32()
        if tag == 6: return self.f64()
        if tag == 7:
            n = self.i32()
            return self.read(n)
        if tag == 8:
            return self.string()
        if tag == 9:
            inner = self.u8()
            n = self.i32()
            return [self.payload(inner) for _ in range(n)]
        if tag == 10:
            d: Dict[str, Any] = {}
            while True:
                inner = self.u8()
                if inner == 0:
                    break
                name = self.string()
                d[name] = self.payload(inner)
            return d
        if tag == 11:
            n = self.i32()
            return [self.i32() for _ in range(n)]
        if tag == 12:
            n = self.i32()
            return [self.i64() for _ in range(n)]
        raise ValueError(f"Unsupported NBT tag {tag}")


def decompress_chunk(raw: bytes) -> Optional[Dict[str, Any]]:
    if len(raw) < 5:
        return None
    length = struct.unpack(">I", raw[:4])[0]
    if length <= 1 or length + 4 > len(raw):
        return None
    compression = raw[4]
    payload = raw[5:4 + length]
    try:
        if compression == 1:
            data = gzip.decompress(payload)
        elif compression == 2:
            data = zlib.decompress(payload)
        elif compression == 3:
            data = payload
        else:
            return None
        return NBTReader(data).parse()
    except Exception:
        return None


def resolve_world_root(path: Path) -> Path:
    p = path.resolve()
    curr = p
    for _ in range(5):
        if (curr / "level.dat").exists():
            return curr
        if curr.parent == curr:
            break
        curr = curr.parent
    return p


def get_dimension_region_dir(world: Path, dimension: str) -> Path:
    candidates: List[Path] = []
    if dimension == "nether":
        candidates = [
            world / "DIM-1" / "region",
            world / "dimensions" / "minecraft" / "the_nether" / "region",
            world / "dimensions" / "minecraft" / "nether" / "region",
            world / "dimensions" / "the_nether" / "region",
            world / "dimensions" / "nether" / "region",
        ]
    elif dimension == "end":
        candidates = [
            world / "DIM1" / "region",
            world / "dimensions" / "minecraft" / "the_end" / "region",
            world / "dimensions" / "minecraft" / "end" / "region",
            world / "dimensions" / "the_end" / "region",
            world / "dimensions" / "end" / "region",
        ]
    else:  # overworld
        candidates = [
            world / "region",
            world / "dimensions" / "minecraft" / "overworld" / "region",
            world / "dimensions" / "overworld" / "region",
        ]
        if world.name == "overworld" and (world / "region").exists():
            candidates.insert(0, world / "region")
        elif world.name == "region" and any(world.glob("*.mca")):
            candidates.insert(0, world)

    for c in candidates:
        if c.exists() and c.is_dir():
            return c

    if dimension == "nether":
        return world / "DIM-1" / "region"
    elif dimension == "end":
        return world / "DIM1" / "region"
    return world / "region"


def get_region_file(world: Path, dimension: str, rx: int, rz: int) -> Path:
    base = get_dimension_region_dir(world, dimension)
    return base / f"r.{rx}.{rz}.mca"


def list_regions(world: Path, dimension: str) -> List[Dict[str, int]]:
    base = get_dimension_region_dir(world, dimension)
    if not base.exists() or not base.is_dir():
        return []
    out = []
    pat = re.compile(r"^r\.(-?\d+)\.(-?\d+)\.mca$")
    for p in base.iterdir():
        m = pat.match(p.name)
        if m:
            out.append({"rx": int(m.group(1)), "rz": int(m.group(2))})
    out.sort(key=lambda r: (r["rz"], r["rx"]))
    return out


def connected_region_area(regions: List[Dict[str, int]]) -> List[Dict[str, int]]:
    if not regions:
        return []
    all_regions = {(r["rx"], r["rz"]) for r in regions}
    start = (0, 0) if (0, 0) in all_regions else min(
        all_regions,
        key=lambda p: (p[0] * p[0] + p[1] * p[1], abs(p[1]), abs(p[0])),
    )
    seen = {start}
    stack = [start]
    while stack:
        rx, rz = stack.pop()
        for nx in range(rx - 1, rx + 2):
            for nz in range(rz - 1, rz + 2):
                if (nx, nz) == (rx, rz):
                    continue
                p = (nx, nz)
                if p in all_regions and p not in seen:
                    seen.add(p)
                    stack.append(p)
    out = [{"rx": rx, "rz": rz} for rx, rz in seen]
    out.sort(key=lambda r: (r["rz"], r["rx"]))
    return out


def region_chunk_offsets(data: bytes) -> List[Tuple[int, int]]:
    offsets = []
    for i in range(1024):
        o = data[i * 4:i * 4 + 4]
        sector = (o[0] << 16) | (o[1] << 8) | o[2]
        count = o[3]
        offsets.append((sector, count))
    return offsets


def bits_needed(palette_len: int) -> int:
    return max(4, (palette_len - 1).bit_length())


def palette_bits_needed(palette_len: int, minimum: int = 1) -> int:
    return max(minimum, (palette_len - 1).bit_length())


def read_packed_compact(data: List[int], index: int, bits: int) -> int:
    if not data:
        return 0
    values_per_long = max(1, 64 // bits)
    long_index = index // values_per_long
    if long_index >= len(data):
        return 0
    start = (index % values_per_long) * bits
    val = data[long_index]
    if val < 0:
        val += 1 << 64
    return (val >> start) & ((1 << bits) - 1)


def read_packed_legacy(data: List[int], index: int, bits: int) -> int:
    if not data:
        return 0
    bit_index = index * bits
    long_index = bit_index >> 6
    start = bit_index & 63
    if long_index >= len(data):
        return 0
    val = data[long_index]
    if val < 0:
        val += 1 << 64
    out = val >> start
    spill = start + bits - 64
    if spill > 0 and long_index + 1 < len(data):
        nxt = data[long_index + 1]
        if nxt < 0:
            nxt += 1 << 64
        out |= nxt << (bits - spill)
    return out & ((1 << bits) - 1)


def read_block_state(data: List[int], index: int, bits: int) -> int:
    if not data:
        return 0
    compact_len = math.ceil(4096 / max(1, 64 // bits))
    legacy_len = math.ceil(4096 * bits / 64)
    if len(data) == compact_len:
        return read_packed_compact(data, index, bits)
    if len(data) == legacy_len:
        return read_packed_legacy(data, index, bits)
    # Prefer the modern non-crossing layout, but fall back to the old layout
    # for odd worlds/modded saves whose section data length does not match.
    pi = read_packed_compact(data, index, bits)
    if pi:
        return pi
    return read_packed_legacy(data, index, bits)


def heightmap_bits(data_len: int) -> int:
    for bits in range(1, 33):
        values_per_long = max(1, 64 // bits)
        if math.ceil(256 / values_per_long) == data_len:
            return bits
    return 9


def read_heightmap(data: Any) -> Optional[List[int]]:
    if not isinstance(data, list) or not data:
        return None
    bits = heightmap_bits(len(data))
    return [read_packed_compact(data, i, bits) for i in range(256)]


def chunk_heightmap(level: Dict[str, Any]) -> Optional[List[int]]:
    maps = level.get("Heightmaps")
    if not isinstance(maps, dict):
        return None
    for name in ("WORLD_SURFACE", "MOTION_BLOCKING", "OCEAN_FLOOR"):
        values = read_heightmap(maps.get(name))
        if values:
            return values
    return None


def old_biome_name(value: Any) -> str:
    old_names = {
        0: "minecraft:ocean", 1: "minecraft:plains", 2: "minecraft:desert", 3: "minecraft:mountains",
        4: "minecraft:forest", 5: "minecraft:taiga", 6: "minecraft:swamp", 7: "minecraft:river",
        10: "minecraft:frozen_ocean", 11: "minecraft:frozen_river", 12: "minecraft:snowy_plains",
        14: "minecraft:mushroom_fields", 16: "minecraft:beach", 17: "minecraft:desert_hills",
        18: "minecraft:wooded_hills", 21: "minecraft:jungle", 22: "minecraft:jungle_hills",
        27: "minecraft:birch_forest", 29: "minecraft:dark_forest", 32: "minecraft:savanna",
        35: "minecraft:badlands", 37: "minecraft:wooded_badlands",
    }
    if isinstance(value, str):
        return value
    if isinstance(value, int):
        return old_names.get(value, "minecraft:plains")
    return "minecraft:plains"


def extract_block_name(entry: Any) -> str:
    if isinstance(entry, str):
        return entry
    if isinstance(entry, dict):
        if "Name" in entry and isinstance(entry["Name"], str):
            return entry["Name"]
        if "id" in entry and isinstance(entry["id"], str):
            return entry["id"]
        if "" in entry and isinstance(entry[""], str):
            return entry[""]
        if "name" in entry and isinstance(entry["name"], str):
            return entry["name"]
        for v in entry.values():
            if isinstance(v, str) and (":" in v or v in AIR_BLOCKS):
                return v
    return "minecraft:air"


def extract_biome_name(entry: Any) -> str:
    if isinstance(entry, str):
        return entry
    if isinstance(entry, dict):
        if "Name" in entry and isinstance(entry["Name"], str):
            return entry["Name"]
        if "id" in entry and isinstance(entry["id"], str):
            return entry["id"]
        if "" in entry and isinstance(entry[""], str):
            return entry[""]
        if "name" in entry and isinstance(entry["name"], str):
            return entry["name"]
        for v in entry.values():
            if isinstance(v, str) and ":" in v:
                return v
    return "minecraft:plains"


def section_biome_at(section: Dict[str, Any], x: int, y: int, z: int) -> Optional[str]:
    biomes = section.get("biomes")
    if not isinstance(biomes, dict):
        return None
    palette = biomes.get("palette")
    if not isinstance(palette, list) or not palette:
        return None
    bx = max(0, min(3, x // 4))
    by = max(0, min(3, y // 4))
    bz = max(0, min(3, z // 4))
    idx = (by * 4 + bz) * 4 + bx
    pdata = biomes.get("data") or []
    pi = read_block_state(pdata, idx, palette_bits_needed(len(palette), 1)) if pdata else 0
    if pi >= len(palette):
        pi = 0
    return extract_biome_name(palette[pi])


def level_biome_at(level: Dict[str, Any], x: int, z: int) -> str:
    biomes = level.get("Biomes")
    if isinstance(biomes, list):
        if len(biomes) >= 256:
            return old_biome_name(biomes[z * 16 + x])
        if len(biomes) >= 64:
            return old_biome_name(biomes[(z // 4) * 4 + (x // 4)])
    if isinstance(biomes, (bytes, bytearray)) and len(biomes) >= 256:
        return old_biome_name(biomes[z * 16 + x])
    return "minecraft:plains"


def old_block_name(block_id: int) -> str:
    names = {
        2: "minecraft:grass_block", 8: "minecraft:water", 9: "minecraft:water",
        18: "minecraft:oak_leaves", 78: "minecraft:snow", 79: "minecraft:ice",
    }
    return names.get(block_id, f"minecraft:legacy_{block_id}")


def old_block_id(section: Dict[str, Any], x: int, y: int, z: int) -> int:
    blocks = section.get("Blocks")
    if not isinstance(blocks, (bytes, bytearray)):
        return 0
    idx = (y * 16 + z) * 16 + x
    if idx >= len(blocks):
        return 0
    bid = blocks[idx]
    add = section.get("Add")
    if isinstance(add, (bytes, bytearray)):
        ai = idx >> 1
        if ai < len(add):
            nib = (add[ai] >> 4) if (idx & 1) else (add[ai] & 0xF)
            bid |= nib << 8
    return bid


def section_y(sec: Dict[str, Any]) -> int:
    y = sec.get("Y", 0)
    if isinstance(y, int):
        return y
    return 0


def surface_from_chunk(root: Dict[str, Any]) -> Tuple[List[Tuple[int, int, int, int]], List[int]]:
    level = root.get("Level", root)
    sections = level.get("sections", level.get("Sections", []))
    if not isinstance(sections, list):
        sections = []
    sections = [s for s in sections if isinstance(s, dict)]
    sections.sort(key=section_y, reverse=True)
    pixels: List[Tuple[int, int, int, int]] = [(0, 0, 0, 0)] * 256
    surface_heights: List[int] = [-9999] * 256

    modern_sections = []
    old_sections = []
    for s in sections:
        bs = s.get("block_states")
        palette = None
        pdata: List[int] = []
        if isinstance(bs, dict):
            palette = bs.get("palette")
            pdata = bs.get("data") or []
        elif "Palette" in s:
            palette = s.get("Palette")
            pdata = s.get("BlockStates") or []
        elif "palette" in s:
            palette = s.get("palette")
            pdata = s.get("data") or []

        if isinstance(palette, list) and palette:
            names = [extract_block_name(entry) for entry in palette]
            if all(name in SKIP_TOP_BLOCKS for name in names):
                continue
            colors = [block_color(name) if name not in SKIP_TOP_BLOCKS else None for name in names]
            modern_sections.append((s, palette, pdata, bits_needed(len(palette)), names, colors))
        elif isinstance(s.get("Blocks"), (bytes, bytearray)):
            old_sections.append(s)

    for z in range(16):
        for x in range(16):
            found = False
            for s, palette, pdata, bits, names, colors in modern_sections:
                sy = section_y(s)
                for y in range(15, -1, -1):
                    idx = (y * 16 + z) * 16 + x
                    pi = read_block_state(pdata, idx, bits) if pdata else 0
                    if pi >= len(palette):
                        continue
                    color = colors[pi]
                    if color:
                        wy = sy * 16 + y
                        biome = section_biome_at(s, x, y, z) or level_biome_at(level, x, z)
                        pixels[z * 16 + x] = (*biome_tinted_color(names[pi], color, biome), block_alpha(names[pi]))
                        surface_heights[z * 16 + x] = wy
                        found = True
                        break
                if found:
                    break
            if found:
                continue
            for s in old_sections:
                sy = section_y(s)
                for y in range(15, -1, -1):
                    bid = old_block_id(s, x, y, z)
                    if bid != 0:
                        wy = sy * 16 + y
                        base = OLD_ID_COLORS.get(bid, (130, 130, 130))
                        name = old_block_name(bid)
                        biome = level_biome_at(level, x, z)
                        pixels[z * 16 + x] = (*biome_tinted_color(name, base, biome), block_alpha(name))
                        surface_heights[z * 16 + x] = wy
                        found = True
                        break
                if found:
                    break
    return pixels, surface_heights


def hillshade_relief(heights: List[int], x: int, z: int) -> float:
    i = z * 512 + x
    h = heights[i]
    if h <= -9999:
        return 0.0
    west = heights[i - 1] if x > 0 and heights[i - 1] > -9999 else h
    east = heights[i + 1] if x < 511 and heights[i + 1] > -9999 else h
    north = heights[i - 512] if z > 0 and heights[i - 512] > -9999 else h
    south = heights[i + 512] if z < 511 and heights[i + 512] > -9999 else h
    relief = ((west - east) + (north - south)) * 0.035
    return max(-0.28, min(0.28, relief))


def render_region(world: Path, dimension: str, rx: int, rz: int) -> Image.Image:
    img = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
    p = get_region_file(world, dimension, rx, rz)
    if not p.exists():
        return img
    data = p.read_bytes()
    if len(data) < 8192:
        return img
    offsets = region_chunk_offsets(data)
    base_pixels: List[Tuple[int, int, int, int]] = [(0, 0, 0, 0)] * (512 * 512)
    heights: List[int] = [-9999] * (512 * 512)
    for local_z in range(32):
        for local_x in range(32):
            sector, count = offsets[local_x + local_z * 32]
            if sector == 0 or count == 0:
                continue
            start = sector * 4096
            end = start + count * 4096
            if end > len(data) or start + 5 > len(data):
                continue
            chunk = decompress_chunk(data[start:end])
            if not chunk:
                continue
            try:
                surf, surf_heights = surface_from_chunk(chunk)
            except Exception:
                continue
            ox = local_x * 16
            oz = local_z * 16
            for z in range(16):
                row = z * 16
                for x in range(16):
                    c = surf[row + x]
                    if c[3]:
                        world_x = ox + x
                        world_z = oz + z
                        idx = world_z * 512 + world_x
                        base_pixels[idx] = c
                        heights[idx] = surf_heights[row + x]
    final_pixels: List[Tuple[int, int, int, int]] = [(0, 0, 0, 0)] * (512 * 512)
    for z in range(512):
        row = z * 512
        for x in range(512):
            idx = row + x
            c = base_pixels[idx]
            if c[3]:
                final_pixels[idx] = (*shade(c[:3], heights[idx], hillshade_relief(heights, x, z)), c[3])
    img.putdata(final_pixels)
    return img


def render_region_png(world: Path, dimension: str, rx: int, rz: int) -> bytes:
    img = render_region(world, dimension, rx, rz)
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=False, compress_level=1)
    return buf.getvalue()


def get_render_pool() -> ProcessPoolExecutor:
    global RENDER_POOL
    with RENDER_POOL_LOCK:
        if RENDER_POOL is None:
            RENDER_POOL = ProcessPoolExecutor(max_workers=RENDER_WORKERS)
        return RENDER_POOL


def shutdown_render_pool() -> None:
    global RENDER_POOL
    with RENDER_POOL_LOCK:
        pool = RENDER_POOL
        RENDER_POOL = None
    if pool is not None:
        pool.shutdown(wait=False, cancel_futures=True)


atexit.register(shutdown_render_pool)


def world_cache_id(world: Path) -> str:
    return hashlib.sha1(str(world.resolve()).encode("utf-8", errors="replace")).hexdigest()[:16]


def tile_cache_path(world: Path, dimension: str, rx: int, rz: int) -> Path:
    return CACHE_ROOT / world_cache_id(world) / CACHE_VERSION / dimension / f"r.{rx}.{rz}.png"


def tile_cache_is_fresh(world: Path, dimension: str, rx: int, rz: int) -> bool:
    src = get_region_file(world, dimension, rx, rz)
    out = tile_cache_path(world, dimension, rx, rz)
    return out.exists() and src.exists() and out.stat().st_mtime >= src.stat().st_mtime


def region_present_chunks(world: Path, dimension: str, rx: int, rz: int) -> List[int]:
    p = get_region_file(world, dimension, rx, rz)
    if not p.exists():
        return []
    try:
        with p.open("rb") as f:
            header = f.read(4096)
    except OSError:
        return []
    if len(header) < 4096:
        return []
    chunks = []
    for i in range(1024):
        o = header[i * 4:i * 4 + 4]
        sector = (o[0] << 16) | (o[1] << 8) | o[2]
        count = o[3]
        if sector and count:
            chunks.append(i)
    return chunks


def rendered_chunks_from_tile(tile: Path) -> Optional[List[int]]:
    try:
        with Image.open(tile) as img:
            alpha = img.convert("RGBA").getchannel("A")
            w, h = alpha.size
            if w <= 0 or h <= 0:
                return []
            chunk_w = w / 32
            chunk_h = h / 32
            chunks = []
            for local_z in range(32):
                for local_x in range(32):
                    left = int(round(local_x * chunk_w))
                    top = int(round(local_z * chunk_h))
                    right = int(round((local_x + 1) * chunk_w))
                    bottom = int(round((local_z + 1) * chunk_h))
                    if right <= left or bottom <= top:
                        continue
                    extrema = alpha.crop((left, top, right, bottom)).getextrema()
                    if extrema and extrema[1] > 0:
                        chunks.append(local_x + local_z * 32)
            return chunks
    except Exception:
        return None


def rendered_chunks_from_region(world: Path, dimension: str, rx: int, rz: int) -> List[int]:
    p = get_region_file(world, dimension, rx, rz)
    if not p.exists():
        return []
    try:
        data = p.read_bytes()
    except OSError:
        return []
    if len(data) < 8192:
        return []
    chunks = []
    offsets = region_chunk_offsets(data)
    for local_z in range(32):
        for local_x in range(32):
            sector, count = offsets[local_x + local_z * 32]
            if sector == 0 or count == 0:
                continue
            start = sector * 4096
            end = start + count * 4096
            if end > len(data) or start + 5 > len(data):
                continue
            chunk = decompress_chunk(data[start:end])
            if not chunk:
                continue
            try:
                surf, _surf_heights = surface_from_chunk(chunk)
            except Exception:
                continue
            if any(c[3] for c in surf):
                chunks.append(local_x + local_z * 32)
    return chunks


def region_rendered_chunks(world: Path, dimension: str, rx: int, rz: int) -> List[int]:
    tile = tile_cache_path(world, dimension, rx, rz)
    if tile_cache_is_fresh(world, dimension, rx, rz):
        chunks = rendered_chunks_from_tile(tile)
        if chunks is not None:
            return chunks
    return rendered_chunks_from_region(world, dimension, rx, rz)


def chunk_cache_status(world: Path, dimension: str, regions: List[Dict[str, int]]) -> Dict[str, Any]:
    out = []
    cached_chunks = 0
    new_chunks = 0
    for r in regions:
        status = "cached" if tile_cache_is_fresh(world, dimension, r["rx"], r["rz"]) else "new"
        if status == "cached":
            chunks = rendered_chunks_from_tile(tile_cache_path(world, dimension, r["rx"], r["rz"]))
            if chunks is None:
                chunks = region_present_chunks(world, dimension, r["rx"], r["rz"])
        else:
            chunks = region_present_chunks(world, dimension, r["rx"], r["rz"])
        if not chunks:
            continue
        if status == "cached":
            cached_chunks += len(chunks)
        else:
            new_chunks += len(chunks)
        out.append({"rx": r["rx"], "rz": r["rz"], "status": status, "chunks": chunks})
    return {
        "regions": out,
        "cachedChunks": cached_chunks,
        "newChunks": new_chunks,
        "totalChunks": cached_chunks + new_chunks,
    }


def clear_tile_cache(world: Path, dimension: Optional[str] = None) -> int:
    base = CACHE_ROOT / world_cache_id(world) / CACHE_VERSION
    target = base / dimension if dimension else base
    try:
        resolved = target.resolve()
        root = CACHE_ROOT.resolve()
        if root not in resolved.parents and resolved != root:
            return 0
        if not resolved.exists():
            return 0
        count = sum(1 for p in resolved.rglob("*.png") if p.is_file())
        shutil.rmtree(resolved)
        return count
    finally:
        with TILE_LOCKS_LOCK:
            TILE_LOCKS.clear()


def get_tile(world: Path, dimension: str, rx: int, rz: int) -> Path:
    src = get_region_file(world, dimension, rx, rz)
    out = tile_cache_path(world, dimension, rx, rz)
    out.parent.mkdir(parents=True, exist_ok=True)
    key = str(out)
    with TILE_LOCKS_LOCK:
        lock = TILE_LOCKS.setdefault(key, threading.Lock())
    with lock:
        if tile_cache_is_fresh(world, dimension, rx, rz):
            return out
        try:
            data = get_render_pool().submit(render_region_png, world, dimension, rx, rz).result()
        except Exception:
            data = render_region_png(world, dimension, rx, rz)
        tmp = out.with_suffix(".tmp.png")
        tmp.write_bytes(data)
        tmp.replace(out)
        return out


def prefetch_tiles(world: Path, dimension: str, regions: List[Dict[str, int]]) -> None:
    ordered = sort_regions_center_out(regions)
    workers = max(1, min(PREFETCH_WORKERS, len(ordered) or 1))

    def render_one(region: Dict[str, int]) -> None:
        with WORLD_LOCK:
            if WORLD_PATH != world:
                return
        get_tile(world, dimension, region["rx"], region["rz"])

    with ThreadPoolExecutor(max_workers=workers) as executor:
        futures = [executor.submit(render_one, r) for r in ordered]
        for future in as_completed(futures):
            with WORLD_LOCK:
                if WORLD_PATH != world:
                    for pending in futures:
                        pending.cancel()
                    return
            try:
                future.result()
            except Exception:
                continue


def sort_regions_center_out(regions: List[Dict[str, int]]) -> List[Dict[str, int]]:
    def ring_key(r: Dict[str, int]) -> Tuple[int, int, int, int, int]:
        rx = r["rx"]
        rz = r["rz"]
        ring = max(abs(rx), abs(rz))
        if ring == 0:
            return (0, 0, 0, 0, 0)
        if rz == -ring:
            side, offset = 0, rx + ring
        elif rx == ring:
            side, offset = 1, rz + ring
        elif rz == ring:
            side, offset = 2, ring - rx
        else:
            side, offset = 3, ring - rz
        return (ring, side, offset, rz, rx)

    return sorted(
        regions,
        key=ring_key,
    )


def start_prefetch(world: Path, dimension: str, regions: List[Dict[str, int]]) -> bool:
    key = f"{world_cache_id(world)}:{dimension}"
    with PREFETCH_LOCK:
        existing = PREFETCH_THREADS.get(key)
        if existing and existing.is_alive():
            return False
        thread = threading.Thread(
            target=prefetch_tiles,
            args=(world, dimension, list(regions)),
            name=f"prefetch-{dimension}",
            daemon=True,
        )
        PREFETCH_THREADS[key] = thread
        thread.start()
        return True


def export_map_png(world: Path, dimension: str, scale: int = 1) -> Tuple[bytes, str]:
    scale = max(1, min(scale, 4))
    regions = connected_region_area(list_regions(world, dimension))
    if not regions:
        img = Image.new("RGBA", (1, 1), (0, 0, 0, 0))
        buf = io.BytesIO()
        img.save(buf, "PNG", optimize=False, compress_level=1)
        return buf.getvalue(), f"{world.name}-{dimension}-empty.png"
    minx, maxx = min(r["rx"] for r in regions), max(r["rx"] for r in regions)
    minz, maxz = min(r["rz"] for r in regions), max(r["rz"] for r in regions)
    width = (maxx - minx + 1) * 512
    height = (maxz - minz + 1) * 512
    img = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    for r in sort_regions_center_out(regions):
        tile_path = get_tile(world, dimension, r["rx"], r["rz"])
        try:
            with Image.open(tile_path) as tile:
                img.alpha_composite(tile.convert("RGBA"), ((r["rx"] - minx) * 512, (r["rz"] - minz) * 512))
        except Exception:
            continue
    if scale > 1:
        img = img.resize((width * scale, height * scale), Image.Resampling.NEAREST)
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=False, compress_level=1)
    safe_name = re.sub(r"[^A-Za-z0-9._-]+", "_", world.name).strip("_") or "world"
    return buf.getvalue(), f"{safe_name}-{dimension}-map-{scale}x.png"


IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".webp", ".bmp"}
XAERO_NATIVE_EXTS = {".xwmc", ".outdated"}


def parse_input_paths(raw: str) -> List[Path]:
    """Parse single or multiple paths separated by semicolon, comma, pipe, or newline."""
    delimiters = [";", "\n", "|", ","]
    parts = [raw]
    for d in delimiters:
        new_parts = []
        for p in parts:
            new_parts.extend(p.split(d))
        parts = new_parts
    out: List[Path] = []
    for part in parts:
        clean = part.strip().strip("\"'").strip()
        if not clean:
            continue
        p = Path(clean).expanduser().resolve()
        if p.exists() and p not in out:
            out.append(p)
    return out


def prepared_xaero_path(path: Path) -> Path:
    if path.is_file() and path.suffix.lower() == ".zip":
        key = hashlib.sha1(f"{path.resolve()}:{path.stat().st_mtime_ns}".encode("utf-8", errors="replace")).hexdigest()[:16]
        out = CACHE_ROOT / "xaero_imports" / key
        marker = out / ".extracted"
        if not marker.exists():
            out.mkdir(parents=True, exist_ok=True)
            with zipfile.ZipFile(path) as zf:
                for info in zf.infolist():
                    name = info.filename.replace("\\", "/")
                    if info.is_dir() or name.startswith("/") or ".." in Path(name).parts:
                        continue
                    suffix = Path(name).suffix.lower()
                    if suffix in IMAGE_EXTS or suffix == ".xwmc" or name.endswith("region.xaero") or name.endswith("cache.xaero"):
                        zf.extract(info, out)
            marker.write_text(str(path), encoding="utf-8")
        return out
    return path


def coordinate_from_path(path: Path) -> Optional[Tuple[int, int]]:
    stem = path.stem
    m = re.search(r"(-?\d+)[_.,\s](-?\d+)$", stem)
    if m:
        return int(m.group(1)), int(m.group(2))
    nums = [int(n) for n in re.findall(r"-?\d+", stem)]
    if len(nums) >= 2:
        return nums[-2], nums[-1]
    text = " ".join(path.parts[-3:])
    nums2 = [int(n) for n in re.findall(r"(?<![A-Za-z0-9])-?\d+(?![A-Za-z0-9])", text)]
    if len(nums2) >= 2:
        return nums2[-2], nums2[-1]
    return None


def xaero_dimension_from_path(path: Path) -> str:
    parts = [p.lower() for p in path.parts]
    for p in parts:
        if p == "dim-1" or "dim%-1" in p or p == "nether":
            return "nether"
        if p == "dim1" or "dim%1" in p or p == "end" or p == "the_end":
            return "end"
        if p == "null" or p == "dim0" or p == "overworld":
            return "overworld"
    return "overworld"


def extract_source_info(path: Path, root_path: Path) -> Tuple[str, str, str]:
    parts = list(path.parts)
    server_part = ""
    mw_part = ""
    for part in parts:
        lp = part.lower()
        if "multiplayer" in lp or "singleplayer" in lp:
            server_part = part
        if "mw$" in lp:
            mw_part = part
    if server_part and mw_part:
        clean_srv = server_part.replace("Multiplayer_", "").replace("Singleplayer_", "")
        name = f"{clean_srv} ({mw_part})"
        source_key = f"{server_part}/{mw_part}"
    elif server_part:
        clean_srv = server_part.replace("Multiplayer_", "").replace("Singleplayer_", "")
        name = clean_srv
        source_key = server_part
    elif mw_part:
        name = mw_part
        source_key = mw_part
    else:
        try:
            rel = path.relative_to(root_path)
            name = rel.parts[0] if len(rel.parts) > 1 else root_path.name
        except Exception:
            name = path.parent.name
        source_key = name
    source_id = hashlib.sha1(source_key.encode("utf-8", errors="replace")).hexdigest()[:12]
    return source_id, name, str(path.parent)


def read_be_i32(data: bytes, pos: int) -> Tuple[int, int]:
    if pos + 4 > len(data):
        raise ValueError("Unexpected end of Xaero cache")
    return struct.unpack(">i", data[pos:pos + 4])[0], pos + 4


def read_be_u32(data: bytes, pos: int) -> Tuple[int, int]:
    if pos + 4 > len(data):
        raise ValueError("Unexpected end of Xaero cache")
    return struct.unpack(">I", data[pos:pos + 4])[0], pos + 4


def skip_xaero_biome_palette(data: bytes, pos: int) -> int:
    count, pos = read_be_u32(data, pos)
    for _ in range(count):
        if pos + 3 > len(data):
            raise ValueError("Unexpected end of Xaero biome palette")
        name_len = struct.unpack(">H", data[pos + 1:pos + 3])[0]
        pos += 3 + name_len
        if pos > len(data):
            raise ValueError("Unexpected end of Xaero biome name")
    return pos


def skip_xaero_biome_index_storage(data: bytes, pos: int, major: int) -> int:
    if major < 19:
        return pos
    palette_size, pos = read_be_i32(data, pos)
    if palette_size <= 0:
        return pos
    for _ in range(palette_size):
        element, pos = read_be_i32(data, pos)
        if element != -1:
            if pos + 2 > len(data):
                raise ValueError("Unexpected end of Xaero biome counts")
            pos += 2
    if major == 19:
        return pos + 1024 * 8
    if pos >= len(data):
        raise ValueError("Unexpected end of Xaero biome data flag")
    has_data = data[pos] == 1
    pos += 1
    if has_data:
        pos += 1024 * 8
    if pos > len(data):
        raise ValueError("Unexpected end of Xaero biome data")
    return pos


def read_java_utf(data: bytes, pos: int) -> Tuple[str, int]:
    if pos + 2 > len(data):
        raise ValueError("Unexpected end of Xaero UTF")
    size = struct.unpack(">H", data[pos:pos + 2])[0]
    pos += 2
    if pos + size > len(data):
        raise ValueError("Unexpected end of Xaero UTF payload")
    return data[pos:pos + size].decode("utf-8", errors="replace"), pos + size


def read_xaero_nbt(data: bytes, pos: int) -> Tuple[Dict[str, Any], int]:
    reader = NBTReader(data[pos:])
    parsed = reader.parse()
    return parsed if isinstance(parsed, dict) else {}, pos + reader.i


def xaero_grade_surface_colors(img: Image.Image) -> Image.Image:
    raw = bytearray(img.tobytes("raw", "RGBA"))
    for i in range(0, len(raw), 4):
        r, g, b = raw[i], raw[i + 1], raw[i + 2]
        if g >= 45 and g >= r + 8 and b > r + 10 and b <= g + 18:
            raw[i + 1] = min(255, int(g * 1.08))
            raw[i + 2] = min(b, int(g * 0.68))
    return Image.frombytes("RGBA", img.size, bytes(raw))


def xaero_block_color(name: str, biome: Optional[str], overlays: List[str]) -> Tuple[int, int, int, int]:
    lname = (name or "").lower()
    lbiome = (biome or "").lower()
    if any("water" in o.lower() for o in overlays) or "water" in lname:
        return (48, 91, 148, 255)
    if "lava" in lname:
        return (215, 89, 36, 255)
    if "snow" in lname:
        return (232, 237, 226, 255)
    if "ice" in lname or "frozen" in lbiome:
        return (130, 157, 214, 255)
    if "sand" in lname or "beach" in lbiome:
        return (194, 181, 116, 255)
    if "terracotta" in lname or "badlands" in lbiome:
        return (177, 100, 59, 255)
    if "stone" in lname or "deepslate" in lname or "andesite" in lname or "tuff" in lname:
        return (104, 108, 105, 255)
    if "gravel" in lname or "clay" in lname:
        return (126, 134, 130, 255)
    if "dirt" in lname or "mud" in lname or "podzol" in lname:
        return (116, 91, 58, 255)
    if "log" in lname or "planks" in lname or "wood" in lname:
        return (122, 91, 50, 255)
    if "netherrack" in lname or "crimson" in lname:
        return (112, 45, 48, 255)
    if "warped" in lname:
        return (45, 116, 103, 255)
    if "flower" in lname or "poppy" in lname or "dandelion" in lname:
        return (112, 146, 64, 255)
    if "leaves" in lname or "grass" in lname or "fern" in lname or "bush" in lname or "moss" in lname:
        if "snowy" in lbiome or "taiga" in lbiome:
            return (86, 132, 76, 255)
        if "jungle" in lbiome:
            return (70, 151, 61, 255)
        return (82, 143, 67, 255)
    return (118, 129, 86, 255)


def xaero_color_patch(raw: bytes) -> Image.Image:
    if len(raw) != 64 * 64 * 4:
        raise ValueError("Unsupported Xaero texture size")
    arr = Image.frombytes("RGBA", (64, 64), raw)
    _a, r, g, b = arr.split()
    return xaero_grade_surface_colors(Image.merge("RGBA", (r, g, b, Image.new("L", (64, 64), 255))))


def skip_xaero_overlay(data: bytes, pos: int, major: int, old_biome_format: bool) -> Tuple[int, Optional[str]]:
    params, pos = read_be_i32(data, pos)
    name = "minecraft:water" if not (params & 1) else None
    if params & 1:
        if params & 1024:
            tag, pos = read_xaero_nbt(data, pos)
            name = str(tag.get("Name", "")) if tag else name
        else:
            _, pos = read_be_i32(data, pos)
    if major < 1 and params & 2:
        _, pos = read_be_i32(data, pos)
    overlay_biome_type = ((params >> 8) & 3) if old_biome_format else 0
    if overlay_biome_type == 2 or (params & 4):
        _, pos = read_be_i32(data, pos)
    if major < 8 and params & 8:
        _, pos = read_be_i32(data, pos)
    return pos, name


def parse_xaero_region_pixel(
    data: bytes,
    pos: int,
    first_params: Optional[int],
    major: int,
    minor: int,
    compatibility_biomes: bool,
    block_palette: List[str],
    biome_palette: List[str],
) -> Tuple[int, Optional[Tuple[str, Optional[str], List[str]]]]:
    if first_params is None:
        params, pos = read_be_i32(data, pos)
    else:
        params = first_params
    if params == -1:
        return pos, None
    block_name = "minecraft:grass_block"
    if params & 1:
        if params & 2097152:
            tag, pos = read_xaero_nbt(data, pos)
            block_name = str(tag.get("Name", "minecraft:stone"))
            block_palette.append(block_name)
        else:
            palette_index, pos = read_be_i32(data, pos)
            if 0 <= palette_index < len(block_palette):
                block_name = block_palette[palette_index]
    if params & 64:
        pos += 1
    if major >= 4 and params & 16777216:
        pos += 1
    old_biome_format = major < 5 or (minor <= 2 and not compatibility_biomes)
    overlays: List[str] = []
    if params & 2:
        if pos >= len(data):
            raise ValueError("Unexpected end of Xaero overlay count")
        overlay_count = data[pos]
        pos += 1
        for _ in range(overlay_count):
            pos, overlay_name = skip_xaero_overlay(data, pos, major, old_biome_format)
            if overlay_name:
                overlays.append(overlay_name)
    overlay_biome_type = ((params >> 2) & 3) if old_biome_format else 0
    if overlay_biome_type == 3:
        _, pos = read_be_i32(data, pos)
    biome_name: Optional[str] = None
    if overlay_biome_type or (params & 1048576):
        if major < 4:
            if pos >= len(data):
                raise ValueError("Unexpected end of Xaero biome")
            biome_id = data[pos]
            pos += 1
            if major >= 3 and biome_id >= 255:
                _, pos = read_be_i32(data, pos)
        elif params & 4194304:
            if params & 8388608:
                _, pos = read_be_i32(data, pos)
            else:
                biome_name, pos = read_java_utf(data, pos)
                biome_palette.append(biome_name)
        else:
            biome_index, pos = read_be_i32(data, pos)
            if 0 <= biome_index < len(biome_palette):
                biome_name = biome_palette[biome_index]
    if major == 2 and params & 16:
        pos += 1
    return pos, (block_name, biome_name, overlays)


def shade_xaero_fallback(img: Image.Image) -> Image.Image:
    src = img.convert("RGBA")
    pixels = src.load()
    out = Image.new("RGBA", src.size, (0, 0, 0, 0))
    dst = out.load()
    width, height = src.size
    for z in range(height):
        for x in range(width):
            r, g, b, a = pixels[x, z]
            if not a:
                continue
            left = pixels[x - 1, z] if x > 0 else (r, g, b, a)
            up = pixels[x, z - 1] if z > 0 else (r, g, b, a)
            right = pixels[x + 1, z] if x + 1 < width else (r, g, b, a)
            down = pixels[x, z + 1] if z + 1 < height else (r, g, b, a)
            lum = 0.299 * r + 0.587 * g + 0.114 * b
            lu = 0.299 * up[0] + 0.587 * up[1] + 0.114 * up[2]
            ll = 0.299 * left[0] + 0.587 * left[1] + 0.114 * left[2]
            lr = 0.299 * right[0] + 0.587 * right[1] + 0.114 * right[2]
            ld = 0.299 * down[0] + 0.587 * down[1] + 0.114 * down[2]
            edge = min(28, (abs(lum - lu) + abs(lum - ll) + abs(lum - lr) + abs(lum - ld)) * 0.08)
            directional = max(-18, min(18, (lu + ll - lr - ld) * 0.045))
            factor = max(0.72, min(1.18, 1 + (directional - edge * 0.35) / 100))
            dst[x, z] = (
                max(0, min(255, int(r * factor))),
                max(0, min(255, int(g * factor))),
                max(0, min(255, int(b * factor))),
                a,
            )
    return out


def render_xaero_region_tile(path: Path, shade: bool = True) -> Image.Image:
    with zipfile.ZipFile(path) as zf:
        data = zf.read("region.xaero")
    pos = 0
    if not data or data[pos] != 0xFF:
        raise ValueError("Unsupported Xaero region header")
    pos += 1
    version, pos = read_be_u32(data, pos)
    major = version & 0xFFFF
    minor = (version >> 16) & 0xFFFF
    compatibility_biomes = False
    if minor == 2 and major >= 5:
        compatibility_biomes = data[pos] == 1
        pos += 1
    tile = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
    px = tile.load()
    block_palette: List[str] = []
    biome_palette: List[str] = []
    while pos < len(data):
        chunk_id = data[pos]
        pos += 1
        if chunk_id == 0xFF:
            break
        chunk_x = chunk_id >> 4
        chunk_z = chunk_id & 0x0F
        if chunk_x >= 8 or chunk_z >= 8:
            break
        for tile_x in range(4):
            for tile_z in range(4):
                first_params, pos = read_be_i32(data, pos)
                if first_params == -1:
                    continue
                for local_x in range(16):
                    for local_z in range(16):
                        pos, pixel = parse_xaero_region_pixel(
                            data,
                            pos,
                            first_params if local_x == 0 and local_z == 0 else None,
                            major,
                            minor,
                            compatibility_biomes,
                            block_palette,
                            biome_palette,
                        )
                        if pixel:
                            block_name, biome_name, overlays = pixel
                            x = chunk_x * 64 + tile_x * 16 + local_x
                            z = chunk_z * 64 + tile_z * 16 + local_z
                            px[x, z] = xaero_block_color(block_name, biome_name, overlays)
                if major >= 4:
                    pos += 1
                if major >= 6:
                    pos += 4
                    if major >= 7:
                        pos += 1
    tile = xaero_grade_surface_colors(tile)
    return shade_xaero_fallback(tile) if shade else tile


def render_xaero_xwmc_tile(path: Path) -> Image.Image:
    with zipfile.ZipFile(path) as zf:
        data = zf.read("cache.xaero")
    version, _ = read_be_u32(data, 0)
    major = version & 0xFFFF
    minor = version >> 16
    sentinel = -1
    for i in range(24, min(len(data), 4096)):
        if data[i] == 0xFF:
            sentinel = i
            break
    if sentinel < 0:
        raise ValueError("No Xaero cache header marker found")
    pos = sentinel + 1
    try:
        pos = skip_xaero_biome_palette(data, pos)
    except Exception:
        pos = sentinel + 5

    tile = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
    while pos < len(data):
        subtile_id = data[pos]
        pos += 1
        if subtile_id == 0xFF:
            break
        try:
            if major == 6:
                _unused, pos = read_be_i32(data, pos)
            passes = 4 if major < 3 else 1
            patch = None
            for pass_index in range(passes):
                if major > 1:
                    if pos >= len(data):
                        raise ValueError("Unexpected end of Xaero texture flag")
                    pos += 1
                _color_format, pos = read_be_i32(data, pos)
                length, pos = read_be_i32(data, pos)
                if length < 0 or pos + length > len(data):
                    raise ValueError("Invalid Xaero texture length")
                raw = data[pos:pos + length]
                pos += length
                if pass_index == 0 and length == 64 * 64 * 4:
                    patch = xaero_color_patch(raw)
            if major >= 14:
                if pos >= len(data):
                    raise ValueError("Unexpected end of Xaero light flag")
                pos += 1
            elif major > 2:
                extra_len, pos = read_be_i32(data, pos)
                if extra_len > 0:
                    pos += extra_len
            if major >= 13:
                long_count = 1024 if minor else 586
                pos += long_count * 8
                if major >= 17:
                    pos += long_count * 8
                if pos > len(data):
                    raise ValueError("Unexpected end of Xaero height data")
                pos = skip_xaero_biome_index_storage(data, pos, major)
                if major == 16:
                    pos += 64 * 8
            if patch:
                x = (subtile_id >> 4) * 64
                z = (subtile_id & 0x0F) * 64
                if x < 512 and z < 512:
                    tile.alpha_composite(patch, (x, z))
        except Exception:
            break
    return tile


def transparent_xaero_tile_path() -> Path:
    out = CACHE_ROOT / "xaero_native_tiles" / "transparent-512.png"
    if not out.exists():
        out.parent.mkdir(parents=True, exist_ok=True)
        Image.new("RGBA", (512, 512), (0, 0, 0, 0)).save(out, "PNG", optimize=False, compress_level=1)
    return out


def render_combined_xaero_tile(
    dimension: str,
    rx: int,
    rz: int,
    mode: str = "combined",
    shade: bool = True,
    active_source_ids: Optional[set[str]] = None,
) -> Path:
    mode = mode if mode in {"combined", "cache", "fallback", "none"} else "combined"
    if mode == "none":
        return transparent_xaero_tile_path()

    layers = XAERO_TILES_MAP.get((dimension, rx, rz), [])
    if active_source_ids is not None:
        layers = [l for l in layers if l["source_id"] in active_source_ids]

    if not layers:
        return transparent_xaero_tile_path()

    # Build deterministic cache key from all layer paths and mtimes
    key_parts = [f"xwmc-v8-{mode}-shade-{int(shade)}", f"dim-{dimension}:{rx},{rz}"]
    newest_source = 0.0
    for l in sorted(layers, key=lambda x: x["source_id"]):
        s_mtime = l.get("mtime", 0.0)
        newest_source = max(newest_source, s_mtime)
        key_parts.append(f"{l['source_id']}:{l.get('xwmc')}:{l.get('zip')}:{l.get('image')}:{s_mtime}")

    key_hash = hashlib.sha1(":".join(key_parts).encode("utf-8", errors="replace")).hexdigest()[:18]
    out = CACHE_ROOT / "xaero_native_tiles" / f"{key_hash}.png"

    if out.exists() and out.stat().st_mtime >= newest_source:
        return out

    out.parent.mkdir(parents=True, exist_ok=True)
    composite = Image.new("RGBA", (512, 512), (0, 0, 0, 0))

    # Sort layers by mtime ascending (oldest first, newest on top)
    sorted_layers = sorted(layers, key=lambda l: l.get("mtime", 0.0))
    for l in sorted_layers:
        try:
            if l.get("image"):
                with Image.open(l["image"]) as img:
                    composite.alpha_composite(img.convert("RGBA").resize((512, 512), Image.Resampling.NEAREST))
                continue

            layer_img = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
            if mode in {"combined", "fallback"} and l.get("zip"):
                try:
                    layer_img = render_xaero_region_tile(Path(l["zip"]), shade)
                except Exception:
                    pass
            if mode in {"combined", "cache"} and l.get("xwmc"):
                try:
                    cached = render_xaero_xwmc_tile(Path(l["xwmc"]))
                    layer_img.alpha_composite(cached)
                except Exception:
                    pass
            composite.alpha_composite(layer_img)
        except Exception:
            continue

    tmp = out.with_suffix(".tmp.png")
    composite.save(tmp, "PNG", optimize=False, compress_level=1)
    tmp.replace(out)
    return out


def scan_xaero_maps(paths: List[Path]) -> Optional[Dict[str, Any]]:
    global XAERO_PATHS, XAERO_SOURCES, XAERO_TILES_MAP, XAERO_ENABLED_SOURCES, XAERO_TILES
    if not paths:
        return None

    raw_files: List[Tuple[Path, Path]] = []  # (file_path, root_source_path)
    for p in paths:
        root = prepared_xaero_path(p)
        if root.is_file():
            raw_files.append((root, root))
        elif root.is_dir():
            for f in root.rglob("*"):
                if f.is_file():
                    raw_files.append((f, root))

    if not raw_files:
        return None

    # Group files into sources and layer mapping
    source_catalog: Dict[str, Dict[str, Any]] = {}
    tiles_map: Dict[Tuple[str, int, int], Dict[str, Dict[str, Any]]] = {}  # (dim, rx, rz) -> { source_id: layer_dict }

    for f, root in raw_files:
        parts_lower = [part.lower() for part in f.parts]
        if "caves" in parts_lower:
            continue
        suffix = f.suffix.lower()
        if suffix not in IMAGE_EXTS and suffix != ".xwmc" and suffix != ".zip":
            continue

        coord = coordinate_from_path(f)
        if coord is None:
            continue
        rx, rz = coord
        dim = xaero_dimension_from_path(f)
        source_id, source_name, source_folder = extract_source_info(f, root)

        if source_id not in source_catalog:
            source_catalog[source_id] = {
                "id": source_id,
                "name": source_name,
                "path": source_folder,
                "regions": set(),
                "dimensions": set(),
                "enabled": True,
            }
        source_catalog[source_id]["regions"].add((dim, rx, rz))
        source_catalog[source_id]["dimensions"].add(dim)

        key = (dim, rx, rz)
        if key not in tiles_map:
            tiles_map[key] = {}
        if source_id not in tiles_map[key]:
            tiles_map[key][source_id] = {
                "source_id": source_id,
                "source_name": source_name,
                "mtime": f.stat().st_mtime,
                "dimension": dim,
                "rx": rx,
                "rz": rz,
            }

        layer = tiles_map[key][source_id]
        layer["mtime"] = max(layer["mtime"], f.stat().st_mtime)

        if suffix in IMAGE_EXTS:
            layer["image"] = str(f)
        elif suffix == ".xwmc":
            layer["xwmc"] = str(f)
        elif suffix == ".zip":
            layer["zip"] = str(f)

    if not tiles_map:
        return None

    # Convert to flattened XAERO_TILES_MAP: (dim, rx, rz) -> list of layers
    final_tiles_map: Dict[Tuple[str, int, int], List[Dict[str, Any]]] = {}
    tiles_list: List[Dict[str, Any]] = []

    for (dim, rx, rz), src_dict in tiles_map.items():
        layers = list(src_dict.values())
        final_tiles_map[(dim, rx, rz)] = layers
        tiles_list.append({
            "rx": rx,
            "rz": rz,
            "dimension": dim,
            "layersCount": len(layers),
            "sources": [l["source_name"] for l in layers],
            "kind": "xaero_combined" if len(layers) > 1 else ("xwmc" if layers[0].get("xwmc") else "xaero_region"),
            "width": 512,
            "height": 512,
        })

    sources_list = []
    for s_id, s_data in sorted(source_catalog.items(), key=lambda x: x[1]["name"]):
        sources_list.append({
            "id": s_id,
            "name": s_data["name"],
            "path": s_data["path"],
            "regionCount": len(s_data["regions"]),
            "dimensions": sorted(list(s_data["dimensions"])),
            "enabled": True,
        })

    XAERO_PATHS = paths
    XAERO_SOURCES = sources_list
    XAERO_TILES_MAP = final_tiles_map
    XAERO_ENABLED_SOURCES = {s["id"] for s in sources_list}
    XAERO_TILES = tiles_list

    dims = {
        "overworld": sum(1 for (d, _, _) in final_tiles_map.keys() if d == "overworld"),
        "nether": sum(1 for (d, _, _) in final_tiles_map.keys() if d == "nether"),
        "end": sum(1 for (d, _, _) in final_tiles_map.keys() if d == "end"),
    }

    total_unique = len(final_tiles_map)
    combined_name = f"Combined Xaero Maps ({len(sources_list)} sources)" if len(sources_list) > 1 else sources_list[0]["name"]

    return {
        "path": "; ".join(str(p) for p in paths),
        "name": combined_name,
        "valid": True,
        "type": "xaero",
        "combined": len(sources_list) > 1,
        "sources": sources_list,
        "dimensions": dims,
        "totalRegions": total_unique,
    }


def xaero_bounds(tiles: List[Dict[str, Any]]) -> Dict[str, int]:
    if not tiles:
        return {"minRx": 0, "maxRx": 0, "minRz": 0, "maxRz": 0}
    return {
        "minRx": min(t["rx"] for t in tiles),
        "maxRx": max(t["rx"] for t in tiles),
        "minRz": min(t["rz"] for t in tiles),
        "maxRz": max(t["rz"] for t in tiles),
    }


def xaero_tile_at(dimension: str, rx: int, rz: int, mode: str = "combined", shade: bool = True) -> Optional[Path]:
    return render_combined_xaero_tile(dimension, rx, rz, mode, shade, XAERO_ENABLED_SOURCES)


def export_xaero_png(dimension: str = "overworld", scale: int = 1) -> Tuple[bytes, str]:
    scale = max(1, min(scale, 4))
    tiles = [t for t in XAERO_TILES if t.get("dimension", "overworld") == dimension]
    if not tiles:
        img = Image.new("RGBA", (1, 1), (0, 0, 0, 0))
        buf = io.BytesIO()
        img.save(buf, "PNG", optimize=False, compress_level=1)
        return buf.getvalue(), "xaero-empty.png"
    bounds = xaero_bounds(tiles)
    tile_size = 512
    width = (bounds["maxRx"] - bounds["minRx"] + 1) * tile_size
    height = (bounds["maxRz"] - bounds["minRz"] + 1) * tile_size
    img = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    for t in tiles:
        rx, rz = t["rx"], t["rz"]
        try:
            tile_path = render_combined_xaero_tile(dimension, rx, rz, "combined", True, XAERO_ENABLED_SOURCES)
            with Image.open(tile_path) as tile:
                x = (rx - bounds["minRx"]) * tile_size
                z = (rz - bounds["minRz"]) * tile_size
                img.alpha_composite(tile.convert("RGBA"), (x, z))
        except Exception:
            continue
    if scale > 1:
        img = img.resize((width * scale, height * scale), Image.Resampling.NEAREST)
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=False, compress_level=1)
    return buf.getvalue(), f"xaero-combined-{dimension}-map-{scale}x.png"


def export_merged_xaero_zip() -> Tuple[bytes, str]:
    """Export a unified merged Xaero World Map zip archive ready for Minecraft."""
    buf = io.BytesIO()
    dim_folder_map = {
        "overworld": "null",
        "nether": "DIM-1",
        "end": "DIM1",
    }
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("server_config.txt", "server_teleport:false\n")
        for dim, folder in dim_folder_map.items():
            zf.writestr(f"{folder}/dimension_config.txt", "dim_teleport:false\n")
            dim_tiles = [k for k in XAERO_TILES_MAP.keys() if k[0] == dim]
            for (_, rx, rz) in dim_tiles:
                layers = XAERO_TILES_MAP.get((dim, rx, rz), [])
                active_layers = [l for l in layers if l["source_id"] in XAERO_ENABLED_SOURCES]
                if not active_layers:
                    continue
                # If single layer has zip, copy it
                best_zip = next((l["zip"] for l in reversed(active_layers) if l.get("zip")), None)
                if best_zip and Path(best_zip).exists():
                    zf.write(best_zip, f"{folder}/mw$combined/{rx}_{rz}.zip")
                best_xwmc = next((l["xwmc"] for l in reversed(active_layers) if l.get("xwmc")), None)
                if best_xwmc and Path(best_xwmc).exists():
                    zf.write(best_xwmc, f"{folder}/mw$combined/cache_1/{rx}_{rz}.xwmc")
    return buf.getvalue(), "combined-xaero-world-map.zip"


def detect_world(path: Path) -> Dict[str, Any]:
    world = resolve_world_root(path)
    dims = {}
    for dim in ("overworld", "nether", "end"):
        regs = list_regions(world, dim)
        dims[dim] = len(regs)
    return {
        "path": str(world),
        "name": world.name,
        "type": "world",
        "valid": (world / "level.dat").exists() or any(dims.values()),
        "dimensions": dims,
    }


def json_response(handler: BaseHTTPRequestHandler, payload: Any, status: int = 200):
    body = json.dumps(payload).encode("utf-8")
    handler.send_response(status)
    handler.send_header("Content-Type", "application/json; charset=utf-8")
    handler.send_header("Content-Length", str(len(body)))
    handler.send_header("Cache-Control", "no-store")
    handler.end_headers()
    handler.wfile.write(body)


def parse_query(path: str) -> Tuple[str, Dict[str, List[str]]]:
    u = urllib.parse.urlparse(path)
    return u.path, urllib.parse.parse_qs(u.query)


def restart_app(server: ThreadingHTTPServer) -> bool:
    global RESTARTING
    with RESTART_LOCK:
        if RESTARTING:
            return False
        RESTARTING = True

    def worker() -> None:
        time.sleep(0.4)
        server.shutdown()
        time.sleep(0.6)
        bat = APP_DIR / "run_windows.bat"
        try:
            subprocess.Popen(
                ["cmd", "/c", "start", "", str(bat)],
                cwd=str(APP_DIR),
                creationflags=getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0),
            )
        except Exception as exc:
            print(f"Failed to restart with {bat}: {exc}", file=sys.stderr)

    threading.Thread(target=worker, name="restart-app", daemon=False).start()
    return True


class ViewerServer(ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, request: Any, client_address: Any) -> None:
        exc_type, _, _ = sys.exc_info()
        if exc_type in (ConnectionResetError, ConnectionAbortedError, BrokenPipeError, KeyboardInterrupt):
            return
        super().handle_error(request, client_address)


class Handler(BaseHTTPRequestHandler):
    server_version = "MCWorldViewer/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:
        return

    def do_GET(self):
        global WORLD_PATH, WORLD_SOURCE, XAERO_PATH, XAERO_PATHS, XAERO_TILES, XAERO_SOURCES, XAERO_ENABLED_SOURCES
        path, qs = parse_query(self.path)
        try:
            if path == "/api/status":
                with WORLD_LOCK:
                    if WORLD_SOURCE == "xaero" and XAERO_PATHS:
                        dims = {
                            "overworld": sum(1 for (d, _, _) in XAERO_TILES_MAP.keys() if d == "overworld"),
                            "nether": sum(1 for (d, _, _) in XAERO_TILES_MAP.keys() if d == "nether"),
                            "end": sum(1 for (d, _, _) in XAERO_TILES_MAP.keys() if d == "end"),
                        }
                        info = {
                            "path": "; ".join(str(p) for p in XAERO_PATHS),
                            "name": f"Combined Xaero Maps ({len(XAERO_SOURCES)} sources)" if len(XAERO_SOURCES) > 1 else (XAERO_SOURCES[0]["name"] if XAERO_SOURCES else "Xaero Map"),
                            "type": "xaero",
                            "combined": len(XAERO_SOURCES) > 1,
                            "valid": True,
                            "sources": XAERO_SOURCES,
                            "dimensions": dims,
                            "totalRegions": len(XAERO_TILES_MAP),
                        }
                    else:
                        info = detect_world(WORLD_PATH) if WORLD_PATH else None
                return json_response(self, {"world": info})

            if path == "/api/restart":
                started = restart_app(self.server)
                return json_response(self, {"restarting": True, "started": started})

            if path == "/api/open":
                raw = qs.get("path", [""])[0]
                parsed_paths = parse_input_paths(raw)
                if not parsed_paths:
                    return json_response(self, {"error": "Folder or file path does not exist."}, 400)

                # Check if it's a single standard Minecraft Java world save
                if len(parsed_paths) == 1 and parsed_paths[0].is_dir():
                    info = detect_world(parsed_paths[0])
                    if info["valid"]:
                        with WORLD_LOCK:
                            WORLD_PATH = Path(info["path"])
                            WORLD_SOURCE = "world"
                            XAERO_PATH = None
                            XAERO_PATHS = []
                            XAERO_TILES = []
                            XAERO_SOURCES = []
                            XAERO_TILES_MAP = {}
                            XAERO_ENABLED_SOURCES = set()
                        return json_response(self, {"world": info})

                # Scan as single or combined Xaero maps / image sources
                xaero_info = scan_xaero_maps(parsed_paths)
                if not xaero_info:
                    return json_response(self, {"error": "Path is not a Minecraft save or readable Xaero map/image source."}, 400)

                with WORLD_LOCK:
                    WORLD_PATH = None
                    WORLD_SOURCE = "xaero"
                    XAERO_PATH = parsed_paths[0]
                    XAERO_PATHS = parsed_paths

                info = {k: v for k, v in xaero_info.items() if k != "tiles"}
                return json_response(self, {"world": info})

            if path == "/api/xaero/sources":
                with WORLD_LOCK:
                    return json_response(self, {
                        "sources": XAERO_SOURCES,
                        "enabled": list(XAERO_ENABLED_SOURCES),
                    })

            if path == "/api/xaero/toggle-source":
                source_id = qs.get("id", [""])[0]
                enabled = qs.get("enabled", ["1"])[0] not in {"0", "false", "False"}
                with WORLD_LOCK:
                    if enabled:
                        XAERO_ENABLED_SOURCES.add(source_id)
                    else:
                        XAERO_ENABLED_SOURCES.discard(source_id)
                    for s in XAERO_SOURCES:
                        if s["id"] == source_id:
                            s["enabled"] = enabled
                    # Recalculate dimensions for active sources
                    active_dims = {"overworld": 0, "nether": 0, "end": 0}
                    for (d, rx, rz), layers in XAERO_TILES_MAP.items():
                        if any(l["source_id"] in XAERO_ENABLED_SOURCES for l in layers):
                            if d in active_dims:
                                active_dims[d] += 1
                return json_response(self, {
                    "sources": XAERO_SOURCES,
                    "enabled": list(XAERO_ENABLED_SOURCES),
                    "dimensions": active_dims,
                })

            if path == "/api/xaero/set-sources":
                ids_str = qs.get("ids", [""])[0]
                active_ids = set(filter(None, ids_str.split(","))) if ids_str else set()
                with WORLD_LOCK:
                    XAERO_ENABLED_SOURCES = active_ids
                    for s in XAERO_SOURCES:
                        s["enabled"] = s["id"] in active_ids
                    active_dims = {"overworld": 0, "nether": 0, "end": 0}
                    for (d, rx, rz), layers in XAERO_TILES_MAP.items():
                        if any(l["source_id"] in XAERO_ENABLED_SOURCES for l in layers):
                            if d in active_dims:
                                active_dims[d] += 1
                return json_response(self, {
                    "sources": XAERO_SOURCES,
                    "enabled": list(XAERO_ENABLED_SOURCES),
                    "dimensions": active_dims,
                })

            if path == "/api/xaero/export-merged":
                with WORLD_LOCK:
                    source = WORLD_SOURCE
                if source != "xaero":
                    return json_response(self, {"error": "No Xaero map loaded."}, 400)
                data, filename = export_merged_xaero_zip()
                self.send_response(200)
                self.send_header("Content-Type", "application/zip")
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Content-Disposition", f'attachment; filename="{filename}"')
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(data)
                return

            if path == "/api/regions":
                dim = qs.get("dimension", ["overworld"])[0]
                with WORLD_LOCK:
                    world = WORLD_PATH
                    source = WORLD_SOURCE
                    if source == "xaero":
                        active_regs = []
                        for (d, rx, rz), layers in XAERO_TILES_MAP.items():
                            if d == dim and (not XAERO_ENABLED_SOURCES or any(l["source_id"] in XAERO_ENABLED_SOURCES for l in layers)):
                                active_regs.append({"rx": rx, "rz": rz})
                        bounds = xaero_bounds(active_regs)
                        return json_response(self, {
                            "regions": active_regs,
                            "totalRegions": len(active_regs),
                            "source": "xaero",
                            "bounds": bounds,
                        })

                if not world:
                    return json_response(self, {"error": "No world folder selected."}, 400)
                all_regs = list_regions(world, dim)
                regs = connected_region_area(all_regs)
                if regs:
                    minx, maxx = min(r["rx"] for r in regs), max(r["rx"] for r in regs)
                    minz, maxz = min(r["rz"] for r in regs), max(r["rz"] for r in regs)
                else:
                    minx = maxx = minz = maxz = 0
                return json_response(self, {
                    "regions": regs,
                    "totalRegions": len(all_regs),
                    "bounds": {"minRx": minx, "maxRx": maxx, "minRz": minz, "maxRz": maxz},
                })

            if path == "/api/prefetch":
                dim = qs.get("dimension", ["overworld"])[0]
                with WORLD_LOCK:
                    world = WORLD_PATH
                    source = WORLD_SOURCE
                    if source == "xaero":
                        active_count = sum(
                            1 for (d, _, _), layers in XAERO_TILES_MAP.items()
                            if d == dim and (not XAERO_ENABLED_SOURCES or any(l["source_id"] in XAERO_ENABLED_SOURCES for l in layers))
                        )
                        return json_response(self, {"started": False, "regions": active_count, "source": "xaero"})
                if not world:
                    return json_response(self, {"error": "No world folder selected."}, 400)
                regs = connected_region_area(list_regions(world, dim))
                started = start_prefetch(world, dim, regs)
                return json_response(self, {"started": started, "regions": len(regs)})

            if path == "/api/chunk-cache-status":
                dim = qs.get("dimension", ["overworld"])[0]
                with WORLD_LOCK:
                    world = WORLD_PATH
                    source = WORLD_SOURCE
                    if source == "xaero":
                        active_regs = [
                            {"rx": rx, "rz": rz, "status": "cached", "chunks": list(range(1024))}
                            for (d, rx, rz), layers in XAERO_TILES_MAP.items()
                            if d == dim and (not XAERO_ENABLED_SOURCES or any(l["source_id"] in XAERO_ENABLED_SOURCES for l in layers))
                        ]
                        total = len(active_regs) * 1024
                        return json_response(self, {"regions": active_regs, "cachedChunks": total, "newChunks": 0, "totalChunks": total, "source": "xaero"})
                if not world:
                    return json_response(self, {"error": "No world folder selected."}, 400)
                regs = connected_region_area(list_regions(world, dim))
                return json_response(self, chunk_cache_status(world, dim, regs))

            if path == "/api/clear-cache":
                dim = qs.get("dimension", ["overworld"])[0]
                all_dims = qs.get("all", ["0"])[0] in {"1", "true", "yes"}
                with WORLD_LOCK:
                    world = WORLD_PATH
                    source = WORLD_SOURCE
                if source == "xaero":
                    return json_response(self, {"deleted": 0, "dimension": dim, "source": "xaero"})
                if not world:
                    return json_response(self, {"error": "No world folder selected."}, 400)
                deleted = clear_tile_cache(world, None if all_dims else dim)
                return json_response(self, {"deleted": deleted, "dimension": None if all_dims else dim})

            if path == "/api/export":
                dim = qs.get("dimension", ["overworld"])[0]
                try:
                    scale = int(qs.get("scale", ["1"])[0])
                except ValueError:
                    scale = 1
                with WORLD_LOCK:
                    world = WORLD_PATH
                    source = WORLD_SOURCE
                if not world:
                    if source == "xaero":
                        data, filename = export_xaero_png(dim, scale)
                    else:
                        self.send_error(400, "No world selected")
                        return
                else:
                    data, filename = export_map_png(world, dim, scale)
                self.send_response(200)
                self.send_header("Content-Type", "image/png")
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Content-Disposition", f'attachment; filename="{filename}"')
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(data)
                return

            if path == "/api/tile":
                dim = qs.get("dimension", ["overworld"])[0]
                rx = int(qs.get("rx", ["0"])[0])
                rz = int(qs.get("rz", ["0"])[0])
                xaero_mode = qs.get("xaeroMode", ["combined"])[0]
                xaero_shade = qs.get("xaeroShade", ["1"])[0] not in {"0", "false", "False"}
                with WORLD_LOCK:
                    world = WORLD_PATH
                    source = WORLD_SOURCE
                if not world:
                    if source == "xaero":
                        tile = xaero_tile_at(dim, rx, rz, xaero_mode, xaero_shade)
                        if not tile or not tile.exists():
                            self.send_error(404, "Xaero tile not found")
                            return
                    else:
                        self.send_error(400, "No world selected")
                        return
                else:
                    tile = get_tile(world, dim, rx, rz)
                data = tile.read_bytes()
                self.send_response(200)
                ctype = "image/png"
                if tile.suffix.lower() in {".jpg", ".jpeg"}:
                    ctype = "image/jpeg"
                elif tile.suffix.lower() == ".webp":
                    ctype = "image/webp"
                elif tile.suffix.lower() == ".bmp":
                    ctype = "image/bmp"
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Cache-Control", "public, max-age=86400")
                self.end_headers()
                self.wfile.write(data)
                return

            # Static files
            if path == "/":
                target = STATIC_DIR / "index.html"
            else:
                safe = path.lstrip("/").replace("..", "")
                target = STATIC_DIR / safe
            if not target.exists() or not target.is_file():
                self.send_error(404)
                return
            ctype = "text/plain"
            if target.suffix == ".html": ctype = "text/html; charset=utf-8"
            elif target.suffix == ".css": ctype = "text/css; charset=utf-8"
            elif target.suffix == ".js": ctype = "application/javascript; charset=utf-8"
            elif target.suffix == ".png": ctype = "image/png"
            data = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError):
            return
        except KeyboardInterrupt:
            return
        except Exception as exc:
            try:
                json_response(self, {"error": str(exc)}, 500)
            except Exception:
                pass



def find_free_port(start: int = 8765) -> int:
    for port in range(start, start + 100):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            try:
                s.bind(("127.0.0.1", port))
                return port
            except OSError:
                continue
    raise RuntimeError("No free localhost port found")


def main() -> int:
    global WORLD_PATH, RENDER_WORKERS, PREFETCH_WORKERS
    parser = argparse.ArgumentParser(description="Fast local Minecraft Java save viewer")
    parser.add_argument("world", nargs="?", help="Path to a Minecraft Java save folder")
    parser.add_argument("--port", type=int, default=8765, help="Preferred localhost port")
    parser.add_argument("--workers", type=int, default=RENDER_WORKERS, help="Parallel CPU workers for uncached region rendering")
    parser.add_argument("--no-browser", action="store_true", help="Do not open the browser automatically")
    args = parser.parse_args()

    RENDER_WORKERS = max(1, min(args.workers, max(1, os.cpu_count() or 1)))
    PREFETCH_WORKERS = RENDER_WORKERS
    if args.world:
        p = Path(args.world).expanduser().resolve()
        if p.exists() and p.is_dir():
            WORLD_PATH = p
        else:
            print(f"World folder not found: {p}", file=sys.stderr)

    port = find_free_port(args.port)
    server = ViewerServer(("127.0.0.1", port), Handler)
    url = f"http://127.0.0.1:{port}/"
    print(f"Minecraft World Viewer running at {url}")
    print(f"Region render workers: {RENDER_WORKERS}")
    if WORLD_PATH:
        print(f"Loaded world: {WORLD_PATH}")
    else:
        print("No world loaded yet. Paste a save-folder path into the browser UI.")
    if not args.no_browser:
        threading.Timer(0.4, lambda: webbrowser.open(url)).start()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nStopped.")
    finally:
        shutdown_render_pool()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
