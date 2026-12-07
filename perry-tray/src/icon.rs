//! The tray icon, drawn in code: two screens side by side.
//!
//! TODO(A2/A3): app icon (`.icns` for the bundle, `.ico` resource for the exe).

/// width and height in pixels (18 pt at 2x)
pub const SIZE: u32 = 36;

/// `SIZE`×`SIZE` RGBA pixels of the icon in a single color. As a macOS template
/// image only the alpha channel is used.
pub fn rgba(color: [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let alpha = if covered(x, y) { u8::MAX } else { 0 };
            pixels.extend_from_slice(&[color[0], color[1], color[2], alpha]);
        }
    }
    pixels
}

fn covered(x: u32, y: u32) -> bool {
    let inside =
        |left, top, right, bottom| (left..right).contains(&x) && (top..bottom).contains(&y);
    // left screen is an outline, right screen is filled
    let left = inside(1, 8, 17, 25) && !inside(4, 11, 14, 22);
    let right = inside(19, 8, 35, 25);
    let stands = inside(7, 25, 11, 28)
        || inside(25, 25, 29, 28)
        || inside(4, 28, 14, 30)
        || inside(22, 28, 32, 30);
    left || right || stands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_a_complete_monochrome_image() {
        let pixels = rgba([1, 2, 3]);
        assert_eq!(pixels.len(), (SIZE * SIZE * 4) as usize);
        assert!(pixels.chunks(4).all(|p| p[..3] == [1, 2, 3]));
        assert!(pixels.chunks(4).any(|p| p[3] == 0));
        assert!(pixels.chunks(4).any(|p| p[3] == u8::MAX));
    }
}
