//! Rasterise the Chinese menu with a Windows system font into a temporary
//! bitmap. The presenter uploads its pixels through the existing menu buffer.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::*;
use windows::core::{PCWSTR, w};

use super::{RIM, localize};

pub(super) fn text_mask(
    lines: &[String],
    (width, height): (u32, u32),
    (cell_w, cell_h): (u32, u32),
    scale: u32,
) -> Option<Vec<u8>> {
    let (width, height) = (width as i32, height as i32);
    let (cell_w, cell_h, rim) = (
        (cell_w * scale) as i32,
        (cell_h * scale) as i32,
        (RIM * scale) as i32,
    );
    // SAFETY: the temporary DC, bitmap and fonts are used on this thread.
    // The bitmap is deselected before deletion, and its pixels are copied out
    // while GDI still owns the mapping and after all drawing has completed.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return None;
        }
        let rendered = (|| {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
            let result = if previous.0.is_null() || bits.is_null() {
                None
            } else {
                let pixels = width as usize * height as usize;
                std::ptr::write_bytes(bits.cast::<u32>(), 0, pixels);
                draw_lines(dc, lines, width, cell_w, cell_h, rim, scale).then(|| {
                    let _ = GdiFlush();
                    std::slice::from_raw_parts(bits.cast::<u32>(), pixels)
                        .iter()
                        .map(|pixel| u8::from(pixel & 0x00ff_ffff != 0))
                        .collect()
                })
            };
            if !previous.0.is_null() {
                let _ = SelectObject(dc, previous);
            }
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            result
        })();
        let _ = DeleteDC(dc);
        rendered
    }
}

/// Tries system fonts that cover the displayed glyphs, including on Windows
/// installations that only have the Traditional Chinese supplemental fonts.
unsafe fn draw_lines(dc: HDC, lines: &[String], width: i32, cell_w: i32, cell_h: i32, rim: i32, scale: u32) -> bool {
    let mut required: Vec<u16> = lines.iter().flat_map(|s| s.encode_utf16()).filter(|&c| c > 0x7f).collect();
    required.sort_unstable();
    required.dedup();
    let mut glyphs = vec![0u16; required.len()];
    // SAFETY: the caller owns the live DC. All pointers below borrow local or
    // static data for synchronous GDI calls.
    unsafe {
        let _ = SetTextColor(dc, windows::Win32::Foundation::COLORREF(0x00ff_ffff));
        let _ = SetBkMode(dc, TRANSPARENT);
        for family in [w!("SimSun"), w!("Microsoft YaHei UI"), w!("Microsoft JhengHei UI"), w!("MingLiU")] {
            let em = (14 * scale as i32).min(cell_h - 2 * scale as i32).min(2 * cell_w);
            let font = CreateFontW(
                -em, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS, NONANTIALIASED_QUALITY, 0, family,
            );
            if font.0.is_null() {
                continue;
            }
            let previous = SelectObject(dc, HGDIOBJ(font.0));
            let available = !previous.0.is_null()
                && (required.is_empty()
                    || (GetGlyphIndicesW(dc, PCWSTR(required.as_ptr()), required.len() as i32, glyphs.as_mut_ptr(), GGI_MARK_NONEXISTING_GLYPHS) != u32::MAX
                        && !glyphs.contains(&u16::MAX)));
            let mut metrics = TEXTMETRICW::default();
            let rendered = available && GetTextMetricsW(dc, &mut metrics).as_bool()
                && lines.iter().enumerate().all(|(row, line)| {
                    if line.is_empty() {
                        return true;
                    }
                    let top = rim + row as i32 * cell_h;
                    let clip = RECT { left: rim, top, right: width - rim, bottom: top + cell_h };
                    let text: Vec<u16> = line.encode_utf16().collect();
                    let mut widths = Vec::with_capacity(text.len());
                    for c in line.chars() {
                        widths.push(localize::char_columns(c) as i32 * cell_w);
                        if c.len_utf16() == 2 {
                            widths.push(0);
                        }
                    }
                    ExtTextOutW(
                        dc, rim, top + (cell_h - metrics.tmHeight).max(0) / 2,
                        ETO_CLIPPED, Some(&clip), PCWSTR(text.as_ptr()), text.len() as u32, Some(widths.as_ptr()),
                    ).as_bool()
                });
            if !previous.0.is_null() {
                let _ = SelectObject(dc, previous);
            }
            let _ = DeleteObject(HGDIOBJ(font.0));
            if rendered {
                return true;
            }
        }
    }
    false
}
