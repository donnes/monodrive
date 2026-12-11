//! Explorer's icons, from the shell's system image list whose size covers
//! the pixels asked for, scaled to them.

use super::Art;
use gpui::RenderImage;
use image::RgbaImage;
use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows_sys::Win32::UI::Controls::ILD_TRANSPARENT;
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList,
    SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows_sys::core::{GUID, HRESULT};

pub(super) fn draw_art(art: &Art, pixels: u32) -> Option<RenderImage> {
    in_apartment();
    let index = match art {
        Art::Type(extension) if extension.is_empty() => icon_index(
            "file".as_ref(),
            FILE_ATTRIBUTE_NORMAL,
            SHGFI_USEFILEATTRIBUTES,
        ),
        Art::Type(extension) => icon_index(
            format!("file.{extension}").as_ref(),
            FILE_ATTRIBUTE_NORMAL,
            SHGFI_USEFILEATTRIBUTES,
        ),
        Art::Folder => icon_index(
            "folder".as_ref(),
            FILE_ATTRIBUTE_DIRECTORY,
            SHGFI_USEFILEATTRIBUTES,
        ),
        Art::Path(path) => icon_index(path.as_os_str(), 0, 0),
    }?;
    let list = match pixels {
        0..=16 => SHIL_SMALL,
        17..=32 => SHIL_LARGE,
        33..=48 => SHIL_EXTRALARGE,
        _ => SHIL_JUMBO,
    };
    let icon = list_icon(list, index)?;
    let picture = icon_pixels(icon);
    // SAFETY: the image list handed this icon over to be destroyed.
    unsafe { DestroyIcon(icon) };
    let mut picture = picture?;
    if list == SHIL_JUMBO {
        picture = drawn_corner(picture);
    }
    for pixel in picture.pixels_mut() {
        let alpha = u16::from(pixel.0[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    if picture.dimensions() != (pixels, pixels) {
        picture = image::imageops::resize(
            &picture,
            pixels,
            pixels,
            image::imageops::FilterType::Triangle,
        );
    }
    Some(RenderImage::new(vec![image::Frame::new(picture)]))
}

/// The shell wants COM on the thread that asks it. A background thread joins
/// the multithreaded apartment once and stays, since it pumps no messages
/// for a single-threaded one.
fn in_apartment() {
    thread_local! {
        // SAFETY: joining an apartment with no reserved pointer.
        static JOINED: HRESULT = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
    }
    JOINED.with(|_| ());
}

/// The system image list's index for what `name` is, read from the disk
/// unless `flags` has `SHGFI_USEFILEATTRIBUTES`.
fn icon_index(name: &OsStr, attributes: u32, flags: u32) -> Option<i32> {
    let name: Vec<u16> = name.encode_wide().chain([0]).collect();
    let mut info = SHFILEINFOW::default();
    // SAFETY: `name` is NUL-terminated and `info` is as large as said.
    let found = unsafe {
        SHGetFileInfoW(
            name.as_ptr(),
            attributes,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            flags | SHGFI_SYSICONINDEX,
        )
    };
    (found != 0).then_some(info.iIcon)
}

const IID_IIMAGELIST: GUID = GUID::from_u128(0x46eb5926_582e_4017_9fdf_e8998daa0950);

/// `IImageList`'s vtable up to `GetIcon`, the last slot used.
#[repr(C)]
struct ImageListVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    add_through_remove: [usize; 7],
    get_icon: unsafe extern "system" fn(*mut c_void, i32, u32, *mut HICON) -> HRESULT,
}

fn list_icon(list: u32, index: i32) -> Option<HICON> {
    let mut object: *mut c_void = null_mut();
    // SAFETY: asks for an interface the out pointer receives.
    let listed = unsafe { SHGetImageList(list as i32, &IID_IIMAGELIST, &mut object) };
    if listed < 0 || object.is_null() {
        return None;
    }
    // SAFETY: a COM object begins with its vtable's address, and
    // `IImageList`'s first slots are laid out as `ImageListVtbl` says.
    let vtbl = unsafe { &**object.cast::<*const ImageListVtbl>() };
    let mut icon: HICON = null_mut();
    // SAFETY: `object` is the live list the vtable came from; the release
    // balances the reference `SHGetImageList` gave.
    let got = unsafe { (vtbl.get_icon)(object, index, ILD_TRANSPARENT, &mut icon) };
    unsafe { (vtbl.release)(object) };
    (got >= 0 && !icon.is_null()).then_some(icon)
}

/// The icon's straight-alpha BGRA pixels. An icon from before alpha
/// channels has none, so its mask says what's transparent.
fn icon_pixels(icon: HICON) -> Option<RgbaImage> {
    let mut info = ICONINFO::default();
    // SAFETY: `icon` is live and `info` receives copies of its bitmaps.
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return None;
    }
    let picture = bitmap_pixels(info.hbmColor).and_then(|mut color| {
        if color.pixels().all(|pixel| pixel.0[3] == 0) {
            let mask = bitmap_pixels(info.hbmMask)?;
            for (pixel, masked) in color.pixels_mut().zip(mask.pixels()) {
                pixel.0[3] = if masked.0[0] == 0 { 255 } else { 0 };
            }
        }
        Some(color)
    });
    // SAFETY: GetIconInfo made these copies for the caller to delete.
    unsafe {
        DeleteObject(info.hbmColor);
        DeleteObject(info.hbmMask);
    }
    picture
}

/// A bitmap's pixels as 32-bit BGRA, top row first.
fn bitmap_pixels(bitmap: HBITMAP) -> Option<RgbaImage> {
    let mut size = BITMAP::default();
    // SAFETY: `size` is the BITMAP the call fills.
    let read = unsafe { GetObjectW(bitmap, size_of::<BITMAP>() as i32, (&raw mut size).cast()) };
    if read == 0 {
        return None;
    }
    let (width, height) = (
        u32::try_from(size.bmWidth).ok()?,
        u32::try_from(size.bmHeight).ok()?,
    );
    let mut format = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.bmWidth,
            biHeight: -size.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut picture = RgbaImage::new(width, height);
    // SAFETY: a memory DC of the screen's, deleted below; `picture` holds
    // the `height` rows of 32-bit pixels `format` asks for.
    let lines = unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height,
            picture.as_mut_ptr().cast(),
            &mut format,
            DIB_RGB_COLORS,
        );
        DeleteDC(dc);
        lines
    };
    (u32::try_from(lines).ok() == Some(height)).then_some(picture)
}

/// The jumbo list draws a type that has no picture that large at its own
/// size in the top left corner; that corner is the icon.
fn drawn_corner(picture: RgbaImage) -> RgbaImage {
    let reach = picture
        .enumerate_pixels()
        .filter(|(_, _, pixel)| pixel.0[3] != 0)
        .map(|(x, y, _)| x.max(y) + 1)
        .max()
        .unwrap_or(0);
    match [16, 32, 48, 64]
        .into_iter()
        .find(|&side| reach <= side && side < picture.width())
    {
        Some(side) => image::imageops::crop_imm(&picture, 0, 0, side, side).to_image(),
        None => picture,
    }
}
