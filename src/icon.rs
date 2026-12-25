//! 图标是一小段刻度：五根，亮几根就是最紧的那项还剩几成。build.rs 也用它生成 exe 图标。

const PLATE: [f32; 3] = [16.0, 38.0, 46.0];

/// 返回 BGRA 像素，自上而下。
pub fn pixels(size: usize, left: f64, hue: [f32; 3]) -> Vec<u8> {
    const SUB: usize = 4;
    let lit = (left / 20.0).ceil().clamp(0.0, 5.0) as usize;
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0.0f32; 4];
            for sy in 0..SUB {
                for sx in 0..SUB {
                    let u = (x as f32 + (sx as f32 + 0.5) / SUB as f32) / size as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / SUB as f32) / size as f32;
                    if let Some(c) = sample(u, v, lit, hue) {
                        for i in 0..3 {
                            sum[i] += c[i];
                        }
                        sum[3] += 1.0;
                    }
                }
            }
            let n = sum[3].max(1.0);
            out.extend([(sum[2] / n) as u8, (sum[1] / n) as u8, (sum[0] / n) as u8, (sum[3] * 255.0 / (SUB * SUB) as f32) as u8]);
        }
    }
    out
}

fn sample(u: f32, v: f32, lit: usize, hue: [f32; 3]) -> Option<[f32; 3]> {
    const RADIUS: f32 = 0.22;
    let (dx, dy) = ((RADIUS - u.min(1.0 - u)).max(0.0), (RADIUS - v.min(1.0 - v)).max(0.0));
    if dx * dx + dy * dy > RADIUS * RADIUS {
        return None;
    }
    let slot = (u - 0.16) / 0.68 * 5.0;
    if (0.0..5.0).contains(&slot) && (0.22..0.78).contains(&slot.fract()) {
        let on = (slot as usize) < lit;
        let top = if on { 0.24 } else { 0.52 };
        if (top..0.76).contains(&v) {
            return Some(if on { hue } else { [0, 1, 2].map(|i| PLATE[i] + (hue[i] - PLATE[i]) * 0.35) });
        }
    }
    Some(PLATE)
}
