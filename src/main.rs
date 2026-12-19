//! Minecraft Local World Viewer & Xaero Map Combiner — Native Rust Edition.

mod anvil;
mod colors;
mod combiner;
mod nbt;
mod server;
mod state;
mod xaero;

use std::fs::File;
use std::io::BufWriter;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use tiny_http::Server;

use crate::anvil::{detect_world, export_map_png_to_writer};
use crate::server::handle_request;
use crate::state::{AppState, WorldSourceKind};
use crate::xaero::{export_xaero_png_to_writer, parse_input_paths, scan_xaero_maps};

#[derive(Parser, Debug)]
#[command(
    name = "minecraft-world-viewer",
    version,
    about = "Fast native Rust local browser viewer and parallel photo combiner for Minecraft Java saves & Xaero's World Map"
)]
struct Cli {
    /// Folder path, file path, or semicolon-separated list of paths
    world: Option<String>,

    /// Host interface to bind to
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Preferred localhost port
    #[arg(long, default_value_t = 8765)]
    port: u16,

    /// Parallel CPU worker threads for region rendering & photo combining
    #[arg(long)]
    workers: Option<usize>,

    /// Do not open the web browser automatically
    #[arg(long)]
    no_browser: bool,

    /// Run headless Rust photo combiner and write combined PNG directly to this file path
    #[arg(long, value_name = "OUTPUT_PNG")]
    export: Option<PathBuf>,

    /// Dimension for --export (overworld, nether, end)
    #[arg(long, default_value = "overworld")]
    dimension: String,

    /// Scale multiplier (1-4) for --export
    #[arg(long, default_value_t = 2)]
    scale: u32,
}

fn find_free_port(host: &str, start: u16) -> Result<u16, String> {
    for offset in 0..100u16 {
        let port = start.saturating_add(offset);
        if TcpListener::bind((host, port)).is_ok() {
            return Ok(port);
        }
    }
    Err(format!("No free port found on {host} starting from {start}"))
}

fn resolve_app_dir() -> PathBuf {
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.join("static").is_dir() {
            return cwd;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn main() {
    let cli = Cli::parse();
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let default_workers = cpu_count.clamp(2, 16);
    let workers = cli
        .workers
        .unwrap_or(default_workers)
        .clamp(1, cpu_count.max(1));

    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build_global();

    let app_dir = resolve_app_dir();
    let state = Arc::new(AppState::new(app_dir, workers));

    if let Some(raw_input) = &cli.world {
        let parsed = parse_input_paths(raw_input);
        if parsed.is_empty() {
            eprintln!("World or Xaero path not found: {raw_input}");
        } else if parsed.len() == 1 && parsed[0].is_dir() {
            let info = detect_world(&parsed[0]);
            if info.valid {
                let mut guard = state.world.write().expect("world lock poisoned");
                guard.world_path = Some(PathBuf::from(&info.path));
                guard.source_kind = Some(WorldSourceKind::World);
                println!("Loaded world: {}", info.path);
            } else if let Some(xaero_info) = scan_xaero_maps(&state, &parsed) {
                println!("Loaded Xaero map: {} ({})", xaero_info.name, xaero_info.path);
            } else {
                eprintln!("Path is not a Minecraft save or readable Xaero map: {raw_input}");
            }
        } else if let Some(xaero_info) = scan_xaero_maps(&state, &parsed) {
            println!("Loaded Xaero maps: {} ({})", xaero_info.name, xaero_info.path);
        } else {
            eprintln!("Path is not a readable Xaero map/image source: {raw_input}");
        }
    }

    // Headless Rust Photo Combiner CLI mode (--export output.png)
    if let Some(out_path) = &cli.export {
        let (world_path, is_xaero) = {
            let guard = state.world.read().expect("world lock poisoned");
            (
                guard.world_path.clone(),
                guard.source_kind == Some(WorldSourceKind::Xaero),
            )
        };
        if world_path.is_none() && !is_xaero {
            eprintln!("Provide a valid Minecraft save, Xaero map, or tile image folder to --export.");
            std::process::exit(1);
        }
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    eprintln!("Failed to create output directory: {e}");
                    std::process::exit(1);
                }
            }
        }
        let file = match File::create(out_path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("Failed to create {}: {e}", out_path.display());
                std::process::exit(1);
            }
        };
        let mut writer = BufWriter::with_capacity(512 * 1024, file);
        let t0 = Instant::now();
        let res = if let Some(world) = world_path {
            export_map_png_to_writer(&state, &world, &cli.dimension, cli.scale, &mut writer)
        } else {
            export_xaero_png_to_writer(&state, &cli.dimension, cli.scale, &mut writer)
        };
        match res {
            Ok((w, h, _)) => {
                let _ = std::io::Write::flush(&mut writer);
                let size_mb = std::fs::metadata(out_path)
                    .map(|m| m.len() as f64 / (1024.0 * 1024.0))
                    .unwrap_or(0.0);
                println!(
                    "Combined {}x{} PNG ({:.2} MB) written to {} in {:.2}s",
                    w,
                    h,
                    size_mb,
                    out_path.display(),
                    t0.elapsed().as_secs_f64()
                );
                return;
            }
            Err(e) => {
                eprintln!("Photo combine failed: {e}");
                std::process::exit(1);
            }
        }
    }

    let port = match find_free_port(&cli.host, cli.port) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let bind_addr = format!("{}:{}", cli.host, port);
    let server = match Server::http(&bind_addr) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("Failed to bind HTTP server on {bind_addr}: {e}");
            std::process::exit(1);
        }
    };

    let url = format!("http://{}:{}/", cli.host, port);
    println!(
        "Minecraft World Viewer (Rust v{}) running at {url}",
        env!("CARGO_PKG_VERSION")
    );
    println!("Region render workers: {}", state.render_workers);
    {
        let guard = state.world.read().expect("world lock poisoned");
        if guard.world_path.is_none() && guard.xaero_paths.is_empty() {
            println!("No world loaded yet. Paste a save-folder or Xaero path into the browser UI.");
        }
    }

    if !cli.no_browser {
        let open_url = url.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(350));
            let _ = open::that(&open_url);
        });
    }

    // Fixed bounded HTTP worker pool avoids spawning a new OS thread per tile request
    let http_workers = (state.render_workers * 2).clamp(8, 32);
    let (tx, rx) = mpsc::channel::<tiny_http::Request>();
    let rx = Arc::new(Mutex::new(rx));
    let mut handles = Vec::with_capacity(http_workers);
    for i in 0..http_workers {
        let rx_worker = Arc::clone(&rx);
        let st = Arc::clone(&state);
        let srv = Arc::clone(&server);
        if let Ok(h) = std::thread::Builder::new()
            .name(format!("http-worker-{i}"))
            .spawn(move || loop {
                let req = {
                    let guard = rx_worker.lock().expect("http queue poisoned");
                    guard.recv()
                };
                match req {
                    Ok(request) => handle_request(request, Arc::clone(&st), Arc::clone(&srv)),
                    Err(_) => break,
                }
            })
        {
            handles.push(h);
        }
    }

    for request in server.incoming_requests() {
        if state.shutdown_requested.load(Ordering::SeqCst) {
            break;
        }
        if tx.send(request).is_err() {
            break;
        }
    }
    drop(tx);
    for h in handles {
        let _ = h.join();
    }
}
