//! Multi-threaded localhost HTTP server and JSON/tile API matching the frontend UI.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tiny_http::{Header, Request, Response, Server, StatusCode};
use url::Url;

use crate::anvil::{
    chunk_cache_status, clear_tile_cache, compute_bounds, connected_region_area, detect_world,
    export_map_png, get_tile, list_regions, start_prefetch,
};
use crate::state::{AppState, RegionCoord, WorldSourceKind};
use crate::xaero::{
    export_merged_xaero_zip, export_xaero_png, parse_input_paths, render_combined_xaero_tile,
    scan_xaero_maps, xaero_bounds,
};

const EMBEDDED_INDEX_HTML: &[u8] = include_bytes!("../static/index.html");
const EMBEDDED_APP_JS: &[u8] = include_bytes!("../static/app.js");
const EMBEDDED_STYLES_CSS: &[u8] = include_bytes!("../static/styles.css");

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid HTTP header")
}

fn respond_json(req: Request, status: u16, payload: Value) {
    let body = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{}".to_vec());
    let resp = Response::from_data(body)
        .with_chunked_threshold(usize::MAX)
        .with_status_code(StatusCode(status))
        .with_header(header("Content-Type", "application/json; charset=utf-8"))
        .with_header(header("Cache-Control", "no-store"))
        .with_header(header("Server", "MCWorldViewer-Rust/1.1"));
    let _ = req.respond(resp);
}

fn respond_bytes(
    req: Request,
    status: u16,
    content_type: &str,
    cache_control: Option<&str>,
    content_disposition: Option<&str>,
    data: Vec<u8>,
) {
    let mut resp = Response::from_data(data)
        .with_chunked_threshold(usize::MAX)
        .with_status_code(StatusCode(status))
        .with_header(header("Content-Type", content_type))
        .with_header(header("Server", "MCWorldViewer-Rust/1.1"));
    if let Some(cc) = cache_control {
        resp = resp.with_header(header("Cache-Control", cc));
    }
    if let Some(cd) = content_disposition {
        resp = resp.with_header(header("Content-Disposition", cd));
    }
    let _ = req.respond(resp);
}

fn parse_url_and_query(raw_url: &str) -> (String, HashMap<String, String>) {
    let dummy = format!("http://localhost{raw_url}");
    match Url::parse(&dummy) {
        Ok(u) => {
            let path = u.path().to_string();
            let mut qs = HashMap::new();
            for (k, v) in u.query_pairs() {
                qs.entry(k.into_owned()).or_insert_with(|| v.into_owned());
            }
            (path, qs)
        }
        Err(_) => (raw_url.to_string(), HashMap::new()),
    }
}

fn is_truthy(val: Option<&String>, default_val: bool) -> bool {
    match val.map(|s| s.as_str()) {
        Some("0" | "false" | "False" | "no" | "NO") => false,
        Some("1" | "true" | "True" | "yes" | "YES") => true,
        _ => default_val,
    }
}

fn spawn_restart(state: Arc<AppState>, server: Arc<Server>) -> bool {
    if state.restarting.swap(true, Ordering::SeqCst) {
        return false;
    }
    let app_dir = state.app_dir.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        state.shutdown_requested.store(true, Ordering::SeqCst);
        server.unblock();
        std::thread::sleep(Duration::from_millis(500));

        let bat = app_dir.join("run_windows.bat");
        if cfg!(target_os = "windows") && bat.exists() {
            let _ = Command::new("cmd")
                .args(["/C", "start", "", &bat.to_string_lossy()])
                .current_dir(&app_dir)
                .spawn();
        } else if let Ok(exe) = std::env::current_exe() {
            let args: Vec<String> = std::env::args().skip(1).collect();
            let _ = Command::new(exe).args(args).current_dir(&app_dir).spawn();
        }
    });
    true
}

pub fn handle_request(req: Request, state: Arc<AppState>, server: Arc<Server>) {
    let (path, qs) = parse_url_and_query(req.url());
    match path.as_str() {
        "/api/status" => handle_status(req, &state),
        "/api/restart" => {
            let started = spawn_restart(state, server);
            respond_json(req, 200, json!({ "restarting": true, "started": started }));
        }
        "/api/open" => handle_open(req, &state, &qs),
        "/api/xaero/sources" => handle_xaero_sources(req, &state),
        "/api/xaero/toggle-source" => handle_xaero_toggle_source(req, &state, &qs),
        "/api/xaero/set-sources" => handle_xaero_set_sources(req, &state, &qs),
        "/api/xaero/export-merged" => handle_xaero_export_merged(req, &state),
        "/api/regions" => handle_regions(req, &state, &qs),
        "/api/prefetch" => handle_prefetch(req, state, &qs),
        "/api/chunk-cache-status" => handle_chunk_cache_status(req, &state, &qs),
        "/api/clear-cache" => handle_clear_cache(req, &state, &qs),
        "/api/export" => handle_export(req, &state, &qs),
        "/api/tile" => handle_tile(req, &state, &qs),
        _ => handle_static(req, &state, &path),
    }
}

fn handle_status(req: Request, state: &AppState) {
    let world_val = {
        let guard = state.world.read().expect("world lock poisoned");
        if guard.source_kind == Some(WorldSourceKind::Xaero) && !guard.xaero_paths.is_empty() {
            let dims = json!({
                "overworld": guard.xaero_tiles_map.keys().filter(|(d, _, _)| d == "overworld").count(),
                "nether": guard.xaero_tiles_map.keys().filter(|(d, _, _)| d == "nether").count(),
                "end": guard.xaero_tiles_map.keys().filter(|(d, _, _)| d == "end").count(),
            });
            let name = if guard.xaero_sources.len() > 1 {
                format!("Combined Xaero Maps ({} sources)", guard.xaero_sources.len())
            } else {
                guard
                    .xaero_sources
                    .first()
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "Xaero Map".to_string())
            };
            let joined = guard
                .xaero_paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("; ");
            json!({
                "path": joined,
                "name": name,
                "type": "xaero",
                "combined": guard.xaero_sources.len() > 1,
                "valid": true,
                "sources": guard.xaero_sources,
                "dimensions": dims,
                "totalRegions": guard.xaero_tiles_map.len(),
            })
        } else if let Some(wp) = &guard.world_path {
            serde_json::to_value(detect_world(wp)).unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    };
    respond_json(req, 200, json!({ "world": world_val }));
}

fn handle_open(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let raw = qs.get("path").map(|s| s.as_str()).unwrap_or("");
    let parsed_paths = parse_input_paths(raw);
    if parsed_paths.is_empty() {
        respond_json(
            req,
            400,
            json!({ "error": "Folder or file path does not exist." }),
        );
        return;
    }

    if parsed_paths.len() == 1 && parsed_paths[0].is_dir() {
        let info = detect_world(&parsed_paths[0]);
        if info.valid {
            {
                let mut guard = state.world.write().expect("world lock poisoned");
                guard.world_path = Some(Path::new(&info.path).to_path_buf());
                guard.source_kind = Some(WorldSourceKind::World);
                guard.xaero_paths.clear();
                guard.xaero_tiles.clear();
                guard.xaero_sources.clear();
                guard.xaero_tiles_map.clear();
                guard.xaero_enabled_sources.clear();
            }
            respond_json(req, 200, json!({ "world": info }));
            return;
        }
    }

    match scan_xaero_maps(state, &parsed_paths) {
        Some(xaero_info) => respond_json(req, 200, json!({ "world": xaero_info })),
        None => respond_json(
            req,
            400,
            json!({ "error": "Path is not a Minecraft save or readable Xaero map/image source." }),
        ),
    }
}

fn handle_xaero_sources(req: Request, state: &AppState) {
    let guard = state.world.read().expect("world lock poisoned");
    let enabled: Vec<String> = guard.xaero_enabled_sources.iter().cloned().collect();
    respond_json(
        req,
        200,
        json!({
            "sources": guard.xaero_sources,
            "enabled": enabled,
        }),
    );
}

fn active_xaero_dims(guard: &crate::state::WorldState) -> HashMap<&'static str, usize> {
    let mut dims = HashMap::from([("overworld", 0usize), ("nether", 0usize), ("end", 0usize)]);
    for ((d, _, _), layers) in &guard.xaero_tiles_map {
        if layers
            .iter()
            .any(|l| guard.xaero_enabled_sources.contains(&l.source_id))
        {
            if let Some(slot) = dims.get_mut(d.as_str()) {
                *slot += 1;
            }
        }
    }
    dims
}

fn handle_xaero_toggle_source(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let source_id = qs.get("id").cloned().unwrap_or_default();
    let enabled = is_truthy(qs.get("enabled"), true);
    let mut guard = state.world.write().expect("world lock poisoned");
    if enabled {
        guard.xaero_enabled_sources.insert(source_id.clone());
    } else {
        guard.xaero_enabled_sources.remove(&source_id);
    }
    for s in &mut guard.xaero_sources {
        if s.id == source_id {
            s.enabled = enabled;
        }
    }
    let active_dims = active_xaero_dims(&guard);
    let enabled_list: Vec<String> = guard.xaero_enabled_sources.iter().cloned().collect();
    respond_json(
        req,
        200,
        json!({
            "sources": guard.xaero_sources,
            "enabled": enabled_list,
            "dimensions": active_dims,
        }),
    );
}

fn handle_xaero_set_sources(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let ids_str = qs.get("ids").map(|s| s.as_str()).unwrap_or("");
    let active_ids: HashSet<String> = ids_str
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    let mut guard = state.world.write().expect("world lock poisoned");
    guard.xaero_enabled_sources = active_ids.clone();
    for s in &mut guard.xaero_sources {
        s.enabled = active_ids.contains(&s.id);
    }
    let active_dims = active_xaero_dims(&guard);
    let enabled_list: Vec<String> = guard.xaero_enabled_sources.iter().cloned().collect();
    respond_json(
        req,
        200,
        json!({
            "sources": guard.xaero_sources,
            "enabled": enabled_list,
            "dimensions": active_dims,
        }),
    );
}

fn handle_xaero_export_merged(req: Request, state: &AppState) {
    let is_xaero = {
        let guard = state.world.read().expect("world lock poisoned");
        guard.source_kind == Some(WorldSourceKind::Xaero)
    };
    if !is_xaero {
        respond_json(req, 400, json!({ "error": "No Xaero map loaded." }));
        return;
    }
    match export_merged_xaero_zip(state) {
        Ok((data, filename)) => {
            let cd = format!("attachment; filename=\"{filename}\"");
            respond_bytes(req, 200, "application/zip", Some("no-store"), Some(&cd), data);
        }
        Err(e) => respond_json(req, 500, json!({ "error": e })),
    }
}

fn handle_regions(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let dim = qs
        .get("dimension")
        .map(|s| s.as_str())
        .unwrap_or("overworld");

    let (world_path, is_xaero, xaero_regs) = {
        let guard = state.world.read().expect("world lock poisoned");
        if guard.source_kind == Some(WorldSourceKind::Xaero) {
            let mut active_regs = Vec::new();
            for ((d, rx, rz), layers) in &guard.xaero_tiles_map {
                if d == dim
                    && (guard.xaero_enabled_sources.is_empty()
                        || layers
                            .iter()
                            .any(|l| guard.xaero_enabled_sources.contains(&l.source_id)))
                {
                    active_regs.push(RegionCoord { rx: *rx, rz: *rz });
                }
            }
            active_regs.sort_by_key(|r| (r.rz, r.rx));
            (None, true, active_regs)
        } else {
            (guard.world_path.clone(), false, Vec::new())
        }
    };

    if is_xaero {
        let bounds = xaero_bounds(&xaero_regs);
        respond_json(
            req,
            200,
            json!({
                "regions": xaero_regs,
                "totalRegions": xaero_regs.len(),
                "source": "xaero",
                "bounds": bounds,
            }),
        );
        return;
    }

    let world = match world_path {
        Some(w) => w,
        None => {
            respond_json(req, 400, json!({ "error": "No world folder selected." }));
            return;
        }
    };
    let all_regs = list_regions(&world, dim);
    let regs = connected_region_area(&all_regs);
    let bounds = compute_bounds(&regs);
    respond_json(
        req,
        200,
        json!({
            "regions": regs,
            "totalRegions": all_regs.len(),
            "bounds": bounds,
        }),
    );
}

fn handle_prefetch(req: Request, state: Arc<AppState>, qs: &HashMap<String, String>) {
    let dim = qs
        .get("dimension")
        .map(|s| s.as_str())
        .unwrap_or("overworld");

    let (world_path, xaero_count) = {
        let guard = state.world.read().expect("world lock poisoned");
        if guard.source_kind == Some(WorldSourceKind::Xaero) {
            let count = guard
                .xaero_tiles_map
                .iter()
                .filter(|((d, _, _), layers)| {
                    d == dim
                        && (guard.xaero_enabled_sources.is_empty()
                            || layers
                                .iter()
                                .any(|l| guard.xaero_enabled_sources.contains(&l.source_id)))
                })
                .count();
            (None, Some(count))
        } else {
            (guard.world_path.clone(), None)
        }
    };

    if let Some(count) = xaero_count {
        respond_json(
            req,
            200,
            json!({ "started": false, "regions": count, "source": "xaero" }),
        );
        return;
    }

    let world = match world_path {
        Some(w) => w,
        None => {
            respond_json(req, 400, json!({ "error": "No world folder selected." }));
            return;
        }
    };
    let regs = connected_region_area(&list_regions(&world, dim));
    let count = regs.len();
    let started = start_prefetch(state, world, dim.to_string(), regs);
    respond_json(req, 200, json!({ "started": started, "regions": count }));
}

fn handle_chunk_cache_status(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let dim = qs
        .get("dimension")
        .map(|s| s.as_str())
        .unwrap_or("overworld");

    let (world_path, xaero_resp) = {
        let guard = state.world.read().expect("world lock poisoned");
        if guard.source_kind == Some(WorldSourceKind::Xaero) {
            let all_chunks: Vec<usize> = (0..1024).collect();
            let active_regs: Vec<Value> = guard
                .xaero_tiles_map
                .iter()
                .filter(|((d, _, _), layers)| {
                    d == dim
                        && (guard.xaero_enabled_sources.is_empty()
                            || layers
                                .iter()
                                .any(|l| guard.xaero_enabled_sources.contains(&l.source_id)))
                })
                .map(|((_, rx, rz), _)| {
                    json!({
                        "rx": rx,
                        "rz": rz,
                        "status": "cached",
                        "chunks": all_chunks,
                    })
                })
                .collect();
            let total = active_regs.len() * 1024;
            (
                None,
                Some(json!({
                    "regions": active_regs,
                    "cachedChunks": total,
                    "newChunks": 0,
                    "totalChunks": total,
                    "source": "xaero",
                })),
            )
        } else {
            (guard.world_path.clone(), None)
        }
    };

    if let Some(resp) = xaero_resp {
        respond_json(req, 200, resp);
        return;
    }

    let world = match world_path {
        Some(w) => w,
        None => {
            respond_json(req, 400, json!({ "error": "No world folder selected." }));
            return;
        }
    };
    let regs = connected_region_area(&list_regions(&world, dim));
    let status = chunk_cache_status(&state.cache_root, &world, dim, &regs);
    respond_json(req, 200, serde_json::to_value(status).unwrap_or(Value::Null));
}

fn handle_clear_cache(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let dim = qs
        .get("dimension")
        .map(|s| s.as_str())
        .unwrap_or("overworld");
    let all_dims = is_truthy(qs.get("all"), false);

    let (world_path, is_xaero) = {
        let guard = state.world.read().expect("world lock poisoned");
        (
            guard.world_path.clone(),
            guard.source_kind == Some(WorldSourceKind::Xaero),
        )
    };
    if is_xaero {
        respond_json(
            req,
            200,
            json!({ "deleted": 0, "dimension": dim, "source": "xaero" }),
        );
        return;
    }
    let world = match world_path {
        Some(w) => w,
        None => {
            respond_json(req, 400, json!({ "error": "No world folder selected." }));
            return;
        }
    };
    let deleted = clear_tile_cache(state, &world, if all_dims { None } else { Some(dim) });
    let dim_val = if all_dims { Value::Null } else { json!(dim) };
    respond_json(req, 200, json!({ "deleted": deleted, "dimension": dim_val }));
}

fn handle_export(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let dim = qs
        .get("dimension")
        .map(|s| s.as_str())
        .unwrap_or("overworld");
    let scale = qs
        .get("scale")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);

    let (world_path, is_xaero) = {
        let guard = state.world.read().expect("world lock poisoned");
        (
            guard.world_path.clone(),
            guard.source_kind == Some(WorldSourceKind::Xaero),
        )
    };

    let result = if let Some(world) = world_path {
        export_map_png(state, &world, dim, scale)
    } else if is_xaero {
        export_xaero_png(state, dim, scale)
    } else {
        respond_json(req, 400, json!({ "error": "No world selected" }));
        return;
    };

    match result {
        Ok((data, filename)) => {
            let cd = format!("attachment; filename=\"{filename}\"");
            respond_bytes(req, 200, "image/png", Some("no-store"), Some(&cd), data);
        }
        Err(e) => respond_json(req, 500, json!({ "error": e })),
    }
}

fn handle_tile(req: Request, state: &AppState, qs: &HashMap<String, String>) {
    let dim = qs
        .get("dimension")
        .map(|s| s.as_str())
        .unwrap_or("overworld");
    let rx = qs
        .get("rx")
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);
    let rz = qs
        .get("rz")
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(0);
    let xaero_mode = qs
        .get("xaeroMode")
        .map(|s| s.as_str())
        .unwrap_or("combined");
    let xaero_shade = is_truthy(qs.get("xaeroShade"), true);

    let (world_path, is_xaero) = {
        let guard = state.world.read().expect("world lock poisoned");
        (
            guard.world_path.clone(),
            guard.source_kind == Some(WorldSourceKind::Xaero),
        )
    };

    let tile_path = if let Some(world) = world_path {
        match get_tile(state, &world, dim, rx, rz) {
            Ok(p) => p,
            Err(e) => {
                respond_json(req, 500, json!({ "error": e }));
                return;
            }
        }
    } else if is_xaero {
        match render_combined_xaero_tile(state, dim, rx, rz, xaero_mode, xaero_shade) {
            Ok(p) if p.exists() => p,
            Ok(_) => {
                respond_json(req, 404, json!({ "error": "Xaero tile not found" }));
                return;
            }
            Err(e) => {
                respond_json(req, 500, json!({ "error": e }));
                return;
            }
        }
    } else {
        respond_json(req, 400, json!({ "error": "No world selected" }));
        return;
    };

    let data = match std::fs::read(&tile_path) {
        Ok(b) => b,
        Err(e) => {
            respond_json(req, 500, json!({ "error": format!("Failed to read tile: {e}") }));
            return;
        }
    };

    let ext = tile_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let ctype = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "image/png",
    };

    respond_bytes(
        req,
        200,
        ctype,
        Some("public, max-age=86400"),
        None,
        data,
    );
}

fn handle_static(req: Request, state: &AppState, path: &str) {
    let rel = if path == "/" || path.is_empty() {
        "index.html"
    } else {
        path.trim_start_matches('/')
    };
    if rel.contains("..") {
        respond_json(req, 404, json!({ "error": "Not found" }));
        return;
    }

    let disk_target = state.static_dir.join(rel);
    let data = if disk_target.exists() && disk_target.is_file() {
        match std::fs::read(&disk_target) {
            Ok(b) => b,
            Err(_) => {
                respond_json(req, 500, json!({ "error": "Failed to read static file" }));
                return;
            }
        }
    } else {
        // Fallback to compile-time embedded UI assets for single-binary portability
        match rel {
            "index.html" => EMBEDDED_INDEX_HTML.to_vec(),
            "app.js" => EMBEDDED_APP_JS.to_vec(),
            "styles.css" => EMBEDDED_STYLES_CSS.to_vec(),
            _ => {
                respond_json(req, 404, json!({ "error": "Not found" }));
                return;
            }
        }
    };

    let ctype = if rel.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if rel.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if rel.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if rel.ends_with(".png") {
        "image/png"
    } else {
        "text/plain; charset=utf-8"
    };

    respond_bytes(req, 200, ctype, None, None, data);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn http_get(port: u16, path: &str) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        let split = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header separator");
        let header_str = String::from_utf8_lossy(&buf[..split]).into_owned();
        let body = buf[split + 4..].to_vec();
        let status = header_str
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        (status, header_str, body)
    }

    #[test]
    fn test_http_api_end_to_end() {
        let tmp = std::env::temp_dir().join(format!("mc_viewer_http_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let s1 = tmp.join("xaero").join("Multiplayer_srv1").join("null").join("mw$1");
        let s2 = tmp.join("xaero").join("Multiplayer_srv2").join("DIM-1").join("mw$2");
        std::fs::create_dir_all(&s1).unwrap();
        std::fs::create_dir_all(&s2).unwrap();
        image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 180, 40, 255]))
            .save(s1.join("0_0.png"))
            .unwrap();
        image::RgbaImage::from_pixel(32, 32, image::Rgba([180, 40, 20, 255]))
            .save(s2.join("1_-1.png"))
            .unwrap();

        let state = Arc::new(AppState::new(tmp.clone(), 2));
        let server = Arc::new(Server::http("127.0.0.1:0").expect("bind ephemeral port"));
        let port = server.server_addr().to_ip().expect("ip addr").port();

        let st_bg = Arc::clone(&state);
        let srv_bg = Arc::clone(&server);
        let handle = std::thread::spawn(move || {
            for req in srv_bg.incoming_requests() {
                if st_bg.shutdown_requested.load(Ordering::SeqCst) {
                    break;
                }
                handle_request(req, Arc::clone(&st_bg), Arc::clone(&srv_bg));
            }
        });

        // 1. Embedded index.html serves cleanly even without static/ in tmp
        let (code, _, body) = http_get(port, "/");
        assert_eq!(code, 200);
        assert!(String::from_utf8_lossy(&body).contains("Minecraft World Viewer"));

        // 2. Initial status has null world
        let (code, _, body) = http_get(port, "/api/status");
        assert_eq!(code, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert!(v["world"].is_null());

        // 3. Open Xaero folder
        let xaero_root = tmp.join("xaero");
        let encoded = url::form_urlencoded::byte_serialize(xaero_root.to_string_lossy().as_bytes())
            .collect::<String>();
        let (code, _, body) = http_get(port, &format!("/api/open?path={encoded}"));
        assert_eq!(code, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["world"]["type"], "xaero");
        assert_eq!(v["world"]["combined"], true);
        assert_eq!(v["world"]["dimensions"]["overworld"], 1);
        assert_eq!(v["world"]["dimensions"]["nether"], 1);

        // 4. Fetch regions & tile PNG
        let (code, _, body) = http_get(port, "/api/regions?dimension=overworld");
        assert_eq!(code, 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["regions"].as_array().unwrap().len(), 1);

        let (code, hdrs, body) = http_get(port, "/api/tile?dimension=overworld&rx=0&rz=0");
        assert_eq!(code, 200);
        assert!(hdrs.to_ascii_lowercase().contains("image/png"));
        assert!(
            body.starts_with(b"\x89PNG"),
            "Unexpected tile body: hdrs={hdrs:?}, len={}, head={:?}",
            body.len(),
            &body[..body.len().min(24)]
        );

        // 5. Export PNG and merged Xaero ZIP
        let (code, _, body) = http_get(port, "/api/export?dimension=overworld&scale=1");
        assert_eq!(code, 200);
        assert!(body.starts_with(b"\x89PNG"));

        let (code, _, body) = http_get(port, "/api/xaero/export-merged");
        assert_eq!(code, 200);
        assert!(body.starts_with(b"PK"));

        // Shut down test server cleanly
        state.shutdown_requested.store(true, Ordering::SeqCst);
        server.unblock();
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
