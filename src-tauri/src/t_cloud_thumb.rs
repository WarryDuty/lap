//! Thumbnails for online-only files (OneDrive, iCloud for Windows) taken from
//! the Windows Shell, so the original never has to be downloaded.
//!
//! The Shell asks the cloud provider's thumbnail handler, the same one Explorer
//! uses for its "Large icons" view. Lap first asks for a thumbnail that is
//! already in the Windows thumbnail cache. Only if there is none does it let the
//! Shell ask the provider. If that ever downloads the original, the fallback is
//! switched off for the rest of the session, so at most one file is affected.

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, Ordering};

/// Cleared when a provider request turned out to download the original.
#[cfg(target_os = "windows")]
static PROVIDER_FALLBACK_SAFE: AtomicBool = AtomicBool::new(true);

/// True when this platform can take a thumbnail of online-only files from the OS.
pub fn enabled() -> bool {
    cfg!(target_os = "windows")
}

/// True when `path` is an online-only file whose thumbnail should come from the Shell.
pub fn eligible(path: &str) -> bool {
    enabled() && crate::t_utils::is_cloud_only_path(path)
}

/// JPEG bytes of the Shell thumbnail of `path`, at most `size` pixels on its long side.
#[cfg(target_os = "windows")]
pub fn shell_thumbnail(path: &str, size: u32) -> Option<Vec<u8>> {
    let rgb = request_on_sta_thread(path, size, true).or_else(|| {
        if !PROVIDER_FALLBACK_SAFE.load(Ordering::Relaxed) {
            return None;
        }
        let rgb = request_on_sta_thread(path, size, false);
        if rgb.is_some() && !crate::t_utils::is_cloud_only_path(path) {
            PROVIDER_FALLBACK_SAFE.store(false, Ordering::Relaxed);
            eprintln!(
                "Shell thumbnail downloaded the original of {path}; \
                 thumbnails of online-only files now use the Windows cache only"
            );
        }
        rgb
    })?;
    crate::t_jpeg::encode_rgb8(&rgb, 85).ok()
}

#[cfg(not(target_os = "windows"))]
pub fn shell_thumbnail(_path: &str, _size: u32) -> Option<Vec<u8>> {
    None
}

/// Shell items need a single-threaded apartment; run each request on its own thread.
#[cfg(target_os = "windows")]
fn request_on_sta_thread(path: &str, size: u32, cache_only: bool) -> Option<image::RgbImage> {
    use std::os::windows::ffi::OsStrExt;

    let absolute = std::path::absolute(path).ok()?;
    let wide: Vec<u16> = absolute.as_os_str().encode_wide().chain([0]).collect();
    let size = size.clamp(16, 2048) as i32;
    std::thread::Builder::new()
        .name("lap-shell-thumbnail".into())
        .spawn(move || unsafe { shell_image(&wide, size, cache_only) })
        .ok()?
        .join()
        .ok()
        .flatten()
}

#[cfg(target_os = "windows")]
unsafe fn shell_image(wide_path: &[u16], size: i32, cache_only: bool) -> Option<image::RgbImage> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_INCACHEONLY, SIIGBF_THUMBNAILONLY,
    };

    let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
    let image = (|| {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None).ok()?;
        let flags = if cache_only {
            SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY
        } else {
            SIIGBF_THUMBNAILONLY
        };
        let bitmap = factory.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
        let rgb = bitmap_to_rgb(bitmap);
        let _ = DeleteObject(bitmap.into());
        rgb
    })();
    if initialized {
        CoUninitialize();
    }
    image
}

#[cfg(target_os = "windows")]
unsafe fn bitmap_to_rgb(bitmap: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<image::RgbImage> {
    use std::ffi::c_void;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS,
    };

    let mut header = BITMAP::default();
    let read = GetObjectW(
        bitmap.into(),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut header as *mut BITMAP as *mut c_void),
    );
    let (width, height) = (header.bmWidth, header.bmHeight.abs());
    if read == 0 || width <= 0 || height <= 0 {
        return None;
    }

    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height; // top-down rows
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB.0;

    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let dc = CreateCompatibleDC(None);
    let lines = GetDIBits(
        dc,
        bitmap,
        0,
        height as u32,
        Some(bgra.as_mut_ptr() as *mut c_void),
        &mut info,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);
    if lines == 0 {
        return None;
    }
    Some(bgra_to_rgb(&bgra, width as u32, height as u32))
}

/// Convert Shell pixels (BGRA, premultiplied alpha) to RGB on a white background.
/// Bitmaps whose alpha channel is entirely zero carry no alpha and are opaque.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn bgra_to_rgb(bgra: &[u8], width: u32, height: u32) -> image::RgbImage {
    let no_alpha = bgra.chunks_exact(4).all(|pixel| pixel[3] == 0);
    let mut rgb = image::RgbImage::new(width, height);
    for (out, pixel) in rgb.pixels_mut().zip(bgra.chunks_exact(4)) {
        let [b, g, r, a] = [pixel[0], pixel[1], pixel[2], pixel[3]];
        let over_white = |channel: u8| {
            if no_alpha || a == 255 {
                channel
            } else {
                (channel as u16 + (255 - a as u16)).min(255) as u8
            }
        };
        *out = image::Rgb([over_white(r), over_white(g), over_white(b)]);
    }
    rgb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_pixels_swap_channels() {
        let rgb = bgra_to_rgb(&[10, 20, 30, 255], 1, 1);
        assert_eq!(rgb.get_pixel(0, 0).0, [30, 20, 10]);
    }

    #[test]
    fn bitmap_without_alpha_is_opaque() {
        let rgb = bgra_to_rgb(&[10, 20, 30, 0, 1, 2, 3, 0], 2, 1);
        assert_eq!(rgb.get_pixel(0, 0).0, [30, 20, 10]);
        assert_eq!(rgb.get_pixel(1, 0).0, [3, 2, 1]);
    }

    #[test]
    fn transparent_pixel_becomes_white() {
        let rgb = bgra_to_rgb(&[0, 0, 0, 0, 10, 20, 30, 255], 2, 1);
        assert_eq!(rgb.get_pixel(0, 0).0, [255, 255, 255]);
    }

    #[test]
    fn local_files_are_not_eligible() {
        let path = std::env::temp_dir().join("lap-cloud-thumb-local.txt");
        std::fs::write(&path, b"local").unwrap();
        assert!(!eligible(path.to_str().unwrap()));
        let _ = std::fs::remove_file(path);
    }
}
