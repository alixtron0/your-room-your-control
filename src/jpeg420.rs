// baseline 4:2:0 jpeg encoder using standard annex k tables (required by mystique hardware decoder)

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const STD_LUMA_Q: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

const STD_CHROMA_Q: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

struct BitWriter {
    out: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self { out: Vec::with_capacity(cap), buf: 0, bits: 0 }
    }

    fn write_bits(&mut self, val: u16, len: u8) {
        self.buf = (self.buf << len) | (val as u32 & ((1u32 << len) - 1));
        self.bits += len;
        while self.bits >= 8 {
            self.bits -= 8;
            let b = ((self.buf >> self.bits) & 0xFF) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0x00);
            }
        }
    }

    fn flush(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits((1u16 << pad) - 1, pad);
        }
    }
}

fn build_huff(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut table = [(0u16, 0u8); 256];
    let mut code: u16 = 0;
    let mut idx = 0usize;
    for (len_m1, &count) in bits.iter().enumerate() {
        let len = (len_m1 + 1) as u8;
        for _ in 0..count {
            let sym = vals[idx] as usize;
            table[sym] = (code, len);
            code += 1;
            idx += 1;
        }
        code <<= 1;
    }
    table
}

fn scale_q(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [1u8; 64];
    for i in 0..64 {
        let v = ((base[i] as u32 * scale + 50) / 100).clamp(1, 255);
        out[i] = v as u8;
    }
    out
}

fn fdct_8x8(block: &mut [f32; 64]) {
    // precomputed cos((2*x + 1) * u * pi / 16)
    const C: [[f32; 8]; 8] = {
        let mut t = [[0.0f32; 8]; 8];
        // initialized at runtime via lazy helper below; keep const placeholder unused
        t[0][0] = 0.0;
        t
    };
    let _ = C;
    static COS: std::sync::OnceLock<[[f32; 8]; 8]> = std::sync::OnceLock::new();
    let cos = COS.get_or_init(|| {
        let mut m = [[0.0f32; 8]; 8];
        for u in 0..8 {
            let alpha = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
            for x in 0..8 {
                m[u][x] = 0.5 * alpha * (((2 * x + 1) as f32) * (u as f32) * std::f32::consts::PI / 16.0).cos();
            }
        }
        m
    });

    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        let row = y * 8;
        for u in 0..8 {
            let mut sum = 0.0f32;
            for x in 0..8 {
                sum += block[row + x] * cos[u][x];
            }
            tmp[row + u] = sum;
        }
    }
    for u in 0..8 {
        for v in 0..8 {
            let mut sum = 0.0f32;
            for y in 0..8 {
                sum += tmp[y * 8 + u] * cos[v][y];
            }
            block[v * 8 + u] = sum;
        }
    }
}

fn bit_cat(v: i32) -> (u8, u16) {
    if v == 0 {
        return (0, 0);
    }
    let abs = v.unsigned_abs();
    let cat = (32 - abs.leading_zeros()) as u8;
    let bits = if v > 0 { v as u16 } else { (v + ((1 << cat) - 1)) as u16 };
    (cat, bits)
}

fn encode_block(
    bw: &mut BitWriter,
    block: &mut [f32; 64],
    q: &[u8; 64],
    dc_tbl: &[(u16, u8); 256],
    ac_tbl: &[(u16, u8); 256],
    prev_dc: &mut i32,
) {
    fdct_8x8(block);
    let mut zz = [0i32; 64];
    for i in 0..64 {
        let k = ZIGZAG[i];
        zz[i] = (block[k] / q[k] as f32).round() as i32;
    }

    let diff = zz[0] - *prev_dc;
    *prev_dc = zz[0];
    let (cat, bits) = bit_cat(diff);
    let (code, len) = dc_tbl[cat as usize];
    bw.write_bits(code, len);
    if cat > 0 {
        bw.write_bits(bits, cat);
    }

    let mut last = 63;
    while last > 0 && zz[last] == 0 {
        last -= 1;
    }
    let mut i = 1;
    while i <= last {
        let mut zeros = 0u8;
        while i <= last && zz[i] == 0 {
            zeros += 1;
            i += 1;
            if zeros == 16 {
                let (c, l) = ac_tbl[0xF0];
                bw.write_bits(c, l);
                zeros = 0;
            }
        }
        let (cat, bits) = bit_cat(zz[i]);
        let sym = ((zeros << 4) | cat) as usize;
        let (c, l) = ac_tbl[sym];
        bw.write_bits(c, l);
        bw.write_bits(bits, cat);
        i += 1;
    }
    if last < 63 {
        let (c, l) = ac_tbl[0x00];
        bw.write_bits(c, l);
    }
}

fn write_dht(out: &mut Vec<u8>, tc_th: u8, bits: &[u8; 16], vals: &[u8]) {
    let len = (2 + 1 + 16 + vals.len()) as u16;
    out.extend_from_slice(&[0xFF, 0xC4]);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(tc_th);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

pub fn encode_rgb(rgb: &[u8], width: u32, height: u32, quality: u8) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let q_y = scale_q(&STD_LUMA_Q, quality);
    let q_c = scale_q(&STD_CHROMA_Q, quality);

    let dc_y = build_huff(&DC_LUMA_BITS, &DC_LUMA_VALS);
    let dc_c = build_huff(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
    let ac_y = build_huff(&AC_LUMA_BITS, &AC_LUMA_VALS);
    let ac_c = build_huff(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

    let mut bw = BitWriter::new(w * h / 4);

    // SOI + APP0 (JFIF 1.1)
    bw.out.extend_from_slice(&[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00,
    ]);

    // DQT luma (0) and chroma (1) in zigzag order
    for (id, qt) in [(0u8, &q_y), (1u8, &q_c)] {
        bw.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, id]);
        for &k in &ZIGZAG {
            bw.out.push(qt[k]);
        }
    }

    // SOF0 baseline 4:2:0 (Y=0x22, Cb=0x11, Cr=0x11)
    bw.out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    bw.out.extend_from_slice(&(height as u16).to_be_bytes());
    bw.out.extend_from_slice(&(width as u16).to_be_bytes());
    bw.out.extend_from_slice(&[
        0x03, // 3 components
        0x01, 0x22, 0x00, // Y: 2x2 sampling, Q0
        0x02, 0x11, 0x01, // Cb: 1x1 sampling, Q1
        0x03, 0x11, 0x01, // Cr: 1x1 sampling, Q1
    ]);

    // DHT standard Annex K tables
    write_dht(&mut bw.out, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
    write_dht(&mut bw.out, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
    write_dht(&mut bw.out, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
    write_dht(&mut bw.out, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);

    // SOS
    bw.out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let sample = |x: usize, y: usize| -> (f32, f32, f32) {
        let cx = x.min(w - 1);
        let cy = y.min(h - 1);
        let off = (cy * w + cx) * 3;
        let r = rgb[off] as f32;
        let g = rgb[off + 1] as f32;
        let b = rgb[off + 2] as f32;
        let yv = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
        let cb = -0.168736 * r - 0.331264 * g + 0.5 * b;
        let cr = 0.5 * r - 0.418688 * g - 0.081312 * b;
        (yv, cb, cr)
    };

    let mut prev_y = 0i32;
    let mut prev_cb = 0i32;
    let mut prev_cr = 0i32;

    let mut y_blocks = [[0.0f32; 64]; 4];
    let mut cb_block = [0.0f32; 64];
    let mut cr_block = [0.0f32; 64];

    for my in (0..h).step_by(16) {
        for mx in (0..w).step_by(16) {
            for by in 0..2 {
                for bx in 0..2 {
                    let b_idx = by * 2 + bx;
                    for dy in 0..8 {
                        for dx in 0..8 {
                            let (yv, _, _) = sample(mx + bx * 8 + dx, my + by * 8 + dy);
                            y_blocks[b_idx][dy * 8 + dx] = yv;
                        }
                    }
                }
            }
            for dy in 0..8 {
                for dx in 0..8 {
                    let sx = mx + dx * 2;
                    let sy = my + dy * 2;
                    let (_, cb0, cr0) = sample(sx, sy);
                    let (_, cb1, cr1) = sample(sx + 1, sy);
                    let (_, cb2, cr2) = sample(sx, sy + 1);
                    let (_, cb3, cr3) = sample(sx + 1, sy + 1);
                    cb_block[dy * 8 + dx] = 0.25 * (cb0 + cb1 + cb2 + cb3);
                    cr_block[dy * 8 + dx] = 0.25 * (cr0 + cr1 + cr2 + cr3);
                }
            }
            for yb in &mut y_blocks {
                encode_block(&mut bw, yb, &q_y, &dc_y, &ac_y, &mut prev_y);
            }
            encode_block(&mut bw, &mut cb_block, &q_c, &dc_c, &ac_c, &mut prev_cb);
            encode_block(&mut bw, &mut cr_block, &q_c, &dc_c, &ac_c, &mut prev_cr);
        }
    }

    bw.flush();
    bw.out.extend_from_slice(&[0xFF, 0xD9]);
    bw.out
}
