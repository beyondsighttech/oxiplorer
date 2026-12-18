//! Multi-monitor enumeration and WIC-backed Desktop wallpaper renderer (PNG/JPEG/BMP/WebP).

use std::ffi::c_void;
use std::path::PathBuf;

use explorer_core::ScreenRect;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, EnumDisplayMonitors, FillRect, GetMonitorInfoW, GetSysColor,
    SetStretchBltMode, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, COLOR_BACKGROUND,
    DIB_RGB_COLORS, HALFTONE, HDC, HMONITOR, MONITORINFO, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::window::{from_wide, os_to_wide, to_wide};

/// Display monitor bounding rectangle and primary flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    /// Monitor bounds in virtual desktop pixel coordinates.
    pub rect: ScreenRect,
    /// `true` if this is the primary display monitor.
    pub is_primary: bool,
}

unsafe extern "system" fn enum_monitor_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    if lparam.0 == 0 {
        return BOOL(0);
    }
    // SAFETY: `lparam` points to `Vec<MonitorRect>` pinned on `enumerate_monitors`'s stack.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<MonitorRect>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    // SAFETY: `info` has valid `cbSize`.
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        out.push(MonitorRect {
            rect: ScreenRect {
                left: info.rcMonitor.left,
                top: info.rcMonitor.top,
                right: info.rcMonitor.right,
                bottom: info.rcMonitor.bottom,
            },
            is_primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
        });
    }
    BOOL(1)
}

/// Enumerates all active display monitors in virtual desktop coordinates.
#[must_use]
pub fn enumerate_monitors() -> Vec<MonitorRect> {
    let mut out = Vec::new();
    // SAFETY: `out` stays pinned on stack for synchronous `EnumDisplayMonitors`.
    let _ = unsafe {
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitor_proc),
            LPARAM(std::ptr::from_mut(&mut out) as isize),
        )
    };
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallpaperStyle {
    Fill,
    Fit,
    Stretch,
    Tile,
    Center,
    Span,
}

struct DecodedImage {
    width: u32,
    height: u32,
    /// Top-down 32bpp BGRA pixel buffer.
    bgra: Vec<u8>,
}

/// Cached multi-monitor Desktop wallpaper renderer decoded via Windows Imaging Component (WIC).
pub struct WallpaperRenderer {
    image: Option<DecodedImage>,
    style: WallpaperStyle,
    monitors: Vec<MonitorRect>,
}

impl WallpaperRenderer {
    /// Reads current `HKCU\Control Panel\Desktop` wallpaper settings and decodes the image.
    #[must_use]
    pub fn load_current() -> Self {
        let path = read_desktop_sz("Wallpaper").map(PathBuf::from);
        let style_str = read_desktop_sz("WallpaperStyle").unwrap_or_else(|| "10".to_string());
        let tile = read_desktop_sz("TileWallpaper").unwrap_or_else(|| "0".to_string());

        let style = if tile.trim() == "1" {
            WallpaperStyle::Tile
        } else {
            match style_str.trim() {
                "2" => WallpaperStyle::Stretch,
                "6" => WallpaperStyle::Fit,
                "10" => WallpaperStyle::Fill,
                "22" => WallpaperStyle::Span,
                _ => WallpaperStyle::Center,
            }
        };

        let image = path
            .filter(|p| !p.as_os_str().is_empty() && p.exists())
            .and_then(|p| decode_image_wic(&p));

        Self {
            image,
            style,
            monitors: enumerate_monitors(),
        }
    }

    /// Paints the desktop wallpaper across every monitor onto `hdc`, offsetting by `virtual_origin`.
    pub fn paint(&self, hdc: HDC, virtual_origin: (i32, i32)) {
        // Fill fallback solid desktop background color first.
        // SAFETY: Standard GDI solid brush creation and cleanup.
        let bg_brush = unsafe {
            CreateSolidBrush(windows::Win32::Foundation::COLORREF(GetSysColor(
                COLOR_BACKGROUND,
            )))
        };
        for mon in &self.monitors {
            let rc = RECT {
                left: mon.rect.left - virtual_origin.0,
                top: mon.rect.top - virtual_origin.1,
                right: mon.rect.right - virtual_origin.0,
                bottom: mon.rect.bottom - virtual_origin.1,
            };
            // SAFETY: Valid `hdc` and owned `bg_brush`.
            unsafe {
                let _ = FillRect(hdc, &rc, bg_brush);
            }
        }
        // SAFETY: Releases GDI brush created above.
        let _ = unsafe { DeleteObject(bg_brush) };

        let Some(ref img) = self.image else {
            return;
        };

        // SAFETY: Enables smooth scaling on `hdc`.
        let _ = unsafe { SetStretchBltMode(hdc, HALFTONE) };

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img.width as i32,
                biHeight: -(img.height as i32), // Top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..BITMAPINFOHEADER::default()
            },
            ..BITMAPINFO::default()
        };

        if self.style == WallpaperStyle::Span {
            let (mut min_x, mut min_y, mut max_x, mut max_y) =
                (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for m in &self.monitors {
                min_x = min_x.min(m.rect.left);
                min_y = min_y.min(m.rect.top);
                max_x = max_x.max(m.rect.right);
                max_y = max_y.max(m.rect.bottom);
            }
            if max_x > min_x && max_y > min_y {
                blit_dib(
                    hdc,
                    &bmi,
                    img,
                    min_x - virtual_origin.0,
                    min_y - virtual_origin.1,
                    max_x - min_x,
                    max_y - min_y,
                );
            }
            return;
        }

        for mon in &self.monitors {
            let dst_x = mon.rect.left - virtual_origin.0;
            let dst_y = mon.rect.top - virtual_origin.1;
            let mon_w = (mon.rect.right - mon.rect.left).max(1);
            let mon_h = (mon.rect.bottom - mon.rect.top).max(1);

            match self.style {
                WallpaperStyle::Stretch | WallpaperStyle::Fill => {
                    blit_dib(hdc, &bmi, img, dst_x, dst_y, mon_w, mon_h);
                }
                WallpaperStyle::Fit => {
                    let scale =
                        (mon_w as f64 / img.width as f64).min(mon_h as f64 / img.height as f64);
                    let w = ((img.width as f64 * scale).round() as i32).max(1);
                    let h = ((img.height as f64 * scale).round() as i32).max(1);
                    let ox = dst_x + (mon_w - w) / 2;
                    let oy = dst_y + (mon_h - h) / 2;
                    blit_dib(hdc, &bmi, img, ox, oy, w, h);
                }
                WallpaperStyle::Center => {
                    let w = img.width as i32;
                    let h = img.height as i32;
                    let ox = dst_x + (mon_w - w) / 2;
                    let oy = dst_y + (mon_h - h) / 2;
                    blit_dib(hdc, &bmi, img, ox, oy, w, h);
                }
                WallpaperStyle::Tile => {
                    let iw = (img.width as i32).max(1);
                    let ih = (img.height as i32).max(1);
                    let mut y = dst_y;
                    while y < dst_y + mon_h {
                        let mut x = dst_x;
                        while x < dst_x + mon_w {
                            blit_dib(hdc, &bmi, img, x, y, iw, ih);
                            x += iw;
                        }
                        y += ih;
                    }
                }
                WallpaperStyle::Span => {}
            }
        }
    }
}

fn blit_dib(hdc: HDC, bmi: &BITMAPINFO, img: &DecodedImage, dx: i32, dy: i32, dw: i32, dh: i32) {
    // SAFETY: `img.bgra` has exact size `width * height * 4` matching `bmi`.
    unsafe {
        let _ = StretchDIBits(
            hdc,
            dx,
            dy,
            dw,
            dh,
            0,
            0,
            img.width as i32,
            img.height as i32,
            Some(img.bgra.as_ptr().cast::<c_void>()),
            bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

fn decode_image_wic(path: &std::path::Path) -> Option<DecodedImage> {
    let wide = os_to_wide(path.as_os_str());
    // SAFETY: Standard WIC COM decoding sequence on initialized thread.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut width = 0u32;
        let mut height = 0u32;
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return None;
        }
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let stride = width.checked_mul(4)?;
        let total = (stride as usize).checked_mul(height as usize)?;
        let mut bgra = vec![0u8; total];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .ok()?;
        Some(DecodedImage {
            width,
            height,
            bgra,
        })
    }
}

fn read_desktop_sz(value_name: &str) -> Option<String> {
    let subkey = to_wide(r"Control Panel\Desktop");
    let val = to_wide(value_name);
    let mut buf = [0u16; 512];
    let mut byte_len = (buf.len() * 2) as u32;
    // SAFETY: Read-only HKCU registry string query into stack UTF-16 buffer.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut byte_len),
        )
    };
    if status.is_ok() {
        Some(from_wide(&buf))
    } else {
        None
    }
}
