//! The FieldLink app icon, drawn in code: a controller on a bus with three devices,
//! white on a blue rounded square. Used by `build.rs` (Windows .ico in the exe) and
//! by the IDE at run time (window and taskbar icon). No dependencies on purpose.

/// Signed distance to a rounded box centred at (cx, cy) with half sizes (hw, hh).
fn rbox(x: f32, y: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (x - cx).abs() - hw + r;
    let qy = (y - cy).abs() - hh + r;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Colour at a point in unit coordinates (0..1), straight RGBA in 0..1.
fn shade(x: f32, y: f32) -> [f32; 4] {
    // Background: rounded square with a vertical gradient.
    if rbox(x, y, 0.5, 0.5, 0.46, 0.46, 0.2) > 0.0 {
        return [0.0; 4];
    }
    let top = [0.18, 0.52, 0.88];
    let bot = [0.08, 0.27, 0.55];
    let mut c = [
        top[0] + (bot[0] - top[0]) * y,
        top[1] + (bot[1] - top[1]) * y,
        top[2] + (bot[2] - top[2]) * y,
        1.0,
    ];
    let white = [1.0, 1.0, 1.0, 1.0];
    let line = 0.035; // half thickness of the bus and drop lines
    let bus_y = 0.47;
    let dev_y = 0.72;
    let devs = [0.25, 0.5, 0.75];
    // Controller on top, joined to the bus.
    let ctrl = rbox(x, y, 0.5, 0.25, 0.17, 0.1, 0.04);
    let riser = rbox(x, y, 0.5, (0.25 + bus_y) / 2.0, line, (bus_y - 0.25) / 2.0, 0.0);
    // The bus.
    let bus = rbox(x, y, 0.5, bus_y, 0.25 + line, line, line);
    let mut shape = ctrl.min(riser).min(bus);
    for d in devs {
        let drop = rbox(x, y, d, (bus_y + dev_y) / 2.0, line, (dev_y - bus_y) / 2.0, 0.0);
        let dev = rbox(x, y, d, dev_y, 0.085, 0.085, 0.03);
        shape = shape.min(drop).min(dev);
    }
    if shape <= 0.0 {
        c = white;
    }
    // A green "running" light on the controller.
    if (x - 0.62).hypot(y - 0.25) < 0.035 {
        c = [0.3, 0.85, 0.45, 1.0];
    }
    c
}

/// The icon as straight (not premultiplied) RGBA, `size` x `size`, rows top to bottom.
pub fn render(size: u32) -> Vec<u8> {
    const SS: u32 = 4; // samples per pixel side
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for px in 0..size {
            // Average premultiplied colour over the samples.
            let mut acc = [0.0f32; 4];
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32;
                    let c = shade(x, y);
                    acc[0] += c[0] * c[3];
                    acc[1] += c[1] * c[3];
                    acc[2] += c[2] * c[3];
                    acc[3] += c[3];
                }
            }
            let n = (SS * SS) as f32;
            let a = acc[3] / n;
            let un = |v: f32| if a > 0.0 { ((v / n) / a * 255.0).round().clamp(0.0, 255.0) as u8 } else { 0 };
            out.extend_from_slice(&[un(acc[0]), un(acc[1]), un(acc[2]), (a * 255.0).round() as u8]);
        }
    }
    out
}

/// A Windows .ico holding the icon at the usual sizes (32-bit BMP images).
#[allow(dead_code)] // used by build.rs only
pub fn ico(sizes: &[u32]) -> Vec<u8> {
    let mut images = Vec::new();
    for &s in sizes {
        let rgba = render(s);
        let mut img = Vec::new();
        // BITMAPINFOHEADER; the height counts the colour image and the AND mask.
        img.extend_from_slice(&40u32.to_le_bytes());
        img.extend_from_slice(&(s as i32).to_le_bytes());
        img.extend_from_slice(&((s * 2) as i32).to_le_bytes());
        img.extend_from_slice(&1u16.to_le_bytes()); // planes
        img.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        img.extend_from_slice(&[0u8; 24]); // BI_RGB, sizes, resolution, palette
        for row in (0..s).rev() {
            for col in 0..s {
                let i = ((row * s + col) * 4) as usize;
                img.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
            }
        }
        // AND mask: all zero (the alpha channel decides), rows padded to 4 bytes.
        let mask_row = ((s + 31) / 32 * 4) as usize;
        img.extend(std::iter::repeat_n(0u8, mask_row * s as usize));
        images.push((s, img));
    }
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, img) in &images {
        let b = if *s >= 256 { 0 } else { *s as u8 };
        out.extend_from_slice(&[b, b, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for (_, img) in images {
        out.extend(img);
    }
    out
}
