//! Xaero's World Map reader, multi-world combiner, tile renderer, and merged ZIP exporter.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use image::imageops::{resize, FilterType};
use image::{Rgba, RgbaImage};
use rayon::prelude::*;
use regex::Regex;
use serde::Serialize;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::combiner::{combine_tiles_to_png_bytes, combine_tiles_to_png_writer};
use crate::nbt::{NbtReader, NbtTag};
use crate::state::{
    alpha_composite_at, atomic_write_bytes, encode_png_fast, expand_tilde, file_mtime_nanos,
    file_mtime_secs, normalize_path, sha1_hex, AppState, Bounds, RegionCoord, XaeroLayer,
    XaeroSource,
};

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];

static COORD_END_RE: OnceLock<Regex> = OnceLock::new();
static COORD_NUM_RE: OnceLock<Regex> = OnceLock::new();

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XaeroWorldInfo {
    pub path: String,
    pub name: String,
    pub valid: bool,
    #[serde(rename = "type")]
    pub kind: String,
    pub combined: bool,
    pub sources: Vec<XaeroSource>,
    pub dimensions: HashMap<String, usize>,
    pub total_regions: usize,
}

#[inline]
fn is_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.iter().any(|&ext| e.eq_ignore_ascii_case(ext)))
        .unwrap_or(false)
}

#[inline]
fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn parse_input_paths(raw: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for part in raw.split(|c| matches!(c, ';' | '\n' | '|' | ',')) {
        let clean = part
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .trim();
        if clean.is_empty() {
            continue;
        }
        let expanded = expand_tilde(clean);
        if expanded.exists() {
            let resolved = normalize_path(&expanded);
            if !out.contains(&resolved) {
                out.push(resolved);
            }
        }
    }
    out
}

pub fn prepared_xaero_path(cache_root: &Path, path: &Path) -> PathBuf {
    if path.is_file() && ext_lower(path) == "zip" {
        let resolved = normalize_path(path);
        let key = sha1_hex(
            &format!("{}:{}", resolved.to_string_lossy(), file_mtime_nanos(&resolved)),
            16,
        );
        let out = cache_root.join("xaero_imports").join(key);
        let marker = out.join(".extracted");
        if !marker.exists() {
            if let Ok(file) = File::open(&resolved) {
                if let Ok(mut archive) = ZipArchive::new(file) {
                    let _ = std::fs::create_dir_all(&out);
                    for i in 0..archive.len() {
                        if let Ok(mut entry) = archive.by_index(i) {
                            let name = entry.name().replace('\\', "/");
                            if entry.is_dir() || name.starts_with('/') {
                                continue;
                            }
                            let rel = Path::new(&name);
                            if rel
                                .components()
                                .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
                            {
                                continue;
                            }
                            let ext = ext_lower(rel);
                            let keep = IMAGE_EXTS.contains(&ext.as_str())
                                || ext == "xwmc"
                                || name.ends_with("region.xaero")
                                || name.ends_with("cache.xaero");
                            if !keep {
                                continue;
                            }
                            let dest = out.join(rel);
                            if let Some(parent) = dest.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            if let Ok(mut f) = File::create(&dest) {
                                let _ = std::io::copy(&mut entry, &mut f);
                            }
                        }
                    }
                    let _ = std::fs::write(&marker, resolved.to_string_lossy().as_bytes());
                }
            }
        }
        return out;
    }
    path.to_path_buf()
}

pub fn coordinate_from_path(path: &Path) -> Option<(i32, i32)> {
    let stem = path.file_stem()?.to_string_lossy();
    let end_re = COORD_END_RE.get_or_init(|| Regex::new(r"(-?\d+)[_.,\s](-?\d+)$").expect("valid coord regex"));
    if let Some(caps) = end_re.captures(&stem) {
        if let (Ok(x), Ok(z)) = (caps[1].parse::<i32>(), caps[2].parse::<i32>()) {
            return Some((x, z));
        }
    }
    let num_re = COORD_NUM_RE.get_or_init(|| Regex::new(r"-?\d+").expect("valid num regex"));
    let nums: Vec<i32> = num_re
        .find_iter(&stem)
        .filter_map(|m| m.as_str().parse::<i32>().ok())
        .collect();
    if nums.len() >= 2 {
        return Some((nums[nums.len() - 2], nums[nums.len() - 1]));
    }
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let tail_start = parts.len().saturating_sub(3);
    let text = parts[tail_start..].join(" ");
    let mut nums2 = Vec::new();
    for token in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
        if let Ok(v) = token.parse::<i32>() {
            nums2.push(v);
        }
    }
    if nums2.len() >= 2 {
        return Some((nums2[nums2.len() - 2], nums2[nums2.len() - 1]));
    }
    None
}

pub fn xaero_dimension_from_path(path: &Path) -> String {
    for comp in path.components() {
        let p = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if p == "dim-1" || p.contains("dim%-1") || p == "nether" {
            return "nether".to_string();
        }
        if p == "dim1" || p.contains("dim%1") || p == "end" || p == "the_end" {
            return "end".to_string();
        }
        if p == "null" || p == "dim0" || p == "overworld" {
            return "overworld".to_string();
        }
    }
    "overworld".to_string()
}

pub fn extract_source_info(path: &Path, root_path: &Path) -> (String, String, String) {
    let mut server_part = String::new();
    let mut mw_part = String::new();
    for comp in path.components() {
        let part = comp.as_os_str().to_string_lossy();
        let lp = part.to_ascii_lowercase();
        if lp.contains("multiplayer") || lp.contains("singleplayer") {
            server_part = part.to_string();
        }
        if lp.contains("mw$") {
            mw_part = part.to_string();
        }
    }

    let (name, source_key) = if !server_part.is_empty() && !mw_part.is_empty() {
        let clean_srv = server_part
            .replace("Multiplayer_", "")
            .replace("Singleplayer_", "");
        (format!("{clean_srv} ({mw_part})"), format!("{server_part}/{mw_part}"))
    } else if !server_part.is_empty() {
        let clean_srv = server_part
            .replace("Multiplayer_", "")
            .replace("Singleplayer_", "");
        (clean_srv, server_part)
    } else if !mw_part.is_empty() {
        (mw_part.clone(), mw_part)
    } else {
        let fallback = if let Ok(rel) = path.strip_prefix(root_path) {
            let comps: Vec<_> = rel.components().collect();
            if comps.len() > 1 {
                comps[0].as_os_str().to_string_lossy().into_owned()
            } else {
                root_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "xaero".to_string())
            }
        } else {
            path.parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "xaero".to_string())
        };
        (fallback.clone(), fallback)
    };

    let source_id = sha1_hex(&source_key, 12);
    let parent_str = path
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    (source_id, name, parent_str)
}

#[inline]
fn read_be_i32(data: &[u8], pos: usize) -> Result<(i32, usize), String> {
    if pos + 4 > data.len() {
        return Err("Unexpected end of Xaero data".to_string());
    }
    let v = i32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    Ok((v, pos + 4))
}

#[inline]
fn read_be_u32(data: &[u8], pos: usize) -> Result<(u32, usize), String> {
    if pos + 4 > data.len() {
        return Err("Unexpected end of Xaero data".to_string());
    }
    let v = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    Ok((v, pos + 4))
}

#[inline]
fn read_be_u16(data: &[u8], pos: usize) -> Result<(u16, usize), String> {
    if pos + 2 > data.len() {
        return Err("Unexpected end of Xaero data".to_string());
    }
    let v = u16::from_be_bytes([data[pos], data[pos + 1]]);
    Ok((v, pos + 2))
}

fn skip_xaero_biome_palette(data: &[u8], mut pos: usize) -> Result<usize, String> {
    let (count, next) = read_be_u32(data, pos)?;
    pos = next;
    for _ in 0..count {
        if pos + 3 > data.len() {
            return Err("Unexpected end of Xaero biome palette".to_string());
        }
        let (name_len, _) = read_be_u16(data, pos + 1)?;
        pos += 3 + name_len as usize;
        if pos > data.len() {
            return Err("Unexpected end of Xaero biome name".to_string());
        }
    }
    Ok(pos)
}

fn skip_xaero_biome_index_storage(data: &[u8], mut pos: usize, major: u32) -> Result<usize, String> {
    if major < 19 {
        return Ok(pos);
    }
    let (palette_size, next) = read_be_i32(data, pos)?;
    pos = next;
    if palette_size <= 0 {
        return Ok(pos);
    }
    for _ in 0..palette_size {
        let (element, n2) = read_be_i32(data, pos)?;
        pos = n2;
        if element != -1 {
            if pos + 2 > data.len() {
                return Err("Unexpected end of Xaero biome counts".to_string());
            }
            pos += 2;
        }
    }
    if major == 19 {
        return Ok(pos + 1024 * 8);
    }
    if pos >= data.len() {
        return Err("Unexpected end of Xaero biome data flag".to_string());
    }
    let has_data = data[pos] == 1;
    pos += 1;
    if has_data {
        pos += 1024 * 8;
    }
    if pos > data.len() {
        return Err("Unexpected end of Xaero biome data".to_string());
    }
    Ok(pos)
}

fn read_java_utf_lower(data: &[u8], pos: usize) -> Result<(String, usize), String> {
    let (size, next) = read_be_u16(data, pos)?;
    let end = next + size as usize;
    if end > data.len() {
        return Err("Unexpected end of Xaero UTF payload".to_string());
    }
    let s = String::from_utf8_lossy(&data[next..end]).to_ascii_lowercase();
    Ok((s, end))
}

fn read_xaero_nbt(data: &[u8], pos: usize) -> Result<(HashMap<String, NbtTag>, usize), String> {
    let mut reader = NbtReader::new(&data[pos..]);
    let parsed = reader.parse()?;
    let map = match parsed {
        Some(NbtTag::Compound(m)) => m,
        _ => HashMap::new(),
    };
    Ok((map, pos + reader.pos))
}

#[inline]
fn xaero_grade_surface_colors_raw(raw: &mut [u8]) {
    for px in raw.chunks_exact_mut(4) {
        let r = px[0];
        let g = px[1];
        let b = px[2];
        if g >= 45
            && (g as i32) >= (r as i32) + 8
            && (b as i32) > (r as i32) + 10
            && (b as i32) <= (g as i32) + 18
        {
            px[1] = ((g as f32 * 1.08) as i32).min(255) as u8;
            px[2] = b.min((g as f32 * 0.68) as u8);
        }
    }
}

#[inline]
fn xaero_block_color_lower(lname: &str, lbiome: &str, has_water_overlay: bool) -> [u8; 4] {
    if has_water_overlay || lname.contains("water") {
        return [48, 91, 148, 255];
    }
    if lname.contains("lava") {
        return [215, 89, 36, 255];
    }
    if lname.contains("snow") {
        return [232, 237, 226, 255];
    }
    if lname.contains("ice") || lbiome.contains("frozen") {
        return [130, 157, 214, 255];
    }
    if lname.contains("sand") || lbiome.contains("beach") {
        return [194, 181, 116, 255];
    }
    if lname.contains("terracotta") || lbiome.contains("badlands") {
        return [177, 100, 59, 255];
    }
    if lname.contains("stone")
        || lname.contains("deepslate")
        || lname.contains("andesite")
        || lname.contains("tuff")
    {
        return [104, 108, 105, 255];
    }
    if lname.contains("gravel") || lname.contains("clay") {
        return [126, 134, 130, 255];
    }
    if lname.contains("dirt") || lname.contains("mud") || lname.contains("podzol") {
        return [116, 91, 58, 255];
    }
    if lname.contains("log") || lname.contains("planks") || lname.contains("wood") {
        return [122, 91, 50, 255];
    }
    if lname.contains("netherrack") || lname.contains("crimson") {
        return [112, 45, 48, 255];
    }
    if lname.contains("warped") {
        return [45, 116, 103, 255];
    }
    if lname.contains("flower") || lname.contains("poppy") || lname.contains("dandelion") {
        return [112, 146, 64, 255];
    }
    if lname.contains("leaves")
        || lname.contains("grass")
        || lname.contains("fern")
        || lname.contains("bush")
        || lname.contains("moss")
    {
        if lbiome.contains("snowy") || lbiome.contains("taiga") {
            return [86, 132, 76, 255];
        }
        if lbiome.contains("jungle") {
            return [70, 151, 61, 255];
        }
        return [82, 143, 67, 255];
    }
    [118, 129, 86, 255]
}

fn xaero_color_patch(raw: &[u8]) -> Result<RgbaImage, String> {
    if raw.len() != 64 * 64 * 4 {
        return Err("Unsupported Xaero texture size".to_string());
    }
    let mut out = vec![0u8; 64 * 64 * 4];
    for (dst, src) in out.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
        dst[0] = src[1];
        dst[1] = src[2];
        dst[2] = src[3];
        dst[3] = 255;
    }
    xaero_grade_surface_colors_raw(&mut out);
    Ok(RgbaImage::from_raw(64, 64, out).expect("64x64 RGBA patch"))
}

/// Skips an overlay entry and returns whether it is a water overlay (zero allocations).
fn skip_xaero_overlay(
    data: &[u8],
    pos: usize,
    major: u32,
    old_biome_format: bool,
) -> Result<(usize, bool), String> {
    let (params, mut pos) = read_be_i32(data, pos)?;
    let mut is_water = (params & 1) == 0;
    if (params & 1) != 0 {
        if (params & 1024) != 0 {
            let (tag, next) = read_xaero_nbt(data, pos)?;
            pos = next;
            if let Some(s) = tag.get("Name").and_then(NbtTag::as_str) {
                is_water = s.to_ascii_lowercase().contains("water");
            }
        } else {
            let (_, next) = read_be_i32(data, pos)?;
            pos = next;
        }
    }
    if major < 1 && (params & 2) != 0 {
        let (_, next) = read_be_i32(data, pos)?;
        pos = next;
    }
    let overlay_biome_type = if old_biome_format { (params >> 8) & 3 } else { 0 };
    if overlay_biome_type == 2 || (params & 4) != 0 {
        let (_, next) = read_be_i32(data, pos)?;
        pos = next;
    }
    if major < 8 && (params & 8) != 0 {
        let (_, next) = read_be_i32(data, pos)?;
        pos = next;
    }
    Ok((pos, is_water))
}

#[allow(clippy::too_many_arguments)]
fn parse_xaero_region_pixel(
    data: &[u8],
    mut pos: usize,
    first_params: Option<i32>,
    major: u32,
    minor: u32,
    compatibility_biomes: bool,
    block_palette: &mut Vec<String>,
    biome_palette: &mut Vec<String>,
) -> Result<(usize, Option<[u8; 4]>), String> {
    let params = match first_params {
        Some(p) => p,
        None => {
            let (p, next) = read_be_i32(data, pos)?;
            pos = next;
            p
        }
    };
    if params == -1 {
        return Ok((pos, None));
    }
    let mut block_idx: Option<usize> = None;
    if (params & 1) != 0 {
        if (params & 2_097_152) != 0 {
            let (tag, next) = read_xaero_nbt(data, pos)?;
            pos = next;
            let bname = tag
                .get("Name")
                .and_then(NbtTag::as_str)
                .unwrap_or("minecraft:stone")
                .to_ascii_lowercase();
            block_idx = Some(block_palette.len());
            block_palette.push(bname);
        } else {
            let (palette_index, next) = read_be_i32(data, pos)?;
            pos = next;
            if palette_index >= 0 && (palette_index as usize) < block_palette.len() {
                block_idx = Some(palette_index as usize);
            }
        }
    }
    if (params & 64) != 0 {
        pos += 1;
    }
    if major >= 4 && (params & 16_777_216) != 0 {
        pos += 1;
    }
    let old_biome_format = major < 5 || (minor <= 2 && !compatibility_biomes);
    let mut has_water_overlay = false;
    if (params & 2) != 0 {
        if pos >= data.len() {
            return Err("Unexpected end of Xaero overlay count".to_string());
        }
        let overlay_count = data[pos];
        pos += 1;
        for _ in 0..overlay_count {
            let (next, is_water) = skip_xaero_overlay(data, pos, major, old_biome_format)?;
            pos = next;
            has_water_overlay |= is_water;
        }
    }
    let overlay_biome_type = if old_biome_format { (params >> 2) & 3 } else { 0 };
    if overlay_biome_type == 3 {
        let (_, next) = read_be_i32(data, pos)?;
        pos = next;
    }
    let mut biome_idx: Option<usize> = None;
    if overlay_biome_type != 0 || (params & 1_048_576) != 0 {
        if major < 4 {
            if pos >= data.len() {
                return Err("Unexpected end of Xaero biome".to_string());
            }
            let biome_id = data[pos];
            pos += 1;
            if major >= 3 && biome_id >= 255 {
                let (_, next) = read_be_i32(data, pos)?;
                pos = next;
            }
        } else if (params & 4_194_304) != 0 {
            if (params & 8_388_608) != 0 {
                let (_, next) = read_be_i32(data, pos)?;
                pos = next;
            } else {
                let (bname, next) = read_java_utf_lower(data, pos)?;
                pos = next;
                biome_idx = Some(biome_palette.len());
                biome_palette.push(bname);
            }
        } else {
            let (bi, next) = read_be_i32(data, pos)?;
            pos = next;
            if bi >= 0 && (bi as usize) < biome_palette.len() {
                biome_idx = Some(bi as usize);
            }
        }
    }
    if major == 2 && (params & 16) != 0 {
        pos += 1;
    }

    let bname = block_idx
        .map(|i| block_palette[i].as_str())
        .unwrap_or("minecraft:grass_block");
    let biome = biome_idx.map(|i| biome_palette[i].as_str()).unwrap_or("");
    Ok((pos, Some(xaero_block_color_lower(bname, biome, has_water_overlay))))
}

fn shade_xaero_fallback_raw(src: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0u8; width * height * 4];
    let stride = width * 4;

    out.par_chunks_exact_mut(stride)
        .enumerate()
        .for_each(|(z, row_out)| {
            let row = z * stride;
            let up_row = if z > 0 { (z - 1) * stride } else { row };
            let down_row = if z + 1 < height { (z + 1) * stride } else { row };
            for x in 0..width {
                let off = row + x * 4;
                let a = src[off + 3];
                if a == 0 {
                    continue;
                }
                let r = src[off] as f32;
                let g = src[off + 1] as f32;
                let b = src[off + 2] as f32;

                let loff = if x > 0 { off - 4 } else { off };
                let roff = if x + 1 < width { off + 4 } else { off };
                let uoff = up_row + x * 4;
                let doff = down_row + x * 4;

                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                let lu = 0.299 * src[uoff] as f32 + 0.587 * src[uoff + 1] as f32 + 0.114 * src[uoff + 2] as f32;
                let ll = 0.299 * src[loff] as f32 + 0.587 * src[loff + 1] as f32 + 0.114 * src[loff + 2] as f32;
                let lr = 0.299 * src[roff] as f32 + 0.587 * src[roff + 1] as f32 + 0.114 * src[roff + 2] as f32;
                let ld = 0.299 * src[doff] as f32 + 0.587 * src[doff + 1] as f32 + 0.114 * src[doff + 2] as f32;

                let edge = (((lum - lu).abs() + (lum - ll).abs() + (lum - lr).abs() + (lum - ld).abs()) * 0.08).min(28.0);
                let directional = ((lu + ll - lr - ld) * 0.045).clamp(-18.0, 18.0);
                let factor = (1.0 + (directional - edge * 0.35) * 0.01).clamp(0.72, 1.18);

                let dout = x * 4;
                row_out[dout] = ((r * factor) as i32).clamp(0, 255) as u8;
                row_out[dout + 1] = ((g * factor) as i32).clamp(0, 255) as u8;
                row_out[dout + 2] = ((b * factor) as i32).clamp(0, 255) as u8;
                row_out[dout + 3] = a;
            }
        });
    out
}

pub fn render_xaero_region_tile(path: &Path, shade: bool) -> Result<RgbaImage, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid zip: {e}"))?;
    let mut entry = archive
        .by_name("region.xaero")
        .map_err(|e| format!("Missing region.xaero: {e}"))?;
    let mut data = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut data)
        .map_err(|e| format!("Failed to read region.xaero: {e}"))?;

    let mut pos = 0usize;
    if data.is_empty() || data[pos] != 0xFF {
        return Err("Unsupported Xaero region header".to_string());
    }
    pos += 1;
    let (version, next) = read_be_u32(&data, pos)?;
    pos = next;
    let major = version & 0xFFFF;
    let minor = (version >> 16) & 0xFFFF;
    let mut compatibility_biomes = false;
    if minor == 2 && major >= 5 {
        if pos >= data.len() {
            return Err("Truncated Xaero region header".to_string());
        }
        compatibility_biomes = data[pos] == 1;
        pos += 1;
    }

    let mut raw = vec![0u8; 512 * 512 * 4];
    let mut block_palette = Vec::with_capacity(256);
    let mut biome_palette = Vec::with_capacity(64);

    while pos < data.len() {
        let chunk_id = data[pos];
        pos += 1;
        if chunk_id == 0xFF {
            break;
        }
        let chunk_x = (chunk_id >> 4) as usize;
        let chunk_z = (chunk_id & 0x0F) as usize;
        if chunk_x >= 8 || chunk_z >= 8 {
            break;
        }
        for tile_x in 0..4usize {
            for tile_z in 0..4usize {
                let (first_params, next) = read_be_i32(&data, pos)?;
                pos = next;
                if first_params == -1 {
                    continue;
                }
                let base_x = chunk_x * 64 + tile_x * 16;
                let base_z = chunk_z * 64 + tile_z * 16;
                for local_x in 0..16usize {
                    for local_z in 0..16usize {
                        let (next, pixel) = parse_xaero_region_pixel(
                            &data,
                            pos,
                            if local_x == 0 && local_z == 0 {
                                Some(first_params)
                            } else {
                                None
                            },
                            major,
                            minor,
                            compatibility_biomes,
                            &mut block_palette,
                            &mut biome_palette,
                        )?;
                        pos = next;
                        if let Some(rgba) = pixel {
                            let off = ((base_z + local_z) * 512 + (base_x + local_x)) * 4;
                            raw[off..off + 4].copy_from_slice(&rgba);
                        }
                    }
                }
                if major >= 4 {
                    pos += 1;
                }
                if major >= 6 {
                    pos += 4;
                    if major >= 7 {
                        pos += 1;
                    }
                }
            }
        }
    }

    xaero_grade_surface_colors_raw(&mut raw);
    let final_raw = if shade {
        shade_xaero_fallback_raw(&raw, 512, 512)
    } else {
        raw
    };
    Ok(RgbaImage::from_raw(512, 512, final_raw).expect("512x512 Xaero tile"))
}

pub fn render_xaero_xwmc_tile(path: &Path) -> Result<RgbaImage, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid xwmc zip: {e}"))?;
    let mut entry = archive
        .by_name("cache.xaero")
        .map_err(|e| format!("Missing cache.xaero: {e}"))?;
    let mut data = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut data)
        .map_err(|e| format!("Failed to read cache.xaero: {e}"))?;

    let (version, _) = read_be_u32(&data, 0)?;
    let major = version & 0xFFFF;
    let minor = version >> 16;

    let limit = data.len().min(4096);
    let sentinel = (24..limit)
        .find(|&i| data[i] == 0xFF)
        .ok_or_else(|| "No Xaero cache header marker found".to_string())?;
    let mut pos = skip_xaero_biome_palette(&data, sentinel + 1).unwrap_or(sentinel + 5);

    let mut tile = RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0]));
    while pos < data.len() {
        let subtile_id = data[pos];
        pos += 1;
        if subtile_id == 0xFF {
            break;
        }
        let step: Result<(), String> = (|| {
            if major == 6 {
                let (_, next) = read_be_i32(&data, pos)?;
                pos = next;
            }
            let passes = if major < 3 { 4 } else { 1 };
            let mut patch: Option<RgbaImage> = None;
            for pass_index in 0..passes {
                if major > 1 {
                    if pos >= data.len() {
                        return Err("Unexpected end of Xaero texture flag".to_string());
                    }
                    pos += 1;
                }
                let (_, n1) = read_be_i32(&data, pos)?;
                pos = n1;
                let (length, n2) = read_be_i32(&data, pos)?;
                pos = n2;
                if length < 0 || pos + length as usize > data.len() {
                    return Err("Invalid Xaero texture length".to_string());
                }
                let raw = &data[pos..pos + length as usize];
                pos += length as usize;
                if pass_index == 0 && length as usize == 64 * 64 * 4 {
                    patch = Some(xaero_color_patch(raw)?);
                }
            }
            if major >= 14 {
                if pos >= data.len() {
                    return Err("Unexpected end of Xaero light flag".to_string());
                }
                pos += 1;
            } else if major > 2 {
                let (extra_len, next) = read_be_i32(&data, pos)?;
                pos = next;
                if extra_len > 0 {
                    pos += extra_len as usize;
                }
            }
            if major >= 13 {
                let long_count = if minor != 0 { 1024 } else { 586 };
                pos += long_count * 8;
                if major >= 17 {
                    pos += long_count * 8;
                }
                if pos > data.len() {
                    return Err("Unexpected end of Xaero height data".to_string());
                }
                pos = skip_xaero_biome_index_storage(&data, pos, major)?;
                if major == 16 {
                    pos += 64 * 8;
                }
            }
            if let Some(p) = patch {
                let x = ((subtile_id >> 4) as u32) * 64;
                let z = ((subtile_id & 0x0F) as u32) * 64;
                if x < 512 && z < 512 {
                    alpha_composite_at(&mut tile, &p, x, z);
                }
            }
            Ok(())
        })();
        if step.is_err() {
            break;
        }
    }
    Ok(tile)
}

pub fn transparent_xaero_tile_path(cache_root: &Path) -> Result<PathBuf, String> {
    let out = cache_root.join("xaero_native_tiles").join("transparent-512.png");
    if !out.exists() {
        let img = RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0]));
        let bytes = encode_png_fast(&img)?;
        atomic_write_bytes(&out, &bytes)?;
    }
    Ok(out)
}

pub fn render_combined_xaero_tile(
    state: &AppState,
    dimension: &str,
    rx: i32,
    rz: i32,
    mode: &str,
    shade: bool,
) -> Result<PathBuf, String> {
    let mode = match mode {
        "combined" | "cache" | "fallback" | "none" => mode,
        _ => "combined",
    };
    if mode == "none" {
        return transparent_xaero_tile_path(&state.cache_root);
    }

    let layers: Vec<XaeroLayer> = {
        let guard = state.world.read().expect("world lock poisoned");
        let list = guard
            .xaero_tiles_map
            .get(&(dimension.to_string(), rx, rz))
            .cloned()
            .unwrap_or_default();
        list.into_iter()
            .filter(|l| guard.xaero_enabled_sources.contains(&l.source_id))
            .collect()
    };

    if layers.is_empty() {
        return transparent_xaero_tile_path(&state.cache_root);
    }

    let mut key_parts = Vec::with_capacity(layers.len() + 2);
    key_parts.push(format!("xwmc-v8-{mode}-shade-{}", i32::from(shade)));
    key_parts.push(format!("dim-{dimension}:{rx},{rz}"));
    let mut newest_source = 0.0f64;
    let mut by_id = layers.clone();
    by_id.sort_unstable_by(|a, b| a.source_id.cmp(&b.source_id));
    for l in &by_id {
        newest_source = newest_source.max(l.mtime);
        key_parts.push(format!(
            "{}:{:?}:{:?}:{:?}:{}",
            l.source_id, l.xwmc, l.zip, l.image, l.mtime
        ));
    }
    let key_hash = sha1_hex(&key_parts.join(":"), 18);
    let out = state
        .cache_root
        .join("xaero_native_tiles")
        .join(format!("{key_hash}.png"));

    let lock_key = out.to_string_lossy().into_owned();
    let lock = state.get_tile_lock(&lock_key);
    let _guard = lock.lock().expect("xaero tile lock poisoned");

    if out.exists() && file_mtime_secs(&out) >= newest_source {
        return Ok(out);
    }

    let mut composite = RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0]));
    let mut sorted_layers = layers;
    sorted_layers.sort_unstable_by(|a, b| {
        a.mtime
            .partial_cmp(&b.mtime)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    for l in &sorted_layers {
        if let Some(img_path) = &l.image {
            if let Ok(img) = image::open(img_path) {
                let rgba = img.to_rgba8();
                let resized = if rgba.dimensions() == (512, 512) {
                    rgba
                } else {
                    resize(&rgba, 512, 512, FilterType::Nearest)
                };
                alpha_composite_at(&mut composite, &resized, 0, 0);
            }
            continue;
        }
        let mut layer_img = RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0]));
        if matches!(mode, "combined" | "fallback") {
            if let Some(zip_path) = &l.zip {
                if let Ok(rendered) = render_xaero_region_tile(zip_path, shade) {
                    layer_img = rendered;
                }
            }
        }
        if matches!(mode, "combined" | "cache") {
            if let Some(xwmc_path) = &l.xwmc {
                if let Ok(cached) = render_xaero_xwmc_tile(xwmc_path) {
                    alpha_composite_at(&mut layer_img, &cached, 0, 0);
                }
            }
        }
        alpha_composite_at(&mut composite, &layer_img, 0, 0);
    }

    let bytes = encode_png_fast(&composite)?;
    atomic_write_bytes(&out, &bytes)?;
    Ok(out)
}

pub fn scan_xaero_maps(state: &AppState, paths: &[PathBuf]) -> Option<XaeroWorldInfo> {
    if paths.is_empty() {
        return None;
    }
    let mut raw_files: Vec<(PathBuf, PathBuf)> = Vec::new();
    for p in paths {
        let root = prepared_xaero_path(&state.cache_root, p);
        if root.is_file() {
            raw_files.push((root.clone(), root));
        } else if root.is_dir() {
            for entry in WalkDir::new(&root).into_iter().flatten() {
                if entry.file_type().is_file() {
                    raw_files.push((entry.into_path(), root.clone()));
                }
            }
        }
    }
    if raw_files.is_empty() {
        return None;
    }

    // Parallel metadata extraction across discovered files
    struct ScannedFile {
        path: PathBuf,
        dim: String,
        rx: i32,
        rz: i32,
        source_id: String,
        source_name: String,
        source_folder: String,
        mtime: f64,
        kind: u8, // 0=image, 1=xwmc, 2=zip
    }

    let scanned: Vec<ScannedFile> = raw_files
        .par_iter()
        .filter_map(|(f, root)| {
            let has_caves = f
                .components()
                .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("caves"));
            if has_caves {
                return None;
            }
            let kind = if is_image_ext(f) {
                0u8
            } else {
                let ext = ext_lower(f);
                if ext == "xwmc" {
                    1u8
                } else if ext == "zip" {
                    2u8
                } else {
                    return None;
                }
            };
            let (rx, rz) = coordinate_from_path(f)?;
            let dim = xaero_dimension_from_path(f);
            let (source_id, source_name, source_folder) = extract_source_info(f, root);
            let mtime = file_mtime_secs(f);
            Some(ScannedFile {
                path: f.clone(),
                dim,
                rx,
                rz,
                source_id,
                source_name,
                source_folder,
                mtime,
                kind,
            })
        })
        .collect();

    if scanned.is_empty() {
        return None;
    }

    struct SourceAcc {
        id: String,
        name: String,
        path: String,
        regions: HashSet<(String, i32, i32)>,
        dimensions: HashSet<String>,
    }

    let mut source_catalog: HashMap<String, SourceAcc> = HashMap::new();
    let mut tiles_map: HashMap<(String, i32, i32), HashMap<String, XaeroLayer>> = HashMap::new();

    for sf in scanned {
        let entry = source_catalog.entry(sf.source_id.clone()).or_insert_with(|| SourceAcc {
            id: sf.source_id.clone(),
            name: sf.source_name.clone(),
            path: sf.source_folder,
            regions: HashSet::new(),
            dimensions: HashSet::new(),
        });
        entry.regions.insert((sf.dim.clone(), sf.rx, sf.rz));
        entry.dimensions.insert(sf.dim.clone());

        let key = (sf.dim.clone(), sf.rx, sf.rz);
        let src_map = tiles_map.entry(key).or_default();
        let layer = src_map.entry(sf.source_id.clone()).or_insert_with(|| XaeroLayer {
            source_id: sf.source_id.clone(),
            source_name: sf.source_name.clone(),
            mtime: sf.mtime,
            dimension: sf.dim.clone(),
            rx: sf.rx,
            rz: sf.rz,
            image: None,
            xwmc: None,
            zip: None,
        });
        layer.mtime = layer.mtime.max(sf.mtime);
        match sf.kind {
            0 => layer.image = Some(sf.path),
            1 => layer.xwmc = Some(sf.path),
            _ => layer.zip = Some(sf.path),
        }
    }

    let mut final_tiles_map: HashMap<(String, i32, i32), Vec<XaeroLayer>> =
        HashMap::with_capacity(tiles_map.len());
    for ((dim, rx, rz), src_dict) in tiles_map {
        let layers: Vec<XaeroLayer> = src_dict.into_values().collect();
        final_tiles_map.insert((dim, rx, rz), layers);
    }

    let mut sources_list: Vec<XaeroSource> = source_catalog
        .into_values()
        .map(|s| {
            let mut dims: Vec<String> = s.dimensions.into_iter().collect();
            dims.sort_unstable();
            XaeroSource {
                id: s.id,
                name: s.name,
                path: s.path,
                region_count: s.regions.len(),
                dimensions: dims,
                enabled: true,
            }
        })
        .collect();
    sources_list.sort_unstable_by(|a, b| a.name.cmp(&b.name));

    let enabled_ids: HashSet<String> = sources_list.iter().map(|s| s.id.clone()).collect();

    let mut dims = HashMap::with_capacity(3);
    dims.insert(
        "overworld".to_string(),
        final_tiles_map.keys().filter(|(d, _, _)| d == "overworld").count(),
    );
    dims.insert(
        "nether".to_string(),
        final_tiles_map.keys().filter(|(d, _, _)| d == "nether").count(),
    );
    dims.insert(
        "end".to_string(),
        final_tiles_map.keys().filter(|(d, _, _)| d == "end").count(),
    );
    let total_unique = final_tiles_map.len();
    let combined_name = if sources_list.len() > 1 {
        format!("Combined Xaero Maps ({} sources)", sources_list.len())
    } else {
        sources_list[0].name.clone()
    };

    {
        let mut guard = state.world.write().expect("world lock poisoned");
        guard.world_path = None;
        guard.source_kind = Some(crate::state::WorldSourceKind::Xaero);
        guard.xaero_paths = paths.to_vec();
        guard.xaero_sources = sources_list.clone();
        guard.xaero_tiles_map = final_tiles_map;
        guard.xaero_enabled_sources = enabled_ids;
    }

    let joined_paths = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("; ");

    Some(XaeroWorldInfo {
        path: joined_paths,
        name: combined_name,
        valid: true,
        kind: "xaero".to_string(),
        combined: sources_list.len() > 1,
        sources: sources_list,
        dimensions: dims,
        total_regions: total_unique,
    })
}

pub fn xaero_bounds(tiles: &[RegionCoord]) -> Bounds {
    crate::anvil::compute_bounds(tiles)
}

pub fn export_xaero_png_to_writer<W: std::io::Write>(
    state: &AppState,
    dimension: &str,
    scale: u32,
    out: &mut W,
) -> Result<(u32, u32, String), String> {
    let scale = scale.clamp(1, 4);
    let coords: Vec<(i32, i32)> = {
        let guard = state.world.read().expect("world lock poisoned");
        guard
            .xaero_tiles_map
            .iter()
            .filter(|((d, _, _), layers)| {
                d == dimension
                    && (guard.xaero_enabled_sources.is_empty()
                        || layers
                            .iter()
                            .any(|l| guard.xaero_enabled_sources.contains(&l.source_id)))
            })
            .map(|((_, rx, rz), _)| (*rx, *rz))
            .collect()
    };
    if coords.is_empty() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        let bytes = encode_png_fast(&img)?;
        out.write_all(&bytes)
            .map_err(|e| format!("PNG write error: {e}"))?;
        return Ok((1, 1, "xaero-empty.png".to_string()));
    }
    let (w, h) = combine_tiles_to_png_writer(&coords, 512, scale, |rx, rz| {
        let tile_path =
            render_combined_xaero_tile(state, dimension, rx, rz, "combined", true).ok()?;
        image::open(&tile_path).ok().map(|i| i.to_rgba8())
    }, out)?;
    Ok((w, h, format!("xaero-combined-{dimension}-map-{scale}x.png")))
}

pub fn export_xaero_png(
    state: &AppState,
    dimension: &str,
    scale: u32,
) -> Result<(Vec<u8>, String), String> {
    let scale = scale.clamp(1, 4);
    let coords: Vec<(i32, i32)> = {
        let guard = state.world.read().expect("world lock poisoned");
        guard
            .xaero_tiles_map
            .iter()
            .filter(|((d, _, _), layers)| {
                d == dimension
                    && (guard.xaero_enabled_sources.is_empty()
                        || layers
                            .iter()
                            .any(|l| guard.xaero_enabled_sources.contains(&l.source_id)))
            })
            .map(|((_, rx, rz), _)| (*rx, *rz))
            .collect()
    };
    if coords.is_empty() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        return Ok((encode_png_fast(&img)?, "xaero-empty.png".to_string()));
    }
    let bytes = combine_tiles_to_png_bytes(&coords, 512, scale, |rx, rz| {
        let tile_path =
            render_combined_xaero_tile(state, dimension, rx, rz, "combined", true).ok()?;
        image::open(&tile_path).ok().map(|i| i.to_rgba8())
    })?;
    Ok((bytes, format!("xaero-combined-{dimension}-map-{scale}x.png")))
}

pub fn export_merged_xaero_zip(state: &AppState) -> Result<(Vec<u8>, String), String> {
    let (tiles_map, enabled) = {
        let guard = state.world.read().expect("world lock poisoned");
        (guard.xaero_tiles_map.clone(), guard.xaero_enabled_sources.clone())
    };
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zf = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zf.start_file("server_config.txt", opts)
            .map_err(|e| format!("Zip error: {e}"))?;
        zf.write_all(b"server_teleport:false\n")
            .map_err(|e| format!("Zip write error: {e}"))?;

        for (dim, folder) in [("overworld", "null"), ("nether", "DIM-1"), ("end", "DIM1")] {
            zf.start_file(format!("{folder}/dimension_config.txt"), opts)
                .map_err(|e| format!("Zip error: {e}"))?;
            zf.write_all(b"dim_teleport:false\n")
                .map_err(|e| format!("Zip write error: {e}"))?;

            for ((d, rx, rz), layers) in &tiles_map {
                if d != dim {
                    continue;
                }
                let mut active: Vec<&XaeroLayer> = layers
                    .iter()
                    .filter(|l| enabled.contains(&l.source_id))
                    .collect();
                if active.is_empty() {
                    continue;
                }
                active.sort_unstable_by(|a, b| {
                    a.mtime
                        .partial_cmp(&b.mtime)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });

                if let Some(best_zip) = active.iter().rev().find_map(|l| l.zip.as_ref()) {
                    if let Ok(bytes) = std::fs::read(best_zip) {
                        let _ = zf.start_file(format!("{folder}/mw$combined/{rx}_{rz}.zip"), opts);
                        let _ = zf.write_all(&bytes);
                    }
                }
                if let Some(best_xwmc) = active.iter().rev().find_map(|l| l.xwmc.as_ref()) {
                    if let Ok(bytes) = std::fs::read(best_xwmc) {
                        let _ = zf.start_file(format!("{folder}/mw$combined/cache_1/{rx}_{rz}.xwmc"), opts);
                        let _ = zf.write_all(&bytes);
                    }
                }
            }
        }
        zf.finish().map_err(|e| format!("Zip finish error: {e}"))?;
    }
    Ok((cursor.into_inner(), "combined-xaero-world-map.zip".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_coordinate_and_dimension_parsing() {
        assert_eq!(coordinate_from_path(Path::new("/a/b/0_-1.zip")), Some((0, -1)));
        assert_eq!(coordinate_from_path(Path::new("/a/b/r.-3.7.png")), Some((-3, 7)));
        assert_eq!(xaero_dimension_from_path(Path::new("/world/DIM-1/mw$1/0_0.zip")), "nether");
        assert_eq!(xaero_dimension_from_path(Path::new("/world/DIM1/mw$1/0_0.zip")), "end");
        assert_eq!(xaero_dimension_from_path(Path::new("/world/null/mw$1/0_0.zip")), "overworld");
    }

    #[test]
    fn test_scan_and_combine_xaero_png_layers() {
        let tmp = std::env::temp_dir().join(format!("mc_viewer_xaero_test_{}", std::process::id()));
        let s1 = tmp.join("Multiplayer_alpha").join("null").join("mw$1");
        let s2 = tmp.join("Multiplayer_beta").join("null").join("mw$2");
        std::fs::create_dir_all(&s1).unwrap();
        std::fs::create_dir_all(&s2).unwrap();

        let img1 = RgbaImage::from_pixel(64, 64, Rgba([255, 0, 0, 255]));
        let img2 = RgbaImage::from_pixel(64, 64, Rgba([0, 255, 0, 128]));
        img1.save(s1.join("0_0.png")).unwrap();
        img2.save(s2.join("0_0.png")).unwrap();

        let state = AppState::new(tmp.clone(), 2);
        let info = scan_xaero_maps(&state, &[tmp.clone()]).expect("should scan xaero maps");
        assert!(info.combined);
        assert_eq!(info.sources.len(), 2);
        assert_eq!(info.dimensions.get("overworld"), Some(&1));

        let combined_tile = render_combined_xaero_tile(&state, "overworld", 0, 0, "combined", true)
            .expect("should render combined tile");
        assert!(combined_tile.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
