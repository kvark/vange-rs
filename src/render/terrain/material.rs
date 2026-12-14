//! Load-time fit of each terrain type's `BEGCOLOR..=ENDCOLOR` ramp to a
//! two-tone linear-RGB material (shadow + lit). The shaders lerp these
//! in sRGB, decode, and light with a real colored sun and local lights
//! — no runtime `t_Palette` index.

use crate::level::TerrainConfig;

/// Least-squares line through a ramp in sRGB byte space, evaluated at
/// t=0 (shadow) and t=1 (fully lit). The first palette entry of each
/// ramp is halved by `PalettePrepare`, so a raw endpoint pair undershoots
/// the mid-ramp olive/ochre the 1998 look actually spends most of its
/// time in; the fit recovers that mid.
///
/// `colors.end` is inclusive, matching `TerrainConfig`.
pub fn fit_ramp(palette: &[[u8; 4]], colors: std::ops::Range<u8>) -> ([u8; 3], [u8; 3]) {
    let start = colors.start as usize;
    let end = colors.end as usize;
    if start >= palette.len() {
        return ([0; 3], [0; 3]);
    }
    let end = end.min(palette.len() - 1).max(start);
    let n = end - start + 1;
    if n == 1 {
        let c = palette[start];
        let rgb = [c[0], c[1], c[2]];
        return (rgb, rgb);
    }

    let mut shadow = [0u8; 3];
    let mut lit = [0u8; 3];
    let nf = n as f32;
    let mut sum_t = 0.0f32;
    let mut sum_t2 = 0.0f32;
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32;
        sum_t += t;
        sum_t2 += t * t;
    }
    let det = nf * sum_t2 - sum_t * sum_t;
    for k in 0..3 {
        let mut sum_c = 0.0f32;
        let mut sum_tc = 0.0f32;
        for i in 0..n {
            let t = i as f32 / (n - 1) as f32;
            let c = f32::from(palette[start + i][k]);
            sum_c += c;
            sum_tc += t * c;
        }
        let slope = (nf * sum_tc - sum_t * sum_c) / det;
        let intercept = (sum_c - slope * sum_t) / nf;
        shadow[k] = intercept.round().clamp(0.0, 255.0) as u8;
        lit[k] = (intercept + slope).round().clamp(0.0, 255.0) as u8;
    }
    (shadow, lit)
}

/// How much of the level each terrain type covers, from a strided sample
/// of the meta map. A double-level pair counts once, by its upper type: that
/// is the surface seen from above, and the one the far ground fades from.
/// Sums to 1 unless the level is empty.
pub fn terrain_coverage(level: &crate::level::Level) -> Vec<f32> {
    let bits = level.terrain_bits();
    let mut counts = vec![0.0f32; level.terrains.len().max(1)];
    let mut total = 0.0;
    // A prime stride walks every column and row of a power-of-two map.
    for (i, &meta) in level.meta.iter().enumerate().step_by(13) {
        // Even texel of a double-level pair holds the lower type, odd the upper.
        if meta & crate::level::DOUBLE_LEVEL != 0 && i & 1 == 0 {
            continue;
        }
        let ty = bits.read(meta) as usize;
        if let Some(c) = counts.get_mut(ty) {
            *c += 1.0;
            total += 1.0;
        }
    }
    if total > 0.0 {
        for c in counts.iter_mut() {
            *c /= total;
        }
    }
    counts
}

/// Distance haze colour in linear RGB: the lit-leaning tone of each land
/// terrain's fitted ramp, weighted by how much of the level it covers, so
/// the far ground fades toward the colour the near ground is made of.
/// Water (type 0) is left out: a blue haze would tint every distance.
/// Pure RGB from the current palette, so it follows the colour cycle.
pub fn haze_color(
    palette: &[[u8; 4]],
    terrains: &[TerrainConfig],
    coverage: &[f32],
    light_scale: f32,
) -> [f32; 3] {
    const LIT_BIAS: f32 = 0.75;
    // How far the tone moves toward its own luminance: the ramps' lit ends
    // are saturated, and distance washes colour out.
    const DESATURATE: f32 = 0.45;
    // The cycle light dims the haze, but never below this share of it, so a
    // night phase stays a dark olive instead of black.
    const LIGHT_FLOOR: f32 = 0.55;
    // The palette animation swings the ramps to nearly twice their resting
    // brightness; the haze is held to the resting reference (about 60,67,47).
    const MAX_LUMA: f32 = 0.2455;
    let mut sum = [0.0f32; 3];
    let mut weight = 0.0f32;
    for (i, terr) in terrains.iter().enumerate().skip(1) {
        let w = coverage.get(i).copied().unwrap_or(0.0);
        if w <= 0.0 {
            continue;
        }
        let (shadow, lit) = fit_ramp(palette, terr.colors.clone());
        for k in 0..3 {
            let c = f32::from(shadow[k]) * (1.0 - LIT_BIAS) + f32::from(lit[k]) * LIT_BIAS;
            sum[k] += c / 255.0 * w;
        }
        weight += w;
    }
    if weight <= 0.0 {
        return [0.1, 0.2, 0.3];
    }
    let scale = LIGHT_FLOOR + (1.0 - LIGHT_FLOOR) * light_scale.clamp(0.0, 1.0);
    let mean = sum.map(|v| v / weight);
    let luma = 0.299 * mean[0] + 0.587 * mean[1] + 0.114 * mean[2];
    let tone = mean.map(|v| (v + (luma - v) * DESATURATE) * scale);
    let mut tone = tone;
    // The grass ramps are a saturated green; the reference haze is olive.
    // Halve the green excess over red, give a quarter of it back to red and
    // trim a little blue, which takes the pinned sky from 53,81,49 to about
    // the target 60,67,47.
    const OLIVE_GREEN: f32 = 0.5;
    const OLIVE_RED: f32 = 0.25;
    const OLIVE_BLUE: f32 = 0.07;
    let excess = (tone[1] - tone[0]).max(0.0);
    tone[1] -= excess * OLIVE_GREEN;
    tone[0] += excess * OLIVE_RED;
    tone[2] -= excess * OLIVE_BLUE;
    // The cap comes last, after the hue shift, which lowers luminance by
    // itself, so nothing the shift does can push the haze past it.
    let cap = (MAX_LUMA / (0.299 * tone[0] + 0.587 * tone[1] + 0.114 * tone[2]).max(1e-4)).min(1.0);
    tone = tone.map(|v| (v * cap).min(1.0));
    tone.map(|v| {
        let srgb = v;
        if srgb <= 0.04045 {
            srgb / 12.92
        } else {
            ((srgb + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// Two-row texture texels, row 0 = shadow sRGB, row 1 = lit sRGB,
/// packed as Rgba8Unorm (the shader decodes after the lerp).
pub fn pack_material_texels(palette: &[[u8; 4]], terrains: &[TerrainConfig]) -> Vec<[u8; 4]> {
    let n = terrains.len();
    let mut data = vec![[0u8, 0, 0, 255]; n.saturating_mul(2)];
    for (i, terr) in terrains.iter().enumerate() {
        let (shadow, lit) = fit_ramp(palette, terr.colors.clone());
        data[i] = [shadow[0], shadow[1], shadow[2], 255];
        data[n + i] = [lit[0], lit[1], lit[2], 255];
    }
    data
}

#[cfg(test)]
mod tests {
    use super::{fit_ramp, haze_color, pack_material_texels};
    use crate::level::TerrainConfig;

    fn srgb_u8_to_linear(c: u8) -> f32 {
        let x = f32::from(c) / 255.0;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    }

    #[test]
    fn srgb_zero_and_white() {
        assert!((srgb_u8_to_linear(0) - 0.0).abs() < 1e-6);
        assert!((srgb_u8_to_linear(255) - 1.0).abs() < 1e-5);
        // 8/255 is still in the linear toe (threshold is 0.04045).
        assert!((srgb_u8_to_linear(8) - 8.0 / 255.0 / 12.92).abs() < 1e-6);
    }

    #[test]
    fn a_linear_srgb_ramp_recovers_its_endpoints() {
        let mut pal = [[0u8; 4]; 256];
        for i in 0..32 {
            let v = (8 + i * 4) as u8;
            pal[32 + i] = [v, v.saturating_add(8), v / 2, 255];
        }
        let (shadow, lit) = fit_ramp(&pal, 32..63);
        assert_eq!(shadow, [8, 16, 4]);
        assert_eq!(lit, [8 + 31 * 4, 16 + 31 * 4, 4 + 31 * 2]);
    }

    #[test]
    fn a_halved_first_entry_does_not_pull_the_mid_down() {
        // Fostral typ 1 shape: first entry halved, then a rising olive ramp.
        let mut pal = [[0u8; 4]; 256];
        for i in 0..32 {
            let t = i as f32 / 31.0;
            pal[32 + i] = [
                (24.0 + t * 128.0).round() as u8,
                (32.0 + t * 136.0).round() as u8,
                (16.0 + t * 112.0).round() as u8,
                255,
            ];
        }
        pal[32] = [8, 12, 4, 255]; // PalettePrepare halving
        let (shadow, lit) = fit_ramp(&pal, 32..63);
        // Mid of the fitted line should sit near the real mid, not the
        // darkened-first-entry lerp (which lands ~10 bytes too dark).
        let mid = [
            (u16::from(shadow[0]) + u16::from(lit[0]) + 1) / 2,
            (u16::from(shadow[1]) + u16::from(lit[1]) + 1) / 2,
            (u16::from(shadow[2]) + u16::from(lit[2]) + 1) / 2,
        ];
        let actual_mid = pal[32 + 16];
        for k in 0..3 {
            let err = (mid[k] as i16 - i16::from(actual_mid[k])).unsigned_abs();
            assert!(
                err <= 6,
                "channel {k}: fitted mid {} vs actual {}",
                mid[k],
                actual_mid[k]
            );
        }
        assert!(shadow[0] > 8, "fit should lift the halved first entry");
    }

    #[test]
    fn pack_writes_shadow_then_lit_rows() {
        let mut pal = [[0u8; 4]; 256];
        pal[0] = [10, 20, 30, 255];
        pal[1] = [40, 50, 60, 255];
        pal[2] = [70, 80, 90, 255];
        pal[3] = [100, 110, 120, 255];
        let terrains = [
            TerrainConfig {
                colors: 0..1,
                ..TerrainConfig::default()
            },
            TerrainConfig {
                colors: 2..3,
                ..TerrainConfig::default()
            },
        ];
        let texels = pack_material_texels(&pal, &terrains);
        assert_eq!(texels.len(), 4);
        // Row 0: both shadows. Linear 2-entry ramps recover the endpoints.
        assert_eq!(texels[0][..3], [10, 20, 30]);
        assert_eq!(texels[1][..3], [70, 80, 90]);
        // Row 1: both lits.
        assert_eq!(texels[2][..3], [40, 50, 60]);
        assert_eq!(texels[3][..3], [100, 110, 120]);
    }

    #[test]
    fn haze_follows_the_covered_land_and_skips_water() {
        let mut palette = [[0u8, 0, 0, 255]; 256];
        for c in palette.iter_mut().skip(10).take(2) {
            *c = [0, 0, 255, 255]; // water ramp: blue
        }
        for c in palette.iter_mut().skip(20).take(2) {
            *c = [50, 80, 20, 255]; // land ramp: green
        }
        let terrains = [
            TerrainConfig {
                colors: 10..11,
                ..Default::default()
            },
            TerrainConfig {
                colors: 20..21,
                ..Default::default()
            },
        ];
        // Mostly water by coverage; the haze still comes from the land.
        let haze = haze_color(&palette, &terrains, &[0.9, 0.1], 1.0);
        assert!(haze[1] > haze[2] * 1.5, "{haze:?}");
        // Dimmed by the cycle light, but not to black.
        let dim = haze_color(&palette, &terrains, &[0.9, 0.1], 0.5);
        assert!(dim[1] < haze[1] && dim[1] > haze[1] * 0.5, "{dim:?}");
        let night = haze_color(&palette, &terrains, &[0.9, 0.1], 0.0);
        assert!(night[1] > haze[1] * 0.2, "{night:?}");
    }

    #[test]
    fn haze_stays_near_the_reference_when_the_palette_flares() {
        let ramp = |c: [u8; 4]| {
            let mut palette = [[0u8, 0, 0, 255]; 256];
            palette.iter_mut().skip(10).take(2).for_each(|e| *e = c);
            palette
        };
        let terrains = [
            TerrainConfig {
                colors: 0..2,
                ..Default::default()
            },
            TerrainConfig {
                colors: 10..12,
                ..Default::default()
            },
        ];
        let luma = |h: [f32; 3]| 0.299 * h[0] + 0.587 * h[1] + 0.114 * h[2];
        let dim = haze_color(&ramp([40, 50, 30, 255]), &terrains, &[0.0, 1.0], 1.0);
        let flare = haze_color(&ramp([250, 250, 250, 255]), &terrains, &[0.0, 1.0], 1.0);
        assert!(
            luma(flare) < 0.065 && luma(flare) >= luma(dim),
            "{flare:?} {dim:?}"
        );
    }

    #[test]
    fn haze_hue_is_olive_not_grass_green() {
        // A saturated grass-green ramp, as Podish's type 1 is.
        let mut palette = [[0u8, 0, 0, 255]; 256];
        palette
            .iter_mut()
            .skip(10)
            .take(2)
            .for_each(|e| *e = [40, 110, 40, 255]);
        let terrains = [
            TerrainConfig {
                colors: 0..2,
                ..Default::default()
            },
            TerrainConfig {
                colors: 10..12,
                ..Default::default()
            },
        ];
        let to_srgb = |l: f32| {
            let s = if l <= 0.0031308 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            s * 255.0
        };
        let [r, g, b] = haze_color(&palette, &terrains, &[0.0, 1.0], 1.0).map(to_srgb);
        // Olive: red close under green, blue well below both. Grass green
        // would have G far above R (the pinned sky read 53,81,49 before).
        assert!(r > g * 0.8 && r < g * 1.05, "{r} {g} {b}");
        assert!(b < g * 0.85 && b > g * 0.55, "{r} {g} {b}");
    }
}
