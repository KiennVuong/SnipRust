use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rgba64 = render_icon_rgba(64);
    fs::write(out_dir.join("icon64.rgba"), &rgba64).expect("write icon64.rgba");

    let ico_bytes = build_ico(&[16, 32, 48, 64, 128]);
    let ico_path = out_dir.join("app.ico");
    fs::write(&ico_path, &ico_bytes).expect("write app.ico");

    // Also save a copy in project assets/ for shortcut inspection if needed
    let _ = fs::create_dir_all("assets");
    let _ = fs::write("assets/app.ico", &ico_bytes);

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let rc_path = out_dir.join("app.rc");
        let ico_escaped = ico_path.to_string_lossy().replace('\\', "/");
        fs::write(&rc_path, format!("1 ICON \"{ico_escaped}\"\n")).expect("write app.rc");

        let obj_path = out_dir.join("app_icon.o");
        let status = Command::new("windres")
            .args([
                rc_path.to_str().unwrap(),
                "-O",
                "coff",
                "-o",
                obj_path.to_str().unwrap(),
            ])
            .status();

        if let Ok(st) = status
            && st.success()
        {
            println!("cargo:rustc-link-arg={}", obj_path.display());
        }
    }
}

/// Draw a crisp modern SnipRust icon: Fluent blue rounded tile, white viewfinder corners,
/// green selection box, and a red numbered-step badge in the bottom-right.
fn render_icon_rgba(size: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;

    for y in 0..size {
        for x in 0..size {
            let u = (x as f32 + 0.5) / s;
            let v = (y as f32 + 0.5) / s;

            // Rounded tile mask (SDF)
            let pad = 0.05;
            let r = 0.22;
            let qx = (u - 0.5).abs() - (0.5 - pad - r);
            let qy = (v - 0.5).abs() - (0.5 - pad - r);
            let dist = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r;
            let aa = 1.2 / s;
            let tile_alpha = ((0.0 - dist) / aa + 0.5).clamp(0.0, 1.0);
            if tile_alpha <= 0.001 {
                continue;
            }

            // Fluent blue gradient background (#0078D4 -> #004E8C)
            let t = (u * 0.35 + v * 0.65).clamp(0.0, 1.0);
            let mut col = [
                lerp(14.0, 0.0, t),
                lerp(132.0, 78.0, t),
                lerp(222.0, 152.0, t),
                255.0 * tile_alpha,
            ];

            // White viewfinder frame (dashed/corner brackets)
            let in_outer = u >= 0.20 && u <= 0.80 && v >= 0.20 && v <= 0.80;
            let in_inner = u >= 0.27 && u <= 0.73 && v >= 0.27 && v <= 0.73;
            let near_corner = (u < 0.38 || u > 0.62) && (v < 0.38 || v > 0.62);
            if in_outer && !in_inner && near_corner {
                blend(&mut col, [255.0, 255.0, 255.0, 245.0 * tile_alpha]);
            }

            // Crisp green inner selection rectangle (#22C55E)
            let g_outer = u >= 0.31 && u <= 0.69 && v >= 0.31 && v <= 0.69;
            let g_inner = u >= 0.37 && u <= 0.63 && v >= 0.37 && v <= 0.63;
            if g_outer && !g_inner {
                blend(&mut col, [34.0, 197.0, 94.0, 255.0 * tile_alpha]);
            }

            // Red step-number badge in bottom-right corner with white ring & crisp "1" bar
            let bx = 0.72;
            let by = 0.72;
            let br = 0.20;
            let bd = (u - bx).hypot(v - by);
            let ring_a = ((br + 0.035 - bd) / aa + 0.5).clamp(0.0, 1.0);
            if ring_a > 0.001 {
                blend(&mut col, [255.0, 255.0, 255.0, 245.0 * ring_a * tile_alpha]);
            }
            let badge_a = ((br - bd) / aa + 0.5).clamp(0.0, 1.0);
            if badge_a > 0.001 {
                blend(&mut col, [239.0, 68.0, 68.0, 255.0 * badge_a * tile_alpha]);
            }

            // Crisp white "1" inside the red badge
            let lx = (u - bx) / br;
            let ly = (v - by) / br;
            let stem = lx.abs() <= 0.16 && ly >= -0.48 && ly <= 0.48;
            let serif = lx >= -0.34 && lx <= 0.05 && ly >= -0.48 && ly <= -0.22 && (ly + lx) >= -0.62;
            let base = lx.abs() <= 0.32 && ly >= 0.30 && ly <= 0.48;
            if badge_a > 0.5 && (stem || serif || base) {
                blend(&mut col, [255.0, 255.0, 255.0, 255.0 * tile_alpha]);
            }

            let idx = ((y * size + x) * 4) as usize;
            buf[idx] = col[0].clamp(0.0, 255.0) as u8;
            buf[idx + 1] = col[1].clamp(0.0, 255.0) as u8;
            buf[idx + 2] = col[2].clamp(0.0, 255.0) as u8;
            buf[idx + 3] = col[3].clamp(0.0, 255.0) as u8;
        }
    }
    buf
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn blend(dst: &mut [f32; 4], src: [f32; 4]) {
    let a = (src[3] / 255.0).clamp(0.0, 1.0);
    let inv = 1.0 - a;
    dst[0] = src[0] * a + dst[0] * inv;
    dst[1] = src[1] * a + dst[1] * inv;
    dst[2] = src[2] * a + dst[2] * inv;
    dst[3] = (src[3] + dst[3] * inv).min(255.0);
}

fn build_ico(sizes: &[u32]) -> Vec<u8> {
    let mut payloads: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());
    for &sz in sizes {
        let rgba = render_icon_rgba(sz);
        let mut dib = Vec::new();
        // BITMAPINFOHEADER (40 bytes)
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(sz as i32).to_le_bytes());
        dib.extend_from_slice(&((sz * 2) as i32).to_le_bytes()); // color + AND mask
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
        dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&(sz * sz * 4).to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]); // pels/colors

        // Bottom-up BGRA pixels
        for y in (0..sz).rev() {
            for x in 0..sz {
                let idx = ((y * sz + x) * 4) as usize;
                dib.push(rgba[idx + 2]);
                dib.push(rgba[idx + 1]);
                dib.push(rgba[idx]);
                dib.push(rgba[idx + 3]);
            }
        }
        // AND mask (padded to 32-bit rows)
        let mask_row = ((sz + 31) / 32) * 4;
        dib.resize(dib.len() + (mask_row * sz) as usize, 0);
        payloads.push((sz, dib));
    }

    let count = payloads.len() as u16;
    let mut out = Vec::new();
    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + (payloads.len() as u32) * 16;
    for (sz, data) in &payloads {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        out.push(dim);
        out.push(dim);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in payloads {
        out.extend_from_slice(&data);
    }
    out
}
