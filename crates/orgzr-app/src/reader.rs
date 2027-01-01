//! Reads the pairing code in a picture of the camera (IF-8), on every system.

use data_encoding::BASE64;
use rxing::BarcodeFormat;

/// The text of the QR code in a grey image, one byte per pixel, row after row. None when there is
/// no readable code, or when `luma` is not a whole number of rows of `width` pixels. Never panics.
pub fn read_code(width: u32, luma: &[u8]) -> Option<String> {
    let row = width as usize;
    // No length but 0 is a multiple of 0: this also refuses a width of 0.
    if luma.is_empty() || !luma.len().is_multiple_of(row) {
        return None;
    }
    let height = u32::try_from(luma.len() / row).ok()?;
    let format = Some(BarcodeFormat::QR_CODE);
    let found = rxing::helpers::detect_in_luma(luma.to_vec(), width, height, format);
    found.ok().map(|code| code.getText().to_owned())
}

/// `read_code` on the image as the page sends it: on Android, arguments are JSON text.
fn read_base64(width: u32, luma: &str) -> Option<String> {
    read_code(width, &BASE64.decode(luma.as_bytes()).ok()?)
}

pub(crate) mod command {
    // `async` keeps the reading off the main thread.
    #[tauri::command(async)]
    pub fn read_code(width: u32, luma: String) -> Option<String> {
        super::read_base64(width, &luma)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_encoding::BASE64;
    use qrcode::{Color, QrCode};

    /// A code with its quiet zone, 5 pixels per module: the width and the grey image.
    fn picture(text: &str) -> (u32, Vec<u8>) {
        let code = QrCode::new(text).unwrap();
        let (modules, colors) = (code.width(), code.to_colors());
        let side = (modules + 8) * 5;
        let module = |pixel: usize| (pixel / 5).checked_sub(4).filter(|m| *m < modules);
        let luma = (0..side * side)
            .map(|i| match (module(i % side), module(i / side)) {
                (Some(x), Some(y)) if colors[y * modules + x] == Color::Dark => 0,
                _ => 255,
            })
            .collect();
        (side as u32, luma)
    }

    #[test]
    fn an_image_in_base64_is_read() {
        let (width, luma) = picture("orgzr1:abc");
        let read = command::read_code(width, BASE64.encode(&luma));
        assert_eq!(read.as_deref(), Some("orgzr1:abc"));
    }

    #[test]
    fn text_that_is_not_base64_gives_none() {
        assert_eq!(read_base64(4, "not base64!"), None);
        // Without its padding.
        assert_eq!(read_base64(1, "AA"), None);
    }

    #[test]
    fn tiny_and_thin_images_give_none() {
        for (width, len) in (1..=30).flat_map(|w| (1..=30).map(move |h| (w, w * h))) {
            assert_eq!(read_code(width, &vec![0; len as usize]), None);
        }
        assert_eq!(read_code(1, &vec![255; 5000]), None);
        assert_eq!(read_code(5000, &vec![255; 5000]), None);
    }
}
