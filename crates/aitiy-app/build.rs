use std::env;
use std::fs;
use std::path::PathBuf;

/// Renders a crisp 4x supersampled anti-aliased Aitiy-RS icon (BGRA, top-down) at `size x size`.
/// Design: rounded dark-slate-to-ocean-blue squircle tile + bright cyan border + sharp geometric
/// "A" mark with a glowing gesture swoop & crosshair accent.
fn render_icon_bgra_top_down(size: u32) -> Vec<u8> {
    let s = size as usize;
    let mut out = vec![0u8; s * s * 4];
    let aa = 4u32;
    let inv_aa2 = 1.0f32 / (aa * aa) as f32;

    for py in 0..size {
        for px in 0..size {
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;

            for sy in 0..aa {
                for sx in 0..aa {
                    let u = ((px as f32) + (sx as f32 + 0.5) / aa as f32) / size as f32;
                    let v = ((py as f32) + (sy as f32 + 0.5) / aa as f32) / size as f32;
                    let (r, g, b, a) = sample_icon(u, v);
                    acc_r += r * a;
                    acc_g += g * a;
                    acc_b += b * a;
                    acc_a += a;
                }
            }

            let a = (acc_a * inv_aa2).clamp(0.0, 1.0);
            let (r, g, b) = if a > 1e-4 {
                (
                    (acc_r * inv_aa2 / a).clamp(0.0, 1.0),
                    (acc_g * inv_aa2 / a).clamp(0.0, 1.0),
                    (acc_b * inv_aa2 / a).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };

            let idx = (py as usize * s + px as usize) * 4;
            out[idx] = (b * 255.0).round() as u8;
            out[idx + 1] = (g * 255.0).round() as u8;
            out[idx + 2] = (r * 255.0).round() as u8;
            out[idx + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

fn sdf_rounded_box(x: f32, y: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = x.abs() - bx + r;
    let qy = y.abs() - by + r;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len2 = vx * vx + vy * vy;
    let t = if len2 > 1e-6 {
        ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = px - (ax + t * vx);
    let dy = py - (ay + t * vy);
    (dx * dx + dy * dy).sqrt()
}

fn sample_icon(u: f32, v: f32) -> (f32, f32, f32, f32) {
    let x = u - 0.5;
    let y = v - 0.5;

    // Outer rounded squircle badge
    let d_box = sdf_rounded_box(x, y, 0.46, 0.46, 0.14);
    if d_box > 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    // Rich diagonal gradient background: deep navy (#0B1528) -> vivid sky blue (#0284C7)
    let t = ((u * 0.65 + (1.0 - v) * 0.55) - 0.1).clamp(0.0, 1.0);
    let mut r = 0.043 * (1.0 - t) + 0.055 * t;
    let mut g = 0.090 * (1.0 - t) + 0.490 * t;
    let mut b = 0.185 * (1.0 - t) + 0.820 * t;

    // Crisp luminous cyan inner rim
    if d_box > -0.042 {
        let rim = ((d_box + 0.042) / 0.042).clamp(0.0, 1.0);
        r = r * (1.0 - rim * 0.55) + 0.220 * (rim * 0.55);
        g = g * (1.0 - rim * 0.55) + 0.780 * (rim * 0.55);
        b = b * (1.0 - rim * 0.55) + 0.990 * (rim * 0.55);
    }

    // Subtle glowing orb behind the "A"
    let d_glow = ((u - 0.52).powi(2) + (v - 0.44).powi(2)).sqrt();
    if d_glow < 0.34 {
        let k = (1.0 - d_glow / 0.34).powi(2) * 0.28;
        r = (r + 0.22 * k).min(1.0);
        g = (g + 0.74 * k).min(1.0);
        b = (b + 0.98 * k).min(1.0);
    }

    // Crisp geometric "A" glyph (left leg, right leg, and sleek cyan gesture-swoop crossbar)
    let stroke = 0.058;
    let d_left = dist_to_segment(u, v, 0.50, 0.21, 0.27, 0.76);
    let d_right = dist_to_segment(u, v, 0.50, 0.21, 0.73, 0.76);
    let d_bar = dist_to_segment(u, v, 0.34, 0.60, 0.72, 0.53);

    // Highlight accent dot (like gesture spark / screenshot crosshair point)
    let d_dot = ((u - 0.76).powi(2) + (v - 0.30).powi(2)).sqrt();

    if d_left <= stroke || d_right <= stroke {
        // Pure crisp white legs
        r = 0.97;
        g = 0.99;
        b = 1.00;
    } else if d_bar <= stroke * 0.76 {
        // Vibrant bright cyan crossbar swoop
        r = 0.45;
        g = 0.93;
        b = 1.00;
    } else if d_dot <= 0.068 {
        // Bright emerald/cyan spark dot
        r = 0.20;
        g = 0.95;
        b = 0.72;
    }

    (r, g, b, 1.0)
}

/// Encodes one 32-bit BGRA icon bitmap resource (`BITMAPINFOHEADER` + bottom-up XOR + 1bpp AND mask).
fn encode_icon_dib(size: u32, top_down_bgra: &[u8]) -> Vec<u8> {
    let s = size as usize;
    let xor_bytes = s * s * 4;
    let and_row_bytes = (s.div_ceil(32)) * 4;
    let and_bytes = and_row_bytes * s;

    let mut dib = Vec::with_capacity(40 + xor_bytes + and_bytes);
    // BITMAPINFOHEADER (40 bytes)
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&((xor_bytes + and_bytes) as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // Bottom-up XOR BGRA pixels
    for y in (0..s).rev() {
        let row = &top_down_bgra[y * s * 4..(y + 1) * s * 4];
        dib.extend_from_slice(row);
    }

    // Bottom-up 1bpp AND mask (1 = transparent where alpha == 0, 0 = opaque)
    for y in (0..s).rev() {
        let mut mask_row = vec![0u8; and_row_bytes];
        for x in 0..s {
            let alpha = top_down_bgra[(y * s + x) * 4 + 3];
            if alpha < 128 {
                mask_row[x / 8] |= 0x80u8 >> (x % 8);
            }
        }
        dib.extend_from_slice(&mask_row);
    }
    dib
}

fn push_res_entry(buf: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
    // Standard 32-byte Win32 .res header for numeric Type & numeric Name
    buf.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    buf.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&res_type.to_le_bytes()); // TYPE
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&res_id.to_le_bytes()); // NAME
    buf.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    buf.extend_from_slice(&0x1030u16.to_le_bytes()); // MemoryFlags (MOVEABLE | PURE | DISCARDABLE)
    buf.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId (en-US)
    buf.extend_from_slice(&0u32.to_le_bytes()); // Version
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(data);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn encode_utf16_nul(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn build_ver_node(key: &str, w_type: u16, value_bytes: &[u8], value_len_units: u16, children: &[Vec<u8>]) -> Vec<u8> {
    let mut node = Vec::new();
    node.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    node.extend_from_slice(&value_len_units.to_le_bytes());
    node.extend_from_slice(&w_type.to_le_bytes());
    node.extend_from_slice(&encode_utf16_nul(key));
    pad4(&mut node);
    if !value_bytes.is_empty() {
        node.extend_from_slice(value_bytes);
    }
    if !children.is_empty() {
        pad4(&mut node);
        for (i, ch) in children.iter().enumerate() {
            if i > 0 {
                pad4(&mut node);
            }
            node.extend_from_slice(ch);
        }
    }
    let len = node.len() as u16;
    node[0..2].copy_from_slice(&len.to_le_bytes());
    node
}

fn build_version_info_data() -> Vec<u8> {
    // 52-byte VS_FIXEDFILEINFO (version 1.0.0.0, VOS_NT_WINDOWS32, VFT_APP)
    let mut fixed = Vec::with_capacity(52);
    fixed.extend_from_slice(&0xFEEF_04BDu32.to_le_bytes()); // dwSignature
    fixed.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // dwStrucVersion
    fixed.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // dwFileVersionMS (1.0)
    fixed.extend_from_slice(&0x0000_0000u32.to_le_bytes()); // dwFileVersionLS (0.0)
    fixed.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // dwProductVersionMS (1.0)
    fixed.extend_from_slice(&0x0000_0000u32.to_le_bytes()); // dwProductVersionLS (0.0)
    fixed.extend_from_slice(&0x0000_003Fu32.to_le_bytes()); // dwFileFlagsMask
    fixed.extend_from_slice(&0x0000_0000u32.to_le_bytes()); // dwFileFlags
    fixed.extend_from_slice(&0x0004_0004u32.to_le_bytes()); // dwFileOS = VOS_NT_WINDOWS32
    fixed.extend_from_slice(&0x0000_0001u32.to_le_bytes()); // dwFileType = VFT_APP
    fixed.extend_from_slice(&0x0000_0000u32.to_le_bytes()); // dwFileSubtype
    fixed.extend_from_slice(&0x0000_0000u32.to_le_bytes()); // dwFileDateMS
    fixed.extend_from_slice(&0x0000_0000u32.to_le_bytes()); // dwFileDateLS

    let fields = [
        ("CompanyName", "Aitiy-RS Open Studio"),
        ("FileDescription", "Aitiy-RS 桌面效率工具（截图贴图 / 鼠标手势 / 悬浮晾衣架 / 硬件监控）"),
        ("FileVersion", "1.0.0.0"),
        ("InternalName", "aitiy-rs"),
        ("LegalCopyright", "Copyright (C) 2026 Aitiy-RS Contributors"),
        ("OriginalFilename", "Aitiy-RS.exe"),
        ("ProductName", "Aitiy-RS"),
        ("ProductVersion", "1.0.0.0"),
    ];
    let str_nodes: Vec<Vec<u8>> = fields
        .iter()
        .map(|(k, v)| {
            let val = encode_utf16_nul(v);
            let units = (val.len() / 2) as u16;
            build_ver_node(k, 1, &val, units, &[])
        })
        .collect();
    // 040904B0 = US English + Unicode (standard across all Windows locales)
    let str_table = build_ver_node("040904B0", 1, &[], 0, &str_nodes);
    let str_file_info = build_ver_node("StringFileInfo", 1, &[], 0, &[str_table]);

    let mut trans_val = Vec::with_capacity(4);
    trans_val.extend_from_slice(&0x0409u16.to_le_bytes());
    trans_val.extend_from_slice(&0x04B0u16.to_le_bytes());
    let var_node = build_ver_node("Translation", 0, &trans_val, 4, &[]);
    let var_file_info = build_ver_node("VarFileInfo", 1, &[], 0, &[var_node]);

    build_ver_node(
        "VS_VERSION_INFO",
        0,
        &fixed,
        fixed.len() as u16,
        &[str_file_info, var_file_info],
    )
}

const APP_MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="amd64" name="Aitiy.RS" type="win32"/>
  <description>Aitiy-RS Desktop Productivity Suite</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

fn build_windows_icon_res(sizes: &[u32]) -> Vec<u8> {
    let mut res = Vec::new();

    // 1. Mandatory 32-byte empty header record identifying 32-bit .res format
    res.extend_from_slice(&0u32.to_le_bytes()); // DataSize = 0
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize = 32
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&0x0000u16.to_le_bytes());
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&0x0000u16.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes());

    let mut group_dir = Vec::new();
    // NEWHEADER: Reserved=0, ResType=1 (ICON), ResCount=sizes.len()
    group_dir.extend_from_slice(&0u16.to_le_bytes());
    group_dir.extend_from_slice(&1u16.to_le_bytes());
    group_dir.extend_from_slice(&(sizes.len() as u16).to_le_bytes());

    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const RT_VERSION: u16 = 16;
    const RT_MANIFEST: u16 = 24;

    for (idx, &sz) in sizes.iter().enumerate() {
        let icon_id = (idx + 1) as u16;
        let bgra = render_icon_bgra_top_down(sz);
        let dib = encode_icon_dib(sz, &bgra);
        push_res_entry(&mut res, RT_ICON, icon_id, &dib);

        // GRPICONDIRENTRY (14 bytes)
        let dim_byte = if sz >= 256 { 0u8 } else { sz as u8 };
        group_dir.push(dim_byte); // bWidth
        group_dir.push(dim_byte); // bHeight
        group_dir.push(0); // bColorCount
        group_dir.push(0); // bReserved
        group_dir.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        group_dir.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        group_dir.extend_from_slice(&(dib.len() as u32).to_le_bytes()); // dwBytesInRes
        group_dir.extend_from_slice(&icon_id.to_le_bytes()); // nID
    }

    push_res_entry(&mut res, RT_GROUP_ICON, 1, &group_dir);

    // 2. Embed complete Windows VERSIONINFO metadata (Explorer Properties -> Details)
    let ver_data = build_version_info_data();
    push_res_entry(&mut res, RT_VERSION, 1, &ver_data);

    // 3. Embed Windows Application Manifest (asInvoker + Win10/11 + PerMonitorV2 DPI)
    push_res_entry(&mut res, RT_MANIFEST, 1, APP_MANIFEST_XML.as_bytes());

    res
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let res_path = out_dir.join("aitiy_icon.res");
    // Multi-size icon set covering Explorer, Taskbar, Alt+Tab, and System Tray at 100%-250% DPI
    let res_bytes = build_windows_icon_res(&[16, 24, 32, 48, 64, 128]);
    fs::write(&res_path, res_bytes).expect("Failed to write aitiy_icon.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}
