//! Writes badge renders to `<out-dir>`: one PNG per (count, size) and a magnified contact sheet.

use std::path::PathBuf;

use iced_tray_spike::badge::{self, ICON_SIZES};
use image::{imageops, RgbaImage};

const COUNTS: [u32; 5] = [0, 1, 9, 10, 99];
const MAGNIFY: u32 = 4;

fn main() {
    let out: PathBuf = std::env::args()
        .nth(1)
        .map(Into::into)
        .unwrap_or_else(|| "badges".into());
    std::fs::create_dir_all(&out).expect("create out dir");

    let cell = ICON_SIZES[ICON_SIZES.len() - 1] * MAGNIFY + 16;
    let mut sheet = RgbaImage::from_pixel(
        cell * ICON_SIZES.len() as u32,
        cell * COUNTS.len() as u32,
        image::Rgba([0x30, 0x30, 0x38, 0xFF]),
    );
    for (row, count) in COUNTS.iter().enumerate() {
        for (col, size) in ICON_SIZES.iter().enumerate() {
            let img = badge::render(*count, *size);
            let png = RgbaImage::from_raw(*size, *size, img.pixels).expect("rgba buffer");
            png.save(out.join(format!("badge-{count}-{size}.png")))
                .expect("save png");
            let big = imageops::resize(&png, size * MAGNIFY, size * MAGNIFY, imageops::Nearest);
            imageops::overlay(
                &mut sheet,
                &big,
                i64::from(col as u32 * cell + 8),
                i64::from(row as u32 * cell + 8),
            );
        }
    }
    sheet.save(out.join("sheet.png")).expect("save sheet");
    println!(
        "wrote {} files to {}",
        COUNTS.len() * ICON_SIZES.len() + 1,
        out.display()
    );
}
