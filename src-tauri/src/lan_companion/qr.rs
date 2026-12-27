//! 纯 Rust 零依赖 ISO/IEC 18004 QR Code 编码器（Byte 模式，EC Level L，V1–V10）。
//!
//! 用于把 `ccswitch-mobile://pair?...` 配对 URI 编成 SVG `<path d="...">`，
//! 避免引入额外依赖，也杜绝 `dangerouslySetInnerHTML`。

const QUIET_ZONE: usize = 2;

/// Each entry: (version, total_codewords, ec_codewords_per_block, num_blocks_g1, data_cw_g1, num_blocks_g2, data_cw_g2)
/// Exact ISO/IEC 18004 Table 9 values for EC Level L, Versions 1..=10.
struct VersionSpec {
    version: u8,
    total_cw: usize,
    ec_cw_per_block: usize,
    b1_count: usize,
    b1_data_cw: usize,
    b2_count: usize,
    b2_data_cw: usize,
    align_centers: &'static [usize],
}

const SPECS: &[VersionSpec] = &[
    VersionSpec { version: 1, total_cw: 26, ec_cw_per_block: 7, b1_count: 1, b1_data_cw: 19, b2_count: 0, b2_data_cw: 0, align_centers: &[] },
    VersionSpec { version: 2, total_cw: 44, ec_cw_per_block: 10, b1_count: 1, b1_data_cw: 34, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 18] },
    VersionSpec { version: 3, total_cw: 70, ec_cw_per_block: 15, b1_count: 1, b1_data_cw: 55, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 22] },
    VersionSpec { version: 4, total_cw: 100, ec_cw_per_block: 20, b1_count: 1, b1_data_cw: 80, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 26] },
    VersionSpec { version: 5, total_cw: 134, ec_cw_per_block: 26, b1_count: 1, b1_data_cw: 108, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 30] },
    VersionSpec { version: 6, total_cw: 172, ec_cw_per_block: 18, b1_count: 2, b1_data_cw: 68, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 34] },
    VersionSpec { version: 7, total_cw: 196, ec_cw_per_block: 20, b1_count: 2, b1_data_cw: 78, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 22, 38] },
    VersionSpec { version: 8, total_cw: 242, ec_cw_per_block: 24, b1_count: 2, b1_data_cw: 97, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 24, 42] },
    VersionSpec { version: 9, total_cw: 292, ec_cw_per_block: 30, b1_count: 2, b1_data_cw: 116, b2_count: 0, b2_data_cw: 0, align_centers: &[6, 26, 46] },
    VersionSpec { version: 10, total_cw: 346, ec_cw_per_block: 18, b1_count: 2, b1_data_cw: 68, b2_count: 2, b2_data_cw: 69, align_centers: &[6, 28, 50] },
];

/// 把 UTF-8 文本编码为带静区的 SVG `(size, path_d)`。
pub fn encode_svg_path(text: &str) -> Result<(u32, String), String> {
    let bytes = text.as_bytes();
    let spec = SPECS
        .iter()
        .find(|s| {
            let count_bits = if s.version <= 9 { 8 } else { 16 };
            let data_cw = s.b1_count * s.b1_data_cw + s.b2_count * s.b2_data_cw;
            let needed_bits = 4 + count_bits + bytes.len() * 8;
            needed_bits <= data_cw * 8
        })
        .ok_or_else(|| format!("Pairing URI too long for QR V1-V10 ({} bytes)", bytes.len()))?;

    let data_codewords = encode_data_codewords(bytes, spec);
    let interleaved = interleave_with_ec(&data_codewords, spec);
    let size = (spec.version as usize) * 4 + 17;

    let mut modules = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    draw_function_patterns(spec, size, &mut modules, &mut is_func);
    place_codewords(&interleaved, size, &mut modules, &mut is_func);

    // Choose the best mask (0..8) minimizing standard QR penalty score.
    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_modules = Vec::new();
    for mask in 0u8..8 {
        let mut candidate = modules.clone();
        apply_mask(mask, size, &mut candidate, &is_func);
        draw_format_bits(mask, size, &mut candidate);
        let penalty = penalty_score(&candidate, size);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_mask = mask;
            best_modules = candidate;
        }
    }
    let _ = best_mask;

    let total_size = size + QUIET_ZONE * 2;
    let mut path = String::with_capacity(size * size * 4);
    for y in 0..size {
        let mut x = 0;
        while x < size {
            if !best_modules[y * size + x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < size && best_modules[y * size + x] {
                x += 1;
            }
            let run = x - start;
            use std::fmt::Write;
            let _ = write!(
                path,
                "M{} {}h{}v1h-{}z",
                start + QUIET_ZONE,
                y + QUIET_ZONE,
                run,
                run
            );
        }
    }

    Ok((total_size as u32, path))
}

fn encode_data_codewords(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let data_capacity_cw = spec.b1_count * spec.b1_data_cw + spec.b2_count * spec.b2_data_cw;
    let capacity_bits = data_capacity_cw * 8;
    let mut bits = Vec::with_capacity(capacity_bits);

    // Mode indicator: Byte (0100)
    push_bits(&mut bits, 0b0100, 4);
    // Character count indicator
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }
    // Terminator (up to 4 zero bits)
    let term = 4usize.min(capacity_bits.saturating_sub(bits.len()));
    push_bits(&mut bits, 0, term);
    // Pad to byte boundary
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut out = Vec::with_capacity(data_capacity_cw);
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for &b in chunk {
            byte = (byte << 1) | u8::from(b);
        }
        out.push(byte);
    }
    let mut pad_idx = 0;
    while out.len() < data_capacity_cw {
        out.push(if pad_idx % 2 == 0 { 0xEC } else { 0x11 });
        pad_idx += 1;
    }
    out
}

fn push_bits(bits: &mut Vec<bool>, value: u32, count: usize) {
    for i in (0..count).rev() {
        bits.push(((value >> i) & 1) != 0);
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let carry = a & 0x80;
        a <<= 1;
        if carry != 0 {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut gen = vec![0u8; degree];
    gen[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            gen[j] = gf_mul(gen[j], root);
            if j + 1 < degree {
                gen[j] ^= gen[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    gen
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.remove(0);
        rem.push(0);
        for (i, &g) in gen.iter().enumerate() {
            rem[i] ^= gf_mul(g, factor);
        }
    }
    rem
}

fn interleave_with_ec(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let gen = rs_generator(spec.ec_cw_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(spec.b1_count + spec.b2_count);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.b1_count + spec.b2_count);
    let mut offset = 0usize;

    for _ in 0..spec.b1_count {
        let slice = &data[offset..offset + spec.b1_data_cw];
        offset += spec.b1_data_cw;
        ec_blocks.push(rs_remainder(slice, &gen));
        data_blocks.push(slice);
    }
    for _ in 0..spec.b2_count {
        let slice = &data[offset..offset + spec.b2_data_cw];
        offset += spec.b2_data_cw;
        ec_blocks.push(rs_remainder(slice, &gen));
        data_blocks.push(slice);
    }

    let max_data = spec.b1_data_cw.max(spec.b2_data_cw);
    let mut out = Vec::with_capacity(spec.total_cw);
    for i in 0..max_data {
        for blk in &data_blocks {
            if i < blk.len() {
                out.push(blk[i]);
            }
        }
    }
    for i in 0..spec.ec_cw_per_block {
        for blk in &ec_blocks {
            out.push(blk[i]);
        }
    }
    out
}

fn set_func(modules: &mut [bool], is_func: &mut [bool], size: usize, x: isize, y: isize, dark: bool) {
    if x < 0 || y < 0 || x >= size as isize || y >= size as isize {
        return;
    }
    let idx = (y as usize) * size + (x as usize);
    modules[idx] = dark;
    is_func[idx] = true;
}

fn draw_finder(modules: &mut [bool], is_func: &mut [bool], size: usize, cx: isize, cy: isize) {
    for dy in -4isize..=4 {
        for dx in -4isize..=4 {
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 2 && dist != 4;
            set_func(modules, is_func, size, cx + dx, cy + dy, dark);
        }
    }
}

fn draw_alignment(modules: &mut [bool], is_func: &mut [bool], size: usize, cx: isize, cy: isize) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dark = dx.abs().max(dy.abs()) != 1;
            set_func(modules, is_func, size, cx + dx, cy + dy, dark);
        }
    }
}

fn draw_function_patterns(spec: &VersionSpec, size: usize, modules: &mut [bool], is_func: &mut [bool]) {
    // Timing patterns
    for i in 0..size {
        set_func(modules, is_func, size, 6, i as isize, i % 2 == 0);
        set_func(modules, is_func, size, i as isize, 6, i % 2 == 0);
    }
    // Finder patterns
    let s = size as isize;
    draw_finder(modules, is_func, size, 3, 3);
    draw_finder(modules, is_func, size, s - 4, 3);
    draw_finder(modules, is_func, size, 3, s - 4);
    // Alignment patterns
    let n = spec.align_centers.len();
    for (i, &ay) in spec.align_centers.iter().enumerate() {
        for (j, &ax) in spec.align_centers.iter().enumerate() {
            let skip = (i == 0 && j == 0) || (i == 0 && j == n - 1) || (i == n - 1 && j == 0);
            if !skip {
                draw_alignment(modules, is_func, size, ax as isize, ay as isize);
            }
        }
    }
    // Reserve format information areas (plus dark module)
    for i in 0..=8 {
        if i != 6 {
            set_func(modules, is_func, size, i, 8, false);
            set_func(modules, is_func, size, 8, i, false);
        }
    }
    for i in 0..8 {
        set_func(modules, is_func, size, s - 1 - i, 8, false);
    }
    for i in 0..7 {
        set_func(modules, is_func, size, 8, s - 1 - i, false);
    }
    set_func(modules, is_func, size, 8, s - 8, true);

    // Version information for V7+
    if spec.version >= 7 {
        let mut rem = spec.version as u32;
        for _ in 0..12 {
            rem = (rem << 1) ^ (((rem >> 11) & 1) * 0x1F25);
        }
        let bits = ((spec.version as u32) << 12) | rem;
        for i in 0..18usize {
            let dark = ((bits >> i) & 1) != 0;
            let a = (s - 11) + (i % 3) as isize;
            let b = (i / 3) as isize;
            set_func(modules, is_func, size, a, b, dark);
            set_func(modules, is_func, size, b, a, dark);
        }
    }
}

fn draw_format_bits(mask: u8, size: usize, modules: &mut [bool]) {
    // EC Level L = 0b01
    let data = ((0b01u32) << 3) | (mask as u32);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ (((rem >> 9) & 1) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    let set = |m: &mut [bool], x: usize, y: usize, dark: bool| {
        m[y * size + x] = dark;
    };

    for i in 0..=5 {
        set(modules, 8, i, ((bits >> i) & 1) != 0);
    }
    set(modules, 8, 7, ((bits >> 6) & 1) != 0);
    set(modules, 8, 8, ((bits >> 7) & 1) != 0);
    set(modules, 7, 8, ((bits >> 8) & 1) != 0);
    for i in 9..15 {
        set(modules, 14 - i, 8, ((bits >> i) & 1) != 0);
    }
    for i in 0..8 {
        set(modules, size - 1 - i, 8, ((bits >> i) & 1) != 0);
    }
    for i in 8..15 {
        set(modules, 8, size - 15 + i, ((bits >> i) & 1) != 0);
    }
    set(modules, 8, size - 8, true);
}

fn place_codewords(data: &[u8], size: usize, modules: &mut [bool], is_func: &mut [bool]) {
    let mut bit_idx = 0usize;
    let total_bits = data.len() * 8;
    let mut right = (size - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2 {
                let x = (right - j) as usize;
                let upward = ((right + 1) & 2) == 0;
                let y = if upward { size - 1 - vert } else { vert };
                let idx = y * size + x;
                if !is_func[idx] && bit_idx < total_bits {
                    let dark = ((data[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0;
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        right -= 2;
    }
}

fn apply_mask(mask: u8, size: usize, modules: &mut [bool], is_func: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_func[idx] {
                continue;
            }
            let invert = match mask {
                0 => (x + y) % 2 == 0,
                1 => y % 2 == 0,
                2 => x % 3 == 0,
                3 => (x + y) % 3 == 0,
                4 => (x / 3 + y / 2) % 2 == 0,
                5 => (x * y) % 2 + (x * y) % 3 == 0,
                6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
                7 => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
                _ => false,
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn penalty_score(modules: &[bool], size: usize) -> u32 {
    let mut score = 0u32;
    // Rule 1: adjacent runs >= 5
    for y in 0..size {
        let mut run = 1u32;
        for x in 1..size {
            if modules[y * size + x] == modules[y * size + x - 1] {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for x in 0..size {
        let mut run = 1u32;
        for y in 1..size {
            if modules[y * size + x] == modules[(y - 1) * size + x] {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    // Rule 2: 2x2 blocks
    for y in 0..(size - 1) {
        for x in 0..(size - 1) {
            let v = modules[y * size + x];
            if modules[y * size + x + 1] == v
                && modules[(y + 1) * size + x] == v
                && modules[(y + 1) * size + x + 1] == v
            {
                score += 3;
            }
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_pairing_uri_to_valid_svg_path() {
        let uri = "ccswitch-mobile://pair?id=550e8400-e29b-41d4-a716-446655440000&name=DESKTOP-JASON&hosts=192.168.1.42:15722&pin=482915";
        let (size, path) = encode_svg_path(uri).expect("qr encode");
        assert!(size >= 25 && size <= 65, "unexpected size {size}");
        assert!(path.starts_with('M'));
        assert!(path.contains('h') && path.contains("v1h-"));
    }

    #[test]
    fn rejects_oversized_payload() {
        let big = "a".repeat(400);
        assert!(encode_svg_path(&big).is_err());
    }
}
