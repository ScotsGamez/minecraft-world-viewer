//! Big-endian Minecraft NBT binary parser and chunk decompression.

use std::collections::HashMap;
use std::io::Read;

use flate2::read::{GzDecoder, ZlibDecoder};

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
    pub fn as_compound(&self) -> Option<&HashMap<String, NbtTag>> {
        match self {
            NbtTag::Compound(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[NbtTag]> {
        match self {
            NbtTag::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            NbtTag::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            NbtTag::Byte(v) => Some(*v as i32),
            NbtTag::Short(v) => Some(*v as i32),
            NbtTag::Int(v) => Some(*v),
            NbtTag::Long(v) => Some(*v as i32),
            _ => None,
        }
    }

    pub fn as_byte_array(&self) -> Option<&[u8]> {
        match self {
            NbtTag::ByteArray(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_int_array(&self) -> Option<&[i32]> {
        match self {
            NbtTag::IntArray(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_long_array(&self) -> Option<&[i64]> {
        match self {
            NbtTag::LongArray(v) => Some(v),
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

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos.checked_add(n).map_or(true, |end| end > self.data.len()) {
            return Err("Unexpected end of NBT data".to_string());
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.read_bytes(1)?[0])
    }

    fn i8(&mut self) -> Result<i8, String> {
        Ok(self.read_bytes(1)?[0] as i8)
    }

    fn i16(&mut self) -> Result<i16, String> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn i32(&mut self) -> Result<i32, String> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i64(&mut self) -> Result<i64, String> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn f32(&mut self) -> Result<f32, String> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn f64(&mut self) -> Result<f64, String> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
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
        let _name = self.string()?;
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
}

pub fn decompress_chunk(raw: &[u8]) -> Option<HashMap<String, NbtTag>> {
    if raw.len() < 5 {
        return None;
    }
    let length = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    if length <= 1 || length + 4 > raw.len() {
        return None;
    }
    let compression = raw[4];
    let payload = &raw[5..4 + length];
    let mut decompressed = Vec::new();
    let bytes: &[u8] = match compression {
        1 => {
            let mut dec = GzDecoder::new(payload);
            dec.read_to_end(&mut decompressed).ok()?;
            &decompressed
        }
        2 => {
            let mut dec = ZlibDecoder::new(payload);
            dec.read_to_end(&mut decompressed).ok()?;
            &decompressed
        }
        3 => payload,
        _ => return None,
    };
    let mut reader = NbtReader::new(bytes);
    match reader.parse().ok()?? {
        NbtTag::Compound(map) => Some(map),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn test_parse_simple_compound_and_decompress() {
        // Build a minimal NBT compound { "Name": "minecraft:stone", "Y": 4i8 }
        let mut nbt = Vec::new();
        nbt.push(10); // TAG_Compound
        nbt.extend_from_slice(&0i16.to_be_bytes()); // root name ""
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
        chunk_raw.push(2); // zlib
        chunk_raw.extend_from_slice(&compressed);

        let parsed = decompress_chunk(&chunk_raw).expect("valid chunk");
        assert_eq!(parsed.get("Name").and_then(NbtTag::as_str), Some("minecraft:stone"));
        assert_eq!(parsed.get("Y").and_then(NbtTag::as_i32), Some(4));
    }
}
