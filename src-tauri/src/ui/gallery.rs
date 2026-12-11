//! Offscreen sample-sheet rendering tests writing PNGs to `target/ui-gallery/` so the
//! native Direct2D + DirectWrite UI layer can be inspected without opening any OS windows.

use std::path::PathBuf;

use windows::core::Result;

use crate::config::{ColorMode, Material};
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{inspect_resolved_runs, TextAlign, TextOptions, VertAlign};
use crate::ui::surface::{DibSurface, Graphics, ImageData};
use crate::ui::tokens::{radii, rgb, spacing, Theme};
use crate::ui::{Point, Rect};

const VIET_SAMPLE: &str = "Tiếng Việt — Phở Hà Nội · Łódź · 12.4 / 32 GB";

fn gallery_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri has workspace root parent")
        .join("target")
        .join("ui-gallery")
}

/// Generates a synthetic 48x48 cover-art bitmap (warm geometric tile) for offscreen bitmap testing.
fn sample_cover_art() -> ImageData {
    let w = 48u32;
    let h = 48u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let dx = x as f32 - 24.0;
            let dy = y as f32 - 24.0;
            let dist = (dx * dx + dy * dy).sqrt();
            let (r, g, b) = if dist < 5.0 {
                (0xE0, 0x40, 0x2F) // Ink accent centre
            } else if dist < 16.0 {
                (0x28, 0x28, 0x26) // vinyl disc
            } else {
                (0x3C, 0x3A, 0x36) // warm charcoal sleeve
            };
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    ImageData::from_rgba(w, h, &rgba).expect("valid synthetic bitmap")
}

fn draw_theme_column(
    p: &mut Painter<'_>,
    theme: &Theme,
    cover: &ImageData,
    origin_x: f32,
    origin_y: f32,
    label: &str,
) -> Result<()> {
    let pal = &theme.palette;
    let bar = &theme.bar;
    let col_w = 380.0;

    // Subtle backdrop panel so translucent glass surfaces & 1px borders are visible in review PNGs.
    let backdrop = match pal.mode {
        ColorMode::Dark => rgb(0x2A, 0x2C, 0x30),
        ColorMode::Light => rgb(0xCE, 0xD1, 0xD6),
    };
    p.fill_rounded_rect(Rect::new(origin_x, origin_y, col_w, 520.0), 16.0, backdrop)?;

    let x = origin_x + 16.0;
    let mut y = origin_y + 12.0;

    // Column heading
    p.draw_text(
        label,
        Rect::new(x, y, col_w - 32.0, 18.0),
        theme.text.widget_mono_detail,
        match pal.mode {
            ColorMode::Dark => rgb(0xD4, 0xD4, 0xCE),
            ColorMode::Light => rgb(0x2B, 0x2B, 0x29),
        },
        TextOptions::default(),
    )?;
    y += 24.0;

    // 1. Bar pills row: Search button + Active window (Vietnamese + ellipsis) + Inter clock + Dot clock
    let pill_h = bar.module_thickness;
    let pill_r = bar.module_radius;

    let search_rect = Rect::new(x, y, pill_h, pill_h);
    p.fill_and_stroke_rounded_rect(search_rect, pill_r, pal.surface, pal.line)?;
    p.draw_icon(
        Icon::Search,
        Rect::new(x + 7.0, y + 7.0, 14.0, 14.0),
        pal.ink,
    )?;

    let title_x = x + pill_h + bar.gap;
    let title_w = 180.0;
    let title_rect = Rect::new(title_x, y, title_w, pill_h);
    p.fill_and_stroke_rounded_rect(title_rect, pill_r, pal.surface, pal.line)?;
    p.draw_text(
        "VS Code — Ghi chú Tiếng Việt dài quá khổ để cắt dấu ba chấm",
        Rect::new(
            title_x + bar.module_pad_x,
            y,
            title_w - bar.module_pad_x * 2.0,
            pill_h,
        ),
        theme.text.bar_module,
        pal.ink,
        TextOptions::single_line(),
    )?;

    let clk_x = title_x + title_w + bar.gap;
    let clk_w = 58.0;
    p.fill_and_stroke_rounded_rect(Rect::new(clk_x, y, clk_w, pill_h), pill_r, pal.surface, pal.line)?;
    p.draw_text(
        "14:28",
        Rect::new(clk_x, y, clk_w, pill_h),
        theme.text.bar_clock,
        pal.ink,
        TextOptions {
            align: TextAlign::Center,
            valign: VertAlign::Center,
            ..TextOptions::default()
        },
    )?;

    let dot_x = clk_x + clk_w + bar.gap;
    let dot_w = 64.0;
    p.fill_and_stroke_rounded_rect(Rect::new(dot_x, y, dot_w, pill_h), pill_r, pal.surface, pal.line)?;
    p.draw_dot_digits("14:28", Point::new(dot_x + 11.0, y + 7.5), bar.dot_height, pal.ink)?;
    y += pill_h + 14.0;

    // 2. Island pills row: Idle date pill (128x28) + Playing compact pill (190x28)
    let idle_rect = Rect::new(x, y, bar.island_idle_width, pill_h);
    p.fill_and_stroke_rounded_rect(idle_rect, pill_r, pal.surface, pal.line)?;
    p.fill_circle(
        Point::new(x + 20.5, y + pill_h * 0.5),
        spacing::ISLAND_DOT_SIZE * 0.5,
        pal.accent,
    )?;
    p.draw_text(
        "Fri 11 Dec",
        Rect::new(x + 31.0, y, 86.0, pill_h),
        theme.text.island_pill,
        pal.ink,
        TextOptions::single_line(),
    )?;

    let play_x = x + bar.island_idle_width + 12.0;
    let play_rect = Rect::new(play_x, y, bar.island_width, pill_h);
    p.fill_and_stroke_rounded_rect(play_rect, pill_r, pal.surface, pal.line)?;
    p.draw_image(
        cover,
        Rect::new(play_x + 10.0, y + 5.0, bar.island_art_size, bar.island_art_size),
        bar.island_art_radius,
    )?;
    p.draw_text(
        "Chiều Hôm Ấy — Demo Track",
        Rect::new(play_x + 36.0, y, 114.0, pill_h),
        theme.text.island_pill,
        pal.ink,
        TextOptions::single_line(),
    )?;
    p.draw_equaliser(
        Rect::new(play_x + 159.0, y + 9.0, 21.0, bar.island_eq_height),
        [0.55, 0.95, 0.45, 0.78],
        pal.accent,
    )?;
    y += pill_h + 14.0;

    // 3. Desktop Clock card (320x136, radius 20)
    let card_w = spacing::WIDGET_W;
    let clock_rect = Rect::new(x, y, card_w, 136.0);
    p.fill_and_stroke_rounded_rect(clock_rect, radii::WIDGET_CARD, pal.surface, pal.line)?;
    p.draw_text(
        "14:28",
        Rect::new(
            x + spacing::WIDGET_PAD_X,
            y + spacing::WIDGET_PAD_Y,
            card_w - spacing::WIDGET_PAD_X * 2.0,
            74.0,
        ),
        theme.text.widget_clock_time,
        pal.ink,
        TextOptions {
            exact_line_height: true,
            ..TextOptions::default()
        },
    )?;
    let date_y = y + spacing::WIDGET_PAD_Y + 72.0 + 8.0;
    p.fill_circle(
        Point::new(x + spacing::WIDGET_PAD_X + 4.0, date_y + 10.0),
        spacing::WIDGET_CLOCK_DOT * 0.5,
        pal.accent,
    )?;
    p.draw_text(
        "Friday, 11 December",
        Rect::new(x + spacing::WIDGET_PAD_X + 16.0, date_y, 240.0, 20.0),
        theme.text.widget_clock_date,
        pal.text_muted,
        TextOptions::single_line(),
    )?;
    y += 136.0 + 14.0;

    // 4. Primitives showcase card: progress line, battery rings (accent / warn / plugged-in),
    //    media + weather icons, and Vietnamese text in both Inter and JetBrains Mono.
    let prim_rect = Rect::new(x, y, card_w, 250.0);
    p.fill_and_stroke_rounded_rect(prim_rect, radii::WIDGET_CARD, pal.surface, pal.line)?;

    let px = x + spacing::WIDGET_PAD_X;
    let pw = card_w - spacing::WIDGET_PAD_X * 2.0;
    let mut py = y + spacing::WIDGET_PAD_Y;

    // Progress line + mono timestamps
    p.draw_text(
        "01:24",
        Rect::new(px, py, 36.0, 14.0),
        theme.text.island_mono,
        pal.text_muted,
        TextOptions::single_line(),
    )?;
    p.draw_progress_line(
        Rect::new(px + 42.0, py + 5.5, pw - 84.0, spacing::PROGRESS_HEIGHT),
        0.62,
        pal.line,
        pal.accent,
    )?;
    p.draw_text(
        "03:45",
        Rect::new(px + pw - 36.0, py, 36.0, 14.0),
        theme.text.island_mono,
        pal.text_muted,
        TextOptions {
            align: TextAlign::End,
            valign: VertAlign::Center,
            ..TextOptions::default()
        },
    )?;
    py += 24.0;

    // Three battery rings: normal (78% + charging bolt), warn (16%), plugged in (None)
    let rings: [(Option<f32>, _, Icon, &str); 3] = [
        (Some(0.78), pal.accent, Icon::DevicePc, "78%"),
        (Some(0.16), pal.warn, Icon::DeviceHeadphones, "16%"),
        (None, pal.accent, Icon::DeviceKeyboard, "Plugged"),
    ];
    for (i, (frac, arc_col, icon, cap)) in rings.iter().enumerate() {
        let cx = px + 34.0 + i as f32 * 82.0;
        let cy = py + 28.0;
        p.draw_ring(
            Point::new(cx, cy),
            spacing::BATTERY_RING_SIZE,
            spacing::BATTERY_RING_STROKE,
            *frac,
            pal.line,
            *arc_col,
        )?;
        p.draw_icon(*icon, Rect::new(cx - 9.0, cy - 9.0, 18.0, 18.0), pal.ink)?;
        p.draw_text(
            cap,
            Rect::new(cx - 32.0, cy + 32.0, 64.0, 14.0),
            theme.text.widget_mono_detail,
            pal.text_muted,
            TextOptions {
                align: TextAlign::Center,
                valign: VertAlign::Center,
                ..TextOptions::default()
            },
        )?;
    }
    // Weather icon beside rings
    p.draw_icon(
        Icon::WeatherPartlyCloudyDay,
        Rect::new(px + pw - 42.0, py + 8.0, 40.0, 40.0),
        pal.ink,
    )?;
    py += 82.0;

    // Control icons row
    for (i, icon) in [Icon::Prev, Icon::Play, Icon::Pause, Icon::Next, Icon::Reset, Icon::Check, Icon::Close, Icon::Bolt]
        .iter()
        .enumerate()
    {
        let ix = px + i as f32 * 30.0;
        let color = if matches!(icon, Icon::Play | Icon::Bolt) {
            pal.accent
        } else {
            pal.ink
        };
        p.draw_icon(*icon, Rect::new(ix, py, 16.0, 16.0), color)?;
    }
    py += 28.0;

    // Vietnamese text samples in Inter 500 + Inter 700 + JetBrains Mono 400
    p.draw_text(
        VIET_SAMPLE,
        Rect::new(px, py, pw, 20.0),
        theme.text.widget_body,
        pal.ink,
        TextOptions::single_line(),
    )?;
    py += 22.0;
    p.draw_text(
        "Đậm 700: Chào buổi sáng, Sài Gòn!",
        Rect::new(px, py, pw, 20.0),
        crate::ui::tokens::TypeStyle::inter(crate::ui::tokens::FontWeight::Bold, 13.0, 1.3),
        pal.ink,
        TextOptions::single_line(),
    )?;
    py += 22.0;
    p.draw_text(
        "Mono: Tiếng Việt · 28°C · 42% CPU",
        Rect::new(px, py, pw, 18.0),
        theme.text.widget_mono_stat,
        pal.text_muted,
        TextOptions::single_line(),
    )?;

    Ok(())
}

fn render_sample_sheet(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    let cover = sample_cover_art();
    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);

    // 2 columns x 2 rows (Dark/Light x Glass/Solid)
    let sheet_w = 800.0;
    let sheet_h = 1096.0;
    let out_path = gallery_dir().join(filename);

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            draw_theme_column(
                p,
                &dark_glass,
                &cover,
                16.0,
                16.0,
                &format!("DARK · GLASS · {}% ({dpi} DPI)", dpi * 100 / 96),
            )?;
            draw_theme_column(
                p,
                &light_glass,
                &cover,
                404.0,
                16.0,
                &format!("LIGHT · GLASS · {}% ({dpi} DPI)", dpi * 100 / 96),
            )?;
            draw_theme_column(
                p,
                &dark_solid,
                &cover,
                16.0,
                556.0,
                &format!("DARK · SOLID · {}% ({dpi} DPI)", dpi * 100 / 96),
            )?;
            draw_theme_column(
                p,
                &light_solid,
                &cover,
                404.0,
                556.0,
                &format!("LIGHT · SOLID · {}% ({dpi} DPI)", dpi * 100 / 96),
            )?;
            Ok(())
        },
    )?;

    Ok(out_path)
}

#[test]
fn offscreen_gallery_writes_100_and_125_sample_sheets_and_verifies_fonts() {
    let gfx = Graphics::new().expect("Graphics::new failed");

    // Verify PNG generation at both 100% (96 DPI) and 125% (120 DPI).
    let png_100 = render_sample_sheet(&gfx, 96, "sample-sheet-100.png").expect("100% PNG failed");
    let png_125 = render_sample_sheet(&gfx, 120, "sample-sheet-125.png").expect("125% PNG failed");

    for (path, expected_w, expected_h) in [
        (&png_100, 800u32, 1096u32),
        (&png_125, 1000u32, 1370u32),
    ] {
        let bytes = std::fs::read(path).expect("sample sheet PNG must exist");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "valid PNG signature");
        let decoded = gfx.decode_image(&bytes).expect("WIC round-trip decode");
        assert_eq!((decoded.width, decoded.height), (expected_w, expected_h));
    }

    // Verify resolved font family names for the gallery's Vietnamese strings are Inter & JetBrains Mono.
    let theme = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let inter_layout = gfx
        .fonts
        .create_layout(
            VIET_SAMPLE,
            theme.text.widget_body,
            TextOptions::default(),
            1000.0,
            40.0,
        )
        .unwrap();
    let inter_runs = inspect_resolved_runs(&inter_layout).unwrap();
    assert!(!inter_runs.is_empty());
    assert!(
        inter_runs.iter().all(|r| r.family == "Inter"),
        "expected Inter for all Vietnamese runs, got {inter_runs:?}"
    );

    let mono_layout = gfx
        .fonts
        .create_layout(
            VIET_SAMPLE,
            theme.text.widget_mono_stat,
            TextOptions::default(),
            1000.0,
            40.0,
        )
        .unwrap();
    let mono_runs = inspect_resolved_runs(&mono_layout).unwrap();
    assert!(!mono_runs.is_empty());
    assert!(
        mono_runs.iter().all(|r| r.family == "JetBrains Mono"),
        "expected JetBrains Mono for all Vietnamese runs, got {mono_runs:?}"
    );
}
