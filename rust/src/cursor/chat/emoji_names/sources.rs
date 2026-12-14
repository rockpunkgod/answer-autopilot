//! Emoji images on this machine, read only: the Apple-style set bundled in the
//! installed WeCom (`WXWorkResources.dll`), and the Windows emoji font for every
//! code point it has, since WeCom draws some nicknames with the font even when it
//! bundles the emoji. Nothing is copied or written anywhere.
use super::{Template, sequence_text};
use image::RgbaImage;
use regex::Regex;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

pub(super) fn load() -> Vec<super::Template> {
    // Without WeCom's own images the font would be compared with emoji WeCom
    // draws in its bundled style; then no emoji nickname is read at all.
    let Some(mut out) = wecom().filter(|t| !t.is_empty()) else {
        eprintln!("表情昵称：未读到企业微信自带表情图，表情昵称仍按内部标识处理");
        return vec![];
    };
    let bundled = out.len();
    // WeCom also draws some nicknames with the Windows emoji font, even for emoji it
    // bundles (🐽 in AA-172), so every font glyph is a template of its own.
    out.extend(font(&HashSet::new()).unwrap_or_default());
    eprintln!(
        "表情昵称：企业微信 {} 自带表情 {bundled} 个，Windows 表情字体 {} 个",
        registry("Version").unwrap_or_default(),
        out.len() - bundled
    );
    out
}

fn registry(value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(OsStr::new(r"Software\Tencent\WXWork"));
    let name = wide(OsStr::new(value));
    let mut size = 0u32;
    let read = |buffer: *mut core::ffi::c_void, size: &mut u32| unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer,
            size,
        )
    };
    if read(std::ptr::null_mut(), &mut size) != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    if read(buf.as_mut_ptr().cast(), &mut size) != 0 {
        return None;
    }
    let n = buf.iter().position(|v| *v == 0).unwrap_or(buf.len());
    String::from_utf16(&buf[..n]).ok()
}

fn resources_dll() -> Option<PathBuf> {
    let exe = PathBuf::from(registry("Executable")?);
    let dir = exe.parent()?;
    if let Some(version) = registry("Version") {
        let dll = dir.join(version).join("WXWorkResources.dll");
        if dll.is_file() {
            return Some(dll);
        }
    }
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path().join("WXWorkResources.dll")))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

struct Module(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

impl Module {
    fn open(path: &Path) -> Option<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
        };
        let path = wide(path.as_os_str());
        let h = unsafe {
            LoadLibraryExW(
                path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
        };
        (!h.is_null()).then_some(Self(h))
    }

    fn resource(&self, id: u16, kind: &str) -> Option<&[u8]> {
        use windows_sys::Win32::System::LibraryLoader::{
            FindResourceW, LoadResource, LockResource, SizeofResource,
        };
        let kind = wide(OsStr::new(kind));
        unsafe {
            let found = FindResourceW(self.0, id as usize as *const u16, kind.as_ptr());
            if found.is_null() {
                return None;
            }
            let size = SizeofResource(self.0, found) as usize;
            let data = LockResource(LoadResource(self.0, found));
            (!data.is_null() && size > 0).then(|| std::slice::from_raw_parts(data.cast(), size))
        }
    }

    fn ids(&self, kind: &str) -> Vec<u16> {
        use windows_sys::Win32::System::LibraryLoader::EnumResourceNamesW;
        unsafe extern "system" fn collect(
            _: windows_sys::Win32::Foundation::HMODULE,
            _: windows_sys::core::PCWSTR,
            name: windows_sys::core::PCWSTR,
            out: isize,
        ) -> windows_sys::core::BOOL {
            let id = name as usize;
            if id >> 16 == 0 {
                unsafe { (*(out as *mut Vec<u16>)).push(id as u16) };
            }
            1
        }
        let kind = wide(OsStr::new(kind));
        let mut ids: Vec<u16> = vec![];
        unsafe {
            EnumResourceNamesW(
                self.0,
                kind.as_ptr(),
                Some(collect),
                &mut ids as *mut Vec<u16> as isize,
            )
        };
        ids
    }
}

// WeCom lists its bundled emoji as `..._APPLEEMOJI_<code points> <resource id>`
// in a text resource; the images are PNG resources with those ids.
fn wecom() -> Option<Vec<Template>> {
    let module = Module::open(&resources_dll()?)?;
    let entry =
        Regex::new(r"IDP_SKIN_WUI_ASSETS_EMOJI_PNG_APPLEEMOJI_([0-9A-F_]+)[ \t]+(\d+)").ok()?;
    let mut out = vec![];
    let mut seen = HashSet::new();
    for id in module.ids("TEXT") {
        let Some(text) = module.resource(id, "TEXT") else {
            continue;
        };
        let text = String::from_utf8_lossy(text);
        if !text.contains("_APPLEEMOJI_") {
            continue;
        }
        for c in entry.captures_iter(&text) {
            let (Some(symbol), Ok(id)) = (sequence_text(&c[1]), c[2].parse::<u16>()) else {
                continue;
            };
            if !seen.insert(symbol.clone()) {
                continue;
            }
            let Some(png) = module.resource(id, "PNG") else {
                continue;
            };
            let Ok(image) = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            else {
                continue;
            };
            out.extend(Template::new(symbol, image.to_rgba8(), true));
        }
    }
    Some(out)
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn table<'a>(font: &'a [u8], tag: &[u8; 4]) -> Option<&'a [u8]> {
    let count = be16(font, 4)? as usize;
    (0..count).find_map(|i| {
        let rec = 12 + i * 16;
        (font.get(rec..rec + 4)? == tag).then_some(())?;
        let (off, len) = (
            be32(font, rec + 8)? as usize,
            be32(font, rec + 12)? as usize,
        );
        font.get(off..off + len)
    })
}

// Code point -> glyph for single code points (cmap format 12, Unicode full).
fn cmap(font: &[u8]) -> Option<Vec<(u32, u16)>> {
    let t = table(font, b"cmap")?;
    let n = be16(t, 2)? as usize;
    let sub = (0..n).find_map(|i| {
        let r = 4 + i * 8;
        (be16(t, r)? == 3 && be16(t, r + 2)? == 10).then_some(be32(t, r + 4)? as usize)
    })?;
    if be16(t, sub)? != 12 {
        return None;
    }
    let groups = be32(t, sub + 12)? as usize;
    let mut out = vec![];
    for g in 0..groups {
        let r = sub + 16 + g * 12;
        let (start, end, glyph) = (be32(t, r)?, be32(t, r + 4)?, be32(t, r + 8)?);
        for cp in start..=end.min(start.saturating_add(4096)) {
            let Some(g) = glyph
                .checked_add(cp - start)
                .and_then(|g| u16::try_from(g).ok())
            else {
                break;
            };
            out.push((cp, g));
        }
    }
    Some(out)
}

// COLR v0 layers (glyph, palette index) per base glyph; CPAL palette 0.
fn layers(font: &[u8], glyph: u16) -> Option<Vec<(u16, [u8; 3])>> {
    let colr = table(font, b"COLR")?;
    let cpal = table(font, b"CPAL")?;
    let (bases, base_at, layer_at) = (
        be16(colr, 2)? as usize,
        be32(colr, 4)? as usize,
        be32(colr, 8)? as usize,
    );
    let (mut lo, mut hi) = (0, bases);
    let mut hit = None;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let g = be16(colr, base_at + mid * 6)?;
        if g == glyph {
            hit = Some(mid);
            break;
        }
        if g < glyph { lo = mid + 1 } else { hi = mid }
    }
    let r = base_at + hit? * 6;
    let (first, count) = (be16(colr, r + 2)? as usize, be16(colr, r + 4)? as usize);
    let records = be32(cpal, 8)? as usize;
    let palette0 = be16(cpal, 12)? as usize;
    (first..first + count)
        .map(|i| {
            let l = layer_at + i * 4;
            let (g, p) = (be16(colr, l)?, be16(colr, l + 2)?);
            let color = if p == 0xFFFF {
                [0, 0, 0]
            } else {
                let c = records + (palette0 + p as usize) * 4;
                [*cpal.get(c + 2)?, *cpal.get(c + 1)?, *cpal.get(c)?]
            };
            Some((g, color))
        })
        .collect()
}

fn font(skip: &HashSet<String>) -> Option<Vec<Template>> {
    let mut painter = Painter::new()?;
    // The tables come from the font GDI actually selected, so glyph numbers
    // always belong to the font that draws them.
    let data = painter.font_data()?;
    let mut out = vec![];
    for (cp, glyph) in cmap(&data)? {
        if cp < 0x2000 {
            continue;
        }
        let Some(text) = sequence_text(&format!("{cp:X}")) else {
            continue;
        };
        if skip.contains(&text) {
            continue;
        }
        let Some(layers) = layers(&data, glyph).filter(|l| !l.is_empty()) else {
            continue;
        };
        if let Some(image) = painter.paint(&layers) {
            out.extend(Template::new(text, image, false));
        }
    }
    Some(out)
}

// GDI draws each colour layer as a plain glyph. Drawing once on white and once
// on black gives both coverage and premultiplied colour.
struct Painter {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    font: windows_sys::Win32::Graphics::Gdi::HFONT,
    bits: *mut u8,
}

const CANVAS: i32 = 64;

impl Painter {
    fn new() -> Option<Self> {
        use windows_sys::Win32::Graphics::Gdi::*;
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = CANVAS;
            info.bmiHeader.biHeight = -CANVAS;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            let face = wide(OsStr::new("Segoe UI Emoji"));
            let font = CreateFontW(
                -36,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                u32::from(ANTIALIASED_QUALITY),
                0,
                face.as_ptr(),
            );
            let painter = Self {
                dc,
                bitmap,
                font,
                bits: bits.cast(),
            };
            if bitmap.is_null() || font.is_null() || painter.bits.is_null() {
                return None;
            }
            SelectObject(dc, bitmap);
            SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            Some(painter)
        }
    }

    fn font_data(&self) -> Option<Vec<u8>> {
        use windows_sys::Win32::Graphics::Gdi::{GDI_ERROR, GetFontData};
        unsafe {
            let size = GetFontData(self.dc, 0, 0, std::ptr::null_mut(), 0);
            if size == 0 || size == GDI_ERROR as u32 {
                return None;
            }
            let mut data = vec![0u8; size as usize];
            (GetFontData(self.dc, 0, 0, data.as_mut_ptr().cast(), size) == size).then_some(data)
        }
    }

    fn pass(&mut self, layers: &[(u16, [u8; 3])], white: bool) -> Vec<u8> {
        use windows_sys::Win32::Graphics::Gdi::*;
        unsafe {
            PatBlt(
                self.dc,
                0,
                0,
                CANVAS,
                CANVAS,
                if white { WHITENESS } else { BLACKNESS },
            );
            for (glyph, [r, g, b]) in layers {
                SetTextColor(
                    self.dc,
                    u32::from(*r) | u32::from(*g) << 8 | u32::from(*b) << 16,
                );
                ExtTextOutW(
                    self.dc,
                    8,
                    4,
                    ETO_GLYPH_INDEX,
                    std::ptr::null(),
                    glyph,
                    1,
                    std::ptr::null(),
                );
            }
            GdiFlush();
            std::slice::from_raw_parts(self.bits, (CANVAS * CANVAS * 4) as usize).to_vec()
        }
    }

    fn paint(&mut self, layers: &[(u16, [u8; 3])]) -> Option<RgbaImage> {
        let on_white = self.pass(layers, true);
        let on_black = self.pass(layers, false);
        let mut out = RgbaImage::new(CANVAS as u32, CANVAS as u32);
        for (i, p) in out.pixels_mut().enumerate() {
            let (w, k) = (&on_white[i * 4..i * 4 + 3], &on_black[i * 4..i * 4 + 3]);
            let clear = (0..3)
                .map(|c| u32::from(w[c].saturating_sub(k[c])))
                .sum::<u32>()
                / 3;
            let alpha = 255 - clear.min(255) as u8;
            // Stored straight (not premultiplied); BGR in the DIB.
            let un = |v: u8| -> u8 {
                if alpha == 0 {
                    0
                } else {
                    (u32::from(v) * 255 / u32::from(alpha)).min(255) as u8
                }
            };
            *p = image::Rgba([un(k[2]), un(k[1]), un(k[0]), alpha]);
        }
        Some(out)
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::*;
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            DeleteObject(self.font);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // FS-READ-156: an emoji WeCom bundles keeps the font's drawing as a template too.
    #[test]
    fn fs_read_156_bundled_emoji_keep_a_font_template() {
        let all = load();
        if !all.iter().any(|t| t.cell) {
            return; // WeCom is not installed on this machine
        }
        let pig = sequence_text("1F43D").unwrap();
        assert!(all.iter().any(|t| t.text == pig && t.cell));
        assert!(all.iter().any(|t| t.text == pig && !t.cell));
    }
}
