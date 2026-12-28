use std::{collections::HashMap, mem::size_of, ptr::null_mut};

use perry_tray::{
    menu::Symbol,
    menu_text::{Text, visible},
};
use tray_icon::menu::{ContextMenu, Menu};
use windows::Win32::{
    Foundation::{COLORREF, ERROR_SUCCESS, RECT, SIZE},
    Graphics::Gdi::{
        ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, COLOR_MENUTEXT,
        CreateCompatibleDC, CreateDIBSection, CreateFontIndirectW, CreateFontW, DEFAULT_CHARSET,
        DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
        DrawTextW, GdiFlush, GetSysColor, GetTextExtentPoint32W, GetTextFaceW, HBITMAP, HDC, HFONT,
        HGDIOBJ, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    },
    System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        HiDpi::{GetDpiForSystem, SystemParametersInfoForDpi},
        WindowsAndMessaging::{
            GetSubMenu, HMENU, MENUITEMINFOW, MIIM_BITMAP, MIIM_STRING, NONCLIENTMETRICSW,
            SPI_GETHIGHCONTRAST, SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
            SetMenuItemInfoW, SystemParametersInfoW,
        },
    },
};
use windows_core::{HSTRING, PCWSTR, PWSTR, w};

/// The items of Windows have one line. Long ones without a check mark become two items, see
/// `perry_tray::menu::in_single_lines`.
pub const TWO_LINES: bool = false;

/// at 96 dpi
const SYMBOL_SIZE: u32 = 16;

pub struct Native {
    menu: HMENU,
    colour: Colour,
    /// the items only refer to them
    bitmaps: HashMap<Symbol, Bitmap>,
}

impl Native {
    pub fn new(menu: &Menu) -> Self {
        Self {
            menu: HMENU(menu.hpopupmenu() as _),
            colour: Colour::of_menus(),
            bitmaps: HashMap::new(),
        }
    }

    /// The colours of Windows may have changed since.
    pub fn prepare(&mut self) {
        self.colour = Colour::of_menus();
    }

    fn set(&self, path: &[usize], change: impl FnOnce(&mut MENUITEMINFOW)) {
        let Some((last, above)) = path.split_last() else {
            return;
        };
        let mut info = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            ..Default::default()
        };
        change(&mut info);
        // SAFETY: The menu is alive as long as this, and what `info` points to for this call.
        // A place that does not exist is an error and nothing else.
        unsafe {
            let menu = above
                .iter()
                .fold(self.menu, |menu, i| GetSubMenu(menu, *i as i32));
            if let Err(e) = SetMenuItemInfoW(menu, *last as u32, true, &info) {
                log::debug!("cannot change an item of the menu: {e}");
            }
        }
    }

    pub fn set_symbol(&mut self, path: &[usize], symbol: Option<Symbol>) {
        let handle = symbol.and_then(|symbol| {
            let colour = self.colour;
            let is_current = |b: &Bitmap| b.colour == colour;
            if !self.bitmaps.get(&symbol).is_some_and(is_current) {
                let size = scaled(SYMBOL_SIZE as f32) as i32;
                let new = Bitmap::new(symbol, size, colour)?;
                // The old one is not in use after this: all items are set anew.
                self.bitmaps.insert(symbol, new);
            }
            Some(self.bitmaps.get(&symbol)?.handle)
        });
        self.set(path, |info| {
            info.fMask = MIIM_BITMAP;
            info.hbmpItem = handle.unwrap_or_default();
        });
    }

    /// `shift` in points, like all widths outside of this file
    pub fn set_text(&self, path: &[usize], text: &Text, shift: f32) {
        let Some(line) = text.lines.last().filter(|_| text.moves) else {
            return;
        };
        let visible = visible(line, shift, &*measure());
        let mut visible: Vec<u16> = wide(&visible);
        self.set(path, |info| {
            info.fMask = MIIM_STRING;
            info.dwTypeData = PWSTR(visible.as_mut_ptr());
        });
    }
}

/// with a NUL, and `&` as itself instead of marking a key
fn wide(text: &str) -> Vec<u16> {
    let text = text.replace('&', "&&");
    text.encode_utf16().chain([0]).collect()
}

fn scaled(points: f32) -> f32 {
    // SAFETY: always possible
    points * unsafe { GetDpiForSystem() } as f32 / 96.
}

/// A context to draw into, with a font.
struct Canvas {
    dc: HDC,
    font: HFONT,
    before: HGDIOBJ,
}

impl Canvas {
    fn new(font: HFONT) -> Self {
        // SAFETY: both are ours until they are deleted together
        unsafe {
            let dc = CreateCompatibleDC(None);
            let before = SelectObject(dc, font.into());
            Self { dc, font, before }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the font is not selected any more when it is deleted
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.font.into());
        }
    }
}

fn menu_font() -> HFONT {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure has the stated size
    unsafe {
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some((&raw mut metrics).cast()),
            0,
            GetDpiForSystem(),
        );
        CreateFontIndirectW(&metrics.lfMenuFont)
    }
}

pub fn measure() -> Box<dyn Fn(&str) -> f32> {
    let canvas = Canvas::new(menu_font());
    let point = scaled(1.);
    Box::new(move |text| {
        // all of it, or only the handle in it would be kept
        let canvas = &canvas;
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        // SAFETY: valid for the length of the text
        let _ = unsafe { GetTextExtentPoint32W(canvas.dc, &text, &mut size) };
        size.cx as f32 / point
    })
}

/// of a symbol: red, green and blue
#[derive(Clone, Copy, Debug, PartialEq)]
struct Colour([u8; 3]);

impl Colour {
    /// The menus of Perry are dark if the apps are, which `tao` asks Windows for.
    fn of_menus() -> Self {
        match !high_contrast() && dark_apps() {
            true => Self([0xFF; 3]),
            false => {
                // SAFETY: always possible
                let [r, g, b, _] = unsafe { GetSysColor(COLOR_MENUTEXT) }.to_le_bytes();
                Self([r, g, b])
            }
        }
    }
}

fn high_contrast() -> bool {
    let mut info = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default();
    // SAFETY: the structure has the stated size
    let known = unsafe {
        let place = Some((&raw mut info).cast());
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, place, none)
    };
    known.is_ok() && info.dwFlags.contains(HCF_HIGHCONTRASTON)
}

fn dark_apps() -> bool {
    let (mut light, mut size) = (1u32, 4u32);
    // SAFETY: a number has the 4 bytes that `size` says
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut size),
        )
    };
    result == ERROR_SUCCESS && light == 0
}

/// in "Segoe Fluent Icons" and "Segoe MDL2 Assets"
fn code(symbol: Symbol) -> u16 {
    match symbol {
        Symbol::Connected => 0xE71B,
        Symbol::Controlling => 0xE962,
        Symbol::NotConnected => 0xE8CD,
        Symbol::Starting => 0xE823,
        Symbol::Stopped => 0xE769,
        Symbol::Warning => 0xE7BA,
        Symbol::Microphone => 0xE720,
        Symbol::NoMicrophone => 0xEC54,
        Symbol::Camera => 0xE714,
        Symbol::NoCamera => 0xE733,
        Symbol::Device => 0xE7F4,
        Symbol::NewDevice => 0xEA18,
        Symbol::AddDevice => 0xE710,
        Symbol::Quiet => 0xE993,
        Symbol::Sound => 0xE994,
        Symbol::Loud => 0xE995,
        Symbol::Permission => 0xE8D7,
        Symbol::Keyboard => 0xE765,
        Symbol::Clipboard => 0xE77F,
        Symbol::Settings => 0xE713,
        Symbol::Logs => 0xE8A5,
        Symbol::Start => 0xE768,
        Symbol::Stop => 0xE71A,
        Symbol::Again => 0xE72C,
        Symbol::Quit => 0xE7E8,
    }
}

/// The font for symbols of Windows 11, or that of Windows 10.
fn symbol_canvas(size: i32) -> Canvas {
    let font = |name: &HSTRING| {
        // SAFETY: a valid name
        Canvas::new(unsafe {
            CreateFontW(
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
                ANTIALIASED_QUALITY,
                0,
                PCWSTR(name.as_ptr()),
            )
        })
    };
    let new = HSTRING::from("Segoe Fluent Icons");
    let canvas = font(&new);
    let mut face = [0; 32];
    // SAFETY: the font is selected
    let length = unsafe { GetTextFaceW(canvas.dc, Some(&mut face)) };
    // with the NUL
    match face.get(..(length as usize).saturating_sub(1)) == Some(&*new) {
        true => canvas,
        false => font(&HSTRING::from("Segoe MDL2 Assets")),
    }
}

struct Bitmap {
    handle: HBITMAP,
    colour: Colour,
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: ours, and in no context
        let _ = unsafe { DeleteObject(self.handle.into()) };
    }
}

impl Bitmap {
    fn new(symbol: Symbol, size: i32, colour: Colour) -> Option<Self> {
        Self::with_pixels(symbol, size, colour, |_| ())
    }

    fn with_pixels(
        symbol: Symbol,
        size: i32,
        colour: Colour,
        look: impl FnOnce(&[u32]),
    ) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                // the first line is at the top
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let canvas = symbol_canvas(size);
        let mut bits = null_mut();
        // SAFETY: The bitmap has `size * size` pixels of 4 bytes, which GDI is done with after
        // the flush.
        unsafe {
            let handle = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0);
            let handle = handle
                .inspect_err(|e| log::warn!("cannot draw a symbol: {e}"))
                .ok()?;
            let bitmap = Self { handle, colour };
            if bits.is_null() {
                return None;
            }
            let before = SelectObject(canvas.dc, handle.into());
            SetBkMode(canvas.dc, TRANSPARENT);
            // white on black: how bright it is, is how much of the pixel is covered
            SetTextColor(canvas.dc, COLORREF(0xFF_FFFF));
            let mut place = RECT {
                right: size,
                bottom: size,
                ..Default::default()
            };
            let format = DT_SINGLELINE | DT_NOPREFIX | DT_CENTER | DT_VCENTER;
            DrawTextW(canvas.dc, &mut [code(symbol)], &mut place, format);
            let _ = GdiFlush();
            SelectObject(canvas.dc, before);
            let count = (size * size) as usize;
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), count);
            for pixel in pixels.iter_mut() {
                *pixel = coloured(*pixel & 0xFF, colour);
            }
            look(pixels);
            Some(bitmap)
        }
    }
}

/// with the colour multiplied by the alpha, as menus want it
fn coloured(alpha: u32, Colour(colour): Colour) -> u32 {
    colour.into_iter().fold(alpha, |pixel, part| {
        (pixel << 8) | ((u32::from(part) * alpha + 127) / 255)
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use perry_tray::menu::{Action, Entry};
    use tray_icon::menu::CheckMenuItem;
    use windows::Win32::UI::WindowsAndMessaging::GetMenuItemInfoW;

    use super::*;
    use crate::look::Look;

    #[test]
    fn the_texts_are_measured_in_the_font_of_menus() {
        let measure = measure();
        assert_eq!(measure(""), 0.);
        let (one, two) = (measure("Perry"), measure("PerryPerry"));
        assert!(
            one > 15. && one < 60. && (two - 2. * one).abs() < 2.,
            "{one} {two}"
        );
    }

    /// what Windows has for an item: its text and whether there is a bitmap
    fn native(menu: HMENU, i: u32) -> (String, bool) {
        let mut text = [0; 200];
        let mut info = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STRING | MIIM_BITMAP,
            dwTypeData: PWSTR(text.as_mut_ptr()),
            cch: text.len() as u32,
            ..Default::default()
        };
        // SAFETY: there is room for `cch` characters
        unsafe { GetMenuItemInfoW(menu, i, true, &mut info) }.unwrap();
        let text = String::from_utf16_lossy(&text[..info.cch as usize]);
        (text, !info.hbmpItem.is_invalid())
    }

    #[test]
    fn a_long_name_moves_in_the_menu() {
        let long = "THE-DESKTOP-WITH-AN-EXTRAORDINARILY-LONG-NAME";
        let entry = |label: &str| Entry::Check {
            symbol: Symbol::Device,
            label: label.to_owned(),
            checked: false,
            action: Action::Quit,
        };
        let entries = [entry("Laptop"), entry(long)];
        let menu = Menu::new();
        for label in ["Laptop", long] {
            let item = CheckMenuItem::new(label, true, false, None);
            menu.append(&item).unwrap();
        }
        let handle = HMENU(menu.hpopupmenu() as _);
        let mut look = Look::new(&menu, &entries);
        assert!(look.moves());
        let (before, has_symbol) = native(handle, 1);
        assert!(has_symbol && long.starts_with(&before), "{before}");
        assert!(before.len() > 10 && before.len() < long.len(), "{before}");
        look.set_open(Duration::from_secs(4));
        let (after, _) = native(handle, 1);
        assert!(after != before && long.contains(&after), "{after}");
        look.set_open(Duration::ZERO);
        assert_eq!(native(handle, 1).0, before);
        assert_eq!(native(handle, 0), ("Laptop".to_owned(), true));
    }

    #[test]
    fn every_symbol_is_drawn_in_its_colour() {
        for symbol in Symbol::ALL {
            for size in [16, 24, 32] {
                let mut pixels = vec![];
                let colour = Colour([0xFF, 0, 0]);
                Bitmap::with_pixels(symbol, size, colour, |all| pixels = all.to_vec()).unwrap();
                let drawn = pixels.iter().filter(|pixel| *pixel >> 24 > 0x80).count();
                assert!(drawn > 8 && drawn < pixels.len() / 2, "{symbol:?} {drawn}");
                for pixel in pixels {
                    let (alpha, red) = (pixel >> 24, (pixel >> 16) & 0xFF);
                    assert!(alpha == red && pixel & 0xFFFF == 0, "{pixel:x}");
                }
            }
        }
    }

    /// Not a test: draws all symbols to look at them, without showing a menu.
    ///
    /// `$env:PERRY_SHOTS="<dir>"; cargo test -p perry-tray symbol_shots -- --ignored`
    #[test]
    #[ignore = "draws pictures to look at"]
    fn symbol_shots() {
        let dir = std::env::var("PERRY_SHOTS").expect("PERRY_SHOTS is a directory");
        std::fs::create_dir_all(&dir).unwrap();
        const SIZE: usize = 32;
        const PITCH: usize = SIZE + 16;
        let width = PITCH * Symbol::ALL.len();
        let mut picture =
            image::RgbImage::from_pixel(width as u32, PITCH as u32, image::Rgb([0xF0, 0xF0, 0xF0]));
        for (i, symbol) in Symbol::ALL.into_iter().enumerate() {
            Bitmap::with_pixels(symbol, SIZE as i32, Colour([0; 3]), |pixels| {
                for (n, pixel) in pixels.iter().enumerate() {
                    let (x, y) = (i * PITCH + 8 + n % SIZE, 8 + n / SIZE);
                    let shade = (0xF0 * (255 - (pixel >> 24)) / 255) as u8;
                    picture.put_pixel(x as u32, y as u32, image::Rgb([shade; 3]));
                }
            });
        }
        let path = std::path::Path::new(&dir).join("menu-symbols.png");
        picture.save(path).unwrap();
    }
}
