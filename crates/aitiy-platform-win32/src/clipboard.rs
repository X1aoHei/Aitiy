use std::thread;
use std::time::Duration;

use aitiy_platform::PlatformError;
use aitiy_screenshot::ScreenshotImage;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;

/// Standard Win32 notification posted to registered clipboard format listeners (`0x031D`).
pub const WM_CLIPBOARDUPDATE: u32 = 0x031D;

pub fn add_clipboard_listener(hwnd: HWND) -> bool {
    unsafe { AddClipboardFormatListener(hwnd).is_ok() }
}

pub fn remove_clipboard_listener(hwnd: HWND) {
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
}

pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Opens the Windows clipboard with brief retry backoff (0ms / 10ms / 25ms) so concurrent
/// clipboard owners (browsers, chat apps, Office) right after `WM_CLIPBOARDUPDATE` never drop data.
fn open_clipboard_with_retry() -> bool {
    for delay_ms in [0u64, 10, 25] {
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
        if unsafe { OpenClipboard(None).is_ok() } {
            return true;
        }
    }
    false
}

pub fn get_clipboard_text() -> Result<Option<String>, PlatformError> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return Ok(None);
        }
        if !open_clipboard_with_retry() {
            return Ok(None);
        }
        let result = (|| {
            let Ok(handle) = GetClipboardData(CF_UNICODETEXT) else {
                return Ok(None);
            };
            let ptr = GlobalLock(HGLOBAL(handle.0)) as *const u16;
            if ptr.is_null() {
                return Ok(None);
            }
            let max_u16 = (GlobalSize(HGLOBAL(handle.0)) / 2).min(65_536);
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(HGLOBAL(handle.0));
            Ok(Some(text))
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Reads an image from the Windows clipboard (`CF_DIB`, 24bpp or 32bpp uncompressed) into
/// a top-down BGRA32 `ScreenshotImage`. Caps dimensions at 4096x4096 to protect RAM.
pub fn get_clipboard_bgra() -> Result<Option<ScreenshotImage>, PlatformError> {
    unsafe {
        if IsClipboardFormatAvailable(CF_DIB).is_err() {
            return Ok(None);
        }
        if !open_clipboard_with_retry() {
            return Ok(None);
        }
        let result = (|| {
            let Ok(handle) = GetClipboardData(CF_DIB) else {
                return Ok(None);
            };
            let hmem = HGLOBAL(handle.0);
            let total_bytes = GlobalSize(hmem);
            let min_hdr = std::mem::size_of::<BITMAPINFOHEADER>();
            if total_bytes < min_hdr {
                return Ok(None);
            }
            let ptr = GlobalLock(hmem) as *const u8;
            if ptr.is_null() {
                return Ok(None);
            }
            let decoded = decode_dib_slice(std::slice::from_raw_parts(ptr, total_bytes));
            let _ = GlobalUnlock(hmem);
            Ok(decoded)
        })();
        let _ = CloseClipboard();
        result
    }
}

fn decode_dib_slice(bytes: &[u8]) -> Option<ScreenshotImage> {
    if bytes.len() < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER) };
    let hdr_size = header.biSize as usize;
    if hdr_size < 40 || hdr_size > bytes.len() {
        return None;
    }
    let w = header.biWidth;
    let h_signed = header.biHeight;
    if w <= 0 || h_signed == 0 {
        return None;
    }
    let w = w as u32;
    let top_down = h_signed < 0;
    let h = h_signed.unsigned_abs();
    if w > 4096 || h > 4096 {
        return None;
    }
    let bpp = header.biBitCount;
    if bpp != 32 && bpp != 24 {
        return None;
    }
    if header.biCompression != BI_RGB.0 && header.biCompression != BI_BITFIELDS.0 {
        return None;
    }
    let mask_extra = if header.biCompression == BI_BITFIELDS.0 && hdr_size == 40 {
        12usize
    } else {
        0usize
    };
    let palette_extra = if header.biClrUsed > 0 {
        (header.biClrUsed as usize) * 4
    } else {
        0usize
    };
    let pixel_offset = hdr_size.checked_add(mask_extra)?.checked_add(palette_extra)?;
    let src_stride = (((w as usize) * (bpp as usize) + 31) / 32) * 4;
    let needed = pixel_offset.checked_add(src_stride.checked_mul(h as usize)?)?;
    if needed > bytes.len() {
        return None;
    }
    let src = &bytes[pixel_offset..needed];
    let dst_stride = (w as usize) * 4;
    let mut bgra = vec![0u8; dst_stride * (h as usize)];

    for y in 0..(h as usize) {
        let sy = if top_down { y } else { h as usize - 1 - y };
        let srow = &src[sy * src_stride..sy * src_stride + src_stride];
        let drow = &mut bgra[y * dst_stride..(y + 1) * dst_stride];
        if bpp == 32 {
            for x in 0..(w as usize) {
                let si = x * 4;
                drow[si] = srow[si];
                drow[si + 1] = srow[si + 1];
                drow[si + 2] = srow[si + 2];
                drow[si + 3] = 255;
            }
        } else {
            for x in 0..(w as usize) {
                let si = x * 3;
                let di = x * 4;
                drow[di] = srow[si];
                drow[di + 1] = srow[si + 1];
                drow[di + 2] = srow[si + 2];
                drow[di + 3] = 255;
            }
        }
    }

    Some(ScreenshotImage::new(w, h, bgra))
}

pub fn set_clipboard_text(text: &str) -> Result<(), PlatformError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * 2;
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|e| PlatformError::Os(format!("GlobalAlloc failed: {e}")))?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(PlatformError::Os("GlobalLock returned null".into()));
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);

        if !open_clipboard_with_retry() {
            let _ = GlobalFree(Some(hmem));
            return Err(PlatformError::Os("OpenClipboard failed after retries".into()));
        }
        let _ = EmptyClipboard();
        let res = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hmem.0)));
        let _ = CloseClipboard();
        if let Err(e) = res {
            let _ = GlobalFree(Some(hmem));
            return Err(PlatformError::Os(format!("SetClipboardData(TEXT) failed: {e}")));
        }
        Ok(())
    }
}

/// Places a top-down BGRA32 image onto the Windows clipboard as `CF_DIB`.
pub fn copy_bgra_to_clipboard(width: u32, height: u32, bgra: &[u8]) -> Result<(), PlatformError> {
    if width == 0 || height == 0 {
        return Err(PlatformError::Os("empty image".into()));
    }
    let row_bytes = (width as usize) * 4;
    let img_bytes = row_bytes * (height as usize);
    if bgra.len() < img_bytes {
        return Err(PlatformError::Os("buffer too small".into()));
    }

    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let total_size = header_size + img_bytes;

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: width as i32,
        biHeight: height as i32, // bottom-up DIB for maximum app compatibility
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: img_bytes as u32,
        ..Default::default()
    };

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total_size)
            .map_err(|e| PlatformError::Os(format!("GlobalAlloc failed: {e}")))?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err(PlatformError::Os("GlobalLock returned null".into()));
        }

        std::ptr::copy_nonoverlapping(
            &header as *const BITMAPINFOHEADER as *const u8,
            ptr,
            header_size,
        );

        let dst_pixels = ptr.add(header_size);
        for y in 0..(height as usize) {
            let src_row = &bgra[(height as usize - 1 - y) * row_bytes..][..row_bytes];
            std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst_pixels.add(y * row_bytes), row_bytes);
        }

        let _ = GlobalUnlock(hmem);

        if !open_clipboard_with_retry() {
            let _ = GlobalFree(Some(hmem));
            return Err(PlatformError::Os("OpenClipboard failed after retries".into()));
        }
        let _ = EmptyClipboard();
        let res = SetClipboardData(CF_DIB, Some(HANDLE(hmem.0)));
        let _ = CloseClipboard();

        if let Err(e) = res {
            let _ = GlobalFree(Some(hmem));
            return Err(PlatformError::Os(format!("SetClipboardData(CF_DIB) failed: {e}")));
        }
        Ok(())
    }
}
