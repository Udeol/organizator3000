//! spec: docs/specs/desktop-and-camera.md
//! Acceptance tests of the code reader (IF-8): `read_code` on grey images drawn from `qrcode`.

use orgzr_app_lib::read_code;
use qrcode::{Color, QrCode};

const SIDE: usize = 720;
const MODULE: f64 = 5.0;
const QUIET: usize = 4;
const DARK: u8 = 50;
const LIGHT: u8 = 190;
const BACKGROUND: u8 = 90;

/// A fixed pseudo-random sequence, so that every run reads the same texts and images.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

/// A text shaped like an invite, of exactly `len` characters.
fn invite_text(len: usize) -> String {
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    let prefix = "orgzr1:";
    let tail = noise(len - prefix.len());
    prefix
        .chars()
        .chain(tail.iter().map(|b| alphabet[usize::from(*b) % 32] as char))
        .collect()
}

/// The code of `text`, with its quiet zone, in the middle of a 720 x 720 image, turned by `degrees`.
fn image(text: &str, degrees: f64) -> Vec<u8> {
    let code = QrCode::new(text.as_bytes()).unwrap();
    let (modules, colors) = (code.width(), code.to_colors());
    let sheet = (modules + 2 * QUIET) as f64 * MODULE;
    let (sin, cos) = degrees.to_radians().sin_cos();
    let middle = SIDE as f64 / 2.0;
    let mut luma = Vec::with_capacity(SIDE * SIDE);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let (dx, dy) = (x as f64 + 0.5 - middle, y as f64 + 0.5 - middle);
            let u = dx * cos + dy * sin + sheet / 2.0;
            let v = dy * cos - dx * sin + sheet / 2.0;
            if !(0.0..sheet).contains(&u) || !(0.0..sheet).contains(&v) {
                luma.push(BACKGROUND);
                continue;
            }
            let column = ((u / MODULE) as usize).checked_sub(QUIET);
            let row = ((v / MODULE) as usize).checked_sub(QUIET);
            let dark = matches!(
                (column, row),
                (Some(c), Some(r)) if c < modules && r < modules && colors[r * modules + c] == Color::Dark
            );
            luma.push(if dark { DARK } else { LIGHT });
        }
    }
    luma
}

fn assert_read(len: usize, degrees: f64) {
    let text = invite_text(len);
    assert_eq!(text.len(), len);
    let read = read_code(SIDE as u32, &image(&text, degrees));
    assert_eq!(
        read.as_deref(),
        Some(text.as_str()),
        "{len} characters at {degrees} degrees"
    );
}

/// A readable image: the control that makes a None of another input meaningful.
fn readable() -> Vec<u8> {
    let luma = image("orgzr1:control", 0.0);
    assert_eq!(
        read_code(SIDE as u32, &luma).as_deref(),
        Some("orgzr1:control")
    );
    luma
}

#[test]
fn ac56_an_upright_code_of_300_characters_is_read() {
    assert_read(300, 0.0);
}

#[test]
fn ac56_an_upright_code_of_600_characters_is_read() {
    assert_read(600, 0.0);
}

#[test]
fn ac56_an_upright_code_of_900_characters_is_read() {
    assert_read(900, 0.0);
}

#[test]
fn ac56_a_turned_code_of_300_characters_is_read() {
    assert_read(300, 13.0);
}

#[test]
fn ac56_a_turned_code_of_600_characters_is_read() {
    assert_read(600, 13.0);
}

#[test]
fn ac56_a_turned_code_of_900_characters_is_read() {
    assert_read(900, 13.0);
}

#[test]
fn ac57_a_plain_grey_image_and_random_noise_hold_no_code() {
    readable();
    assert_eq!(read_code(SIDE as u32, &vec![128; SIDE * SIDE]), None);
    assert_eq!(read_code(SIDE as u32, &noise(SIDE * SIDE)), None);
}

#[test]
fn ac57_an_empty_slice_or_a_width_of_0_gives_none() {
    let luma = readable();
    assert_eq!(read_code(SIDE as u32, &[]), None);
    assert_eq!(read_code(0, &[]), None);
    assert_eq!(read_code(0, &luma), None);
}

#[test]
fn ac57_a_slice_that_is_not_a_whole_number_of_rows_gives_none() {
    let mut luma = readable();
    // The code is still all there: only the length is wrong.
    luma.push(BACKGROUND);
    assert_eq!(read_code(SIDE as u32, &luma), None);
    // Less than one row.
    assert_eq!(read_code(SIDE as u32, &luma[..SIDE - 1]), None);
    assert_eq!(read_code(u32::MAX, &luma), None);
}
