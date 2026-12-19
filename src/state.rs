//! Shared application state, synchronization primitives, and path/hashing helpers.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::UNIX_EPOCH;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ColorType, ImageEncoder, RgbaImage};
use serde::Serialize;
use sha1::{Digest, Sha1};

pub const CACHE_VERSION: &str = "v9";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldSourceKind {
    World,
    Xaero,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionCoord {
    pub rx: i32,
    pub rz: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub min_rx: i32,
    pub max_rx: i32,
    pub min_rz: i32,
    pub max_rz: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct XaeroSource {
    pub id: String,
    pub name: String,
    pub path: String,
    pub region_count: usize,
    pub dimensions: Vec<String>,
    pub enabled: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct XaeroLayer {
    pub source_id: String,
    pub source_name: String,
    pub mtime: f64,
    pub dimension: String,
    pub rx: i32,
    pub rz: i32,
    pub image: Option<PathBuf>,
    pub xwmc: Option<PathBuf>,
    pub zip: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct XaeroTileSummary {
    pub rx: i32,
    pub rz: i32,
    pub dimension: String,
}

#[derive(Debug, Default)]
pub struct WorldState {
    pub world_path: Option<PathBuf>,
    pub source_kind: Option<WorldSourceKind>,
    pub xaero_paths: Vec<PathBuf>,
    pub xaero_tiles: Vec<XaeroTileSummary>,
    pub xaero_tiles_map: HashMap<(String, i32, i32), Vec<XaeroLayer>>,
    pub xaero_sources: Vec<XaeroSource>,
    pub xaero_enabled_sources: HashSet<String>,
}

pub struct AppState {
    pub app_dir: PathBuf,
    pub static_dir: PathBuf,
    pub cache_root: PathBuf,
    pub render_workers: usize,
    pub world: RwLock<WorldState>,
    pub tile_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub active_prefetches: Mutex<HashSet<String>>,
    pub restarting: AtomicBool,
    pub shutdown_requested: AtomicBool,
}

impl AppState {
    pub fn new(app_dir: PathBuf, render_workers: usize) -> Self {
        let static_dir = app_dir.join("static");
        let cache_root = app_dir.join(".tile_cache");
        Self {
            app_dir,
            static_dir,
            cache_root,
            render_workers,
            world: RwLock::new(WorldState::default()),
            tile_locks: Mutex::new(HashMap::new()),
            active_prefetches: Mutex::new(HashSet::new()),
            restarting: AtomicBool::new(false),
            shutdown_requested: AtomicBool::new(false),
        }
    }

    pub fn get_tile_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut guard = self.tile_locks.lock().expect("tile_locks poisoned");
        guard
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub fn clear_tile_locks(&self) {
        let mut guard = self.tile_locks.lock().expect("tile_locks poisoned");
        guard.clear();
    }
}

pub fn sha1_hex(input: &str, prefix_len: usize) -> String {
    let digest = Sha1::digest(input.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex.truncate(prefix_len.min(hex.len()));
    hex
}

pub fn normalize_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim_prefix(&resolved)
}

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            return PathBuf::from(home).join(rest);
        }
    } else if raw == "~" {
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(raw)
}

pub fn file_mtime_secs(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn file_mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub fn encode_png_fast(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let encoder = PngEncoder::new_with_quality(&mut buf, CompressionType::Default, FilterType::Sub);
    encoder
        .write_image(img.as_raw(), img.width(), img.height(), ColorType::Rgba8.into())
        .map_err(|e| format!("Failed to encode PNG: {e}"))?;
    Ok(buf)
}

pub fn alpha_composite_at(dst: &mut RgbaImage, src: &RgbaImage, ox: u32, oz: u32) {
    let dst_w = dst.width();
    let dst_h = dst.height();
    let src_w = src.width();
    let src_h = src.height();
    for sy in 0..src_h {
        let dy = oz + sy;
        if dy >= dst_h {
            break;
        }
        for sx in 0..src_w {
            let dx = ox + sx;
            if dx >= dst_w {
                break;
            }
            let sp = src.get_pixel(sx, sy).0;
            let sa = sp[3] as f64 / 255.0;
            if sp[3] == 0 {
                continue;
            }
            let dp = dst.get_pixel(dx, dy).0;
            if sp[3] == 255 || dp[3] == 0 {
                dst.put_pixel(dx, dy, image::Rgba(sp));
                continue;
            }
            let da = dp[3] as f64 / 255.0;
            let out_a = sa + da * (1.0 - sa);
            if out_a <= 0.0 {
                continue;
            }
            let inv = da * (1.0 - sa);
            let r = ((sp[0] as f64 * sa + dp[0] as f64 * inv) / out_a).round().clamp(0.0, 255.0) as u8;
            let g = ((sp[1] as f64 * sa + dp[1] as f64 * inv) / out_a).round().clamp(0.0, 255.0) as u8;
            let b = ((sp[2] as f64 * sa + dp[2] as f64 * inv) / out_a).round().clamp(0.0, 255.0) as u8;
            let a = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            dst.put_pixel(dx, dy, image::Rgba([r, g, b, a]));
        }
    }
}

pub fn atomic_write_bytes(target: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create cache dir {}: {e}", parent.display()))?;
    }
    let tmp_name = format!(
        "{}.{}.tmp",
        target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "tile".to_string()),
        std::process::id()
    );
    let tmp = target.with_file_name(tmp_name);
    std::fs::write(&tmp, data)
        .map_err(|e| format!("Failed to write temp file {}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, target) {
        // On Windows, rename fails if target already exists; remove then rename.
        if target.exists() {
            let _ = std::fs::remove_file(target);
            std::fs::rename(&tmp, target)
                .map_err(|e2| format!("Failed to move {} -> {}: {e2}", tmp.display(), target.display()))?;
        } else {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("Failed to move {} -> {}: {e}", tmp.display(), target.display()));
        }
    }
    Ok(())
}
