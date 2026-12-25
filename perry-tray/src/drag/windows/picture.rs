//! What the card looks like, and the image of the native drag.

use std::{mem::size_of, ptr::null_mut};

use windows::Win32::{
    Foundation::{COLORREF, RECT, SIZE},
    Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_GRAYTEXT,
        COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleDC, CreateDIBSection, CreateFontW,
        DEFAULT_CHARSET, DIB_RGB_COLORS, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
        DeleteDC, DeleteObject, DrawTextW, FillRect, FrameRect, GdiFlush, GetSysColor,
        GetSysColorBrush, HBITMAP, HDC, OUT_DEFAULT_PRECIS, SYS_COLOR_INDEX, SelectObject,
        SetBkMode, SetTextColor, TRANSPARENT,
    },
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
    UI::{
        Shell::{
            SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
        },
        WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON},
    },
};
use windows_core::{HSTRING, Result, w};

use super::scaled;
use crate::drag::system::{Item, lines};

/// at 96 dpi
const WIDTH: i32 = 230;
const HEIGHT: i32 = 44;

pub fn size(dpi: i32) -> SIZE {
    SIZE {
        cx: scaled(WIDTH, dpi),
        cy: scaled(HEIGHT, dpi),
    }
}

pub struct Icon(HICON);

impl Icon {
    /// by the type of the item, which need not exist
    pub fn of(item: &Item) -> Option<Self> {
        let attributes = match item.folder {
            true => FILE_ATTRIBUTE_DIRECTORY,
            false => FILE_ATTRIBUTE_NORMAL,
        };
        let mut info = SHFILEINFOW::default();
        // SAFETY: the structure has the stated size, and the icon is ours
        unsafe {
            SHGetFileInfoW(
                &HSTRING::from(&item.name),
                attributes,
                Some(&mut info),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
            );
        }
        (!info.hIcon.is_invalid()).then_some(Self(info.hIcon))
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: ours, and not used any more
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

pub struct Picture<'a> {
    pub title: &'a str,
    pub items: &'a [Item],
    /// of the first item
    pub icon: Option<&'a Icon>,
    pub dpi: i32,
}

impl Picture<'_> {
    /// Icon by type, name, and "+2 more".
    pub fn draw(&self, dc: HDC) {
        let SIZE { cx, cy } = size(self.dpi);
        let px = |length| scaled(length, self.dpi);
        let all = RECT {
            left: 0,
            top: 0,
            right: cx,
            bottom: cy,
        };
        // SAFETY: the brushes belong to the system
        unsafe {
            FillRect(dc, &all, GetSysColorBrush(COLOR_WINDOW));
            FrameRect(dc, &all, GetSysColorBrush(COLOR_GRAYTEXT));
            SetBkMode(dc, TRANSPARENT);
        }
        let mut left = px(14);
        if let Some(Icon(icon)) = self.icon {
            // SAFETY: a valid icon
            let _ =
                unsafe { DrawIconEx(dc, px(7), px(6), *icon, px(32), px(32), 0, None, DI_NORMAL) };
            left = px(46);
        }
        let line = |top, bottom| RECT {
            left,
            top: px(top),
            right: cx - px(10),
            bottom: px(bottom),
        };
        let (name, more) = lines(self.title, self.items);
        let place = if more.is_some() { (5, 24) } else { (0, HEIGHT) };
        text(dc, &name, line(place.0, place.1), px(13), COLOR_WINDOWTEXT);
        if let Some(more) = more {
            text(dc, &more, line(24, 40), px(11), COLOR_GRAYTEXT);
        }
    }

    /// For the shell: 32 bits, every pixel opaque. The caller has to delete it.
    pub fn bitmap(&self) -> Result<HBITMAP> {
        self.with_pixels(|_| ())
    }

    fn with_pixels(&self, look: impl FnOnce(&[u32])) -> Result<HBITMAP> {
        let SIZE { cx, cy } = size(self.dpi);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cx,
                // the first line is at the top
                biHeight: -cy,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        // SAFETY: The bitmap has `cx * cy` pixels of 4 bytes, which GDI is done with after the
        // flush.
        unsafe {
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            let before = SelectObject(dc, bitmap.into());
            self.draw(dc);
            let _ = GdiFlush();
            SelectObject(dc, before);
            let _ = DeleteDC(dc);
            if !bits.is_null() {
                let count = (cx * cy) as usize;
                let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), count);
                // GDI leaves the alpha at 0
                pixels.iter_mut().for_each(|pixel| *pixel |= 0xFF00_0000);
                look(pixels);
            }
            Ok(bitmap)
        }
    }
}

/// in one line; what is too long is shortened at the end
fn text(dc: HDC, text: &str, mut place: RECT, size: i32, colour: SYS_COLOR_INDEX) {
    let mut text: Vec<u16> = text.encode_utf16().collect();
    // nothing to draw, and the length of the buffer would mean something else
    if text.is_empty() {
        return;
    }
    let format = DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX | DT_VCENTER;
    // SAFETY: a valid text and place; the font is deleted once it is no longer in use
    unsafe {
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let before = SelectObject(dc, font.into());
        SetTextColor(dc, COLORREF(GetSysColor(colour)));
        DrawTextW(dc, &mut text, &mut place, format);
        SelectObject(dc, before);
        let _ = DeleteObject(font.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, folder: bool) -> Item {
        let name = name.to_owned();
        Item { name, folder }
    }

    /// width, height and pixels, without a window
    fn draw(items: &[Item], dpi: i32) -> (i32, i32, Vec<u32>) {
        let icon = items.first().and_then(Icon::of);
        let picture = Picture {
            title: "Files from Jazzy Kite",
            items,
            icon: icon.as_ref(),
            dpi,
        };
        let mut pixels = Vec::new();
        let bitmap = picture.with_pixels(|all| pixels = all.to_vec()).unwrap();
        // SAFETY: ours
        let _ = unsafe { DeleteObject(bitmap.into()) };
        let SIZE { cx, cy } = size(dpi);
        (cx, cy, pixels)
    }

    #[test]
    fn the_card_is_drawn_at_every_scaling() {
        let _ole = super::super::Ole::new().unwrap();
        for dpi in [96, 120, 144, 192, 288] {
            let (width, height, empty) = draw(&[], dpi);
            assert_eq!(empty.len(), (width * height) as usize);
            assert!(empty.iter().all(|pixel| pixel >> 24 == 0xFF));
            let (.., full) = draw(&[item("a.txt", false), item("b", true)], dpi);
            assert!(empty != full);
        }
    }

    /// Not a test: draws the card to look at it, without showing a window.
    ///
    /// `$env:PERRY_SHOTS="<dir>"; cargo test -p perry-tray card_shots -- --ignored`
    #[test]
    #[ignore = "draws pictures to look at"]
    fn card_shots() {
        let _ole = super::super::Ole::new().unwrap();
        let dir = std::env::var("PERRY_SHOTS").expect("PERRY_SHOTS is a directory");
        std::fs::create_dir_all(&dir).unwrap();
        let long = "A report with quite a long name, final version (2).pdf";
        for (name, items) in [
            ("waiting", vec![]),
            ("one", vec![item("Notes.txt", false)]),
            (
                "several",
                vec![item(long, false), item("b", true), item("c", true)],
            ),
            ("folder", vec![item("Holidays 2026", true)]),
        ] {
            for dpi in [96, 144] {
                let (width, height, pixels) = draw(&items, dpi);
                // a BMP file: 14 bytes, the same header as above, and the pixels
                let length = 54 + pixels.len() as u32 * 4;
                let mut file = b"BM".to_vec();
                for number in [length, 0, 54, 40, width as u32, -height as u32, 0x20_0001] {
                    file.extend(number.to_le_bytes());
                }
                file.resize(54, 0);
                file.extend(pixels.iter().flat_map(|pixel| pixel.to_le_bytes()));
                let path = std::path::Path::new(&dir).join(format!("card-{name}-{dpi}.bmp"));
                std::fs::write(path, file).unwrap();
            }
        }
    }
}
