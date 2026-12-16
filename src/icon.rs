//! Minimalist vector studio broadcast microphone icon rasterizer & multi-size `.ico` builder.

/// Rasterize a minimalist studio broadcast microphone emblem at `size x size` RGBA.
pub fn generate_icon_rgba(size: u32) -> Vec<u8> {
    let mut out = vec![0_u8; (size * size * 4) as usize];
    let inv = 1.0 / size.max(1) as f32;
    let aa = 1.5 * inv;

    for py in 0..size {
        for px in 0..size {
            let u = (px as f32 + 0.5) * inv * 2.0 - 1.0; // [-1, 1]
            let v = (py as f32 + 0.5) * inv * 2.0 - 1.0; // [-1, 1]

            // Rounded squircle background (#181C24) + subtle border rim (#2A3242)
            let d_bg = sd_rounded_box(u, v, 0.88, 0.88, 0.28);
            let bg_alpha = smoothstep(aa, -aa, d_bg);
            if bg_alpha <= 0.0 {
                continue;
            }

            let mut r = 24.0_f32;
            let mut g = 28.0_f32;
            let mut b = 36.0_f32;

            // Subtle border rim
            let rim = smoothstep(aa, -aa, d_bg.abs() - 0.025);
            if rim > 0.0 {
                r = lerp(r, 42.0, rim);
                g = lerp(g, 50.0, rim);
                b = lerp(b, 66.0, rim);
            }

            // Brushed silver capsule (pill shape centered at (0, -0.14))
            let d_cap = sd_capsule(u, v + 0.14, 0.24, 0.24);
            let cap_cov = smoothstep(aa, -aa, d_cap);
            if cap_cov > 0.0 {
                let shade = 0.86 + 0.14 * (1.0 - (u / 0.26).abs().clamp(0.0, 1.0));
                let cr = 203.0 * shade;
                let cg = 213.0 * shade;
                let cb = 225.0 * shade;
                r = lerp(r, cr, cap_cov);
                g = lerp(g, cg, cap_cov);
                b = lerp(b, cb, cap_cov);

                // Clean #38BDF8 accent ring around capsule mid-band
                let d_ring = (v + 0.05).abs() - 0.032;
                let ring_cov = smoothstep(aa, -aa, d_ring) * cap_cov;
                if ring_cov > 0.0 {
                    r = lerp(r, 56.0, ring_cov);
                    g = lerp(g, 189.0, ring_cov);
                    b = lerp(b, 248.0, ring_cov);
                }
            }

            // Minimalist U-yoke cradle & stem (#94A3B8)
            let d_arc = ((u * u + (v + 0.04).max(0.0).powi(2)).sqrt() - 0.36).abs() - 0.038;
            let arc_mask = if (-0.04..=0.36).contains(&v) { 1.0 } else { 0.0 };
            let d_stem = sd_rounded_box(u, v - 0.44, 0.042, 0.12, 0.02);
            let d_base = sd_rounded_box(u, v - 0.57, 0.22, 0.038, 0.02);
            let stand_cov = (smoothstep(aa, -aa, d_arc) * arc_mask)
                .max(smoothstep(aa, -aa, d_stem))
                .max(smoothstep(aa, -aa, d_base));
            if stand_cov > 0.0 {
                r = lerp(r, 148.0, stand_cov);
                g = lerp(g, 163.0, stand_cov);
                b = lerp(b, 184.0, stand_cov);
            }

            let idx = ((py * size + px) * 4) as usize;
            out[idx] = r.round().clamp(0.0, 255.0) as u8;
            out[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            out[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            out[idx + 3] = (bg_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    out
}

/// Build a multi-size Windows `.ico` (16x16, 32x32, 48x48, 256x256) with uncompressed RGBA DIBs.
pub fn generate_multi_size_ico() -> Vec<u8> {
    let sizes = [16_u32, 32, 48, 256];
    let header_len = 6 + sizes.len() * 16;
    let mut blobs: Vec<Vec<u8>> = Vec::with_capacity(sizes.len());

    for &sz in &sizes {
        let rgba = generate_icon_rgba(sz);
        let and_mask_row = sz.div_ceil(32) * 4;
        let and_mask_len = (and_mask_row * sz) as usize;
        let mut dib = Vec::with_capacity(40 + rgba.len() + and_mask_len);

        // BITMAPINFOHEADER (40 bytes)
        dib.extend_from_slice(&40_u32.to_le_bytes());
        dib.extend_from_slice(&(sz as i32).to_le_bytes());
        dib.extend_from_slice(&((sz * 2) as i32).to_le_bytes()); // height * 2 for XOR+AND
        dib.extend_from_slice(&1_u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32_u16.to_le_bytes()); // bpp
        dib.extend_from_slice(&0_u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&(rgba.len() as u32).to_le_bytes());
        dib.extend_from_slice(&[0_u8; 16]);

        // Bottom-up BGRA pixels
        for row in (0..sz).rev() {
            let start = (row * sz * 4) as usize;
            for px in rgba[start..start + (sz * 4) as usize].as_chunks::<4>().0 {
                dib.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        }
        dib.resize(dib.len() + and_mask_len, 0);
        blobs.push(dib);
    }

    let mut ico = Vec::new();
    ico.extend_from_slice(&0_u16.to_le_bytes());
    ico.extend_from_slice(&1_u16.to_le_bytes());
    ico.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    let mut offset = header_len as u32;
    for (i, &sz) in sizes.iter().enumerate() {
        let dim = if sz >= 256 { 0_u8 } else { sz as u8 };
        ico.push(dim);
        ico.push(dim);
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1_u16.to_le_bytes());
        ico.extend_from_slice(&32_u16.to_le_bytes());
        ico.extend_from_slice(&(blobs[i].len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += blobs[i].len() as u32;
    }

    for blob in blobs {
        ico.extend_from_slice(&blob);
    }
    ico
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

#[inline]
fn sd_capsule(px: f32, py: f32, half_h: f32, r: f32) -> f32 {
    let cy = py.clamp(-half_h, half_h);
    (px * px + (py - cy) * (py - cy)).sqrt() - r
}
