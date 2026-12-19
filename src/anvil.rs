//! Minecraft Java Edition Anvil (.mca) world detection, parallel rendering, caching, and export.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{Rgba, RgbaImage};
use rayon::prelude::*;
use serde::Serialize;
use walkdir::WalkDir;

use crate::colors::{
    apply_precomputed_tint, biome_tinted_color, block_alpha, hillshade_relief, old_id_color,
    shade, PrecomputedBiome, PrecomputedBlock,
};
use crate::combiner::{combine_tiles_to_png_bytes, combine_tiles_to_png_writer};
use crate::nbt::{decompress_chunk_bytes, parse_chunk_surface, LegacyBiomes, RawChunk, RawSection};
use crate::state::{
    atomic_write_bytes, encode_png_fast, file_mtime_secs, normalize_path, sha1_hex, AppState,
    Bounds, RegionCoord, CACHE_VERSION,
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

#[inline]
fn parse_mca_coords(filename: &str) -> Option<(i32, i32)> {
    let inner = filename.strip_prefix("r.")?.strip_suffix(".mca")?;
    let (rx_str, rz_str) = inner.split_once('.')?;
    let rx = rx_str.parse::<i32>().ok()?;
    let rz = rz_str.parse::<i32>().ok()?;
    Some((rx, rz))
}

pub fn get_region_file(world: &Path, dimension: &str, rx: i32, rz: i32) -> PathBuf {
    get_dimension_region_dir(world, dimension).join(format!("r.{rx}.{rz}.mca"))
}

pub fn list_regions(world: &Path, dimension: &str) -> Vec<RegionCoord> {
    let base = get_dimension_region_dir(world, dimension);
    if !base.exists() || !base.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&base) {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            if let Some(s) = fname.to_str() {
                if let Some((rx, rz)) = parse_mca_coords(s) {
                    out.push(RegionCoord { rx, rz });
                }
            }
        }
    }
    out.sort_unstable_by_key(|r| (r.rz, r.rx));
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
    let mut seen = HashSet::with_capacity(all.len());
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
    out.sort_unstable_by_key(|r| (r.rz, r.rx));
    out
}

pub fn sort_regions_center_out(regions: &[RegionCoord]) -> Vec<RegionCoord> {
    let mut out = regions.to_vec();
    out.sort_unstable_by_key(|r| {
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
    let mut dims = HashMap::with_capacity(3);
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

#[inline]
fn bit_length(n: usize) -> usize {
    if n == 0 {
        0
    } else {
        (usize::BITS - n.leading_zeros()) as usize
    }
}

#[inline]
fn palette_bits_needed(palette_len: usize, minimum: usize) -> usize {
    minimum.max(bit_length(palette_len.saturating_sub(1)))
}

#[derive(Clone, Copy)]
enum PackingMode {
    Single,
    Compact,
    Legacy,
    Fallback,
}

/// Zero-copy big-endian packed long array reader with precomputed bit-packing parameters.
struct PackedLongs<'a> {
    bytes: &'a [u8],
    long_count: usize,
    bits: usize,
    values_per_long: usize,
    mask: u64,
    mode: PackingMode,
}

impl<'a> PackedLongs<'a> {
    fn new(bytes: &'a [u8], palette_len: usize, min_bits: usize, expected_entries: usize) -> Self {
        let long_count = bytes.len() / 8;
        if long_count == 0 {
            return Self {
                bytes,
                long_count: 0,
                bits: 0,
                values_per_long: 1,
                mask: 0,
                mode: PackingMode::Single,
            };
        }
        let bits = palette_bits_needed(palette_len, min_bits);
        let values_per_long = (64 / bits).max(1);
        let mask = if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 };
        let compact_len = (expected_entries + values_per_long - 1) / values_per_long;
        let legacy_len = (expected_entries * bits + 63) / 64;
        let mode = if long_count == compact_len {
            PackingMode::Compact
        } else if long_count == legacy_len {
            PackingMode::Legacy
        } else {
            PackingMode::Fallback
        };
        Self {
            bytes,
            long_count,
            bits,
            values_per_long,
            mask,
            mode,
        }
    }

    #[inline]
    fn load_u64(&self, long_index: usize) -> u64 {
        let off = long_index * 8;
        u64::from_be_bytes([
            self.bytes[off],
            self.bytes[off + 1],
            self.bytes[off + 2],
            self.bytes[off + 3],
            self.bytes[off + 4],
            self.bytes[off + 5],
            self.bytes[off + 6],
            self.bytes[off + 7],
        ])
    }

    #[inline]
    fn get_compact(&self, index: usize) -> usize {
        let long_index = index / self.values_per_long;
        if long_index >= self.long_count {
            return 0;
        }
        let start = (index % self.values_per_long) * self.bits;
        ((self.load_u64(long_index) >> start) & self.mask) as usize
    }

    #[inline]
    fn get_legacy(&self, index: usize) -> usize {
        let bit_index = index * self.bits;
        let long_index = bit_index >> 6;
        if long_index >= self.long_count {
            return 0;
        }
        let start = bit_index & 63;
        let mut out = self.load_u64(long_index) >> start;
        if start + self.bits > 64 && long_index + 1 < self.long_count {
            let spill = start + self.bits - 64;
            out |= self.load_u64(long_index + 1) << (self.bits - spill);
        }
        (out & self.mask) as usize
    }

    #[inline]
    fn get(&self, index: usize) -> usize {
        match self.mode {
            PackingMode::Single => 0,
            PackingMode::Compact => self.get_compact(index),
            PackingMode::Legacy => self.get_legacy(index),
            PackingMode::Fallback => {
                let v = self.get_compact(index);
                if v != 0 {
                    v
                } else {
                    self.get_legacy(index)
                }
            }
        }
    }
}

#[inline]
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

fn legacy_biome_at(biomes: &LegacyBiomes<'_>, x: usize, z: usize) -> PrecomputedBiome {
    let name = match biomes {
        LegacyBiomes::None => return PrecomputedBiome::PLAINS,
        LegacyBiomes::Bytes(b) if b.len() >= 256 => old_biome_name_from_id(b[z * 16 + x] as i32),
        LegacyBiomes::Ints(bytes) => {
            let count = bytes.len() / 4;
            let idx = if count >= 256 {
                z * 16 + x
            } else if count >= 64 {
                (z / 4) * 4 + (x / 4)
            } else {
                return PrecomputedBiome::PLAINS;
            };
            let off = idx * 4;
            let id = i32::from_be_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
            old_biome_name_from_id(id)
        }
        LegacyBiomes::Strings(list) => {
            if list.len() >= 256 {
                list[z * 16 + x]
            } else if list.len() >= 64 {
                list[(z / 4) * 4 + (x / 4)]
            } else {
                return PrecomputedBiome::PLAINS;
            }
        }
        _ => return PrecomputedBiome::PLAINS,
    };
    PrecomputedBiome::from_name(name)
}

#[inline]
fn old_block_name(block_id: u16) -> &'static str {
    match block_id {
        2 => "minecraft:grass_block",
        8 | 9 => "minecraft:water",
        18 => "minecraft:oak_leaves",
        78 => "minecraft:snow",
        79 => "minecraft:ice",
        _ => "",
    }
}

#[inline]
fn old_block_id(blocks: &[u8], add: &[u8], idx: usize) -> u16 {
    if idx >= blocks.len() {
        return 0;
    }
    let mut bid = blocks[idx] as u16;
    if !add.is_empty() {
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

struct ChunkScratch {
    decompress: Vec<u8>,
    order: Vec<usize>,
    blocks: Vec<PrecomputedBlock>,
    biomes: Vec<PrecomputedBiome>,
}

impl ChunkScratch {
    fn new() -> Self {
        Self {
            decompress: Vec::with_capacity(64 * 1024),
            order: Vec::with_capacity(32),
            blocks: Vec::with_capacity(64),
            biomes: Vec::with_capacity(16),
        }
    }
}

/// Lazily scans chunk sections top-down, stopping as soon as all 256 columns have surface blocks.
fn surface_from_raw_chunk_with_scratch(
    chunk: &RawChunk<'_>,
    scratch: &mut ChunkScratch,
) -> ([[u8; 4]; 256], [i32; 256]) {
    let mut pixels = [[0u8; 4]; 256];
    let mut surface_heights = [-9999i32; 256];
    let mut remaining = 256usize;

    scratch.order.clear();
    scratch.order.extend(0..chunk.sections.len());
    scratch
        .order
        .sort_unstable_by(|&a, &b| chunk.sections[b].y.cmp(&chunk.sections[a].y));

    let mut has_legacy = false;

    // Modern paletted sections: prepare palette/biomes lazily per section and stop once remaining == 0!
    for i in 0..scratch.order.len() {
        if remaining == 0 {
            break;
        }
        let sec_idx = scratch.order[i];
        let s: &RawSection<'_> = &chunk.sections[sec_idx];
        if s.block_palette.is_empty() {
            if !s.legacy_blocks.is_empty() {
                has_legacy = true;
            }
            continue;
        }

        scratch.blocks.clear();
        let mut any_solid = false;
        for &name in &s.block_palette {
            let pb = PrecomputedBlock::from_name(name);
            if !pb.skip {
                any_solid = true;
            }
            scratch.blocks.push(pb);
        }
        if !any_solid {
            continue;
        }

        let block_packed = PackedLongs::new(s.block_data, scratch.blocks.len(), 4, 4096);
        let has_sec_biomes = !s.biome_palette.is_empty();
        scratch.biomes.clear();
        if has_sec_biomes {
            for &b in &s.biome_palette {
                scratch.biomes.push(PrecomputedBiome::from_name(b));
            }
        }
        let biome_packed = if has_sec_biomes {
            PackedLongs::new(s.biome_data, scratch.biomes.len(), 1, 64)
        } else {
            PackedLongs::new(&[], 0, 1, 64)
        };

        let base_y = s.y * 16;

        // Fast path: uniform single-block section (no packed block data)
        if matches!(block_packed.mode, PackingMode::Single) {
            let block = scratch.blocks[0];
            if !block.skip {
                let wy = base_y + 15;
                for z in 0..16 {
                    let row = z * 16;
                    for x in 0..16 {
                        let col = row + x;
                        if pixels[col][3] != 0 {
                            continue;
                        }
                        let biome = if has_sec_biomes {
                            let bidx = (3 * 4 + (z >> 2)) * 4 + (x >> 2);
                            let bi = biome_packed.get(bidx);
                            scratch.biomes[if bi < scratch.biomes.len() { bi } else { 0 }]
                        } else {
                            legacy_biome_at(&chunk.legacy_biomes, x, z)
                        };
                        pixels[col] = apply_precomputed_tint(block, biome);
                        surface_heights[col] = wy;
                        remaining -= 1;
                    }
                }
            }
            continue;
        }

        // Standard section scan: only visit columns still uncovered
        for z in 0..16 {
            let row = z * 16;
            for x in 0..16 {
                let col = row + x;
                if pixels[col][3] != 0 {
                    continue;
                }
                for y in (0..16).rev() {
                    let idx = (y << 8) | col;
                    let pi = block_packed.get(idx);
                    if pi >= scratch.blocks.len() {
                        continue;
                    }
                    let block = scratch.blocks[pi];
                    if !block.skip {
                        let biome = if has_sec_biomes {
                            let bidx = (((y >> 2) << 2) | (z >> 2)) * 4 + (x >> 2);
                            let bi = biome_packed.get(bidx);
                            scratch.biomes[if bi < scratch.biomes.len() { bi } else { 0 }]
                        } else {
                            legacy_biome_at(&chunk.legacy_biomes, x, z)
                        };
                        pixels[col] = apply_precomputed_tint(block, biome);
                        surface_heights[col] = base_y + y as i32;
                        remaining -= 1;
                        break;
                    }
                }
            }
        }
    }

    // Legacy block-ID sections fallback
    if remaining > 0 && has_legacy {
        for i in 0..scratch.order.len() {
            if remaining == 0 {
                break;
            }
            let s = &chunk.sections[scratch.order[i]];
            if !s.block_palette.is_empty() || s.legacy_blocks.is_empty() {
                continue;
            }
            let base_y = s.y * 16;
            for z in 0..16 {
                let row = z * 16;
                for x in 0..16 {
                    let col = row + x;
                    if pixels[col][3] != 0 {
                        continue;
                    }
                    for y in (0..16).rev() {
                        let idx = (y << 8) | col;
                        let bid = old_block_id(s.legacy_blocks, s.legacy_add, idx);
                        if bid != 0 {
                            let base = old_id_color(bid);
                            let name = old_block_name(bid);
                            let rgba = if name.is_empty() {
                                [base[0], base[1], base[2], 255]
                            } else {
                                let biome_str = match &chunk.legacy_biomes {
                                    LegacyBiomes::Bytes(b) if b.len() >= 256 => {
                                        old_biome_name_from_id(b[col] as i32)
                                    }
                                    LegacyBiomes::Ints(bytes) if bytes.len() >= 1024 => {
                                        let off = col * 4;
                                        old_biome_name_from_id(i32::from_be_bytes([
                                            bytes[off],
                                            bytes[off + 1],
                                            bytes[off + 2],
                                            bytes[off + 3],
                                        ]))
                                    }
                                    _ => "minecraft:plains",
                                };
                                let tinted = biome_tinted_color(name, base, biome_str);
                                [tinted[0], tinted[1], tinted[2], block_alpha(name)]
                            };
                            pixels[col] = rgba;
                            surface_heights[col] = base_y + y as i32;
                            remaining -= 1;
                            break;
                        }
                    }
                }
            }
        }
    }

    (pixels, surface_heights)
}

pub fn render_region(world: &Path, dimension: &str, rx: i32, rz: i32) -> RgbaImage {
    let p = get_region_file(world, dimension, rx, rz);
    let data = match std::fs::read(&p) {
        Ok(d) if d.len() >= 8192 => d,
        _ => return RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0])),
    };
    let offsets = region_chunk_offsets(&data);

    let mut base_pixels = vec![[0u8; 4]; 512 * 512];
    let mut heights = vec![-9999i32; 512 * 512];

    // Process 32 horizontal chunk strips in parallel, writing directly into base_pixels & heights
    // with zero intermediate chunk buffer allocation.
    base_pixels
        .par_chunks_exact_mut(512 * 16)
        .zip(heights.par_chunks_exact_mut(512 * 16))
        .enumerate()
        .for_each_init(ChunkScratch::new, |scratch, (local_z, (pix_strip, h_strip))| {
            let row_chunk_base = local_z * 32;
            for local_x in 0..32usize {
                let (sector, count) = offsets[row_chunk_base + local_x];
                if sector == 0 || count == 0 {
                    continue;
                }
                let start = sector * 4096;
                let end = start + count * 4096;
                if end > data.len() || start + 5 > data.len() {
                    continue;
                }
                let raw_chunk = {
                    let nbt_bytes = match decompress_chunk_bytes(&data[start..end], &mut scratch.decompress) {
                        Some(b) => b,
                        None => continue,
                    };
                    match parse_chunk_surface(nbt_bytes) {
                        Some(c) => c,
                        None => continue,
                    }
                };
                // Split borrow: use temporary scratch fields safely via helper
                let mut local_order = std::mem::take(&mut scratch.order);
                let mut local_blocks = std::mem::take(&mut scratch.blocks);
                let mut local_biomes = std::mem::take(&mut scratch.biomes);
                let mut tmp_scratch = ChunkScratch {
                    decompress: Vec::new(),
                    order: local_order,
                    blocks: local_blocks,
                    biomes: local_biomes,
                };
                let (surf, surf_heights) = surface_from_raw_chunk_with_scratch(&raw_chunk, &mut tmp_scratch);
                local_order = tmp_scratch.order;
                local_blocks = tmp_scratch.blocks;
                local_biomes = tmp_scratch.biomes;
                scratch.order = local_order;
                scratch.blocks = local_blocks;
                scratch.biomes = local_biomes;

                let ox = local_x * 16;
                for z in 0..16 {
                    let src_row = z * 16;
                    let dst_row = z * 512 + ox;
                    for x in 0..16 {
                        let c = surf[src_row + x];
                        if c[3] != 0 {
                            pix_strip[dst_row + x] = c;
                            h_strip[dst_row + x] = surf_heights[src_row + x];
                        }
                    }
                }
            }
        });

    // Apply height shading and hillshade relief directly into a flat RGBA buffer.
    let mut raw_rgba = vec![0u8; 512 * 512 * 4];
    raw_rgba
        .par_chunks_exact_mut(512 * 4)
        .enumerate()
        .for_each(|(z, row_out)| {
            let row = z * 512;
            for x in 0..512 {
                let idx = row + x;
                let c = base_pixels[idx];
                if c[3] != 0 {
                    let relief = hillshade_relief(&heights, x, z);
                    let shaded = shade([c[0], c[1], c[2]], heights[idx], relief);
                    let off = x * 4;
                    row_out[off] = shaded[0];
                    row_out[off + 1] = shaded[1];
                    row_out[off + 2] = shaded[2];
                    row_out[off + 3] = c[3];
                }
            }
        });

    RgbaImage::from_raw(512, 512, raw_rgba).expect("512x512 RGBA buffer")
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
    let mut chunks = Vec::with_capacity(512);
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
    let raw = img.as_raw();
    let stride = (w as usize) * 4;
    let chunk_w = w as f64 / 32.0;
    let chunk_h = h as f64 / 32.0;
    let mut chunks = Vec::with_capacity(512);
    for local_z in 0..32 {
        let top = (local_z as f64 * chunk_h).round() as usize;
        let bottom = (((local_z + 1) as f64 * chunk_h).round() as usize).min(h as usize);
        if bottom <= top {
            continue;
        }
        for local_x in 0..32 {
            let left = (local_x as f64 * chunk_w).round() as usize;
            let right = (((local_x + 1) as f64 * chunk_w).round() as usize).min(w as usize);
            if right <= left {
                continue;
            }
            let mut has_alpha = false;
            'check: for y in top..bottom {
                let row = &raw[y * stride..y * stride + right * 4];
                let mut off = left * 4 + 3;
                while off < row.len() {
                    if row[off] > 0 {
                        has_alpha = true;
                        break 'check;
                    }
                    off += 4;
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
    let per_region: Vec<ChunkCacheRegion> = regions
        .par_iter()
        .filter_map(|r| {
            let is_cached = tile_cache_is_fresh(cache_root, world, dimension, r.rx, r.rz);
            let status = if is_cached { "cached" } else { "new" };
            let chunks = if is_cached {
                rendered_chunks_from_tile(&tile_cache_path(cache_root, world, dimension, r.rx, r.rz))
                    .unwrap_or_else(|| region_present_chunks(world, dimension, r.rx, r.rz))
            } else {
                region_present_chunks(world, dimension, r.rx, r.rz)
            };
            if chunks.is_empty() {
                None
            } else {
                Some(ChunkCacheRegion {
                    rx: r.rx,
                    rz: r.rz,
                    status: status.to_string(),
                    chunks,
                })
            }
        })
        .collect();

    let mut cached_chunks = 0usize;
    let mut new_chunks = 0usize;
    for r in &per_region {
        if r.status == "cached" {
            cached_chunks += r.chunks.len();
        } else {
            new_chunks += r.chunks.len();
        }
    }
    ChunkCacheStatus {
        regions: per_region,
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

fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            last_underscore = false;
        } else if !last_underscore {
            out.push('_');
            last_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "world".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Loads a region's RGBA tile from fresh disk cache, or renders it directly without PNG re-decode.
pub fn get_tile_image(
    state: &AppState,
    world: &Path,
    dimension: &str,
    rx: i32,
    rz: i32,
) -> Option<RgbaImage> {
    let out = tile_cache_path(&state.cache_root, world, dimension, rx, rz);
    if tile_cache_is_fresh(&state.cache_root, world, dimension, rx, rz) {
        if let Ok(img) = image::open(&out) {
            return Some(img.to_rgba8());
        }
    }
    let key = out.to_string_lossy().into_owned();
    let lock = state.get_tile_lock(&key);
    let _guard = lock.lock().expect("tile lock poisoned");
    if tile_cache_is_fresh(&state.cache_root, world, dimension, rx, rz) {
        if let Ok(img) = image::open(&out) {
            return Some(img.to_rgba8());
        }
    }
    let img = render_region(world, dimension, rx, rz);
    if let Ok(png_bytes) = encode_png_fast(&img) {
        let _ = atomic_write_bytes(&out, &png_bytes);
    }
    Some(img)
}

pub fn export_map_png_to_writer<W: std::io::Write>(
    state: &AppState,
    world: &Path,
    dimension: &str,
    scale: u32,
    out: &mut W,
) -> Result<(u32, u32, String), String> {
    let scale = scale.clamp(1, 4);
    let regions = connected_region_area(&list_regions(world, dimension));
    let world_name = world
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "world".to_string());
    let safe_name = sanitize_filename(&world_name);
    if regions.is_empty() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        let bytes = encode_png_fast(&img)?;
        out.write_all(&bytes)
            .map_err(|e| format!("PNG write error: {e}"))?;
        return Ok((1, 1, format!("{safe_name}-{dimension}-empty.png")));
    }

    let coords: Vec<(i32, i32)> = regions.iter().map(|r| (r.rx, r.rz)).collect();
    let (w, h) = combine_tiles_to_png_writer(&coords, 512, scale, |rx, rz| {
        get_tile_image(state, world, dimension, rx, rz)
    }, out)?;
    Ok((w, h, format!("{safe_name}-{dimension}-map-{scale}x.png")))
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
    let safe_name = sanitize_filename(&world_name);
    if regions.is_empty() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        return Ok((encode_png_fast(&img)?, format!("{safe_name}-{dimension}-empty.png")));
    }
    let coords: Vec<(i32, i32)> = regions.iter().map(|r| (r.rx, r.rz)).collect();
    let bytes = combine_tiles_to_png_bytes(&coords, 512, scale, |rx, rz| {
        get_tile_image(state, world, dimension, rx, rz)
    })?;
    Ok((bytes, format!("{safe_name}-{dimension}-map-{scale}x.png")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn build_minimal_mca_with_single_grass_chunk() -> Vec<u8> {
        let mut nbt = Vec::new();
        nbt.push(10);
        nbt.extend_from_slice(&0i16.to_be_bytes());
        nbt.push(9);
        nbt.extend_from_slice(&8i16.to_be_bytes());
        nbt.extend_from_slice(b"sections");
        nbt.push(10);
        nbt.extend_from_slice(&1i32.to_be_bytes());
        nbt.push(1);
        nbt.extend_from_slice(&1i16.to_be_bytes());
        nbt.extend_from_slice(b"Y");
        nbt.push(4);
        nbt.push(10);
        nbt.extend_from_slice(&12i16.to_be_bytes());
        nbt.extend_from_slice(b"block_states");
        nbt.push(9);
        nbt.extend_from_slice(&7i16.to_be_bytes());
        nbt.extend_from_slice(b"palette");
        nbt.push(10);
        nbt.extend_from_slice(&1i32.to_be_bytes());
        nbt.push(8);
        nbt.extend_from_slice(&4i16.to_be_bytes());
        nbt.extend_from_slice(b"Name");
        let block = b"minecraft:grass_block";
        nbt.extend_from_slice(&(block.len() as i16).to_be_bytes());
        nbt.extend_from_slice(block);
        nbt.push(0);
        nbt.push(0);
        nbt.push(0);
        nbt.push(0);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let mut mca = vec![0u8; 4096 * 3];
        mca[0] = 0;
        mca[1] = 0;
        mca[2] = 2;
        mca[3] = 1;

        let chunk_start = 4096 * 2;
        let len_field = (compressed.len() + 1) as u32;
        mca[chunk_start..chunk_start + 4].copy_from_slice(&len_field.to_be_bytes());
        mca[chunk_start + 4] = 2;
        mca[chunk_start + 5..chunk_start + 5 + compressed.len()].copy_from_slice(&compressed);
        mca
    }

    #[test]
    fn test_connected_and_center_out_sorting() {
        let regs = vec![
            RegionCoord { rx: 0, rz: 0 },
            RegionCoord { rx: 1, rz: 0 },
            RegionCoord { rx: 10, rz: 10 },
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
        assert_eq!(img.get_pixel(0, 0).0[3], 255);
        assert!(img.get_pixel(0, 0).0[1] > img.get_pixel(0, 0).0[0]);
        assert_eq!(img.get_pixel(20, 0).0[3], 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn build_realistic_full_mca_region() -> Vec<u8> {
        let palette_blocks = [
            "minecraft:air",
            "minecraft:stone",
            "minecraft:dirt",
            "minecraft:grass_block",
            "minecraft:water",
            "minecraft:sand",
            "minecraft:oak_log",
            "minecraft:oak_leaves",
            "minecraft:gravel",
            "minecraft:deepslate",
            "minecraft:andesite",
            "minecraft:diorite",
            "minecraft:granite",
            "minecraft:coal_ore",
            "minecraft:iron_ore",
            "minecraft:snow",
        ];
        let biome_names = [
            "minecraft:plains",
            "minecraft:forest",
            "minecraft:desert",
            "minecraft:taiga",
        ];

        let mut single_chunk_nbt = Vec::with_capacity(64 * 1024);
        single_chunk_nbt.push(10);
        single_chunk_nbt.extend_from_slice(&0i16.to_be_bytes());

        single_chunk_nbt.push(10);
        single_chunk_nbt.extend_from_slice(&10i16.to_be_bytes());
        single_chunk_nbt.extend_from_slice(b"Heightmaps");
        single_chunk_nbt.push(12);
        single_chunk_nbt.extend_from_slice(&13i16.to_be_bytes());
        single_chunk_nbt.extend_from_slice(b"WORLD_SURFACE");
        single_chunk_nbt.extend_from_slice(&37i32.to_be_bytes());
        for i in 0..37i64 {
            single_chunk_nbt.extend_from_slice(&(i * 17).to_be_bytes());
        }
        single_chunk_nbt.push(0);

        single_chunk_nbt.push(9);
        single_chunk_nbt.extend_from_slice(&14i16.to_be_bytes());
        single_chunk_nbt.extend_from_slice(b"block_entities");
        single_chunk_nbt.push(10);
        single_chunk_nbt.extend_from_slice(&16i32.to_be_bytes());
        for i in 0..16i32 {
            single_chunk_nbt.push(8);
            single_chunk_nbt.extend_from_slice(&2i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"id");
            single_chunk_nbt.extend_from_slice(&15i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"minecraft:chest");
            single_chunk_nbt.push(3);
            single_chunk_nbt.extend_from_slice(&1i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"x");
            single_chunk_nbt.extend_from_slice(&i.to_be_bytes());
            single_chunk_nbt.push(0);
        }

        single_chunk_nbt.push(9);
        single_chunk_nbt.extend_from_slice(&8i16.to_be_bytes());
        single_chunk_nbt.extend_from_slice(b"sections");
        single_chunk_nbt.push(10);
        single_chunk_nbt.extend_from_slice(&8i32.to_be_bytes());

        let light_bytes = vec![0xFFu8; 2048];
        for sy in 0..8i8 {
            single_chunk_nbt.push(1);
            single_chunk_nbt.extend_from_slice(&1i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"Y");
            single_chunk_nbt.push(sy as u8);

            single_chunk_nbt.push(7);
            single_chunk_nbt.extend_from_slice(&8i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"SkyLight");
            single_chunk_nbt.extend_from_slice(&(light_bytes.len() as i32).to_be_bytes());
            single_chunk_nbt.extend_from_slice(&light_bytes);

            single_chunk_nbt.push(7);
            single_chunk_nbt.extend_from_slice(&10i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"BlockLight");
            single_chunk_nbt.extend_from_slice(&(light_bytes.len() as i32).to_be_bytes());
            single_chunk_nbt.extend_from_slice(&light_bytes);

            single_chunk_nbt.push(10);
            single_chunk_nbt.extend_from_slice(&12i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"block_states");
            single_chunk_nbt.push(9);
            single_chunk_nbt.extend_from_slice(&7i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"palette");
            single_chunk_nbt.push(10);
            single_chunk_nbt.extend_from_slice(&(palette_blocks.len() as i32).to_be_bytes());
            for bname in &palette_blocks {
                single_chunk_nbt.push(8);
                single_chunk_nbt.extend_from_slice(&4i16.to_be_bytes());
                single_chunk_nbt.extend_from_slice(b"Name");
                single_chunk_nbt.extend_from_slice(&(bname.len() as i16).to_be_bytes());
                single_chunk_nbt.extend_from_slice(bname.as_bytes());
                single_chunk_nbt.push(10);
                single_chunk_nbt.extend_from_slice(&10i16.to_be_bytes());
                single_chunk_nbt.extend_from_slice(b"Properties");
                single_chunk_nbt.push(8);
                single_chunk_nbt.extend_from_slice(&5i16.to_be_bytes());
                single_chunk_nbt.extend_from_slice(b"snowy");
                single_chunk_nbt.extend_from_slice(&5i16.to_be_bytes());
                single_chunk_nbt.extend_from_slice(b"false");
                single_chunk_nbt.push(0);
                single_chunk_nbt.push(0);
            }
            single_chunk_nbt.push(12);
            single_chunk_nbt.extend_from_slice(&4i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"data");
            single_chunk_nbt.extend_from_slice(&256i32.to_be_bytes());
            for li in 0..256usize {
                let y = li / 16;
                let long_val: u64 = if sy >= 6 {
                    0
                } else if sy == 5 {
                    if y < 3 { 0x0007_0000_0007_0000u64 } else { 0 }
                } else if sy == 4 {
                    if y < 10 { 0x3333_3333_3333_4444u64 } else { 0 }
                } else {
                    0x1111_1111_2222_2222u64
                };
                single_chunk_nbt.extend_from_slice(&(long_val as i64).to_be_bytes());
            }
            single_chunk_nbt.push(0);

            single_chunk_nbt.push(10);
            single_chunk_nbt.extend_from_slice(&6i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"biomes");
            single_chunk_nbt.push(9);
            single_chunk_nbt.extend_from_slice(&7i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"palette");
            single_chunk_nbt.push(8);
            single_chunk_nbt.extend_from_slice(&(biome_names.len() as i32).to_be_bytes());
            for bn in &biome_names {
                single_chunk_nbt.extend_from_slice(&(bn.len() as i16).to_be_bytes());
                single_chunk_nbt.extend_from_slice(bn.as_bytes());
            }
            single_chunk_nbt.push(12);
            single_chunk_nbt.extend_from_slice(&4i16.to_be_bytes());
            single_chunk_nbt.extend_from_slice(b"data");
            single_chunk_nbt.extend_from_slice(&2i32.to_be_bytes());
            single_chunk_nbt.extend_from_slice(&0x0123_0123_0123_0123i64.to_be_bytes());
            single_chunk_nbt.extend_from_slice(&0x3210_3210_3210_3210i64.to_be_bytes());
            single_chunk_nbt.push(0);

            single_chunk_nbt.push(0);
        }
        single_chunk_nbt.push(0);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&single_chunk_nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let sectors_per_chunk = ((compressed.len() + 5) + 4095) / 4096;
        let total_sectors = 2 + 1024 * sectors_per_chunk;
        let mut mca = vec![0u8; total_sectors * 4096];
        let len_field = (compressed.len() + 1) as u32;

        for i in 0..1024usize {
            let sector = 2 + i * sectors_per_chunk;
            let hdr = i * 4;
            mca[hdr] = ((sector >> 16) & 0xFF) as u8;
            mca[hdr + 1] = ((sector >> 8) & 0xFF) as u8;
            mca[hdr + 2] = (sector & 0xFF) as u8;
            mca[hdr + 3] = sectors_per_chunk as u8;

            let start = sector * 4096;
            mca[start..start + 4].copy_from_slice(&len_field.to_be_bytes());
            mca[start + 4] = 2;
            mca[start + 5..start + 5 + compressed.len()].copy_from_slice(&compressed);
        }
        mca
    }

    #[test]
    #[ignore]
    fn bench_render_full_region() {
        let tmp = std::env::temp_dir().join(format!("mc_viewer_bench_{}", std::process::id()));
        let region_dir = tmp.join("region");
        std::fs::create_dir_all(&region_dir).unwrap();
        std::fs::write(tmp.join("level.dat"), b"dummy").unwrap();
        let mca = build_realistic_full_mca_region();
        let mca_bytes = mca.len();
        std::fs::write(region_dir.join("r.0.0.mca"), &mca).unwrap();

        let t0 = std::time::Instant::now();
        let png = render_region_png(&tmp, "overworld", 0, 0).unwrap();
        let elapsed_first = t0.elapsed();

        let t1 = std::time::Instant::now();
        let runs = 10;
        for _ in 0..runs {
            let _ = render_region_png(&tmp, "overworld", 0, 0).unwrap();
        }
        let avg = t1.elapsed() / runs;

        println!(
            "BENCH full 1024-chunk region ({:.2} MB .mca): first={:.2}ms avg={:.2}ms png={} bytes",
            mca_bytes as f64 / (1024.0 * 1024.0),
            elapsed_first.as_secs_f64() * 1000.0,
            avg.as_secs_f64() * 1000.0,
            png.len()
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
