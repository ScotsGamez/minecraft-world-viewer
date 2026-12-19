//! Xaero's World Map reader, multi-world combiner, tile renderer, and merged ZIP exporter.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use image::imageops::{resize, FilterType};
use image::{Rgba, RgbaImage};
use regex::Regex;
use serde::Serialize;
use walkdir::WalkDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::nbt::{NbtReader, NbtTag};
use crate::state::{
    alpha_composite_at, atomic_write_bytes, encode_png_fast, expand_tilde, file_mtime_nanos,
    file_mtime_secs, normalize_path, sha1_hex, AppState, Bounds, RegionCoord, XaeroLayer,
    XaeroSource, XaeroTileSummary,
};

const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp"];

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

fn is_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            IMAGE_EXTS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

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
    let end_re = Regex::new(r"(-?\d+)[_.,\s](-?\d+)$").expect("valid coord regex");
    if let Some(caps) = end_re.captures(&stem) {
        if let (Ok(x), Ok(z)) = (caps[1].parse::<i32>(), caps[2].parse::<i32>()) {
            return Some((x, z));
        }
    }
    let num_re = Regex::new(r"-?\d+").expect("valid num regex");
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

fn read_be_i32(data: &[u8], pos: usize) -> Result<(i32, usize), String> {
    if pos + 4 > data.len() {
        return Err("Unexpected end of Xaero data".to_string());
    }
    let v = i32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    Ok((v, pos + 4))
}

fn read_be_u32(data: &[u8], pos: usize) -> Result<(u32, usize), String> {
    if pos + 4 > data.len() {
        return Err("Unexpected end of Xaero data".to_string());
    }
    let v = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    Ok((v, pos + 4))
}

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

fn read_java_utf(data: &[u8], pos: usize) -> Result<(String, usize), String> {
    let (size, next) = read_be_u16(data, pos)?;
    let end = next + size as usize;
    if end > data.len() {
        return Err("Unexpected end of Xaero UTF payload".to_string());
    }
    let s = String::from_utf8_lossy(&data[next..end]).into_owned();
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

fn xaero_grade_surface_colors(img: &mut RgbaImage) {
    for p in img.pixels_mut() {
        let [r, g, b, _a] = p.0;
        if g >= 45 && (g as i32) >= (r as i32) + 8 && (b as i32) > (r as i32) + 10 && (b as i32) <= (g as i32) + 18 {
            p.0[1] = ((g as f64 * 1.08) as i32).min(255) as u8;
            p.0[2] = b.min((g as f64 * 0.68) as u8);
        }
    }
}

fn xaero_block_color(name: &str, biome: Option<&str>, overlays: &[String]) -> [u8; 4] {
    let lname = name.to_ascii_lowercase();
    let lbiome = biome.unwrap_or("").to_ascii_lowercase();
    if overlays.iter().any(|o| o.to_ascii_lowercase().contains("water")) || lname.contains("water") {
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
    if lname.contains("stone") || lname.contains("deepslate") || lname.contains("andesite") || lname.contains("tuff") {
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
    let mut img = RgbaImage::new(64, 64);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let i = ((y * 64 + x) * 4) as usize;
            // Xaero stores ARGB bytes -> convert to (R, G, B, 255)
            let r = raw[i + 1];
            let g = raw[i + 2];
            let b = raw[i + 3];
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    xaero_grade_surface_colors(&mut img);
    Ok(img)
}

fn skip_xaero_overlay(
    data: &[u8],
    pos: usize,
    major: u32,
    old_biome_format: bool,
) -> Result<(usize, Option<String>), String> {
    let (params, mut pos) = read_be_i32(data, pos)?;
    let mut name = if (params & 1) == 0 {
        Some("minecraft:water".to_string())
    } else {
        None
    };
    if (params & 1) != 0 {
        if (params & 1024) != 0 {
            let (tag, next) = read_xaero_nbt(data, pos)?;
            pos = next;
            if let Some(s) = tag.get("Name").and_then(NbtTag::as_str) {
                name = Some(s.to_string());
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
    Ok((pos, name))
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
) -> Result<(usize, Option<(String, Option<String>, Vec<String>)>), String> {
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
    let mut block_name = "minecraft:grass_block".to_string();
    if (params & 1) != 0 {
        if (params & 2_097_152) != 0 {
            let (tag, next) = read_xaero_nbt(data, pos)?;
            pos = next;
            block_name = tag
                .get("Name")
                .and_then(NbtTag::as_str)
                .unwrap_or("minecraft:stone")
                .to_string();
            block_palette.push(block_name.clone());
        } else {
            let (palette_index, next) = read_be_i32(data, pos)?;
            pos = next;
            if palette_index >= 0 && (palette_index as usize) < block_palette.len() {
                block_name = block_palette[palette_index as usize].clone();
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
    let mut overlays = Vec::new();
    if (params & 2) != 0 {
        if pos >= data.len() {
            return Err("Unexpected end of Xaero overlay count".to_string());
        }
        let overlay_count = data[pos];
        pos += 1;
        for _ in 0..overlay_count {
            let (next, overlay_name) = skip_xaero_overlay(data, pos, major, old_biome_format)?;
            pos = next;
            if let Some(n) = overlay_name {
                overlays.push(n);
            }
        }
    }
    let overlay_biome_type = if old_biome_format { (params >> 2) & 3 } else { 0 };
    if overlay_biome_type == 3 {
        let (_, next) = read_be_i32(data, pos)?;
        pos = next;
    }
    let mut biome_name: Option<String> = None;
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
                let (bname, next) = read_java_utf(data, pos)?;
                pos = next;
                biome_palette.push(bname.clone());
                biome_name = Some(bname);
            }
        } else {
            let (biome_index, next) = read_be_i32(data, pos)?;
            pos = next;
            if biome_index >= 0 && (biome_index as usize) < biome_palette.len() {
                biome_name = Some(biome_palette[biome_index as usize].clone());
            }
        }
    }
    if major == 2 && (params & 16) != 0 {
        pos += 1;
    }
    Ok((pos, Some((block_name, biome_name, overlays))))
}

fn shade_xaero_fallback(src: &RgbaImage) -> RgbaImage {
    let (width, height) = src.dimensions();
    let mut out = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));
    for z in 0..height {
        for x in 0..width {
            let [r, g, b, a] = src.get_pixel(x, z).0;
            if a == 0 {
                continue;
            }
            let left = if x > 0 { src.get_pixel(x - 1, z).0 } else { [r, g, b, a] };
            let up = if z > 0 { src.get_pixel(x, z - 1).0 } else { [r, g, b, a] };
            let right = if x + 1 < width { src.get_pixel(x + 1, z).0 } else { [r, g, b, a] };
            let down = if z + 1 < height { src.get_pixel(x, z + 1).0 } else { [r, g, b, a] };
            let lum = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
            let lu = 0.299 * up[0] as f64 + 0.587 * up[1] as f64 + 0.114 * up[2] as f64;
            let ll = 0.299 * left[0] as f64 + 0.587 * left[1] as f64 + 0.114 * left[2] as f64;
            let lr = 0.299 * right[0] as f64 + 0.587 * right[1] as f64 + 0.114 * right[2] as f64;
            let ld = 0.299 * down[0] as f64 + 0.587 * down[1] as f64 + 0.114 * down[2] as f64;
            let edge = ((lum - lu).abs() + (lum - ll).abs() + (lum - lr).abs() + (lum - ld).abs()) * 0.08;
            let edge = edge.min(28.0);
            let directional = ((lu + ll - lr - ld) * 0.045).clamp(-18.0, 18.0);
            let factor = (1.0 + (directional - edge * 0.35) / 100.0).clamp(0.72, 1.18);
            out.put_pixel(
                x,
                z,
                Rgba([
                    ((r as f64 * factor) as i32).clamp(0, 255) as u8,
                    ((g as f64 * factor) as i32).clamp(0, 255) as u8,
                    ((b as f64 * factor) as i32).clamp(0, 255) as u8,
                    a,
                ]),
            );
        }
    }
    out
}

pub fn render_xaero_region_tile(path: &Path, shade: bool) -> Result<RgbaImage, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid zip: {e}"))?;
    let mut entry = archive
        .by_name("region.xaero")
        .map_err(|e| format!("Missing region.xaero: {e}"))?;
    let mut data = Vec::new();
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

    let mut tile = RgbaImage::from_pixel(512, 512, Rgba([0, 0, 0, 0]));
    let mut block_palette = Vec::new();
    let mut biome_palette = Vec::new();

    while pos < data.len() {
        let chunk_id = data[pos];
        pos += 1;
        if chunk_id == 0xFF {
            break;
        }
        let chunk_x = (chunk_id >> 4) as u32;
        let chunk_z = (chunk_id & 0x0F) as u32;
        if chunk_x >= 8 || chunk_z >= 8 {
            break;
        }
        for tile_x in 0..4u32 {
            for tile_z in 0..4u32 {
                let (first_params, next) = read_be_i32(&data, pos)?;
                pos = next;
                if first_params == -1 {
                    continue;
                }
                for local_x in 0..16u32 {
                    for local_z in 0..16u32 {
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
                        if let Some((block_name, biome_name, overlays)) = pixel {
                            let x = chunk_x * 64 + tile_x * 16 + local_x;
                            let z = chunk_z * 64 + tile_z * 16 + local_z;
                            tile.put_pixel(
                                x,
                                z,
                                Rgba(xaero_block_color(&block_name, biome_name.as_deref(), &overlays)),
                            );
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

    xaero_grade_surface_colors(&mut tile);
    if shade {
        Ok(shade_xaero_fallback(&tile))
    } else {
        Ok(tile)
    }
}

pub fn render_xaero_xwmc_tile(path: &Path) -> Result<RgbaImage, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid xwmc zip: {e}"))?;
    let mut entry = archive
        .by_name("cache.xaero")
        .map_err(|e| format!("Missing cache.xaero: {e}"))?;
    let mut data = Vec::new();
    entry
        .read_to_end(&mut data)
        .map_err(|e| format!("Failed to read cache.xaero: {e}"))?;

    let (version, _) = read_be_u32(&data, 0)?;
    let major = version & 0xFFFF;
    let minor = version >> 16;

    let mut sentinel: Option<usize> = None;
    let limit = data.len().min(4096);
    for i in 24..limit {
        if data[i] == 0xFF {
            sentinel = Some(i);
            break;
        }
    }
    let sentinel = sentinel.ok_or_else(|| "No Xaero cache header marker found".to_string())?;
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

    let mut key_parts = vec![
        format!("xwmc-v8-{mode}-shade-{}", i32::from(shade)),
        format!("dim-{dimension}:{rx},{rz}"),
    ];
    let mut newest_source = 0.0f64;
    let mut by_id = layers.clone();
    by_id.sort_by(|a, b| a.source_id.cmp(&b.source_id));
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
    sorted_layers.sort_by(|a, b| {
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

    struct SourceAcc {
        id: String,
        name: String,
        path: String,
        regions: HashSet<(String, i32, i32)>,
        dimensions: HashSet<String>,
    }

    let mut source_catalog: HashMap<String, SourceAcc> = HashMap::new();
    let mut tiles_map: HashMap<(String, i32, i32), HashMap<String, XaeroLayer>> = HashMap::new();

    for (f, root) in raw_files {
        let has_caves = f
            .components()
            .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("caves"));
        if has_caves {
            continue;
        }
        let ext = ext_lower(&f);
        let is_img = is_image_ext(&f);
        if !is_img && ext != "xwmc" && ext != "zip" {
            continue;
        }
        let (rx, rz) = match coordinate_from_path(&f) {
            Some(c) => c,
            None => continue,
        };
        let dim = xaero_dimension_from_path(&f);
        let (source_id, source_name, source_folder) = extract_source_info(&f, &root);

        let entry = source_catalog.entry(source_id.clone()).or_insert_with(|| SourceAcc {
            id: source_id.clone(),
            name: source_name.clone(),
            path: source_folder,
            regions: HashSet::new(),
            dimensions: HashSet::new(),
        });
        entry.regions.insert((dim.clone(), rx, rz));
        entry.dimensions.insert(dim.clone());

        let mtime = file_mtime_secs(&f);
        let key = (dim.clone(), rx, rz);
        let src_map = tiles_map.entry(key).or_default();
        let layer = src_map.entry(source_id.clone()).or_insert_with(|| XaeroLayer {
            source_id: source_id.clone(),
            source_name: source_name.clone(),
            mtime,
            dimension: dim.clone(),
            rx,
            rz,
            image: None,
            xwmc: None,
            zip: None,
        });
        layer.mtime = layer.mtime.max(mtime);
        if is_img {
            layer.image = Some(f);
        } else if ext == "xwmc" {
            layer.xwmc = Some(f);
        } else if ext == "zip" {
            layer.zip = Some(f);
        }
    }

    if tiles_map.is_empty() {
        return None;
    }

    let mut final_tiles_map: HashMap<(String, i32, i32), Vec<XaeroLayer>> = HashMap::new();
    let mut tiles_list = Vec::new();
    for ((dim, rx, rz), src_dict) in tiles_map {
        let layers: Vec<XaeroLayer> = src_dict.into_values().collect();
        tiles_list.push(XaeroTileSummary {
            rx,
            rz,
            dimension: dim.clone(),
        });
        final_tiles_map.insert((dim, rx, rz), layers);
    }

    let mut sources_list: Vec<XaeroSource> = source_catalog
        .into_values()
        .map(|s| {
            let mut dims: Vec<String> = s.dimensions.into_iter().collect();
            dims.sort();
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
    sources_list.sort_by(|a, b| a.name.cmp(&b.name));

    let enabled_ids: HashSet<String> = sources_list.iter().map(|s| s.id.clone()).collect();

    let mut dims = HashMap::new();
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
        guard.xaero_tiles = tiles_list;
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

pub fn export_xaero_png(
    state: &AppState,
    dimension: &str,
    scale: u32,
) -> Result<(Vec<u8>, String), String> {
    let scale = scale.clamp(1, 4);
    let coords: Vec<RegionCoord> = {
        let guard = state.world.read().expect("world lock poisoned");
        guard
            .xaero_tiles
            .iter()
            .filter(|t| t.dimension == dimension)
            .map(|t| RegionCoord { rx: t.rx, rz: t.rz })
            .collect()
    };
    if coords.is_empty() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0]));
        return Ok((encode_png_fast(&img)?, "xaero-empty.png".to_string()));
    }
    let bounds = xaero_bounds(&coords);
    let tile_size = 512u32;
    let width = ((bounds.max_rx - bounds.min_rx + 1) as u32) * tile_size;
    let height = ((bounds.max_rz - bounds.min_rz + 1) as u32) * tile_size;
    let mut img = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 0]));

    for c in coords {
        if let Ok(tile_path) = render_combined_xaero_tile(state, dimension, c.rx, c.rz, "combined", true) {
            if let Ok(tile) = image::open(&tile_path) {
                let x = ((c.rx - bounds.min_rx) as u32) * tile_size;
                let z = ((c.rz - bounds.min_rz) as u32) * tile_size;
                alpha_composite_at(&mut img, &tile.to_rgba8(), x, z);
            }
        }
    }

    let final_img = if scale > 1 {
        resize(&img, width * scale, height * scale, FilterType::Nearest)
    } else {
        img
    };
    Ok((
        encode_png_fast(&final_img)?,
        format!("xaero-combined-{dimension}-map-{scale}x.png"),
    ))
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
                active.sort_by(|a, b| {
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
