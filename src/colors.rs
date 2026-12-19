//! Block, biome, and terrain shading color tables with precomputed palette/biome lookup structs.

use blake2::digest::{Update, VariableOutput};
use blake2::Blake2bVar;

pub const AIR_BLOCKS: &[&str] = &[
    "minecraft:air",
    "minecraft:cave_air",
    "minecraft:void_air",
    "air",
    "cave_air",
    "void_air",
];

pub const SKIP_TOP_BLOCKS: &[&str] = &[
    "minecraft:air",
    "minecraft:cave_air",
    "minecraft:void_air",
    "air",
    "cave_air",
    "void_air",
    "minecraft:barrier",
    "minecraft:structure_void",
    "minecraft:light",
    "minecraft:moving_piston",
    "barrier",
    "structure_void",
    "light",
    "moving_piston",
];

#[inline]
pub fn is_air_block(name: &str) -> bool {
    AIR_BLOCKS.contains(&name)
}

#[inline]
pub fn is_skip_top_block(name: &str) -> bool {
    SKIP_TOP_BLOCKS.contains(&name)
}

const COLOR_RULES: &[(&str, [u8; 3])] = &[
    ("grass_block", [93, 148, 68]),
    ("short_grass", [93, 148, 68]),
    ("grass", [93, 148, 68]),
    ("podzol", [93, 66, 36]),
    ("mycelium", [111, 99, 113]),
    ("dirt_path", [148, 121, 72]),
    ("farmland", [94, 58, 33]),
    ("coarse_dirt", [111, 78, 55]),
    ("rooted_dirt", [117, 84, 59]),
    ("dirt", [120, 85, 58]),
    ("mud", [64, 58, 61]),
    ("red_sandstone", [181, 96, 34]),
    ("sandstone", [214, 201, 140]),
    ("red_sand", [190, 101, 33]),
    ("soul_sand", [81, 62, 50]),
    ("sand", [219, 207, 163]),
    ("cobblestone", [105, 105, 105]),
    ("dripstone", [128, 103, 82]),
    ("blackstone", [43, 38, 45]),
    ("end_stone", [220, 223, 158]),
    ("stone", [124, 124, 124]),
    ("andesite", [136, 136, 136]),
    ("diorite", [188, 188, 188]),
    ("granite", [149, 103, 85]),
    ("deepslate", [75, 75, 82]),
    ("tuff", [111, 109, 103]),
    ("calcite", [223, 220, 211]),
    ("gravel", [134, 128, 127]),
    ("clay", [159, 166, 178]),
    ("snow_block", [240, 252, 252]),
    ("powder_snow", [238, 250, 250]),
    ("snow", [245, 253, 253]),
    ("packed_ice", [112, 158, 255]),
    ("blue_ice", [92, 142, 255]),
    ("ice", [138, 176, 255]),
    ("water", [51, 95, 212]),
    ("lava", [238, 101, 27]),
    ("oak_leaves", [66, 118, 41]),
    ("birch_leaves", [88, 139, 52]),
    ("spruce_leaves", [45, 87, 45]),
    ("jungle_leaves", [54, 126, 43]),
    ("acacia_leaves", [69, 124, 40]),
    ("dark_oak_leaves", [45, 91, 36]),
    ("mangrove_leaves", [57, 119, 59]),
    ("azalea_leaves", [74, 135, 70]),
    ("leaves", [63, 120, 45]),
    ("oak_log", [109, 84, 50]),
    ("spruce_log", [78, 55, 34]),
    ("birch_log", [199, 185, 126]),
    ("jungle_log", [91, 68, 34]),
    ("acacia_log", [154, 87, 55]),
    ("dark_oak_log", [61, 42, 24]),
    ("mangrove_log", [107, 47, 40]),
    ("cherry_log", [222, 155, 170]),
    ("log", [105, 75, 43]),
    ("oak_planks", [162, 130, 78]),
    ("spruce_planks", [114, 83, 48]),
    ("birch_planks", [192, 175, 121]),
    ("jungle_planks", [160, 112, 77]),
    ("acacia_planks", [169, 91, 51]),
    ("dark_oak_planks", [66, 43, 20]),
    ("mangrove_planks", [117, 54, 48]),
    ("cherry_planks", [226, 177, 186]),
    ("planks", [150, 110, 65]),
    ("wool", [221, 221, 221]),
    ("concrete", [140, 140, 140]),
    ("terracotta", [152, 94, 67]),
    ("white_", [230, 232, 232]),
    ("orange_", [240, 118, 19]),
    ("magenta_", [190, 68, 201]),
    ("light_blue_", [58, 175, 217]),
    ("yellow_", [248, 197, 39]),
    ("lime_", [112, 185, 25]),
    ("pink_", [237, 141, 172]),
    ("gray_", [62, 68, 71]),
    ("light_gray_", [142, 142, 134]),
    ("cyan_", [21, 137, 145]),
    ("purple_", [121, 42, 172]),
    ("blue_", [53, 57, 157]),
    ("brown_", [114, 71, 40]),
    ("green_", [84, 109, 27]),
    ("red_", [161, 39, 34]),
    ("black_", [20, 21, 25]),
    ("glass", [150, 190, 210]),
    ("bedrock", [84, 84, 84]),
    ("obsidian", [24, 20, 37]),
    ("netherrack", [112, 54, 55]),
    ("crimson", [118, 38, 60]),
    ("warped", [43, 107, 101]),
    ("soul_soil", [75, 58, 47]),
    ("basalt", [73, 72, 78]),
    ("purpur", [169, 122, 169]),
    ("prismarine", [92, 169, 152]),
    ("sea_lantern", [172, 199, 190]),
];

#[inline]
pub fn old_id_color(block_id: u16) -> [u8; 3] {
    match block_id {
        1 => [124, 124, 124],
        2 => [93, 148, 68],
        3 => [120, 85, 58],
        4 => [105, 105, 105],
        5 => [150, 110, 65],
        7 => [84, 84, 84],
        8 | 9 => [51, 95, 212],
        10 | 11 => [238, 101, 27],
        12 => [219, 207, 163],
        13 => [134, 128, 127],
        17 => [105, 75, 43],
        18 => [63, 120, 45],
        20 => [150, 190, 210],
        24 => [214, 201, 140],
        35 => [221, 221, 221],
        78 => [245, 253, 253],
        79 => [138, 176, 255],
        80 => [240, 252, 252],
        82 => [159, 166, 178],
        87 => [112, 54, 55],
        88 => [81, 62, 50],
        89 => [172, 199, 190],
        121 => [220, 223, 158],
        159 | 172 => [152, 94, 67],
        174 => [112, 158, 255],
        179 => [181, 96, 34],
        _ => [130, 130, 130],
    }
}

const BIOME_GRASS_COLORS: &[(&str, [u8; 3])] = &[
    ("swamp", [106, 112, 58]),
    ("mangrove_swamp", [106, 112, 58]),
    ("jungle", [89, 168, 48]),
    ("bamboo_jungle", [89, 168, 48]),
    ("dark_forest", [80, 114, 31]),
    ("forest", [121, 192, 90]),
    ("birch_forest", [137, 199, 90]),
    ("taiga", [134, 169, 102]),
    ("old_growth", [129, 160, 95]),
    ("savanna", [189, 178, 95]),
    ("badlands", [144, 129, 77]),
    ("desert", [181, 169, 92]),
    ("snow", [128, 180, 151]),
    ("frozen", [128, 180, 151]),
    ("ice_spikes", [128, 180, 151]),
    ("meadow", [132, 204, 94]),
    ("cherry_grove", [181, 210, 119]),
    ("lush_caves", [107, 191, 69]),
    ("plains", [145, 189, 89]),
];

const BIOME_FOLIAGE_COLORS: &[(&str, [u8; 3])] = &[
    ("swamp", [96, 123, 67]),
    ("mangrove_swamp", [96, 123, 67]),
    ("jungle", [48, 116, 33]),
    ("bamboo_jungle", [48, 116, 33]),
    ("dark_forest", [59, 81, 26]),
    ("forest", [89, 160, 49]),
    ("birch_forest", [128, 167, 85]),
    ("taiga", [104, 143, 89]),
    ("old_growth", [96, 128, 80]),
    ("savanna", [172, 156, 68]),
    ("badlands", [121, 105, 53]),
    ("desert", [151, 139, 70]),
    ("snow", [96, 145, 117]),
    ("frozen", [96, 145, 117]),
    ("ice_spikes", [96, 145, 117]),
    ("meadow", [92, 169, 57]),
    ("cherry_grove", [184, 126, 141]),
    ("lush_caves", [82, 165, 54]),
    ("plains", [119, 171, 47]),
];

const BIOME_WATER_COLORS: &[(&str, [u8; 3])] = &[
    ("swamp", [97, 123, 100]),
    ("mangrove_swamp", [58, 91, 71]),
    ("warm_ocean", [67, 213, 238]),
    ("lukewarm_ocean", [69, 173, 242]),
    ("cold_ocean", [61, 87, 214]),
    ("frozen_ocean", [57, 56, 201]),
    ("river", [62, 118, 216]),
    ("frozen_river", [57, 56, 201]),
    ("ocean", [63, 118, 228]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TintKind {
    None,
    Water,
    Grass,
    Foliage,
}

#[derive(Debug, Clone, Copy)]
pub struct PrecomputedBlock {
    pub color: [u8; 3],
    pub alpha: u8,
    pub tint: TintKind,
    pub skip: bool,
}

impl PrecomputedBlock {
    pub fn from_name(name: &str) -> Self {
        if is_skip_top_block(name) {
            return Self {
                color: [0, 0, 0],
                alpha: 0,
                tint: TintKind::None,
                skip: true,
            };
        }
        let n = name.split_once(':').map(|(_, rest)| rest).unwrap_or(name);
        let color = block_color_stripped(n);
        let alpha = if n.contains("water") {
            175
        } else if n.contains("glass") || n.contains("ice") {
            210
        } else {
            255
        };
        let tint = if n.contains("water") {
            TintKind::Water
        } else if n.contains("grass_block")
            || matches!(
                n,
                "grass" | "short_grass" | "fern" | "tall_grass" | "large_fern" | "vine"
            )
        {
            TintKind::Grass
        } else if n.contains("leaves") && !n.contains("spruce") && !n.contains("birch") {
            TintKind::Foliage
        } else {
            TintKind::None
        };
        Self {
            color,
            alpha,
            tint,
            skip: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PrecomputedBiome {
    pub grass: [u8; 3],
    pub foliage: [u8; 3],
    pub water: Option<[u8; 3]>,
}

impl PrecomputedBiome {
    pub const PLAINS: Self = Self {
        grass: [145, 189, 89],
        foliage: [119, 171, 47],
        water: None,
    };

    pub fn from_name(biome: &str) -> Self {
        if biome.is_empty() {
            return Self::PLAINS;
        }
        let b = biome.split_once(':').map(|(_, rest)| rest).unwrap_or(biome);
        let grass = biome_match_stripped(b, BIOME_GRASS_COLORS).unwrap_or([145, 189, 89]);
        let foliage = biome_match_stripped(b, BIOME_FOLIAGE_COLORS).unwrap_or([119, 171, 47]);
        let water = biome_match_stripped(b, BIOME_WATER_COLORS);
        Self {
            grass,
            foliage,
            water,
        }
    }
}

#[inline]
fn biome_match_stripped(b: &str, rules: &[(&str, [u8; 3])]) -> Option<[u8; 3]> {
    for &(needle, color) in rules {
        if b.contains(needle) {
            return Some(color);
        }
    }
    None
}

#[inline]
fn blend_color_f32(a: [u8; 3], b: [u8; 3], amount: f32) -> [u8; 3] {
    let inv = 1.0 - amount;
    [
        ((a[0] as f32 * inv + b[0] as f32 * amount) as i32).clamp(0, 255) as u8,
        ((a[1] as f32 * inv + b[1] as f32 * amount) as i32).clamp(0, 255) as u8,
        ((a[2] as f32 * inv + b[2] as f32 * amount) as i32).clamp(0, 255) as u8,
    ]
}

#[inline]
pub fn apply_precomputed_tint(block: PrecomputedBlock, biome: PrecomputedBiome) -> [u8; 4] {
    let rgb = match block.tint {
        TintKind::None => block.color,
        TintKind::Water => match biome.water {
            Some(w) => blend_color_f32(block.color, w, 0.42),
            None => block.color,
        },
        TintKind::Grass => blend_color_f32(block.color, biome.grass, 0.48),
        TintKind::Foliage => blend_color_f32(block.color, biome.foliage, 0.45),
    };
    [rgb[0], rgb[1], rgb[2], block.alpha]
}

#[inline]
pub fn shade(color: [u8; 3], y: i32, relief: f32) -> [u8; 3] {
    let clamped_y = (y + 64).clamp(0, 320) as f32;
    let factor = (0.82 + clamped_y * (1.0 / 1300.0) + relief).clamp(0.55, 1.35);
    [
        ((color[0] as f32 * factor) as i32).clamp(0, 255) as u8,
        ((color[1] as f32 * factor) as i32).clamp(0, 255) as u8,
        ((color[2] as f32 * factor) as i32).clamp(0, 255) as u8,
    ]
}

fn block_color_stripped(n: &str) -> [u8; 3] {
    for &(needle, color) in COLOR_RULES {
        if n.contains(needle) {
            return color;
        }
    }
    let mut hasher = Blake2bVar::new(3).expect("valid blake2b digest size");
    hasher.update(n.as_bytes());
    let mut h = [0u8; 3];
    hasher
        .finalize_variable(&mut h)
        .expect("valid blake2b output buffer");
    [80 + h[0] / 3, 80 + h[1] / 3, 80 + h[2] / 3]
}

#[allow(dead_code)]
pub fn block_color(name: &str) -> [u8; 3] {
    let n = name.split_once(':').map(|(_, rest)| rest).unwrap_or(name);
    block_color_stripped(n)
}

#[inline]
pub fn biome_tinted_color(block_name: &str, base: [u8; 3], biome: &str) -> [u8; 3] {
    if biome.is_empty() {
        return base;
    }
    let pb = PrecomputedBlock {
        color: base,
        ..PrecomputedBlock::from_name(block_name)
    };
    let bi = PrecomputedBiome::from_name(biome);
    let rgba = apply_precomputed_tint(pb, bi);
    [rgba[0], rgba[1], rgba[2]]
}

#[inline]
pub fn block_alpha(block_name: &str) -> u8 {
    let n = block_name
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or(block_name);
    if n.contains("water") {
        return 175;
    }
    if n.contains("glass") || n.contains("ice") {
        return 210;
    }
    255
}

#[inline]
pub fn hillshade_relief(heights: &[i32], x: usize, z: usize) -> f32 {
    let i = z * 512 + x;
    let h = heights[i];
    if h <= -9999 {
        return 0.0;
    }
    let west = if x > 0 && heights[i - 1] > -9999 {
        heights[i - 1]
    } else {
        h
    };
    let east = if x < 511 && heights[i + 1] > -9999 {
        heights[i + 1]
    } else {
        h
    };
    let north = if z > 0 && heights[i - 512] > -9999 {
        heights[i - 512]
    } else {
        h
    };
    let south = if z < 511 && heights[i + 512] > -9999 {
        heights[i + 512]
    } else {
        h
    };
    let relief = ((west - east) + (north - south)) as f32 * 0.035;
    relief.clamp(-0.28, 0.28)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_known_block_colors() {
        assert_eq!(block_color("minecraft:grass_block"), [93, 148, 68]);
        assert_eq!(block_color("minecraft:water"), [51, 95, 212]);
        assert_eq!(block_color("minecraft:end_stone"), [220, 223, 158]);
    }

    #[test]
    fn test_unknown_block_deterministic_color() {
        let c1 = block_color("mod:custom_crystal_ore");
        let c2 = block_color("mod:custom_crystal_ore");
        assert_eq!(c1, c2);
        assert!(c1[0] >= 80 && c1[1] >= 80 && c1[2] >= 80);
    }

    #[test]
    fn test_biome_tinting_and_shading() {
        let tinted = biome_tinted_color("minecraft:grass_block", [93, 148, 68], "minecraft:desert");
        assert_ne!(tinted, [93, 148, 68]);
        let shaded = shade([100, 100, 100], 64, 0.0);
        assert!(shaded[0] >= 90 && shaded[0] <= 100);
    }
}
