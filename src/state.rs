//! Shared application state, synchronization primitives, fast PNG/compositing, and bounded tile cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::UNIX_EPOCH;

use image::RgbaImage;
use serde::Serialize;
use sha1::{Digest, Sha1};

pub const CACHE_VERSION: &str = "v9";
const MEM_TILE_CACHE_CAPACITY: usize = 128;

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

#[derive(Default)]
struct TileMemCache {
    map: HashMap<PathBuf, (u128, Arc<Vec<u8>>)>,
    order: VecDeque<PathBuf>,
}

impl TileMemCache {
    fn get(&self, path: &Path, mtime_ns: u128) -> Option<Arc<Vec<u8>>> {
        let (cached_mtime, bytes) = self.map.get(path)?;
        if *cached_mtime == mtime_ns {
            Some(Arc::clone(bytes))
        } else {
            None
        }
    }

    fn insert(&mut self, path: PathBuf, mtime_ns: u128, bytes: Arc<Vec<u8>>) {
        if !self.map.contains_key(&path) {
            if self.order.len() >= MEM_TILE_CACHE_CAPACITY {
                if let Some(evicted) = self.order.pop_front() {
                    self.map.remove(&evicted);
                }
            }
            self.order.push_back(path.clone());
        }
        self.map.insert(path, (mtime_ns, bytes));
    }

    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

pub struct AppState {
    pub app_dir: PathBuf,
    pub static_dir: PathBuf,
    pub cache_root: PathBuf,
    pub render_workers: usize,
    pub world: RwLock<WorldState>,
    pub tile_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    tile_mem_cache: RwLock<TileMemCache>,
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
            tile_mem_cache: RwLock::new(TileMemCache::default()),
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
        self.tile_locks.lock().expect("tile_locks poisoned").clear();
        self.tile_mem_cache
            .write()
            .expect("tile_mem_cache poisoned")
            .clear();
    }

    /// Reads a cached tile PNG from RAM if fresh, otherwise loads from disk and caches in RAM.
    pub fn read_tile_cached(&self, path: &Path) -> Result<Arc<Vec<u8>>, String> {
        let mtime_ns = file_mtime_nanos(path);
        if mtime_ns != 0 {
            let guard = self.tile_mem_cache.read().expect("tile_mem_cache poisoned");
            if let Some(hit) = guard.get(path, mtime_ns) {
                return Ok(hit);
            }
        }
        let bytes = Arc::new(
            std::fs::read(path).map_err(|e| format!("Failed to read tile {}: {e}", path.display()))?,
        );
        if mtime_ns != 0 {
            let mut guard = self.tile_mem_cache.write().expect("tile_mem_cache poisoned");
            guard.insert(path.to_path_buf(), mtime_ns, Arc::clone(&bytes));
        }
        Ok(bytes)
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

#[inline]
pub fn file_mtime_secs(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[inline]
pub fn file_mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Fast LZ77-compressed PNG encoder with Sub scanline filtering (small files + fast encoding).
pub fn encode_png_fast(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = Vec::with_capacity((img.width() * img.height()) as usize / 8 + 1024);
    {
        let mut encoder = png::Encoder::new(&mut buf, img.width(), img.height());
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Balanced);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("Failed to write PNG header: {e}"))?;
        writer
            .write_image_data(img.as_raw())
            .map_err(|e| format!("Failed to encode PNG data: {e}"))?;
    }
    Ok(buf)
}

/// Fast flat-slice integer Porter-Duff Source-Over alpha compositing.
pub fn alpha_composite_at(dst: &mut RgbaImage, src: &RgbaImage, ox: u32, oz: u32) {
    let dst_w = dst.width() as usize;
    let dst_h = dst.height() as usize;
    let src_w = src.width() as usize;
    let src_h = src.height() as usize;
    let ox = ox as usize;
    let oz = oz as usize;

    if ox >= dst_w || oz >= dst_h {
        return;
    }
    let copy_w = src_w.min(dst_w - ox);
    let copy_h = src_h.min(dst_h - oz);
    let dst_stride = dst_w * 4;
    let src_stride = src_w * 4;

    let dst_raw = dst.as_mut();
    let src_raw = src.as_raw();

    for sy in 0..copy_h {
        let s_row = &src_raw[sy * src_stride..sy * src_stride + copy_w * 4];
        let d_off = (oz + sy) * dst_stride + ox * 4;
        let d_row = &mut dst_raw[d_off..d_off + copy_w * 4];

        for (dp, sp) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)) {
            let sa = sp[3] as u32;
            if sa == 0 {
                continue;
            }
            let da = dp[3] as u32;
            if sa == 255 || da == 0 {
                dp.copy_from_slice(sp);
                continue;
            }
            let inv_sa = 255 - sa;
            let da_inv = da * inv_sa;
            let out_a_255 = sa * 255 + da_inv;
            if out_a_255 == 0 {
                continue;
            }
            let half = out_a_255 / 2;
            dp[0] = (((sp[0] as u32 * sa * 255) + (dp[0] as u32 * da_inv) + half) / out_a_255) as u8;
            dp[1] = (((sp[1] as u32 * sa * 255) + (dp[1] as u32 * da_inv) + half) / out_a_255) as u8;
            dp[2] = (((sp[2] as u32 * sa * 255) + (dp[2] as u32 * da_inv) + half) / out_a_255) as u8;
            dp[3] = ((out_a_255 + 127) / 255) as u8;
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
