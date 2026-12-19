//! Minecraft Java Edition Anvil (.mca) world detection, parsing, rendering, caching, and export.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::imageops::{resize, FilterType};
use image::{Rgba, RgbaImage};
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use walkdir::WalkDir;

use crate::colors::{
    biome_tinted_color, block_alpha, block_color, hillshade_relief, is_air_block,
    is_skip_top_block, old_id_color, shade,
};
use crate::nbt::{decompress_chunk, NbtTag};
use crate::state::{
    alpha_composite_at, atomic_write_bytes, encode_png_fast, file_mtime_secs, normalize_path,
    sha1_hex, AppState, Bounds, RegionCoord, CACHE_VERSION,
};

#[derive(Debug, Clone, Serialize)]
pub struct WorldInfo {
    pub path: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub valid: bool,
    pub dimensions: HashMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkCacheRegion {
    pub rx: i32,
    pub rz: i32,
    pub status: String,
    pub chunks: Vec<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkCacheStatus {
    pub regions: Vec<ChunkCacheRegion>,
    pub cached_chunks: usize,
    pub new_chunks: usize,
    pub total_chunks: usize,
}

pub fn resolve_world_root(path: &Path) -> PathBuf {
    let p = normalize_path(path);
    let mut curr = p.as_path();
    for _ in 0..5 {
        if curr.join("level.dat").exists() {
            return curr.to_path_buf();
        }
        match curr.parent() {
            Some(parent) if parent != curr => curr = parent,
            _ => break,
        }
    }
    p
}

pub fn get_dimension_region_dir(world: &Path, dimension: &str) -> PathBuf {
    let mut candidates: Vec<PathBuf> = match dimension {
        "nether" => vec![
            world.join("DIM-1").join("region"),
            world.join("dimensions").join("minecraft").join("the_nether").join("region"),
            world.join("dimensions").join("minecraft").join("nether").join("region"),
            world.join("dimensions").join("the_nether").join("region"),
            world.join("dimensions").join("nether").join("region"),
        ],
        "end" => vec![
            world.join("DIM1").join("region"),
            world.join("dimensions").join("minecraft").join("the_end").join("region"),
            world.join("dimensions").join("minecraft").join("end").join("region"),
            world.join("dimensions").join("the_end").join("region"),
            world.join("dimensions").join("end").join("region"),
        ],
        _ => {
            let mut list = vec![
                world.join("region"),
                world.join("dimensions").join("minecraft").join("overworld").join("region"),
                world.join("dimensions").join("overworld").join("region"),
            ];
            let name = world.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "overworld" && world.join("region").exists() {
                list.insert(0, world.join("region"));
            } else if name == "region" && has_mca_files(world) {
                list.insert(0, world.to_path_buf());
            }
            list
        }
    };

    for c in candidates.drain(..) {
        if c.exists() && c.is_dir() {
            return c;
        }
    }

    match dimension {
        "nether" => world.join("DIM-1").join("region"),
        "end" => world.join("DIM1").join("region"),
        _ => world.join("region"),
    }
}

fn has_mca_files(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .map(|entries| {
            entries.flatten().any(|e| {
                e.path()
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("mca"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn get_region_file(world: &Path, dimension: &str, rx: i32, rz: i32) -> PathBuf {
    get_dimension_region_dir(world, dimension).join(format!("r.{rx}.{rz}.mca"))
}

pub fn list_regions(world: &Path, dimension: &str) -> Vec<RegionCoord> {
    let base = get_dimension_region_dir(world, dimension);
    if !base.exists() || !base.is_dir() {
        return Vec::new();
    }
    let pat = Regex::new(r"^r\.(-?\d+)\.(-?\d+)\.mca$").expect("valid mca regex");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&base) {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let s = fname.to_string_lossy();
            if let Some(caps) = pat.captures(&s) {
                if let (Ok(rx), Ok(rz)) = (caps[1].parse::<i32>(), caps[2].parse::<i32>()) {
                    out.push(RegionCoord { rx, rz });
                }
            }
        }
    }
    out.sort_by_key(|r| (r.rz, r.rx));
    out
}

pub fn connected_region_area(regions: &[RegionCoord]) -> Vec<RegionCoord> {
    if regions.is_empty() {
        return Vec::new();
    }
    let all: HashSet<(i32, i32)> = regions.iter().map(|r| (r.rx, r.rz)).collect();
    let start = if all.contains(&(0, 0)) {
        (0, 0)
    } else {
        *all.iter()
            .min_by_key(|&&(rx, rz)| {
                let d2 = (rx as i64) * (rx as i64) + (rz as i64) * (rz as i64);
                (d2, rz.abs(), rx.abs())
            })
            .expect("non-empty regions")
    };
    let mut seen = HashSet::new();
    seen.insert(start);
    let mut stack = vec![start];
    while let Some((rx, rz)) = stack.pop() {
        for nx in (rx - 1)..=(rx + 1) {
            for nz in (rz - 1)..=(rz + 1) {
                if (nx, nz) == (rx, rz) {
                    continue;
                }
                let p = (nx, nz);
                if all.contains(&p) && seen.insert(p) {
                    stack.push(p);
                }
            }
        }
    }
    let mut out: Vec<RegionCoord> = seen
        .into_iter()
        .map(|(rx, rz)| RegionCoord { rx, rz })
        .collect();
    out.sort_by_key(|r| (r.rz, r.rx));
    out
}

pub fn sort_regions_center_out(regions: &[RegionCoord]) -> Vec<RegionCoord> {
    let mut out = regions.to_vec();
    out.sort_by_key(|r| {
        let ring = r.rx.abs().max(r.rz.abs());
        if ring == 0 {
            return (0, 0, 0, 0, 0);
        }
        let (side, offset) = if r.rz == -ring {
            (0, r.rx + ring)
        } else if r.rx == ring {
            (1, r.rz + ring)
        } else if r.rz == ring {
            (2, ring - r.rx)
        } else {
            (3, ring - r.rz)
        };
        (ring, side, offset, r.rz, r.rx)
    });
    out
}

pub fn compute_bounds(regions: &[RegionCoord]) -> Bounds {
    if regions.is_empty() {
        return Bounds {
            min_rx: 0,
            max_rx: 0,
            min_rz: 0,
            max_rz: 0,
        };
    }
    let mut min_rx = i32::MAX;
    let mut max_rx = i32::MIN;
    let mut min_rz = i32::MAX;
    let mut max_rz = i32::MIN;
    for r in regions {
        min_rx = min_rx.min(r.rx);
        max_rx = max_rx.max(r.rx);
        min_rz = min_rz.min(r.rz);
        max_rz = max_rz.max(r.rz);
    }
    Bounds {
        min_rx,
        max_rx,
        min_rz,
        max_rz,
    }
}

pub fn detect_world(path: &Path) -> WorldInfo {
    let world = resolve_world_root(path);
    let mut dims = HashMap::new();
    for dim in ["overworld", "nether", "end"] {
        dims.insert(dim.to_string(), list_regions(&world, dim).len());
    }
    let valid = world.join("level.dat").exists() || dims.values().any(|&c| c > 0);
    let name = world
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "world".to_string());
    WorldInfo {
        path: world.to_string_lossy().into_owned(),
        name,
        kind: "world".to_string(),
        valid,
        dimensions: dims,
    }
}

fn region_chunk_offsets(data: &[u8]) -> [(usize, usize); 1024] {
    let mut offsets = [(0usize, 0usize); 1024];
    for i in 0..1024 {
        let base = i * 4;
        let sector = ((data[base] as usize) << 16)
            | ((data[base + 1] as usize) << 8)
            | (data[base + 2] as usize);
        let count = data[base + 3] as usize;
        offsets[i] = (sector, count);
    }
    offsets
}

fn bit_length(n: usize) -> usize {
    if n == 0 {
        0
    } else {
        (usize::BITS - n.leading_zeros()) as usize
    }
}

fn bits_needed(palette_len: usize) -> usize {
    4.max(bit_length(palette_len.saturating_sub(1)))
}

fn palette_bits_needed(palette_len: usize, minimum: usize) -> usize {
    minimum.max(bit_length(palette_len.saturating_sub(1)))
}

fn read_packed_compact(data: &[i64], index: usize, bits: usize) -> usize {
    if data.is_empty() || bits == 0 {
        return 0;
    }
    let values_per_long = (64 / bits).max(1);
    let long_index = index / values_per_long;
    if long_index >= data.len() {
        return 0;
    }
    let start = (index % values_per_long) * bits;
    let val = data[long_index] as u64;
    let mask = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
    ((val >> start) & mask) as usize
}

fn read_packed_legacy(data: &[i64], index: usize, bits: usize) -> usize {
    if data.is_empty() || bits == 0 {
        return 0;
    }
    let bit_index = index * bits;
    let long_index = bit_index >> 6;
    let start = bit_index & 63;
    if long_index >= data.len() {
        return 0;
    }
    let val = data[long_index] as u64;
    let mut out = val >> start;
    if start + bits > 64 && long_index + 1 < data.len() {
        let spill = start + bits - 64;
        let nxt = data[long_index + 1] as u64;
        out |= nxt << (bits - spill);
    }
    let mask = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
    (out & mask) as usize
}

fn read_block_state(data: &[i64], index: usize, bits: usize) -> usize {
    if data.is_empty() {
        return 0;
    }
    let values_per_long = (64 / bits).max(1);
    let compact_len = (4096 + values_per_long - 1) / values_per_long;
    let legacy_len = (4096 * bits + 63) / 64;
    if data.len() == compact_len {
        return read_packed_compact(data, index, bits);
    }
    if data.len() == legacy_len {
        return read_packed_legacy(data, index, bits);
    }
    let pi = read_packed_compact(data, index, bits);
    if pi != 0 {
        return pi;
    }
    read_packed_legacy(data, index, bits)
}

fn old_biome_name_from_id(value: i32) -> &'static str {
    match value {
        0 => "minecraft:ocean",
        1 => "minecraft:plains",
        2 => "minecraft:desert",
        3 => "minecraft:mountains",
        4 => "minecraft:forest",
        5 => "minecraft:taiga",
        6 => "minecraft:swamp",
        7 => "minecraft:river",
        10 => "minecraft:frozen_ocean",
        11 => "minecraft:frozen_river",
        12 => "minecraft:snowy_plains",
        14 => "minecraft:mushroom_fields",
        16 => "minecraft:beach",
        17 => "minecraft:desert_hills",
        18 => "minecraft:wooded_hills",
        21 => "minecraft:jungle",
        22 => "minecraft:jungle_hills",
        27 => "minecraft:birch_forest",
        29 => "minecraft:dark_forest",
        32 => "minecraft:savanna",
        35 => "minecraft:badlands",
        37 => "minecraft:wooded_badlands",
        _ => "minecraft:plains",
    }
}

fn extract_block_name(entry: &NbtTag) -> String {
    if let Some(s) = entry.as_str() {
        return s.to_string();
    }
    if let Some(map) = entry.as_compound() {
        for key in ["Name", "id", "", "name"] {
            if let Some(s) = map.get(key).and_then(NbtTag::as_str) {
                return s.to_string();
            }
        }
        for v in map.values() {
            if let Some(s) = v.as_str() {
                if s.contains(':') || is_air_block(s) {
                    return s.to_string();
                }
            }
        }
    }
    "minecraft:air".to_string()
}

fn extract_biome_name(entry: &NbtTag) -> String {
    if let Some(s) = entry.as_str() {
        return s.to_string();
    }
    if let Some(map) = entry.as_compound() {
        for key in ["Name", "id", "", "name"] {
            if let Some(s) = map.get(key).and_then(NbtTag::as_str) {
                return s.to_string();
            }
        }
        for v in map.values() {
            if let Some(s) = v.as_str() {
                if s.contains(':') {
                    return s.to_string();
                }
            }
        }
    }
    "minecraft:plains".to_string()
}

fn section_biome_at(section: &HashMap<String, NbtTag>, x: usize, y: usize, z: usize) -> Option<String> {
    let biomes = section.get("biomes")?.as_compound()?;
    let palette = biomes.get("palette")?.as_list()?;
    if palette.is_empty() {
        return None;
    }
    let bx = (x / 4).min(3);
    let by = (y / 4).min(3);
    let bz = (z / 4).min(3);
    let idx = (by * 4 + bz) * 4 + bx;
    let pi = if let Some(pdata) = biomes.get("data").and_then(NbtTag::as_long_array) {
        if pdata.is_empty() {
            0
        } else {
            let bits = palette_bits_needed(palette.len(), 1);
            let v = read_block_state(pdata, idx, bits);
            if v >= palette.len() { 0 } else { v }
        }
    } else {
        0
    };
    Some(extract_biome_name(&palette[pi]))
}

fn level_biome_at(level: &HashMap<String, NbtTag>, x: usize, z: usize) -> String {
    if let Some(biomes) = level.get("Biomes") {
        if let Some(arr) = biomes.as_int_array() {
            if arr.len() >= 256 {
                return old_biome_name_from_id(arr[z * 16 + x]).to_string();
            }
            if arr.len() >= 64 {
                return old_biome_name_from_id(arr[(z / 4) * 4 + (x / 4)]).to_string();
            }
        } else if let Some(bytes) = biomes.as_byte_array() {
            if bytes.len() >= 256 {
                return old_biome_name_from_id(bytes[z * 16 + x] as i32).to_string();
            }
        } else if let Some(list) = biomes.as_list() {
            if list.len() >= 256 {
                if let Some(s) = list[z * 16 + x].as_str() {
                    return s.to_string();
                }
                if let Some(id) = list[z * 16 + x].as_i32() {
                    return old_biome_name_from_id(id).to_string();
                }
            } else if list.len() >= 64 {
                let entry = &list[(z / 4) * 4 + (x / 4)];
                if let Some(s) = entry.as_str() {
                    return s.to_string();
                }
                if let Some(id) = entry.as_i32() {
                    return old_biome_name_from_id(id).to_string();
                }
            }
        }
    }
    "minecraft:plains".to_string()
}

fn old_block_name(block_id: u16) -> String {
    match block_id {
        2 => "minecraft:grass_block".to_string(),
        8 | 9 => "minecraft:water".to_string(),
        18 => "minecraft:oak_leaves".to_string(),
        78 => "minecraft:snow".to_string(),
        79 => "minecraft:ice".to_string(),
        _ => format!("minecraft:legacy_{block_id}"),
    }
}

fn old_block_id(section: &HashMap<String, NbtTag>, x: usize, y: usize, z: usize) -> u16 {
    let blocks = match section.get("Blocks").and_then(NbtTag::as_byte_array) {
        Some(b) => b,
        None => return 0,
    };
    let idx = (y * 16 + z) * 16 + x;
    if idx >= blocks.len() {
        return 0;
    }
    let mut bid = blocks[idx] as u16;
    if let Some(add) = section.get("Add").and_then(NbtTag::as_byte_array) {
        let ai = idx >> 1;
        if ai < add.len() {
            let nib = if (idx & 1) != 0 {
                (add[ai] >> 4) as u16
            } else {
                (add[ai] & 0xF) as u16
            };
            bid |= nib << 8;
        }
    }
    bid
}

fn section_y(sec: &HashMap<String, NbtTag>) -> i32 {
    sec.get("Y").and_then(NbtTag::as_i32).unwrap_or(0)
}

struct ModernSection<'a> {
    sec: &'a HashMap<String, NbtTag>,
    sy: i32,
    pdata: &'a [i64],
    bits: usize,
    names: Vec<String>,
    colors: Vec<Option<[u8; 3]>>,
}

pub fn surface_from_chunk(root: &HashMap<String, NbtTag>) -> ([[u8; 4]; 256], [i32; 256]) {
    let level = root
        .get("Level")
        .and_then(NbtTag::as_compound)
        .unwrap_or(root);
    let raw_sections = level
        .get("sections")
        .or_else(|| level.get("Sections"))
        .and_then(NbtTag::as_list)
        .unwrap_or(&[]);

    let mut sections: Vec<&HashMap<String, NbtTag>> = raw_sections
        .iter()
        .filter_map(NbtTag::as_compound)
        .collect();
    sections.sort_by(|a, b| section_y(b).cmp(&section_y(a)));

    let mut pixels = [[0u8; 4]; 256];
    let mut surface_heights = [-9999i32; 256];

    let mut modern_sections: Vec<ModernSection<'_>> = Vec::new();
    let mut old_sections: Vec<&HashMap<String, NbtTag>> = Vec::new();

    for s in sections {
        let (palette, pdata) = if let Some(bs) = s.get("block_states").and_then(NbtTag::as_compound) {
            (
                bs.get("palette").and_then(NbtTag::as_list),
                bs.get("data").and_then(NbtTag::as_long_array).unwrap_or(&[]),
            )
        } else if s.contains_key("Palette") {
            (
                s.get("Palette").and_then(NbtTag::as_list),
                s.get("BlockStates").and_then(NbtTag::as_long_array).unwrap_or(&[]),
            )
        } else if s.contains_key("palette") {
            (
                s.get("palette").and_then(NbtTag::as_list),
                s.get("data").and_then(NbtTag::as_long_array).unwrap_or(&[]),
            )
        } else {
            (None, &[][..])
        };

        if let Some(pal) = palette {
            if !pal.is_empty() {
                let names: Vec<String> = pal.iter().map(extract_block_name).collect();
                if names.iter().all(|n| is_skip_top_block(n)) {
                    continue;
                }
                let colors: Vec<Option<[u8; 3]>> = names
                    .iter()
                    .map(|n| {
                        if is_skip_top_block(n) {
                            None
                        } else {
                            Some(block_color(n))
                        }
                    })
                    .collect();
                modern_sections.push(ModernSection {
                    sec: s,
                    sy: section_y(s),
                    pdata,
                    bits: bits_needed(pal.len()),
                    names,
                    colors,
                });
                continue;
            }
        }
        if s.get("Blocks").and_then(NbtTag::as_byte_array).is_some() {
            old_sections.push(s);
        }
    }

    for z in 0..16 {
        for x in 0..16 {
            let mut found = false;
            for ms in &modern_sections {
                for y in (0..16).rev() {
                    let idx = (y * 16 + z) * 16 + x;
                    let pi = if ms.pdata.is_empty() {
                        0
                    } else {
                        read_block_state(ms.pdata, idx, ms.bits)
                    };
                    if pi >= ms.colors.len() {
                        continue;
                    }
                    if let Some(color) = ms.colors[pi] {
                        let wy = ms.sy * 16 + y as i32;
                        let biome = section_biome_at(ms.sec, x, y, z)
                            .unwrap_or_else(|| level_biome_at(level, x, z));
                        let tinted = biome_tinted_color(&ms.names[pi], color, &biome);
                        let alpha = block_alpha(&ms.names[pi]);
                        pixels[z * 16 + x] = [tinted[0], tinted[1], tinted[2], alpha];
                        surface_heights[z * 16 + x] = wy;
                        found = true;
                        break;
                    }
                }
                if found {
                    break;
                }
            }
            if found {
                continue;
            }
            for s in &old_sections {
                let sy = section_y(s);
                for y in (0..16).rev() {
                    let bid = old_block_id(s, x, y, z);
                    if bid != 0 {
                        let wy = sy * 16 + y as i32;
                        let base = old_id_color(bid);
                        let name = old_block_name(bid);
                        let biome = level_biome_at(level, x, z);
                        let tinted = biome_tinted_color(&name, base, &biome);
                        let alpha = block_alpha(&name);
                        pixels[z * 16 + x] = [tinted[0], tinted[1], tinted[2], alpha];
                        surface_heights[z * 16 + x] = wy;
                        found = true;
                        break;
                    }
                }
                if found {
                    break;
                }
            }
        }
    }

    (pixels, surface_heights)
}

pub fn render_region(world: &Path, dimension: &str, rx: i32, rz: i32) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0]));
    let p = get_region_file(world, dimension, rx, rz);
    let data = match std::fs::read(&p) {
        Ok(d) if d.len() >= 8192 => d,
        _ => return img,
    };
    let offsets = region_chunk_offsets(&data);
    let mut base_pixels = vec![[0u8; 4]; 512 * 512];
    let mut heights = vec![-9999i32; 512 * 512];

    for local_z in 0..32 {
        for local_x in 0..32 {
            let (sector, count) = offsets[local_x + local_z * 32];
            if sector == 0 || count == 0 {
                continue;
            }
            let start = sector * 4096;
            let end = start + count * 4096;
            if end > data.len() || start + 5 > data.len() {
                continue;
            }
            let chunk = match decompress_chunk(&data[start..end]) {
                Some(c) => c,
                None => continue,
            };
            let (surf, surf_heights) = surface_from_chunk(&chunk);
            let ox = local_x * 16;
            let oz = local_z * 16;
            for z in 0..16 {
                let row = z * 16;
                for x in 0..16 {
                    let c = surf[row + x];
                    if c[3] != 0 {
                        let idx = (oz + z) * 512 + (ox + x);
                        base_pixels[idx] = c;
                        heights[idx] = surf_heights[row + x];
                    }
                }
            }
        }
    }

    for z in 0..512 {
        let row = z * 512;
        for x in 0..512 {
            let idx = row + x;
            let c = base_pixels[idx];
            if c[3] != 0 {
                let relief = hillshade_relief(&heights, x, z);
                let shaded = shade([c[0], c[1], c[2]], heights[idx], relief);
                img.put_pixel(x as u32, z as u32, Rgba([shaded[0], shaded[1], shaded[2], c[3]]));
            }
        }
    }
    img
}

pub fn render_region_png(world: &Path, dimension: &str, rx: i32, rz: i32) -> Result<Vec<u8>, String> {
    let img = render_region(world, dimension, rx, rz);
    encode_png_fast(&img)
}

pub fn world_cache_id(world: &Path) -> String {
    let resolved = normalize_path(world);
    sha1_hex(&resolved.to_string_lossy(), 16)
}

pub fn tile_cache_path(cache_root: &Path, world: &Path, dimension: &str, rx: i32, rz: i32) -> PathBuf {
    cache_root
        .join(world_cache_id(world))
        .join(CACHE_VERSION)
        .join(dimension)
        .join(format!("r.{rx}.{rz}.png"))
}

pub fn tile_cache_is_fresh(cache_root: &Path, world: &Path, dimension: &str, rx: i32, rz: i32) -> bool {
    let src = get_region_file(world, dimension, rx, rz);
    let out = tile_cache_path(cache_root, world, dimension, rx, rz);
    out.exists() && src.exists() && file_mtime_secs(&out) >= file_mtime_secs(&src)
}

pub fn get_tile(state: &AppState, world: &Path, dimension: &str, rx: i32, rz: i32) -> Result<PathBuf, String> {
    let out = tile_cache_path(&state.cache_root, world, dimension, rx, rz);
    let key = out.to_string_lossy().into_owned();
    let lock = state.get_tile_lock(&key);
    let _guard = lock.lock().expect("tile lock poisoned");
    if tile_cache_is_fresh(&state.cache_root, world, dimension, rx, rz) {
        return Ok(out);
    }
    let data = render_region_png(world, dimension, rx, rz)?;
    atomic_write_bytes(&out, &data)?;
    Ok(out)
}

pub fn region_present_chunks(world: &Path, dimension: &str, rx: i32, rz: i32) -> Vec<usize> {
    let p = get_region_file(world, dimension, rx, rz);
    let mut f = match File::open(&p) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let mut header = [0u8; 4096];
    if f.read_exact(&mut header).is_err() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    for i in 0..1024 {
        let b = i * 4;
        let sector = ((header[b] as usize) << 16)
            | ((header[b + 1] as usize) << 8)
            | (header[b + 2] as usize);
        let count = header[b + 3];
        if sector != 0 && count != 0 {
            chunks.push(i);
        }
    }
    chunks
}

pub fn rendered_chunks_from_tile(tile: &Path) -> Option<Vec<usize>> {
    let img = image::open(tile).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Some(Vec::new());
    }
    let chunk_w = w as f64 / 32.0;
    let chunk_h = h as f64 / 32.0;
    let mut chunks = Vec::new();
    for local_z in 0..32 {
        for local_x in 0..32 {
            let left = (local_x as f64 * chunk_w).round() as u32;
            let top = (local_z as f64 * chunk_h).round() as u32;
            let right = ((local_x + 1) as f64 * chunk_w).round() as u32;
            let bottom = ((local_z + 1) as f64 * chunk_h).round() as u32;
            if right <= left || bottom <= top {
                continue;
            }
            let mut has_alpha = false;
            'check: for y in top..bottom.min(h) {
                for x in left..right.min(w) {
                    if img.get_pixel(x, y).0[3] > 0 {
                        has_alpha = true;
                        break 'check;
                    }
                }
            }
            if has_alpha {
                chunks.push(local_x + local_z * 32);
            }
        }
    }
    Some(chunks)
}

pub fn chunk_cache_status(
    cache_root: &Path,
    world: &Path,
    dimension: &str,
    regions: &[RegionCoord],
) -> ChunkCacheStatus {
    let mut out = Vec::new();
    let mut cached_chunks = 0usize;
    let mut new_chunks = 0usize;
    for r in regions {
        let is_cached = tile_cache_is_fresh(cache_root, world, dimension, r.rx, r.rz);
        let status = if is_cached { "cached" } else { "new" };
        let chunks = if is_cached {
            rendered_chunks_from_tile(&tile_cache_path(cache_root, world, dimension, r.rx, r.rz))
                .unwrap_or_else(|| region_present_chunks(world, dimension, r.rx, r.rz))
        } else {
            region_present_chunks(world, dimension, r.rx, r.rz)
        };
        if chunks.is_empty() {
            continue;
        }
        if is_cached {
            cached_chunks += chunks.len();
        } else {
            new_chunks += chunks.len();
        }
        out.push(ChunkCacheRegion {
            rx: r.rx,
            rz: r.rz,
            status: status.to_string(),
            chunks,
        });
    }
    ChunkCacheStatus {
        regions: out,
        cached_chunks,
        new_chunks,
        total_chunks: cached_chunks + new_chunks,
    }
}

pub fn clear_tile_cache(state: &AppState, world: &Path, dimension: Option<&str>) -> usize {
    let base = state
        .cache_root
        .join(world_cache_id(world))
        .join(CACHE_VERSION);
    let target = match dimension {
        Some(dim) => base.join(dim),
        None => base,
    };
    let count = if target.exists() {
        let resolved_target = normalize_path(&target);
        let resolved_root = normalize_path(&state.cache_root);
        if resolved_target.starts_with(&resolved_root) {
            let png_count = WalkDir::new(&resolved_target)
                .into_iter()
                .flatten()
                .filter(|e| {
                    e.file_type().is_file()
                        && e.path()
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.eq_ignore_ascii_case("png"))
                            .unwrap_or(false)
                })
                .count();
            let _ = std::fs::remove_dir_all(&resolved_target);
            png_count
        } else {
            0
        }
    } else {
        0
    };
    state.clear_tile_locks();
    count
}

pub fn start_prefetch(
    state: Arc<AppState>,
    world: PathBuf,
    dimension: String,
    regions: Vec<RegionCoord>,
) -> bool {
    let key = format!("{}:{dimension}", world_cache_id(&world));
    {
        let mut active = state
            .active_prefetches
            .lock()
            .expect("active_prefetches poisoned");
        if active.contains(&key) {
            return false;
        }
        active.insert(key.clone());
    }

    std::thread::Builder::new()
        .name(format!("prefetch-{dimension}"))
        .spawn(move || {
            let ordered = sort_regions_center_out(&regions);
            ordered.par_iter().for_each(|r| {
                let still_same = {
                    let guard = state.world.read().expect("world lock poisoned");
                    guard.world_path.as_deref() == Some(world.as_path())
                };
                if !still_same {
                    return;
                }
                let _ = get_tile(&state, &world, &dimension, r.rx, r.rz);
            });
            let mut active = state
                .active_prefetches
                .lock()
                .expect("active_prefetches poisoned");
            active.remove(&key);
        })
        .is_ok()
}

pub fn export_map_png(
    state: &AppState,
    world: &Path,
    dimension: &str,
    scale: u32,
) -> Result<(Vec<u8>, String), String> {
    let scale = scale.clamp(1, 4);
    let regions = connected_region_area(&list_regions(world, dimension));
    let world_name = world
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "world".to_string());
    if regions.is_empty() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        return Ok((encode_png_fast(&img)?, format!("{world_name}-{dimension}-empty.png")));
    }
    let bounds = compute_bounds(&regions);
    let width = ((bounds.max_rx - bounds.min_rx + 1) as u32) * 512;
    let height = ((bounds.max_rz - bounds.min_rz + 1) as u32) * 512;
    let mut img = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));

    for r in sort_regions_center_out(&regions) {
        if let Ok(tile_path) = get_tile(state, world, dimension, r.rx, r.rz) {
            if let Ok(tile) = image::open(&tile_path) {
                let ox = ((r.rx - bounds.min_rx) as u32) * 512;
                let oz = ((r.rz - bounds.min_rz) as u32) * 512;
                alpha_composite_at(&mut img, &tile.to_rgba8(), ox, oz);
            }
        }
    }

    let final_img = if scale > 1 {
        resize(&img, width * scale, height * scale, FilterType::Nearest)
    } else {
        img
    };

    let safe_re = Regex::new(r"[^A-Za-z0-9._-]+").expect("valid filename regex");
    let safe_name = safe_re
        .replace_all(&world_name, "_")
        .trim_matches('_')
        .to_string();
    let safe_name = if safe_name.is_empty() {
        "world".to_string()
    } else {
        safe_name
    };
    Ok((
        encode_png_fast(&final_img)?,
        format!("{safe_name}-{dimension}-map-{scale}x.png"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn build_minimal_mca_with_single_grass_chunk() -> Vec<u8> {
        // Build a minimal modern chunk with one section (Y=4) containing single palette entry grass_block
        let mut nbt = Vec::new();
        // Root Compound ""
        nbt.push(10);
        nbt.extend_from_slice(&0i16.to_be_bytes());
        // sections: List of Compound (1 element)
        nbt.push(9);
        nbt.extend_from_slice(&8i16.to_be_bytes());
        nbt.extend_from_slice(b"sections");
        nbt.push(10); // element type: Compound
        nbt.extend_from_slice(&1i32.to_be_bytes());
        // Section 0:
        nbt.push(1); // Byte "Y" = 4
        nbt.extend_from_slice(&1i16.to_be_bytes());
        nbt.extend_from_slice(b"Y");
        nbt.push(4);
        // Compound "block_states"
        nbt.push(10);
        nbt.extend_from_slice(&12i16.to_be_bytes());
        nbt.extend_from_slice(b"block_states");
        // List "palette" of Compound (1 item)
        nbt.push(9);
        nbt.extend_from_slice(&7i16.to_be_bytes());
        nbt.extend_from_slice(b"palette");
        nbt.push(10);
        nbt.extend_from_slice(&1i32.to_be_bytes());
        // Palette entry 0: { Name: "minecraft:grass_block" }
        nbt.push(8);
        nbt.extend_from_slice(&4i16.to_be_bytes());
        nbt.extend_from_slice(b"Name");
        let block = b"minecraft:grass_block";
        nbt.extend_from_slice(&(block.len() as i16).to_be_bytes());
        nbt.extend_from_slice(block);
        nbt.push(0); // end palette entry 0
        nbt.push(0); // end block_states
        nbt.push(0); // end section 0
        nbt.push(0); // end root

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let mut mca = vec![0u8; 4096 * 3];
        // Chunk (0,0) at sector 2, count 1
        mca[0] = 0;
        mca[1] = 0;
        mca[2] = 2;
        mca[3] = 1;

        let chunk_start = 4096 * 2;
        let len_field = (compressed.len() + 1) as u32;
        mca[chunk_start..chunk_start + 4].copy_from_slice(&len_field.to_be_bytes());
        mca[chunk_start + 4] = 2; // zlib
        mca[chunk_start + 5..chunk_start + 5 + compressed.len()].copy_from_slice(&compressed);
        mca
    }

    #[test]
    fn test_connected_and_center_out_sorting() {
        let regs = vec![
            RegionCoord { rx: 0, rz: 0 },
            RegionCoord { rx: 1, rz: 0 },
            RegionCoord { rx: 10, rz: 10 }, // disconnected
        ];
        let connected = connected_region_area(&regs);
        assert_eq!(connected.len(), 2);
        let sorted = sort_regions_center_out(&connected);
        assert_eq!((sorted[0].rx, sorted[0].rz), (0, 0));
    }

    #[test]
    fn test_render_synthetic_mca_region() {
        let tmp = std::env::temp_dir().join(format!("mc_viewer_test_{}", std::process::id()));
        let region_dir = tmp.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        std::fs::write(tmp.join("level.dat"), b"dummy").unwrap();
        std::fs::write(region_dir.join("r.0.0.mca"), build_minimal_mca_with_single_grass_chunk()).unwrap();

        let info = detect_world(&tmp);
        assert!(info.valid);
        assert_eq!(info.dimensions.get("overworld"), Some(&1));

        let img = render_region(&tmp, "overworld", 0, 0);
        assert_eq!(img.dimensions(), (512, 512));
        // Top-left 16x16 chunk should have opaque green pixels, while chunk (1,0) is transparent
        assert_eq!(img.get_pixel(0, 0).0[3], 255);
        assert!(img.get_pixel(0, 0).0[1] > img.get_pixel(0, 0).0[0]);
        assert_eq!(img.get_pixel(20, 0).0[3], 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
