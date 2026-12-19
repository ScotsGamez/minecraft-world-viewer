//! Big-endian Minecraft NBT binary parsers:
//! - General `NbtReader` (used for Xaero NBT payloads)
//! - High-speed streaming zero-copy `parse_chunk_surface` parser (skips lighting, entities,
//!   heightmaps, structures, and block properties without allocating).

use std::collections::HashMap;
use std::io::Read;

use flate2::read::{GzDecoder, ZlibDecoder};

use crate::colors::is_air_block;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum NbtTag {
    End,
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    ByteArray(Vec<u8>),
    String(String),
    List(Vec<NbtTag>),
    Compound(HashMap<String, NbtTag>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
}

impl NbtTag {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            NbtTag::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

pub struct NbtReader<'a> {
    data: &'a [u8],
    pub pos: usize,
}

impl<'a> NbtReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or_else(|| "NBT offset overflow".to_string())?;
        if end > self.data.len() {
            return Err("Unexpected end of NBT data".to_string());
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.read_bytes(1)?[0])
    }

    #[inline]
    fn i8(&mut self) -> Result<i8, String> {
        Ok(self.read_bytes(1)?[0] as i8)
    }

    #[inline]
    fn i16(&mut self) -> Result<i16, String> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    #[inline]
    fn i32(&mut self) -> Result<i32, String> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn i64(&mut self) -> Result<i64, String> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    fn f32(&mut self) -> Result<f32, String> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn f64(&mut self) -> Result<f64, String> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    fn str_slice(&mut self) -> Result<&'a str, String> {
        let n = self.i16()?;
        if n < 0 {
            return Err(format!("Negative NBT string length: {n}"));
        }
        let bytes = self.read_bytes(n as usize)?;
        Ok(std::str::from_utf8(bytes).unwrap_or(""))
    }

    fn string(&mut self) -> Result<String, String> {
        let n = self.i16()?;
        if n < 0 {
            return Err(format!("Negative NBT string length: {n}"));
        }
        let bytes = self.read_bytes(n as usize)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn parse(&mut self) -> Result<Option<NbtTag>, String> {
        let tag = self.u8()?;
        if tag == 0 {
            return Ok(None);
        }
        let _name = self.str_slice()?;
        self.payload(tag).map(Some)
    }

    fn payload(&mut self, tag: u8) -> Result<NbtTag, String> {
        match tag {
            0 => Ok(NbtTag::End),
            1 => Ok(NbtTag::Byte(self.i8()?)),
            2 => Ok(NbtTag::Short(self.i16()?)),
            3 => Ok(NbtTag::Int(self.i32()?)),
            4 => Ok(NbtTag::Long(self.i64()?)),
            5 => Ok(NbtTag::Float(self.f32()?)),
            6 => Ok(NbtTag::Double(self.f64()?)),
            7 => {
                let n = self.i32()?;
                if n < 0 {
                    return Err(format!("Negative NBT byte array length: {n}"));
                }
                Ok(NbtTag::ByteArray(self.read_bytes(n as usize)?.to_vec()))
            }
            8 => Ok(NbtTag::String(self.string()?)),
            9 => {
                let inner = self.u8()?;
                let n = self.i32()?;
                if n <= 0 {
                    return Ok(NbtTag::List(Vec::new()));
                }
                let mut items = Vec::with_capacity((n as usize).min(4096));
                for _ in 0..n {
                    items.push(self.payload(inner)?);
                }
                Ok(NbtTag::List(items))
            }
            10 => {
                let mut map = HashMap::new();
                loop {
                    let inner = self.u8()?;
                    if inner == 0 {
                        break;
                    }
                    let name = self.string()?;
                    let val = self.payload(inner)?;
                    map.insert(name, val);
                }
                Ok(NbtTag::Compound(map))
            }
            11 => {
                let n = self.i32()?;
                if n <= 0 {
                    return Ok(NbtTag::IntArray(Vec::new()));
                }
                let mut arr = Vec::with_capacity((n as usize).min(4096));
                for _ in 0..n {
                    arr.push(self.i32()?);
                }
                Ok(NbtTag::IntArray(arr))
            }
            12 => {
                let n = self.i32()?;
                if n <= 0 {
                    return Ok(NbtTag::LongArray(Vec::new()));
                }
                let mut arr = Vec::with_capacity((n as usize).min(4096));
                for _ in 0..n {
                    arr.push(self.i64()?);
                }
                Ok(NbtTag::LongArray(arr))
            }
            other => Err(format!("Unsupported NBT tag {other}")),
        }
    }

    /// Skip an arbitrary NBT payload without allocating any memory.
    fn skip_payload(&mut self, tag: u8) -> Result<(), String> {
        match tag {
            0 => Ok(()),
            1 => self.read_bytes(1).map(|_| ()),
            2 => self.read_bytes(2).map(|_| ()),
            3 | 5 => self.read_bytes(4).map(|_| ()),
            4 | 6 => self.read_bytes(8).map(|_| ()),
            7 => {
                let n = self.i32()?;
                if n > 0 {
                    self.read_bytes(n as usize)?;
                }
                Ok(())
            }
            8 => {
                let n = self.i16()?;
                if n > 0 {
                    self.read_bytes(n as usize)?;
                }
                Ok(())
            }
            9 => {
                let inner = self.u8()?;
                let n = self.i32()?;
                if n <= 0 {
                    return Ok(());
                }
                let count = n as usize;
                match inner {
                    0 => Ok(()),
                    1 => self.read_bytes(count).map(|_| ()),
                    2 => self.read_bytes(count.saturating_mul(2)).map(|_| ()),
                    3 | 5 => self.read_bytes(count.saturating_mul(4)).map(|_| ()),
                    4 | 6 => self.read_bytes(count.saturating_mul(8)).map(|_| ()),
                    _ => {
                        for _ in 0..count {
                            self.skip_payload(inner)?;
                        }
                        Ok(())
                    }
                }
            }
            10 => {
                loop {
                    let inner = self.u8()?;
                    if inner == 0 {
                        break;
                    }
                    let n = self.i16()?;
                    if n > 0 {
                        self.read_bytes(n as usize)?;
                    }
                    self.skip_payload(inner)?;
                }
                Ok(())
            }
            11 => {
                let n = self.i32()?;
                if n > 0 {
                    self.read_bytes((n as usize).saturating_mul(4))?;
                }
                Ok(())
            }
            12 => {
                let n = self.i32()?;
                if n > 0 {
                    self.read_bytes((n as usize).saturating_mul(8))?;
                }
                Ok(())
            }
            other => Err(format!("Unsupported NBT tag {other}")),
        }
    }

    fn read_long_array_bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.i32()?;
        if n <= 0 {
            return Ok(&[]);
        }
        self.read_bytes((n as usize).saturating_mul(8))
    }

    fn read_int_array_bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.i32()?;
        if n <= 0 {
            return Ok(&[]);
        }
        self.read_bytes((n as usize).saturating_mul(4))
    }

    fn read_byte_array_bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.i32()?;
        if n <= 0 {
            return Ok(&[]);
        }
        self.read_bytes(n as usize)
    }

    fn read_int_like(&mut self, tag: u8) -> Result<Option<i32>, String> {
        match tag {
            1 => Ok(Some(self.i8()? as i32)),
            2 => Ok(Some(self.i16()? as i32)),
            3 => Ok(Some(self.i32()?)),
            4 => Ok(Some(self.i64()? as i32)),
            other => {
                self.skip_payload(other)?;
                Ok(None)
            }
        }
    }

    fn parse_palette_entry_name(&mut self, is_biome: bool) -> Result<&'a str, String> {
        let mut best: Option<&'a str> = None;
        let mut priority = 0u8;
        loop {
            let inner = self.u8()?;
            if inner == 0 {
                break;
            }
            let key = self.str_slice()?;
            if inner == 8 {
                let val = self.str_slice()?;
                let p = match key {
                    "Name" => 5,
                    "id" => 4,
                    "" => 3,
                    "name" => 2,
                    _ if val.contains(':') || (!is_biome && is_air_block(val)) => 1,
                    _ => 0,
                };
                if p > priority {
                    priority = p;
                    best = Some(val);
                }
            } else {
                self.skip_payload(inner)?;
            }
        }
        Ok(best.unwrap_or(if is_biome { "minecraft:plains" } else { "minecraft:air" }))
    }

    fn parse_name_palette_list(&mut self, is_biome: bool) -> Result<Vec<&'a str>, String> {
        let inner = self.u8()?;
        let n = self.i32()?;
        if n <= 0 {
            return Ok(Vec::new());
        }
        let count = n as usize;
        let mut out = Vec::with_capacity(count.min(256));
        match inner {
            8 => {
                for _ in 0..count {
                    out.push(self.str_slice()?);
                }
            }
            10 => {
                for _ in 0..count {
                    out.push(self.parse_palette_entry_name(is_biome)?);
                }
            }
            _ => {
                for _ in 0..count {
                    self.skip_payload(inner)?;
                }
            }
        }
        Ok(out)
    }

    fn parse_paletted_container(
        &mut self,
        is_biome: bool,
    ) -> Result<(Vec<&'a str>, &'a [u8]), String> {
        let mut palette = Vec::new();
        let mut data: &'a [u8] = &[];
        loop {
            let inner = self.u8()?;
            if inner == 0 {
                break;
            }
            let key = self.str_slice()?;
            match (key, inner) {
                ("palette", 9) => palette = self.parse_name_palette_list(is_biome)?,
                ("data", 12) => data = self.read_long_array_bytes()?,
                _ => self.skip_payload(inner)?,
            }
        }
        Ok((palette, data))
    }

    fn parse_section(&mut self) -> Result<RawSection<'a>, String> {
        let mut sec = RawSection::default();
        loop {
            let inner = self.u8()?;
            if inner == 0 {
                break;
            }
            let key = self.str_slice()?;
            match (key, inner) {
                ("Y", t) => {
                    if let Some(y) = self.read_int_like(t)? {
                        sec.y = y;
                    }
                }
                ("block_states", 10) => {
                    let (pal, dat) = self.parse_paletted_container(false)?;
                    sec.block_palette = pal;
                    sec.block_data = dat;
                }
                ("Palette", 9) => {
                    if sec.block_palette.is_empty() {
                        sec.block_palette = self.parse_name_palette_list(false)?;
                    } else {
                        self.skip_payload(inner)?;
                    }
                }
                ("BlockStates", 12) => {
                    if sec.block_data.is_empty() {
                        sec.block_data = self.read_long_array_bytes()?;
                    } else {
                        self.skip_payload(inner)?;
                    }
                }
                ("palette", 9) => {
                    if sec.block_palette.is_empty() {
                        sec.block_palette = self.parse_name_palette_list(false)?;
                    } else {
                        self.skip_payload(inner)?;
                    }
                }
                ("data", 12) => {
                    if sec.block_data.is_empty() {
                        sec.block_data = self.read_long_array_bytes()?;
                    } else {
                        self.skip_payload(inner)?;
                    }
                }
                ("biomes", 10) => {
                    let (pal, dat) = self.parse_paletted_container(true)?;
                    sec.biome_palette = pal;
                    sec.biome_data = dat;
                }
                ("Blocks", 7) => sec.legacy_blocks = self.read_byte_array_bytes()?,
                ("Add", 7) => sec.legacy_add = self.read_byte_array_bytes()?,
                _ => self.skip_payload(inner)?,
            }
        }
        Ok(sec)
    }

    fn parse_sections_list(&mut self) -> Result<Vec<RawSection<'a>>, String> {
        let inner = self.u8()?;
        let n = self.i32()?;
        if n <= 0 {
            return Ok(Vec::new());
        }
        let count = n as usize;
        if inner != 10 {
            for _ in 0..count {
                self.skip_payload(inner)?;
            }
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(count.min(32));
        for _ in 0..count {
            out.push(self.parse_section()?);
        }
        Ok(out)
    }

    fn parse_legacy_biomes(&mut self, tag: u8) -> Result<LegacyBiomes<'a>, String> {
        match tag {
            7 => Ok(LegacyBiomes::Bytes(self.read_byte_array_bytes()?)),
            11 => Ok(LegacyBiomes::Ints(self.read_int_array_bytes()?)),
            9 => {
                let inner = self.u8()?;
                let n = self.i32()?;
                if n <= 0 {
                    return Ok(LegacyBiomes::None);
                }
                let count = n as usize;
                match inner {
                    8 => {
                        let mut v = Vec::with_capacity(count.min(1024));
                        for _ in 0..count {
                            v.push(self.str_slice()?);
                        }
                        Ok(LegacyBiomes::Strings(v))
                    }
                    3 => Ok(LegacyBiomes::Ints(self.read_bytes(count.saturating_mul(4))?)),
                    1 => Ok(LegacyBiomes::Bytes(self.read_bytes(count)?)),
                    _ => {
                        for _ in 0..count {
                            self.skip_payload(inner)?;
                        }
                        Ok(LegacyBiomes::None)
                    }
                }
            }
            _ => {
                self.skip_payload(tag)?;
                Ok(LegacyBiomes::None)
            }
        }
    }

    fn parse_level_compound(&mut self, chunk: &mut RawChunk<'a>) -> Result<(), String> {
        loop {
            let inner = self.u8()?;
            if inner == 0 {
                break;
            }
            let key = self.str_slice()?;
            match (key, inner) {
                ("Level", 10) => {
                    // Older Anvil saves wrap chunk fields inside a "Level" compound
                    self.parse_level_compound(chunk)?;
                }
                ("sections" | "Sections", 9) => {
                    chunk.sections = self.parse_sections_list()?;
                }
                ("Biomes", t) => {
                    chunk.legacy_biomes = self.parse_legacy_biomes(t)?;
                }
                _ => self.skip_payload(inner)?,
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub enum LegacyBiomes<'a> {
    #[default]
    None,
    Bytes(&'a [u8]),
    Ints(&'a [u8]),
    Strings(Vec<&'a str>),
}

#[derive(Debug, Default)]
pub struct RawSection<'a> {
    pub y: i32,
    pub block_palette: Vec<&'a str>,
    pub block_data: &'a [u8],
    pub biome_palette: Vec<&'a str>,
    pub biome_data: &'a [u8],
    pub legacy_blocks: &'a [u8],
    pub legacy_add: &'a [u8],
}

#[derive(Debug, Default)]
pub struct RawChunk<'a> {
    pub sections: Vec<RawSection<'a>>,
    pub legacy_biomes: LegacyBiomes<'a>,
}

/// Decompresses a chunk from a region sector slice into a reusable `scratch` buffer,
/// returning a borrowed slice of the uncompressed NBT bytes.
pub fn decompress_chunk_bytes<'a>(raw: &'a [u8], scratch: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    if raw.len() < 5 {
        return None;
    }
    let length = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if length <= 1 || length + 4 > raw.len() {
        return None;
    }
    let compression = raw[4];
    let payload = &raw[5..4 + length];
    match compression {
        1 => {
            scratch.clear();
            let mut dec = GzDecoder::new(payload);
            dec.read_to_end(scratch).ok()?;
            Some(scratch.as_slice())
        }
        2 => {
            scratch.clear();
            let mut dec = ZlibDecoder::new(payload);
            dec.read_to_end(scratch).ok()?;
            Some(scratch.as_slice())
        }
        3 => Some(payload),
        _ => None,
    }
}

/// Fast zero-copy streaming parser extracting only the surface-relevant fields of a chunk.
pub fn parse_chunk_surface(nbt_bytes: &[u8]) -> Option<RawChunk<'_>> {
    let mut reader = NbtReader::new(nbt_bytes);
    let root_tag = reader.u8().ok()?;
    if root_tag != 10 {
        return None;
    }
    let _root_name = reader.str_slice().ok()?;
    let mut chunk = RawChunk::default();
    reader.parse_level_compound(&mut chunk).ok()?;
    Some(chunk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn test_parse_simple_compound_and_decompress() {
        let mut nbt = Vec::new();
        nbt.push(10); // TAG_Compound
        nbt.extend_from_slice(&0i16.to_be_bytes());
        nbt.push(8); // TAG_String
        nbt.extend_from_slice(&4i16.to_be_bytes());
        nbt.extend_from_slice(b"Name");
        nbt.extend_from_slice(&15i16.to_be_bytes());
        nbt.extend_from_slice(b"minecraft:stone");
        nbt.push(1); // TAG_Byte
        nbt.extend_from_slice(&1i16.to_be_bytes());
        nbt.extend_from_slice(b"Y");
        nbt.push(4);
        nbt.push(0); // TAG_End

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&nbt).unwrap();
        let compressed = enc.finish().unwrap();

        let mut chunk_raw = Vec::new();
        let total_len = (compressed.len() + 1) as u32;
        chunk_raw.extend_from_slice(&total_len.to_be_bytes());
        chunk_raw.push(2);
        chunk_raw.extend_from_slice(&compressed);

        let mut scratch = Vec::new();
        let bytes = decompress_chunk_bytes(&chunk_raw, &mut scratch).expect("valid chunk");
        let mut reader = NbtReader::new(bytes);
        let parsed = reader.parse().unwrap().unwrap();
        match parsed {
            NbtTag::Compound(map) => {
                assert_eq!(map.get("Name").and_then(NbtTag::as_str), Some("minecraft:stone"));
            }
            _ => panic!("expected compound"),
        }
    }
}
