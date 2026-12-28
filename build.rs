use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let ico_path = out_dir.join("app.ico");
    let manifest_path = out_dir.join("app.manifest");
    let rc_path = out_dir.join("app.rc");
    let res_obj_path = out_dir.join("app_res.o");

    // 1. Generate crisp multi-resolution RGBA Windows icon (16, 32, 48px)
    let ico_bytes = generate_ico(&[16, 32, 48]);
    fs::write(&ico_path, ico_bytes).expect("failed to write app.ico");

    // 2. Generate modern Windows 10/11 Per-Monitor V2 DPI + Common Controls v6 manifest
    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="amd64" name="StrataDisk.App" type="win32"/>
  <description>StrataDisk - Parallel Disk Space &amp; Treemap Analyzer</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;
    fs::write(&manifest_path, manifest).expect("failed to write app.manifest");

    // 3. Write resource script
    let ico_rc = ico_path.to_string_lossy().replace('\\', "/");
    let manifest_rc = manifest_path.to_string_lossy().replace('\\', "/");
    let rc_content = format!(
        "1 ICON \"{}\"\n1 24 \"{}\"\n",
        ico_rc, manifest_rc
    );
    fs::write(&rc_path, rc_content).expect("failed to write app.rc");

    // 4. Compile resource script via windres (MinGW GNU toolchain)
    let status = Command::new("windres")
        .arg(&rc_path)
        .arg("-O")
        .arg("coff")
        .arg("-o")
        .arg(&res_obj_path)
        .status();

    if let Ok(s) = status {
        if s.success() {
            println!("cargo:rustc-link-arg={}", res_obj_path.display());
        } else {
            println!("cargo:warning=windres returned non-zero status; icon/manifest skipped");
        }
    } else {
        println!("cargo:warning=windres not found; icon/manifest skipped");
    }
}

/// Renders a layered StrataDisk treemap icon into a multi-size Windows .ICO buffer.
fn generate_ico(sizes: &[u32]) -> Vec<u8> {
    let mut images: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());
    for &size in sizes {
        images.push((size, render_icon_dib(size)));
    }

    let count = images.len() as u16;
    let mut out = Vec::new();

    // ICONDIR header (6 bytes)
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + 16u32 * (images.len() as u32);
    for (size, dib) in &images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bit count
        out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += dib.len() as u32;
    }

    for (_, dib) in images {
        out.extend_from_slice(&dib);
    }
    out
}

fn render_icon_dib(size: u32) -> Vec<u8> {
    let w = size as i32;
    let h = size as i32;
    let mut dib = Vec::new();

    // BITMAPINFOHEADER (40 bytes) — height is 2*h for XOR + AND masks
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&w.to_le_bytes());
    dib.extend_from_slice(&(h * 2).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // planes
    dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    // Render with 4x4 supersampling for razor-sharp anti-aliased edges
    let mut pixels = vec![[0u8; 4]; (size * size) as usize];
    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let u = (px as f32 + (sx as f32 + 0.5) * 0.25) / size as f32;
                    let v = (py as f32 + (sy as f32 + 0.5) * 0.25) / size as f32;
                    let c = sample_icon_pixel(u, v);
                    acc[0] += c[0] * c[3];
                    acc[1] += c[1] * c[3];
                    acc[2] += c[2] * c[3];
                    acc[3] += c[3];
                }
            }
            let a = (acc[3] / 16.0).clamp(0.0, 1.0);
            let (r, g, b) = if a > 1e-4 {
                (
                    (acc[0] / acc[3]).clamp(0.0, 1.0),
                    (acc[1] / acc[3]).clamp(0.0, 1.0),
                    (acc[2] / acc[3]).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };
            let idx = (py * size + px) as usize;
            pixels[idx] = [
                (b * 255.0).round() as u8,
                (g * 255.0).round() as u8,
                (r * 255.0).round() as u8,
                (a * 255.0).round() as u8,
            ];
        }
    }

    // Bottom-up DIB row order
    for py in (0..size).rev() {
        for px in 0..size {
            dib.extend_from_slice(&pixels[(py * size + px) as usize]);
        }
    }

    // AND mask (1 bit per pixel, padded to 4-byte rows)
    let mask_row_bytes = ((size + 31) / 32) * 4;
    for py in (0..size).rev() {
        let mut row = vec![0u8; mask_row_bytes as usize];
        for px in 0..size {
            let alpha = pixels[(py * size + px) as usize][3];
            if alpha < 16 {
                row[(px / 8) as usize] |= 1 << (7 - (px % 8));
            }
        }
        dib.extend_from_slice(&row);
    }

    dib
}

fn sdf_round_rect(x: f32, y: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let dx = (x - cx).abs() - hw + r;
    let dy = (y - cy).abs() - hh + r;
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - r
}

fn sample_icon_pixel(u: f32, v: f32) -> [f32; 4] {
    // Outer dark obsidian squircle
    let d_bg = sdf_round_rect(u, v, 0.5, 0.5, 0.45, 0.45, 0.19);
    if d_bg > 0.0 {
        return [0.0, 0.0, 0.0, 0.0];
    }

    // Subtle dark slate vertical gradient
    let mut r = 0.065 + v * 0.035;
    let mut g = 0.082 + v * 0.035;
    let mut b = 0.125 + v * 0.045;

    // Subtle rim highlight
    if d_bg > -0.028 {
        r += 0.14;
        g += 0.18;
        b += 0.25;
    }

    // Four jewel-toned treemap tiles inside with generous padding
    struct Tile {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        top: [f32; 3],
        bot: [f32; 3],
    }

    let tiles = [
        // Large left cyan-blue block
        Tile {
            x0: 0.15,
            y0: 0.15,
            x1: 0.54,
            y1: 0.60,
            top: [0.22, 0.78, 0.96],
            bot: [0.11, 0.50, 0.88],
        },
        // Top-right indigo-violet block
        Tile {
            x0: 0.59,
            y0: 0.15,
            x1: 0.85,
            y1: 0.47,
            top: [0.56, 0.46, 0.98],
            bot: [0.39, 0.28, 0.84],
        },
        // Bottom-left emerald block
        Tile {
            x0: 0.15,
            y0: 0.65,
            x1: 0.54,
            y1: 0.85,
            top: [0.20, 0.83, 0.60],
            bot: [0.08, 0.60, 0.44],
        },
        // Bottom-right amber-coral block
        Tile {
            x0: 0.59,
            y0: 0.52,
            x1: 0.85,
            y1: 0.85,
            top: [0.98, 0.68, 0.24],
            bot: [0.89, 0.42, 0.18],
        },
    ];

    for t in &tiles {
        let cx = (t.x0 + t.x1) * 0.5;
        let cy = (t.y0 + t.y1) * 0.5;
        let hw = (t.x1 - t.x0) * 0.5;
        let hh = (t.y1 - t.y0) * 0.5;
        let d = sdf_round_rect(u, v, cx, cy, hw, hh, 0.045);
        if d <= 0.0 {
            let ty = ((v - t.y0) / (t.y1 - t.y0)).clamp(0.0, 1.0);
            r = t.top[0] * (1.0 - ty) + t.bot[0] * ty;
            g = t.top[1] * (1.0 - ty) + t.bot[1] * ty;
            b = t.top[2] * (1.0 - ty) + t.bot[2] * ty;
            // Inner top highlight gloss
            if v - t.y0 < 0.03 {
                r = (r + 0.14).min(1.0);
                g = (g + 0.14).min(1.0);
                b = (b + 0.14).min(1.0);
            }
            break;
        }
    }

    [r, g, b, 1.0]
}
