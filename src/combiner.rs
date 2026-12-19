//! Ultra-fast streaming, multi-threaded Rust photo combiner and parallel PNG encoder.
//!
//! Instead of loading every region tile into RAM, allocating a giant full-resolution canvas,
//! resizing single-threaded, and running single-threaded PNG compression, this combiner:
//! 1. Processes one horizontal region strip (`tile_size` source rows) at a time (constant strip RAM).
//! 2. Loads/renders all tiles in each strip in parallel via Rayon.
//! 3. Upscales nearest-neighbor scanlines on-the-fly using PNG `Sub` filter for each source row
//!    and PNG `Up` filter (all-zero diff!) for duplicated vertical `scale > 1` rows.
//! 4. Compresses scanline bands across all CPU cores in parallel using `zlib-rs` raw deflate
//!    (`FlushCompress::Sync`), combines Adler-32 checksums via `adler32_combine`, and streams
//!    100% spec-compliant `IDAT` chunks directly to any `std::io::Write`.

use std::collections::HashMap;
use std::io::Write;

use flate2::{Compress, Compression, FlushCompress, Status};
use image::RgbaImage;
use rayon::prelude::*;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const ADLER_MOD: u64 = 65521;
const IDAT_MAX_CHUNK: usize = 256 * 1024;
const ROWS_PER_DEFLATE_BAND: usize = 32;

/// Combines two Adler-32 checksums `adler1` (first block) and `adler2` (second block of `len2` bytes).
#[inline]
fn adler32_combine(adler1: u32, adler2: u32, len2: usize) -> u32 {
    let rem = (len2 as u64) % ADLER_MOD;
    let mut sum1 = (adler1 & 0xFFFF) as u64;
    let mut sum2 = (rem * sum1) % ADLER_MOD;
    sum1 += ((adler2 & 0xFFFF) as u64) + ADLER_MOD - 1;
    sum2 += (((adler1 >> 16) & 0xFFFF) as u64)
        + (((adler2 >> 16) & 0xFFFF) as u64)
        + ADLER_MOD
        - rem;
    if sum1 >= ADLER_MOD {
        sum1 -= ADLER_MOD;
    }
    if sum1 >= ADLER_MOD {
        sum1 -= ADLER_MOD;
    }
    if sum2 >= (ADLER_MOD << 1) {
        sum2 -= ADLER_MOD << 1;
    }
    if sum2 >= ADLER_MOD {
        sum2 -= ADLER_MOD;
    }
    ((sum2 << 16) | sum1) as u32
}

fn write_png_chunk<W: Write>(out: &mut W, chunk_type: &[u8; 4], data: &[u8]) -> Result<(), String> {
    let len = u32::try_from(data.len())
        .map_err(|_| "PNG chunk exceeds 4 GiB limit".to_string())?;
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(chunk_type);
    hasher.update(data);
    let crc = hasher.finalize();

    out.write_all(&len.to_be_bytes())
        .map_err(|e| format!("PNG write error: {e}"))?;
    out.write_all(chunk_type)
        .map_err(|e| format!("PNG write error: {e}"))?;
    out.write_all(data)
        .map_err(|e| format!("PNG write error: {e}"))?;
    out.write_all(&crc.to_be_bytes())
        .map_err(|e| format!("PNG write error: {e}"))?;
    Ok(())
}

fn write_idat_stream<W: Write>(out: &mut W, data: &[u8]) -> Result<(), String> {
    for slice in data.chunks(IDAT_MAX_CHUNK) {
        write_png_chunk(out, b"IDAT", slice)?;
    }
    Ok(())
}

/// Raw-deflates `input` with `FlushCompress::Sync`, producing a byte-aligned non-final deflate block.
fn deflate_sync_block(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut comp = Compress::new(Compression::fast(), false);
    let mut out = Vec::with_capacity((input.len() / 8).max(256));
    let mut tmp = [0u8; 32 * 1024];

    let mut in_pos = 0usize;
    while in_pos < input.len() {
        let before_in = comp.total_in();
        let before_out = comp.total_out();
        let status = comp
            .compress(&input[in_pos..], &mut tmp, FlushCompress::None)
            .map_err(|e| format!("Deflate error: {e}"))?;
        let consumed = (comp.total_in() - before_in) as usize;
        let produced = (comp.total_out() - before_out) as usize;
        in_pos += consumed;
        if produced > 0 {
            out.extend_from_slice(&tmp[..produced]);
        }
        if status == Status::StreamEnd {
            break;
        }
    }

    loop {
        let before_out = comp.total_out();
        let status = comp
            .compress(&[], &mut tmp, FlushCompress::Sync)
            .map_err(|e| format!("Deflate sync flush error: {e}"))?;
        let produced = (comp.total_out() - before_out) as usize;
        if produced > 0 {
            out.extend_from_slice(&tmp[..produced]);
        }
        if produced < tmp.len() || status == Status::StreamEnd {
            break;
        }
    }
    Ok(out)
}

/// Emits a valid empty final raw deflate block (`BFINAL=1`) to terminate concatenated sync blocks.
fn deflate_final_empty_block() -> Result<Vec<u8>, String> {
    let mut comp = Compress::new(Compression::fast(), false);
    let mut out = [0u8; 64];
    comp.compress(&[], &mut out, FlushCompress::Finish)
        .map_err(|e| format!("Deflate finish error: {e}"))?;
    let n = comp.total_out() as usize;
    Ok(out[..n].to_vec())
}

/// Filters a band of source RGBA rows (each `src_width * 4` bytes) with nearest-neighbor `scale`.
/// - First copy of each source row uses PNG `Sub` filter (`1`).
/// - Repeated vertical rows (`1..scale`) use PNG `Up` filter (`2`), which is 100% zeros!
fn filter_and_compress_band(
    strip_rgba: &[u8],
    src_width: usize,
    start_row: usize,
    row_count: usize,
    scale: usize,
) -> Result<(Vec<u8>, u32, usize), String> {
    let src_stride = src_width * 4;
    let out_width = src_width * scale;
    let out_row_bytes = out_width * 4;
    let filtered_row_len = 1 + out_row_bytes;
    let total_filtered_len = filtered_row_len * row_count * scale;

    let mut filtered = vec![0u8; total_filtered_len];
    let mut dst_off = 0usize;

    if scale == 1 {
        for r in 0..row_count {
            let src = &strip_rgba[(start_row + r) * src_stride..(start_row + r + 1) * src_stride];
            let dst = &mut filtered[dst_off..dst_off + filtered_row_len];
            dst[0] = 1; // PNG Sub filter
            if src_stride >= 4 {
                dst[1..5].copy_from_slice(&src[0..4]);
                for i in 4..src_stride {
                    dst[1 + i] = src[i].wrapping_sub(src[i - 4]);
                }
            }
            dst_off += filtered_row_len;
        }
    } else {
        // For scale > 1:
        // Horizontal Sub filter on nearest-neighbor repeated pixels:
        // Pixel 0 copy 0 = src[0..4]; copies 1..scale = [0,0,0,0]!
        // Pixel x copy 0 = src[x] - src[x-1]; copies 1..scale = [0,0,0,0]!
        // Vertical repeat rows 1..scale: filter byte 2 (Up) + all zeros!
        let step = scale * 4;
        for r in 0..row_count {
            let src = &strip_rgba[(start_row + r) * src_stride..(start_row + r + 1) * src_stride];
            let dst = &mut filtered[dst_off..dst_off + filtered_row_len];
            dst[0] = 1; // PNG Sub filter for primary row
            if src_width > 0 {
                dst[1] = src[0];
                dst[2] = src[1];
                dst[3] = src[2];
                dst[4] = src[3];
                // Remaining (scale - 1) copies of pixel 0 are already 0!
                for x in 1..src_width {
                    let s = x * 4;
                    let d = 1 + x * step;
                    dst[d] = src[s].wrapping_sub(src[s - 4]);
                    dst[d + 1] = src[s + 1].wrapping_sub(src[s - 3]);
                    dst[d + 2] = src[s + 2].wrapping_sub(src[s - 2]);
                    dst[d + 3] = src[s + 3].wrapping_sub(src[s - 1]);
                    // Copies 1..scale of pixel x are already 0!
                }
            }
            dst_off += filtered_row_len;

            for _rep in 1..scale {
                // PNG Up filter (2) against identical row above => every byte is 0 (already zero-initialized!)
                filtered[dst_off] = 2;
                dst_off += filtered_row_len;
            }
        }
    }

    let adler = simd_adler32::adler32(&filtered.as_slice());
    let compressed = deflate_sync_block(&filtered)?;
    Ok((compressed, adler, total_filtered_len))
}

/// Fast-path for an entirely transparent (all-zero) strip of `row_count * scale` rows.
fn compress_empty_strip(
    src_width: usize,
    row_count: usize,
    scale: usize,
) -> Result<(Vec<u8>, u32, usize), String> {
    let out_row_bytes = src_width * scale * 4;
    let filtered_row_len = 1 + out_row_bytes;
    let total_len = filtered_row_len * row_count * scale;
    // Filter type 0 (None) + all zeros compresses to a few hundred bytes in microseconds.
    let zeros = vec![0u8; total_len];
    let adler = simd_adler32::adler32(&zeros.as_slice());
    let compressed = deflate_sync_block(&zeros)?;
    Ok((compressed, adler, total_len))
}

/// Streaming parallel photo combiner: stitches coordinate-indexed `tile_size x tile_size` RGBA tiles
/// directly into a valid, spec-compliant PNG written to `out`.
///
/// `load_tile(rx, rz)` is invoked in parallel for every tile coordinate present in each row strip.
pub fn combine_tiles_to_png_writer<W, F>(
    coords: &[(i32, i32)],
    tile_size: u32,
    scale: u32,
    load_tile: F,
    out: &mut W,
) -> Result<(u32, u32), String>
where
    W: Write,
    F: Fn(i32, i32) -> Option<RgbaImage> + Sync,
{
    let scale = scale.clamp(1, 4);
    if coords.is_empty() {
        let mut empty = Vec::new();
        write_minimal_empty_png(&mut empty)?;
        out.write_all(&empty)
            .map_err(|e| format!("PNG write error: {e}"))?;
        return Ok((1, 1));
    }

    let mut min_rx = i32::MAX;
    let mut max_rx = i32::MIN;
    let mut min_rz = i32::MAX;
    let mut max_rz = i32::MIN;
    let mut rows_map: HashMap<i32, Vec<i32>> = HashMap::new();
    for &(rx, rz) in coords {
        min_rx = min_rx.min(rx);
        max_rx = max_rx.max(rx);
        min_rz = min_rz.min(rz);
        max_rz = max_rz.max(rz);
        rows_map.entry(rz).or_default().push(rx);
    }

    let cols = (max_rx - min_rx + 1) as u64;
    let rows = (max_rz - min_rz + 1) as u64;
    let src_width = cols * (tile_size as u64);
    let src_height = rows * (tile_size as u64);
    let out_width = u32::try_from(src_width * (scale as u64))
        .map_err(|_| "Combined image width exceeds PNG u32 limit".to_string())?;
    let out_height = u32::try_from(src_height * (scale as u64))
        .map_err(|_| "Combined image height exceeds PNG u32 limit".to_string())?;

    // 1. PNG Signature + IHDR
    out.write_all(PNG_SIGNATURE)
        .map_err(|e| format!("PNG write error: {e}"))?;
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&out_width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&out_height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    ihdr[10] = 0; // deflate
    ihdr[11] = 0; // adaptive filter
    ihdr[12] = 0; // no interlace
    write_png_chunk(out, b"IHDR", &ihdr)?;

    // 2. Zlib header (CMF=0x78 deflate 32K window, FLG=0x01 fast level, check bits valid)
    let mut idat_pending: Vec<u8> = Vec::with_capacity(IDAT_MAX_CHUNK + 64 * 1024);
    idat_pending.extend_from_slice(&[0x78, 0x01]);

    let mut running_adler: u32 = 1;
    let tile_sz = tile_size as usize;
    let src_w = src_width as usize;
    let scale_u = scale as usize;

    // Reusable single-strip RGBA buffer (constant RAM regardless of total map height!)
    let mut strip_rgba = vec![0u8; src_w * tile_sz * 4];

    // 3. Process one horizontal region strip at a time
    for rz in min_rz..=max_rz {
        let row_rxs = match rows_map.get(&rz) {
            Some(list) if !list.is_empty() => list,
            _ => {
                // Entire region row is empty -> ultra-fast empty strip compression
                let (comp, adler, len) = compress_empty_strip(src_w, tile_sz, scale_u)?;
                running_adler = adler32_combine(running_adler, adler, len);
                flush_idat_buffer(out, &mut idat_pending, &comp)?;
                continue;
            }
        };

        // Load/render all tiles in this strip in parallel
        let loaded: Vec<(i32, RgbaImage)> = row_rxs
            .par_iter()
            .filter_map(|&rx| {
                let img = load_tile(rx, rz)?;
                Some((rx, img))
            })
            .collect();

        if loaded.is_empty() {
            let (comp, adler, len) = compress_empty_strip(src_w, tile_sz, scale_u)?;
            running_adler = adler32_combine(running_adler, adler, len);
            flush_idat_buffer(out, &mut idat_pending, &comp)?;
            continue;
        }

        // Clear strip and blit all tiles directly into strip_rgba
        strip_rgba.fill(0);
        let strip_stride = src_w * 4;
        for (rx, tile) in &loaded {
            let ox = ((rx - min_rx) as usize) * tile_sz;
            let tw = (tile.width() as usize).min(tile_sz);
            let th = (tile.height() as usize).min(tile_sz);
            let t_raw = tile.as_raw();
            let t_stride = (tile.width() as usize) * 4;
            for y in 0..th {
                let s_off = y * t_stride;
                let d_off = y * strip_stride + ox * 4;
                strip_rgba[d_off..d_off + tw * 4]
                    .copy_from_slice(&t_raw[s_off..s_off + tw * 4]);
            }
        }
        drop(loaded);

        // Filter & compress bands of rows in parallel across all CPU cores!
        let band_starts: Vec<(usize, usize)> = (0..tile_sz)
            .step_by(ROWS_PER_DEFLATE_BAND)
            .map(|start| (start, ROWS_PER_DEFLATE_BAND.min(tile_sz - start)))
            .collect();

        let compressed_bands: Result<Vec<(Vec<u8>, u32, usize)>, String> = band_starts
            .par_iter()
            .map(|&(start, count)| {
                filter_and_compress_band(&strip_rgba, src_w, start, count, scale_u)
            })
            .collect();

        for (comp, adler, len) in compressed_bands? {
            running_adler = adler32_combine(running_adler, adler, len);
            flush_idat_buffer(out, &mut idat_pending, &comp)?;
        }
    }

    // 4. Final empty deflate block + 4-byte combined Adler-32 trailer
    let end_block = deflate_final_empty_block()?;
    idat_pending.extend_from_slice(&end_block);
    idat_pending.extend_from_slice(&running_adler.to_be_bytes());
    if !idat_pending.is_empty() {
        write_idat_stream(out, &idat_pending)?;
    }

    // 5. PNG IEND
    write_png_chunk(out, b"IEND", &[])?;
    Ok((out_width, out_height))
}

fn flush_idat_buffer<W: Write>(
    out: &mut W,
    pending: &mut Vec<u8>,
    chunk: &[u8],
) -> Result<(), String> {
    pending.extend_from_slice(chunk);
    if pending.len() >= IDAT_MAX_CHUNK {
        let full_chunks = (pending.len() / IDAT_MAX_CHUNK) * IDAT_MAX_CHUNK;
        write_idat_stream(out, &pending[..full_chunks])?;
        pending.drain(..full_chunks);
    }
    Ok(())
}

fn write_minimal_empty_png<W: Write>(out: &mut W) -> Result<(), String> {
    let img = RgbaImage::from_pixel(1, 1, image::Rgba([0, 0, 0, 0]));
    let bytes = crate::state::encode_png_fast(&img)?;
    out.write_all(&bytes)
        .map_err(|e| format!("PNG write error: {e}"))
}

pub fn combine_tiles_to_png_bytes<F>(
    coords: &[(i32, i32)],
    tile_size: u32,
    scale: u32,
    load_tile: F,
) -> Result<Vec<u8>, String>
where
    F: Fn(i32, i32) -> Option<RgbaImage> + Sync,
{
    let mut buf = Vec::with_capacity(1024 * 1024);
    combine_tiles_to_png_writer(coords, tile_size, scale, load_tile, &mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::imageops::{resize, FilterType};
    use image::Rgba;

    fn make_pattern_tile(rx: i32, rz: i32, size: u32) -> RgbaImage {
        let mut raw = vec![0u8; (size * size * 4) as usize];
        for y in 0..size {
            for x in 0..size {
                let off = ((y * size + x) * 4) as usize;
                raw[off] = ((x as i32 * 3 + rx * 37) & 0xFF) as u8;
                raw[off + 1] = ((y as i32 * 5 + rz * 53) & 0xFF) as u8;
                raw[off + 2] = (((x ^ y) as i32 + rx + rz) & 0xFF) as u8;
                raw[off + 3] = if (x + y) % 11 == 0 { 175 } else { 255 };
            }
        }
        RgbaImage::from_raw(size, size, raw).unwrap()
    }

    #[test]
    fn test_parallel_png_pixel_exact_all_scales() {
        // Sparse 3x3 layout with a completely empty middle row (rz = 0)
        let coords = vec![(-1, -1), (1, -1), (0, 1)];
        let tile_size = 32u32;

        for scale in 1..=4u32 {
            let bytes = combine_tiles_to_png_bytes(&coords, tile_size, scale, |rx, rz| {
                Some(make_pattern_tile(rx, rz, tile_size))
            })
            .expect("combine PNG");

            let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                .expect("valid PNG decoded back by image crate")
                .to_rgba8();

            let expected_w = 3 * tile_size * scale;
            let expected_h = 3 * tile_size * scale;
            assert_eq!(decoded.dimensions(), (expected_w, expected_h));

            // Build reference image via standard single-threaded imageops::resize
            let mut ref_1x = RgbaImage::from_pixel(3 * tile_size, 3 * tile_size, Rgba([0, 0, 0, 0]));
            for &(rx, rz) in &coords {
                let t = make_pattern_tile(rx, rz, tile_size);
                crate::state::alpha_composite_at(
                    &mut ref_1x,
                    &t,
                    ((rx + 1) as u32) * tile_size,
                    ((rz + 1) as u32) * tile_size,
                );
            }
            let ref_scaled = if scale > 1 {
                resize(&ref_1x, expected_w, expected_h, FilterType::Nearest)
            } else {
                ref_1x
            };
            assert_eq!(
                decoded.as_raw(),
                ref_scaled.as_raw(),
                "pixel mismatch at scale {scale}x"
            );
        }
    }

    #[test]
    #[ignore]
    fn bench_photo_combiner_vs_legacy() {
        // 8x8 regions = 64 tiles = 4096x4096 at 1x, 8192x8192 at 2x (67M pixels / 268MB RGBA!)
        let mut coords = Vec::new();
        for rz in 0..8 {
            for rx in 0..8 {
                coords.push((rx, rz));
            }
        }
        let tiles: HashMap<(i32, i32), RgbaImage> = coords
            .par_iter()
            .map(|&(rx, rz)| ((rx, rz), make_pattern_tile(rx, rz, 512)))
            .collect();

        // Benchmark OLD legacy path (full canvas + single-threaded resize + single-threaded PNG)
        let t_old = std::time::Instant::now();
        let mut full = RgbaImage::from_pixel(8 * 512, 8 * 512, Rgba([0, 0, 0, 0]));
        for &(rx, rz) in &coords {
            crate::state::alpha_composite_at(
                &mut full,
                &tiles[&(rx, rz)],
                (rx as u32) * 512,
                (rz as u32) * 512,
            );
        }
        let resized = resize(&full, 8 * 512 * 2, 8 * 512 * 2, FilterType::Nearest);
        let old_png = crate::state::encode_png_fast(&resized).unwrap();
        let old_ms = t_old.elapsed().as_secs_f64() * 1000.0;
        drop(full);
        drop(resized);

        // Benchmark NEW streaming parallel photo combiner at 2x
        let t_new2 = std::time::Instant::now();
        let new_png2 = combine_tiles_to_png_bytes(&coords, 512, 2, |rx, rz| {
            tiles.get(&(rx, rz)).cloned()
        })
        .unwrap();
        let new2_ms = t_new2.elapsed().as_secs_f64() * 1000.0;

        // Also verify decoded PNG validity
        let decoded = image::load_from_memory_with_format(&new_png2, image::ImageFormat::Png)
            .expect("valid 8192x8192 PNG");
        assert_eq!(decoded.width(), 8192);
        assert_eq!(decoded.height(), 8192);

        // Also benchmark 4x (16384x16384 = 268M pixels = 1.07 GB raw RGBA!)
        let t_new4 = std::time::Instant::now();
        let new_png4 = combine_tiles_to_png_bytes(&coords, 512, 4, |rx, rz| {
            tiles.get(&(rx, rz)).cloned()
        })
        .unwrap();
        let new4_ms = t_new4.elapsed().as_secs_f64() * 1000.0;

        println!(
            "BENCH 8x8 regions (8192x8192 @ 2x): OLD={old_ms:.1}ms ({:.2} MB) vs NEW={new2_ms:.1}ms ({:.2} MB) => {:.1}x faster!",
            old_png.len() as f64 / (1024.0 * 1024.0),
            new_png2.len() as f64 / (1024.0 * 1024.0),
            old_ms / new2_ms
        );
        println!(
            "BENCH 8x8 regions (16384x16384 @ 4x, 1.07 GB raw): NEW={new4_ms:.1}ms ({:.2} MB)",
            new_png4.len() as f64 / (1024.0 * 1024.0),
        );
    }
}
