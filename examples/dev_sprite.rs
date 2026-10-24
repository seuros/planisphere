//! Regenerates the development sprite in `dev/sprites/` (`cargo run --example dev_sprite`).
//! Three 24 px icons: `star` and `warehouse` in colour, `dot` as an SDF tinted by `icon-color`.

use std::f32::consts::PI;

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

const CELL: u32 = 24;

fn paint(r: u8, g: u8, b: u8) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, 255);
    paint.anti_alias = true;
    paint
}

fn star(sheet: &mut Pixmap, left: f32) {
    let mut path = PathBuilder::new();
    for i in 0..10 {
        #[expect(clippy::cast_precision_loss, reason = "ten points")]
        let angle = -PI / 2.0 + i as f32 * PI / 5.0;
        let radius = if i % 2 == 0 { 10.5 } else { 4.5 };
        let (x, y) = (
            f32::mul_add(radius, angle.cos(), left + 12.0),
            f32::mul_add(radius, angle.sin(), 12.5),
        );
        if i == 0 { path.move_to(x, y) } else { path.line_to(x, y) }
    }
    path.close();
    let path = path.finish().expect("star");
    sheet.fill_path(
        &path,
        &paint(0xf2, 0xb7, 0x05),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    sheet.stroke_path(
        &path,
        &paint(0x7a, 0x4a, 0x00),
        &Stroke { width: 1.2, ..Stroke::default() },
        Transform::identity(),
        None,
    );
}

fn warehouse(sheet: &mut Pixmap, left: f32) {
    let mut path = PathBuilder::new();
    path.move_to(left + 3.0, 21.0);
    path.line_to(left + 3.0, 10.0);
    path.line_to(left + 12.0, 4.0);
    path.line_to(left + 21.0, 10.0);
    path.line_to(left + 21.0, 21.0);
    path.close();
    let path = path.finish().expect("warehouse");
    sheet.fill_path(
        &path,
        &paint(0x3d, 0x40, 0x5b),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    let door = PathBuilder::from_rect(
        tiny_skia::Rect::from_xywh(left + 8.5, 13.0, 7.0, 8.0).expect("door"),
    );
    sheet.fill_path(
        &door,
        &paint(0xf4, 0xf1, 0xea),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// A disc of radius 7 as a signed distance field (tiny-sdf: edge at 192, 8 px each side).
fn dot(sheet: &mut Pixmap, left: u32) {
    let width = sheet.width();
    let pixels = sheet.pixels_mut();
    for y in 0..CELL {
        for x in 0..CELL {
            #[expect(clippy::cast_precision_loss, reason = "tiny coordinates")]
            let d = (x as f32 - 11.5).hypot(y as f32 - 11.5) - 7.0;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "clamped")]
            let a = (255.0 * (1.0 - (d / 8.0 + 0.25))).clamp(0.0, 255.0) as u8;
            pixels[(y * width + left + x) as usize] =
                tiny_skia::PremultipliedColorU8::from_rgba(0, 0, 0, a).expect("black with alpha");
        }
    }
}

fn main() {
    let mut sheet = Pixmap::new(CELL * 3, CELL).expect("sheet");
    sheet.fill(Color::TRANSPARENT);
    star(&mut sheet, 0.0);
    warehouse(&mut sheet, 24.0);
    dot(&mut sheet, 48);
    sheet.save_png("dev/sprites/dev.png").expect("write dev/sprites/dev.png");
    let index = serde_json::json!({
        "star": {"x": 0, "y": 0, "width": CELL, "height": CELL, "pixelRatio": 1},
        "warehouse": {"x": 24, "y": 0, "width": CELL, "height": CELL, "pixelRatio": 1},
        "dot": {"x": 48, "y": 0, "width": CELL, "height": CELL, "pixelRatio": 1, "sdf": true},
    });
    std::fs::write(
        "dev/sprites/dev.json",
        serde_json::to_string_pretty(&index).expect("json") + "\n",
    )
    .expect("write dev/sprites/dev.json");
    println!("wrote dev/sprites/dev.png and dev/sprites/dev.json");
}
