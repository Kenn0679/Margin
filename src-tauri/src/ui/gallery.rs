//! Offscreen sample-sheet rendering tests writing PNGs to `target/ui-gallery/` so the
//! native Direct2D + DirectWrite UI layer can be inspected without opening any OS windows.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use windows::core::Result;

use crate::active_window::{extract_dominant_color, format_app_tooltip, FALLBACK_GLOW_COLOR};
use crate::bar::{
    measure_tooltip_size, paint_app_pill, paint_bar_scene, paint_tooltip, AppCrossfadeFrame,
    AppCrossfadeState, AppPillVisual,
};
use crate::batteries::{BatteriesPayload, BatteryDeviceKind, BatteryEntry};
use crate::config::{BarEdge, ClockDigits, ColorMode, MarginConfig, Material, WeatherUnits};
use crate::island::{
    idle_media_payload, paint_island_scene, IslandPaintInput, IslandViewKind, IslandViewState,
    PillGeometry,
};
use crate::notes::{NoteItem, NotesPayload, MAX_NOTES_ITEMS, MAX_NOTE_TEXT_CHARS};
use crate::ui::notes_card::{notes_card_height, paint_notes_card, NotesCardView, NotesHint, NotesHit};
use crate::media::{MediaAction, MediaControls, MediaPayload, PlaybackState};
use crate::pomodoro::{PomodoroPayload, PomodoroPhase, PomodoroStatus};
use crate::system_stats::SystemStatsPayload;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{inspect_resolved_runs, TextAlign, TextOptions, VertAlign};
use crate::ui::surface::{DibSurface, Graphics, ImageData};
use crate::ui::tokens::{radii, rgb, spacing, Theme};
use crate::ui::widgets::{
    paint_batteries_card, paint_clock_card, paint_now_playing_card, paint_pomodoro_card,
    paint_system_card, paint_weather_card, weather_icon_glyph, NowPlayingPaintInput,
    PomodoroButton,
};
use crate::ui::{Point, Rect, Size};
use crate::weather::{WeatherIcon, WeatherPayload, WeatherReading, WeatherStatus};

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
                (0xEF, 0x44, 0x44) // Ink accent centre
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

/// Generates a synthetic crisp app icon at `px x px` (rounded emblem with inner highlight)
/// so gallery tests exercise real dominant-colour extraction and pixel-aligned icon blitting.
fn sample_app_icon(px: u32, r: u8, g: u8, b: u8) -> Arc<ImageData> {
    let mut rgba = vec![0u8; (px * px * 4) as usize];
    let center = (px as f32 - 1.0) * 0.5;
    let rad = px as f32 * 0.44;
    for y in 0..px {
        for x in 0..px {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * px + x) * 4) as usize;
            if dist <= rad {
                let inner = dist < rad * 0.42;
                let (pr, pg, pb) = if inner {
                    (
                        r.saturating_add(48),
                        g.saturating_add(48),
                        b.saturating_add(48),
                    )
                } else {
                    (r, g, b)
                };
                rgba[idx] = pr;
                rgba[idx + 1] = pg;
                rgba[idx + 2] = pb;
                rgba[idx + 3] = 255;
            }
        }
    }
    Arc::new(ImageData::from_rgba(px, px, &rgba).expect("valid synthetic app icon"))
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

    // 1. Bar pills row: Search button + Icon-only active app pill (46x28) + Inter clock + Dot clock
    let pill_h = bar.module_thickness;
    let pill_r = bar.module_radius;

    let search_rect = Rect::new(x, y, pill_h, pill_h);
    p.fill_and_stroke_rounded_rect(search_rect, pill_r, pal.surface(), pal.line)?;
    p.draw_icon(
        Icon::Search,
        Rect::new(x + 7.0, y + 7.0, 14.0, 14.0),
        pal.ink,
    )?;

    let icon_px = p.scale().dip_to_px(spacing::APP_ICON_SIZE) as u32;
    let app_icon = sample_app_icon(icon_px, 0x00, 0x7A, 0xCC);
    let app_visual = AppPillVisual {
        app_key: "exe:code.exe".to_string(),
        glow_color: extract_dominant_color(&app_icon),
        icon: Some(app_icon),
    };
    let app_frame = AppCrossfadeFrame {
        outgoing: None,
        incoming: Some((&app_visual, 1.0, 1.0)),
    };
    let app_x = x + pill_h + bar.gap;
    let app_rect = Rect::new(app_x, y, spacing::APP_PILL_MAIN, pill_h);
    paint_app_pill(p, theme, app_rect, pill_r, BarEdge::Top, &app_frame)?;

    let clk_x = app_x + spacing::APP_PILL_MAIN + bar.gap;
    let clk_w = 62.0;
    p.fill_and_stroke_rounded_rect(Rect::new(clk_x, y, clk_w, pill_h), pill_r, pal.surface(), pal.line)?;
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
    p.fill_and_stroke_rounded_rect(Rect::new(dot_x, y, dot_w, pill_h), pill_r, pal.surface(), pal.line)?;
    p.draw_dot_digits("14:28", Point::new(dot_x + 11.0, y + 7.5), bar.dot_height, pal.ink)?;
    y += pill_h + 14.0;

    // 2. Island pills row: Idle date pill (128x28) + Playing compact pill (190x28)
    let idle_rect = Rect::new(x, y, bar.island_idle_width, pill_h);
    p.fill_and_stroke_rounded_rect(idle_rect, pill_r, pal.surface(), pal.line)?;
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
    p.fill_and_stroke_rounded_rect(play_rect, pill_r, pal.surface(), pal.line)?;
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
    p.fill_and_stroke_rounded_rect(clock_rect, radii::WIDGET_CARD, pal.surface(), pal.line)?;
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
    p.fill_and_stroke_rounded_rect(prim_rect, radii::WIDGET_CARD, pal.surface(), pal.line)?;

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
        (Some(0.16), pal.accent, Icon::DeviceHeadphones, "16%"),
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

fn draw_bar_pill_edge_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    let sheet_w = 880.0;
    let sheet_h = 620.0;
    let out_path = gallery_dir().join(filename);
    let icon_px = ((16.0 * dpi as f64) / 96.0).round() as u32;

    let blue_icon = sample_app_icon(icon_px, 0x00, 0x7A, 0xCC);
    let green_icon = sample_app_icon(icon_px, 0x1D, 0xB9, 0x54);
    let orange_icon = sample_app_icon(icon_px, 0xF2, 0x65, 0x22);
    let mono_icon = sample_app_icon(icon_px, 0xC8, 0xC8, 0xC4);

    let blue_vis = AppPillVisual {
        app_key: "exe:code.exe".to_string(),
        glow_color: extract_dominant_color(&blue_icon),
        icon: Some(blue_icon),
    };
    let green_vis = AppPillVisual {
        app_key: "exe:spotify.exe".to_string(),
        glow_color: extract_dominant_color(&green_icon),
        icon: Some(green_icon),
    };
    let orange_vis = AppPillVisual {
        app_key: "exe:firefox.exe".to_string(),
        glow_color: extract_dominant_color(&orange_icon),
        icon: Some(orange_icon),
    };
    let mono_vis = AppPillVisual {
        app_key: "exe:wt.exe".to_string(),
        glow_color: extract_dominant_color(&mono_icon),
        icon: Some(mono_icon),
    };
    let empty_icon_vis = AppPillVisual {
        app_key: "exe:unknown.exe".to_string(),
        glow_color: FALLBACK_GLOW_COLOR,
        icon: None,
    };

    let mut mid_fade = AppCrossfadeState::default();
    let t0 = Instant::now();
    mid_fade.set_app(Some(blue_vis.clone()), true, None, t0);
    mid_fade.set_app(Some(orange_vis.clone()), true, None, t0);
    let mid_frame = mid_fade.frame_at_progress(0.5);

    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let mut light_dot = Theme::new(ColorMode::Light, Material::Glass, 38);
    light_dot.clock_digits = ClockDigits::Dot;

    let default_cfg = MarginConfig::default();

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            let label_style = dark_glass.text.widget_mono_detail;
            let label_ink = rgb(0xD4, 0xD4, 0xCE);

            p.draw_text(
                &format!("ACTIVE APP PILL & FOUR-EDGE BAR GALLERY · {}% ({dpi} DPI)", dpi * 100 / 96),
                Rect::new(16.0, 12.0, 840.0, 18.0),
                label_style,
                label_ink,
                TextOptions::default(),
            )?;

            // --- 1. Pill states row (Dark Glass & Light Glass): chromatic, mono fallback, no-icon, mid-crossfade ---
            let states: [(&str, AppCrossfadeFrame<'_>); 6] = [
                ("blue", AppCrossfadeFrame { outgoing: None, incoming: Some((&blue_vis, 1.0, 1.0)) }),
                ("green", AppCrossfadeFrame { outgoing: None, incoming: Some((&green_vis, 1.0, 1.0)) }),
                ("orange", AppCrossfadeFrame { outgoing: None, incoming: Some((&orange_vis, 1.0, 1.0)) }),
                ("mono", AppCrossfadeFrame { outgoing: None, incoming: Some((&mono_vis, 1.0, 1.0)) }),
                ("no-icon", AppCrossfadeFrame { outgoing: None, incoming: Some((&empty_icon_vis, 1.0, 1.0)) }),
                ("fade 50%", mid_frame.clone()),
            ];

            for (row_idx, (theme, bg, y0)) in [
                (&dark_glass, rgb(0x2A, 0x2C, 0x30), 38.0f32),
                (&light_glass, rgb(0xCE, 0xD1, 0xD6), 108.0f32),
            ]
            .into_iter()
            .enumerate()
            {
                p.fill_rounded_rect(Rect::new(16.0, y0, 848.0, 60.0), 12.0, bg)?;
                let heading = if row_idx == 0 { "DARK · GLASS" } else { "LIGHT · GLASS" };
                let head_col = if row_idx == 0 { label_ink } else { rgb(0x2B, 0x2B, 0x29) };
                p.draw_text(heading, Rect::new(28.0, y0 + 22.0, 100.0, 16.0), label_style, head_col, TextOptions::default())?;

                for (i, (cap, frame)) in states.iter().enumerate() {
                    let px = 140.0 + i as f32 * 116.0;
                    let pill = Rect::new(px, y0 + 10.0, spacing::APP_PILL_MAIN, theme.bar.module_thickness);
                    paint_app_pill(p, theme, pill, theme.bar.module_radius, BarEdge::Top, frame)?;
                    p.draw_text(
                        cap,
                        Rect::new(px, y0 + 42.0, 96.0, 14.0),
                        label_style,
                        head_col,
                        TextOptions::default(),
                    )?;
                }
            }

            // --- 2. Top edge bar (with tooltip BELOW pill) ---
            let top_panel = Rect::new(16.0, 182.0, 416.0, 92.0);
            p.fill_rounded_rect(top_panel, 12.0, rgb(0x2A, 0x2C, 0x30))?;
            let top_bar_origin = Point::new(24.0, 190.0);
            let top_frame = AppCrossfadeFrame {
                outgoing: None,
                incoming: Some((&blue_vis, 1.0, 1.0)),
            };
            // Render full bar scene inside a sub-area by offsetting a dedicated offscreen layout.
            let mut top_surf = DibSurface::new(gfx.clone(), 400.0, 38.0, dpi)?;
            top_surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
                let _ = paint_bar_scene(
                    bp,
                    &dark_glass,
                    &default_cfg,
                    BarEdge::Top,
                    Size::new(400.0, 38.0),
                    "14:28",
                    Some(&top_frame),
                    false,
                    None,
                )?;
                Ok(())
            })?;
            let top_img = ImageData {
                width: top_surf.width_px() as u32,
                height: top_surf.height_px() as u32,
                pbgra: top_surf.pixels_pbgra().to_vec(),
            };
            p.draw_image(&top_img, Rect::new(top_bar_origin.x, top_bar_origin.y, 400.0, 38.0), 0.0)?;
            let top_tip_text = format_app_tooltip(
                "Visual Studio Code",
                "bar.rs — Margin Tiếng Việt rất dài để kiểm tra dấu ba chấm",
            );
            let top_tip_sz = measure_tooltip_size(gfx, &dark_glass, &top_tip_text, 280.0);
            paint_tooltip(
                p,
                &dark_glass,
                Rect::new(top_bar_origin.x + 5.0, top_bar_origin.y + 39.0, top_tip_sz.width, top_tip_sz.height),
                &top_tip_text,
            )?;

            // --- 3. Bottom edge bar (with tooltip ABOVE pill) + hidden-app variant ---
            let bot_panel = Rect::new(448.0, 182.0, 416.0, 92.0);
            p.fill_rounded_rect(bot_panel, 12.0, rgb(0x2A, 0x2C, 0x30))?;
            let bot_bar_origin = Point::new(456.0, 228.0);
            let bot_frame = AppCrossfadeFrame {
                outgoing: None,
                incoming: Some((&green_vis, 1.0, 1.0)),
            };
            let mut bot_surf = DibSurface::new(gfx.clone(), 400.0, 38.0, dpi)?;
            bot_surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
                let _ = paint_bar_scene(
                    bp,
                    &dark_solid,
                    &default_cfg,
                    BarEdge::Bottom,
                    Size::new(400.0, 38.0),
                    "14:28",
                    Some(&bot_frame),
                    false,
                    None,
                )?;
                Ok(())
            })?;
            let bot_img = ImageData {
                width: bot_surf.width_px() as u32,
                height: bot_surf.height_px() as u32,
                pbgra: bot_surf.pixels_pbgra().to_vec(),
            };
            p.draw_image(&bot_img, Rect::new(bot_bar_origin.x, bot_bar_origin.y, 400.0, 38.0), 0.0)?;
            let bot_tip_text = format_app_tooltip("Spotify", "Chiều Hôm Ấy");
            let bot_tip_sz = measure_tooltip_size(gfx, &dark_solid, &bot_tip_text, 260.0);
            paint_tooltip(
                p,
                &dark_solid,
                Rect::new(
                    bot_bar_origin.x + 5.0,
                    bot_bar_origin.y + 5.0 - spacing::TOOLTIP_GAP - bot_tip_sz.height,
                    bot_tip_sz.width,
                    bot_tip_sz.height,
                ),
                &bot_tip_text,
            )?;

            // --- 4. Left edge bar (28x46 pill, dot below icon, tooltip to RIGHT, HH over MM Inter) ---
            let left_panel = Rect::new(16.0, 290.0, 416.0, 314.0);
            p.fill_rounded_rect(left_panel, 12.0, rgb(0x2A, 0x2C, 0x30))?;
            let left_origin = Point::new(24.0, 298.0);
            let mut left_surf = DibSurface::new(gfx.clone(), 38.0, 298.0, dpi)?;
            left_surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
                let _ = paint_bar_scene(
                    bp,
                    &dark_glass,
                    &default_cfg,
                    BarEdge::Left,
                    Size::new(38.0, 298.0),
                    "14:28",
                    Some(&top_frame),
                    false,
                    None,
                )?;
                Ok(())
            })?;
            let left_img = ImageData {
                width: left_surf.width_px() as u32,
                height: left_surf.height_px() as u32,
                pbgra: left_surf.pixels_pbgra().to_vec(),
            };
            p.draw_image(&left_img, Rect::new(left_origin.x, left_origin.y, 38.0, 298.0), 0.0)?;
            let left_tip_text = format_app_tooltip("Visual Studio Code", "Left edge tooltip");
            let left_tip_sz = measure_tooltip_size(gfx, &dark_glass, &left_tip_text, 260.0);
            paint_tooltip(
                p,
                &dark_glass,
                Rect::new(
                    left_origin.x + 33.0 + spacing::TOOLTIP_GAP,
                    left_origin.y + 5.0 + (46.0 - left_tip_sz.height) * 0.5,
                    left_tip_sz.width,
                    left_tip_sz.height,
                ),
                &left_tip_text,
            )?;
            // Also show hidden-active-app bar preview inside the bottom half of left_panel
            p.draw_text("NO ACTIVE APP (PILL HIDDEN)", Rect::new(82.0, 460.0, 240.0, 16.0), label_style, label_ink, TextOptions::default())?;
            let mut hidden_surf = DibSurface::new(gfx.clone(), 330.0, 38.0, dpi)?;
            hidden_surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
                let _ = paint_bar_scene(
                    bp,
                    &dark_glass,
                    &default_cfg,
                    BarEdge::Top,
                    Size::new(330.0, 38.0),
                    "14:28",
                    None,
                    false,
                    None,
                )?;
                Ok(())
            })?;
            let hidden_img = ImageData {
                width: hidden_surf.width_px() as u32,
                height: hidden_surf.height_px() as u32,
                pbgra: hidden_surf.pixels_pbgra().to_vec(),
            };
            p.draw_image(&hidden_img, Rect::new(82.0, 482.0, 330.0, 38.0), 0.0)?;

            // --- 5. Right edge bar (Light Glass, 28x46 pill, tooltip to LEFT, HH over MM Dot Matrix) ---
            let right_panel = Rect::new(448.0, 290.0, 416.0, 314.0);
            p.fill_rounded_rect(right_panel, 12.0, rgb(0xCE, 0xD1, 0xD6))?;
            let right_origin = Point::new(818.0, 298.0);
            let right_frame = AppCrossfadeFrame {
                outgoing: None,
                incoming: Some((&orange_vis, 1.0, 1.0)),
            };
            let mut right_surf = DibSurface::new(gfx.clone(), 38.0, 298.0, dpi)?;
            right_surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
                let _ = paint_bar_scene(
                    bp,
                    &light_dot,
                    &default_cfg,
                    BarEdge::Right,
                    Size::new(38.0, 298.0),
                    "14:28",
                    Some(&right_frame),
                    false,
                    None,
                )?;
                Ok(())
            })?;
            let right_img = ImageData {
                width: right_surf.width_px() as u32,
                height: right_surf.height_px() as u32,
                pbgra: right_surf.pixels_pbgra().to_vec(),
            };
            p.draw_image(&right_img, Rect::new(right_origin.x, right_origin.y, 38.0, 298.0), 0.0)?;
            let right_tip_text = format_app_tooltip("Firefox", "Right edge tooltip");
            let right_tip_sz = measure_tooltip_size(gfx, &light_dot, &right_tip_text, 260.0);
            paint_tooltip(
                p,
                &light_dot,
                Rect::new(
                    right_origin.x + 5.0 - spacing::TOOLTIP_GAP - right_tip_sz.width,
                    right_origin.y + 5.0 + (46.0 - right_tip_sz.height) * 0.5,
                    right_tip_sz.width,
                    right_tip_sz.height,
                ),
                &right_tip_text,
            )?;

            Ok(())
        },
    )?;

    Ok(out_path)
}

fn draw_bar_tray_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::bar::paint_bar_scene_with_chips;
    use crate::systray::{paint_preview, TrayIcon};
    let out = gallery_dir().join(filename);
    DibSurface::render_to_png(gfx.clone(), 624.0, 220.0, dpi, rgb(45, 47, 55), &out, |p| {
        for (x, mode, material) in [
            (12.0, ColorMode::Dark, Material::Glass),
            (318.0, ColorMode::Light, Material::Solid),
        ] {
            let theme = Theme::new(mode, material, 38);
            let mut bar = DibSurface::new(gfx.clone(), 294.0, 38.0, dpi)?;
            bar.render(crate::ui::tokens::TRANSPARENT, |bp| {
                // The popover is open: the chevron turns back toward the bar with the accent tint.
                paint_bar_scene_with_chips(
                    bp, &theme, &MarginConfig::default(), BarEdge::Top,
                    Size::new(294.0, 38.0), "16:47", None, false, &[], true, None,
                ).map(|_| ())
            })?;
            p.draw_image(
                &ImageData { width: bar.width_px() as u32, height: bar.height_px() as u32, pbgra: bar.pixels_pbgra().to_vec() },
                Rect::new(x, 8.0, 294.0, 38.0),
                0.0,
            )?;

            let fixtures = [
                ("UniKey", Some((48, 150, 90))),
                ("Discord", Some((88, 101, 242))),
                ("Windows Security – actions recommended", Some((65, 144, 230))),
                ("OneDrive", Some((55, 114, 242))),
                ("Steam", None),
                ("Riot Vanguard", None),
                ("NVIDIA Settings", Some((118, 185, 0))),
            ];
            let icons: Vec<_> = fixtures.into_iter().map(|(name, color)| TrayIcon {
                label: name.into(),
                bitmap: color.map(|(r, g, b)| sample_app_icon(20, r, g, b)),
            }).collect();
            let mut panel = DibSurface::new(gfx.clone(), 240.0, 130.0, dpi)?;
            panel.render(crate::ui::tokens::TRANSPARENT, |pp| paint_preview(pp, &theme, icons.clone()))?;
            p.draw_image(
                &ImageData { width: panel.width_px() as u32, height: panel.height_px() as u32, pbgra: panel.pixels_pbgra().to_vec() },
                Rect::new(x + 45.0, 46.0, 240.0, 130.0),
                0.0,
            )?;
        }
        Ok(())
    })?;
    Ok(out)
}

fn draw_audio_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    let out = gallery_dir().join(filename);
    DibSurface::render_to_png(gfx.clone(), 592.0, 240.0, dpi, rgb(45, 47, 55), &out, |p| {
        let size = Size::new(crate::audio_popup::WIDTH, 218.0);
        for (x, mode) in [(8.0, ColorMode::Dark), (304.0, ColorMode::Light)] {
            let theme = Theme::new(mode, Material::Glass, 38);
            let mut panel = DibSurface::new(gfx.clone(), size.width, size.height, dpi)?;
            panel.render(crate::ui::tokens::TRANSPARENT, |pp| crate::audio_popup::paint_preview(pp, &theme, size))?;
            p.draw_image(
                &ImageData { width: panel.width_px() as u32, height: panel.height_px() as u32, pbgra: panel.pixels_pbgra().to_vec() },
                Rect::new(x, 10.0, size.width, size.height),
                0.0,
            )?;
        }
        Ok(())
    })?;
    Ok(out)
}

fn draw_island_states_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    let sheet_w = 880.0;
    let sheet_h = 896.0;
    let out_path = gallery_dir().join(filename);
    let cover = sample_cover_art();

    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);

    let playing_track = MediaPayload {
        status: PlaybackState::Playing,
        title: "Chiều Hôm Ấy — Acoustic Live".to_string(),
        artist: "JayKii".to_string(),
        app_name: "YouTube Music".to_string(),
        source_app_id: "MSEdge".to_string(),
        position_ms: 84_000,
        duration_ms: 225_000,
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: true,
            can_play_pause: true,
            can_next: true,
            can_seek: false,
        },
        art_revision: 1,
        cover_art: None,
    };
    let paused_track = MediaPayload {
        status: PlaybackState::Paused,
        title: "Midnight Rain".to_string(),
        artist: "Sample Artist".to_string(),
        app_name: "Spotify".to_string(),
        source_app_id: "Spotify".to_string(),
        position_ms: 112_000,
        duration_ms: 198_000,
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: false,
            can_play_pause: true,
            can_next: true,
            can_seek: false,
        },
        art_revision: 2,
        cover_art: None,
    };
    let idle_track = idle_media_payload();

    let focus_pom = PomodoroPayload {
        phase: PomodoroPhase::Focus,
        round: 2,
        total_rounds: 4,
        status: PomodoroStatus::Running,
        remaining_ms: (24 * 60 + 18) * 1000,
        phase_duration_ms: 25 * 60 * 1000,
        show_in_island: true,
        island_visible: true,
    };
    let long_break_pom = PomodoroPayload {
        phase: PomodoroPhase::LongBreak,
        round: 4,
        total_rounds: 4,
        status: PomodoroStatus::Finished,
        remaining_ms: 15 * 60 * 1000,
        phase_duration_ms: 15 * 60 * 1000,
        show_in_island: true,
        island_visible: true,
    };

    let render_island_tile = |theme: &Theme,
                              stage_w: f32,
                              stage_h: f32,
                              input: &IslandPaintInput<'_>|
     -> Result<ImageData> {
        let mut surf = DibSurface::new(gfx.clone(), stage_w, stage_h, dpi)?;
        surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
            paint_island_scene(bp, theme, Size::new(stage_w, stage_h), input, None)
        })?;
        Ok(ImageData {
            width: surf.width_px() as u32,
            height: surf.height_px() as u32,
            pbgra: surf.pixels_pbgra().to_vec(),
        })
    };

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            let label_style = dark_glass.text.widget_mono_detail;
            let label_dark_bg = rgb(0xD4, 0xD4, 0xCE);
            let label_light_bg = rgb(0x2B, 0x2B, 0x29);

            p.draw_text(
                &format!(
                    "NATIVE ISLAND STATES GALLERY · {}% ({dpi} DPI)",
                    dpi * 100 / 96
                ),
                Rect::new(16.0, 12.0, 848.0, 18.0),
                label_style,
                label_dark_bg,
                TextOptions::default(),
            )?;

            // --- Row 1 & Row 2: Collapsed states across Dark Glass & Light Glass ---
            for (row_idx, (theme, bg, y0)) in [
                (&dark_glass, rgb(0x2A, 0x2C, 0x30), 38.0f32),
                (&light_glass, rgb(0xCE, 0xD1, 0xD6), 132.0f32),
            ]
            .into_iter()
            .enumerate()
            {
                let cap_col = if row_idx == 0 {
                    label_dark_bg
                } else {
                    label_light_bg
                };
                p.fill_rounded_rect(Rect::new(16.0, y0, 848.0, 84.0), 12.0, bg)?;
                let heading = if row_idx == 0 {
                    "DARK · GLASS — COLLAPSED STATES"
                } else {
                    "LIGHT · GLASS — COLLAPSED STATES"
                };
                p.draw_text(
                    heading,
                    Rect::new(28.0, y0 + 8.0, 320.0, 14.0),
                    label_style,
                    cap_col,
                    TextOptions::default(),
                )?;

                let collapsed_specs: [(&str, f32, IslandPaintInput<'_>); 5] = [
                    (
                        "idle capsule",
                        140.0,
                        IslandPaintInput {
                            view: IslandViewState {
                                kind: IslandViewKind::Date,
                                status: PlaybackState::Idle,
                            },
                            pill_geom: PillGeometry::for_view(IslandViewKind::Date, 38.0),
                            flat_top: true,
                            is_animating_size: false,
                            hover_backing_open: false,
                            short_date: "",
                            media: &idle_track,
                            cover_art: None,
                            display_position_ms: 0,
                            pomodoro: &focus_pom,
                            eq_elapsed_secs: None,
                            hovered_button: None,
                        },
                    ),
                    (
                        "playing",
                        202.0,
                        IslandPaintInput {
                            view: IslandViewState {
                                kind: IslandViewKind::Compact,
                                status: PlaybackState::Playing,
                            },
                            pill_geom: PillGeometry::for_view(IslandViewKind::Compact, 38.0),
                            flat_top: true,
                            is_animating_size: false,
                            hover_backing_open: false,
                            short_date: "Fri 11 Dec",
                            media: &playing_track,
                            cover_art: Some(&cover),
                            display_position_ms: 84_000,
                            pomodoro: &focus_pom,
                            eq_elapsed_secs: Some(0.35),
                            hovered_button: None,
                        },
                    ),
                    (
                        "paused (no art)",
                        202.0,
                        IslandPaintInput {
                            view: IslandViewState {
                                kind: IslandViewKind::Compact,
                                status: PlaybackState::Paused,
                            },
                            pill_geom: PillGeometry::for_view(IslandViewKind::Compact, 38.0),
                            flat_top: true,
                            is_animating_size: false,
                            hover_backing_open: false,
                            short_date: "Fri 11 Dec",
                            media: &paused_track,
                            cover_art: None,
                            display_position_ms: 112_000,
                            pomodoro: &focus_pom,
                            eq_elapsed_secs: None,
                            hovered_button: None,
                        },
                    ),
                    (
                        "focus timer",
                        202.0,
                        IslandPaintInput {
                            view: IslandViewState {
                                kind: IslandViewKind::Timer,
                                status: PlaybackState::Idle,
                            },
                            pill_geom: PillGeometry::for_view(IslandViewKind::Timer, 38.0),
                            flat_top: true,
                            is_animating_size: false,
                            hover_backing_open: false,
                            short_date: "Fri 11 Dec",
                            media: &idle_track,
                            cover_art: None,
                            display_position_ms: 0,
                            pomodoro: if row_idx == 0 {
                                &focus_pom
                            } else {
                                &long_break_pom
                            },
                            eq_elapsed_secs: None,
                            hovered_button: None,
                        },
                    ),
                    (
                        "eq pill",
                        76.0,
                        IslandPaintInput {
                            view: IslandViewState {
                                kind: IslandViewKind::Pill,
                                status: if row_idx == 0 {
                                    PlaybackState::Playing
                                } else {
                                    PlaybackState::Paused
                                },
                            },
                            pill_geom: PillGeometry::for_view(IslandViewKind::Pill, 38.0),
                            flat_top: true,
                            is_animating_size: false,
                            hover_backing_open: false,
                            short_date: "Fri 11 Dec",
                            media: &playing_track,
                            cover_art: None,
                            display_position_ms: 0,
                            pomodoro: &focus_pom,
                            eq_elapsed_secs: if row_idx == 0 { Some(0.4) } else { None },
                            hovered_button: None,
                        },
                    ),
                ];

                let mut cx = 24.0;
                for (cap, tile_w, input) in &collapsed_specs {
                    let tile = render_island_tile(theme, *tile_w, 38.0, input)?;
                    // Draw flush to the top edge of the sample cell (y0 + 24.0).
                    p.draw_line(Point::new(cx, y0 + 24.0), Point::new(cx + *tile_w, y0 + 24.0), 1.0, theme.palette.line)?;
                    p.draw_image(&tile, Rect::new(cx, y0 + 24.0, *tile_w, 38.0), 0.0)?;
                    p.draw_text(
                        cap,
                        Rect::new(cx + 6.0, y0 + 64.0, *tile_w - 6.0, 14.0),
                        label_style,
                        cap_col,
                        TextOptions::default(),
                    )?;
                    cx += *tile_w + 2.0;
                }
            }

            // --- Row 3: Island Panel 360x160 (Playing + Hover button highlight, Dark Glass & Light Glass) ---
            for (col_idx, (theme, bg, x0, heading)) in [
                (&dark_glass, rgb(0x2A, 0x2C, 0x30), 16.0f32, "HOVER · PLAYING · DARK GLASS"),
                (&light_glass, rgb(0xCE, 0xD1, 0xD6), 448.0f32, "HOVER · PLAYING · LIGHT GLASS"),
            ]
            .into_iter()
            .enumerate()
            {
                let cap_col = if col_idx == 0 {
                    label_dark_bg
                } else {
                    label_light_bg
                };
                p.fill_rounded_rect(Rect::new(x0, 228.0, 416.0, 208.0), 12.0, bg)?;
                p.draw_text(
                    heading,
                    Rect::new(x0 + 16.0, 238.0, 380.0, 14.0),
                    label_style,
                    cap_col,
                    TextOptions::default(),
                )?;
                let tile = render_island_tile(
                    theme,
                    380.0,
                    176.0,
                    &IslandPaintInput {
                        view: IslandViewState {
                            kind: IslandViewKind::Open,
                            status: PlaybackState::Playing,
                        },
                        pill_geom: PillGeometry::for_view(IslandViewKind::Open, 38.0),
                        flat_top: true,
                        is_animating_size: false,
                        hover_backing_open: false,
                        short_date: "Fri 11 Dec",
                        media: &playing_track,
                        cover_art: Some(&cover),
                        display_position_ms: 84_000,
                        pomodoro: &focus_pom,
                        eq_elapsed_secs: None,
                        hovered_button: Some(MediaAction::PlayPause),
                    },
                )?;
                p.draw_image(&tile, Rect::new(x0 + 18.0, 256.0, 380.0, 176.0), 0.0)?;
            }

            // --- Row 4: Hover Paused (disabled prev, no art, Dark Solid) & "nothing playing" (Light Solid) ---
            p.fill_rounded_rect(Rect::new(16.0, 448.0, 416.0, 208.0), 12.0, rgb(0x2A, 0x2C, 0x30))?;
            p.draw_text(
                "HOVER · PAUSED (PREV DISABLED, NO ART) · DARK SOLID",
                Rect::new(32.0, 458.0, 384.0, 14.0),
                label_style,
                label_dark_bg,
                TextOptions::default(),
            )?;
            let paused_hover = render_island_tile(
                &dark_solid,
                380.0,
                176.0,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Open,
                        status: PlaybackState::Paused,
                    },
                    pill_geom: PillGeometry::for_view(IslandViewKind::Open, 38.0),
                    flat_top: true,
                    is_animating_size: false,
                    hover_backing_open: false,
                    short_date: "Fri 11 Dec",
                    media: &paused_track,
                    cover_art: None,
                    display_position_ms: 112_000,
                    pomodoro: &focus_pom,
                    eq_elapsed_secs: None,
                    hovered_button: Some(MediaAction::Next),
                },
            )?;
            p.draw_image(&paused_hover, Rect::new(34.0, 476.0, 380.0, 176.0), 0.0)?;

            p.fill_rounded_rect(Rect::new(448.0, 448.0, 416.0, 208.0), 12.0, rgb(0xCE, 0xD1, 0xD6))?;
            p.draw_text(
                "HOVER · NOTHING PLAYING (LOCKED OPEN) · LIGHT SOLID",
                Rect::new(464.0, 458.0, 384.0, 14.0),
                label_style,
                label_light_bg,
                TextOptions::default(),
            )?;
            let nothing_hover = render_island_tile(
                &light_solid,
                380.0,
                176.0,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Open,
                        status: PlaybackState::Idle,
                    },
                    pill_geom: PillGeometry::for_view(IslandViewKind::Open, 38.0),
                    flat_top: true,
                    is_animating_size: false,
                    hover_backing_open: false,
                    short_date: "Fri 11 Dec",
                    media: &idle_track,
                    cover_art: None,
                    display_position_ms: 0,
                    pomodoro: &focus_pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
            )?;
            p.draw_image(&nothing_hover, Rect::new(466.0, 476.0, 380.0, 176.0), 0.0)?;

            // --- Row 5: Mid-transition spring frame ---
            p.fill_rounded_rect(Rect::new(16.0, 668.0, 848.0, 208.0), 12.0, rgb(0x2A, 0x2C, 0x30))?;
            p.draw_text(
                "SPRING MID-TRANSITION (COMPACT TO ISLAND PANEL)",
                Rect::new(32.0, 678.0, 600.0, 14.0),
                label_style,
                label_dark_bg,
                TextOptions::default(),
            )?;
            let mid_geom = PillGeometry::for_view(IslandViewKind::Compact, 38.0)
                .lerp(PillGeometry::for_view(IslandViewKind::Open, 38.0), crate::island::spring_progress(0.3));
            let mid_tile = render_island_tile(
                &dark_glass,
                380.0,
                176.0,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Open,
                        status: PlaybackState::Playing,
                    },
                    pill_geom: mid_geom,
                    flat_top: true,
                    is_animating_size: true,
                    hover_backing_open: false,
                    short_date: "Fri 11 Dec",
                    media: &playing_track,
                    cover_art: Some(&cover),
                    display_position_ms: 84_000,
                    pomodoro: &focus_pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
            )?;
            p.draw_image(&mid_tile, Rect::new(250.0, 696.0, 380.0, 176.0), 0.0)?;

            Ok(())
        },
    )?;

    Ok(out_path)
}

/// Renders the S3 Island notch gallery across all four Ink theme combinations
/// (Dark Glass, Light Glass, Dark Solid, Light Solid): idle capsule (64x18), Music pill (190x28),
/// and Music panel (360x160).
fn draw_island_notch_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    let sheet_w = 880.0;
    let sheet_h = 592.0;
    let out_path = gallery_dir().join(filename);
    let cover = sample_cover_art();
    let idle_track = idle_media_payload();
    let playing_track = MediaPayload {
        status: PlaybackState::Playing,
        title: "Chiều Hôm Ấy — Acoustic Live".to_string(),
        artist: "JayKii".to_string(),
        app_name: "YouTube Music".to_string(),
        source_app_id: "MSEdge".to_string(),
        position_ms: 84_000,
        duration_ms: 225_000,
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: true,
            can_play_pause: true,
            can_next: true,
            can_seek: false,
        },
        art_revision: 1,
        cover_art: None,
    };
    let focus_pom = PomodoroPayload {
        phase: PomodoroPhase::Focus,
        round: 2,
        total_rounds: 4,
        status: PomodoroStatus::Running,
        remaining_ms: (24 * 60 + 18) * 1000,
        phase_duration_ms: 25 * 60 * 1000,
        show_in_island: true,
        island_visible: true,
    };

    let render_tile = |theme: &Theme, stage_w: f32, stage_h: f32, input: &IslandPaintInput<'_>| -> Result<ImageData> {
        let mut surf = DibSurface::new(gfx.clone(), stage_w, stage_h, dpi)?;
        surf.render(crate::ui::tokens::TRANSPARENT, |bp| {
            paint_island_scene(bp, theme, Size::new(stage_w, stage_h), input, None)
        })?;
        Ok(ImageData {
            width: surf.width_px() as u32,
            height: surf.height_px() as u32,
            pbgra: surf.pixels_pbgra().to_vec(),
        })
    };

    let quads = [
        ("DARK · GLASS", Theme::new(ColorMode::Dark, Material::Glass, 38), rgb(0x2A, 0x2C, 0x30), rgb(0xD4, 0xD4, 0xCE), 16.0f32, 38.0f32),
        ("LIGHT · GLASS", Theme::new(ColorMode::Light, Material::Glass, 38), rgb(0xCE, 0xD1, 0xD6), rgb(0x2B, 0x2B, 0x29), 448.0f32, 38.0f32),
        ("DARK · SOLID", Theme::new(ColorMode::Dark, Material::Solid, 38), rgb(0x2A, 0x2C, 0x30), rgb(0xD4, 0xD4, 0xCE), 16.0f32, 314.0f32),
        ("LIGHT · SOLID", Theme::new(ColorMode::Light, Material::Solid, 38), rgb(0xCE, 0xD1, 0xD6), rgb(0x2B, 0x2B, 0x29), 448.0f32, 314.0f32),
    ];

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            let label_style = quads[0].1.text.widget_mono_detail;
            p.draw_text(
                &format!("ISLAND NOTCH GALLERY (IDLE CAPSULE · MUSIC · PANEL) · {}% ({dpi} DPI)", dpi * 100 / 96),
                Rect::new(16.0, 12.0, 848.0, 18.0),
                label_style,
                rgb(0xD4, 0xD4, 0xCE),
                TextOptions::default(),
            )?;

            for (title, theme, bg, cap_col, x0, y0) in &quads {
                p.fill_rounded_rect(Rect::new(*x0, *y0, 416.0, 264.0), 12.0, *bg)?;
                p.draw_text(title, Rect::new(x0 + 16.0, y0 + 8.0, 380.0, 14.0), label_style, *cap_col, TextOptions::default())?;

                // Top-edge notch strip (flush to y0 + 26.0): idle capsule (64x18), hovered date pill (128x28), Music pill (190x28).
                let row1_y = y0 + 26.0;
                p.draw_line(Point::new(x0 + 12.0, row1_y), Point::new(x0 + 404.0, row1_y), 1.0, theme.palette.line)?;
                let idle_tile = render_tile(
                    theme,
                    72.0,
                    32.0,
                    &IslandPaintInput {
                        view: IslandViewState { kind: IslandViewKind::Date, status: PlaybackState::Idle },
                        pill_geom: PillGeometry::for_view(IslandViewKind::Date, 38.0),
                        flat_top: true,
                        is_animating_size: false,
                        hover_backing_open: false,
                        short_date: "Wed 16 Dec",
                        media: &idle_track,
                        cover_art: None,
                        display_position_ms: 0,
                        pomodoro: &focus_pom,
                        eq_elapsed_secs: None,
                        hovered_button: None,
                    },
                )?;
                let date_hover_tile = render_tile(
                    theme,
                    132.0,
                    32.0,
                    &IslandPaintInput {
                        view: IslandViewState { kind: IslandViewKind::DateExpanded, status: PlaybackState::Idle },
                        pill_geom: PillGeometry::for_view(IslandViewKind::DateExpanded, 38.0),
                        flat_top: true,
                        is_animating_size: false,
                        hover_backing_open: false,
                        short_date: "Wed 16 Dec",
                        media: &idle_track,
                        cover_art: None,
                        display_position_ms: 0,
                        pomodoro: &focus_pom,
                        eq_elapsed_secs: None,
                        hovered_button: None,
                    },
                )?;
                let music_tile = render_tile(
                    theme,
                    196.0,
                    32.0,
                    &IslandPaintInput {
                        view: IslandViewState { kind: IslandViewKind::Compact, status: PlaybackState::Playing },
                        pill_geom: PillGeometry::for_view(IslandViewKind::Compact, 38.0),
                        flat_top: true,
                        is_animating_size: false,
                        hover_backing_open: false,
                        short_date: "Wed 16 Dec",
                        media: &playing_track,
                        cover_art: Some(&cover),
                        display_position_ms: 84_000,
                        pomodoro: &focus_pom,
                        eq_elapsed_secs: Some(0.35),
                        hovered_button: None,
                    },
                )?;
                // Music card flush to top edge of its cell (y0 + 72.0).
                let row2_y = y0 + 72.0;
                p.draw_line(Point::new(x0 + 18.0, row2_y), Point::new(x0 + 398.0, row2_y), 1.0, theme.palette.line)?;
                let panel_tile = render_tile(
                    theme,
                    380.0,
                    176.0,
                    &IslandPaintInput {
                        view: IslandViewState { kind: IslandViewKind::Open, status: PlaybackState::Playing },
                        pill_geom: PillGeometry::for_view(IslandViewKind::Open, 38.0),
                        flat_top: true,
                        is_animating_size: false,
                        hover_backing_open: false,
                        short_date: "Wed 16 Dec",
                        media: &playing_track,
                        cover_art: Some(&cover),
                        display_position_ms: 84_000,
                        pomodoro: &focus_pom,
                        eq_elapsed_secs: None,
                        hovered_button: Some(MediaAction::PlayPause),
                    },
                )?;
                p.draw_image(&idle_tile, Rect::new(x0 + 8.0, row1_y, 72.0, 32.0), 0.0)?;
                p.draw_image(&date_hover_tile, Rect::new(x0 + 82.0, row1_y, 132.0, 32.0), 0.0)?;
                p.draw_image(&music_tile, Rect::new(x0 + 216.0, row1_y, 196.0, 32.0), 0.0)?;
                p.draw_image(&panel_tile, Rect::new(x0 + 18.0, row2_y, 380.0, 176.0), 0.0)?;
            }
            Ok(())
        },
    )?;

    Ok(out_path)
}

fn draw_widgets_states_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    let sheet_w = 1068.0;
    let sheet_h = 1300.0;
    let out_path = gallery_dir().join(filename);

    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);

    let gib: u64 = 1024 * 1024 * 1024;
    let sys_active = SystemStatsPayload {
        cpu_percent: Some(38),
        ram_used_bytes: (18.4 * gib as f64).round() as u64,
        ram_total_bytes: 32 * gib,
        ram_percent: 58,
        ram_standby_bytes: Some(8 * gib),
        cpu_history: vec![12, 16, 19, 58, 38, 44, 27, 11, 16, 9, 13, 35, 25, 21, 28, 40, 81, 42,
            35, 68, 36, 33, 16, 10, 15, 27, 33, 24, 39, 38],
    };
    let sys_initial = SystemStatsPayload::default();
    let sys_high = SystemStatsPayload {
        cpu_percent: Some(92),
        ram_used_bytes: (28.6 * gib as f64).round() as u64,
        ram_total_bytes: 32 * gib,
        ram_percent: 89,
        ram_standby_bytes: Some(2 * gib),
        cpu_history: vec![63, 71, 86, 60, 84, 81, 92, 73, 86, 77, 84, 92],
    };

    let bat_four = BatteriesPayload {
        devices: vec![
            BatteryEntry {
                id: "this-pc".into(),
                name: "This PC".into(),
                kind: BatteryDeviceKind::Pc,
                percent: Some(100),
                charging: false,
                pc_power: Some(crate::batteries::PcPowerDetail { ac_connected: Some(true), remaining_secs: None }),
            },
            BatteryEntry {
                id: "bt:1".into(),
                name: "WH-1000XM5".into(),
                kind: BatteryDeviceKind::Headphones,
                percent: Some(62),
                charging: false,
                pc_power: None,
            },
            BatteryEntry {
                id: "bt:2".into(),
                name: "MX Master 3S".into(),
                kind: BatteryDeviceKind::Mouse,
                percent: Some(16),
                charging: false,
                pc_power: None,
            },
            BatteryEntry {
                id: "bt:3".into(),
                name: "Keychron Q1 Pro".into(),
                kind: BatteryDeviceKind::Keyboard,
                percent: Some(100),
                charging: false,
                pc_power: None,
            },
        ],
    };
    let bat_six = BatteriesPayload {
        devices: vec![
            BatteryEntry {
                id: "this-pc".into(),
                name: "This PC".into(),
                kind: BatteryDeviceKind::Pc,
                percent: Some(14),
                charging: false,
                pc_power: Some(crate::batteries::PcPowerDetail { ac_connected: Some(false), remaining_secs: Some(2460) }),
            },
            BatteryEntry {
                id: "bt:1".into(),
                name: "Sony Speaker".into(),
                kind: BatteryDeviceKind::Speaker,
                percent: Some(75),
                charging: false,
                pc_power: None,
            },
            BatteryEntry {
                id: "bt:2".into(),
                name: "DualSense".into(),
                kind: BatteryDeviceKind::Gamepad,
                percent: Some(19),
                charging: false,
                pc_power: None,
            },
            BatteryEntry {
                id: "bt:3".into(),
                name: "Pixel 9".into(),
                kind: BatteryDeviceKind::Phone,
                percent: Some(52),
                charging: false,
                pc_power: None,
            },
            BatteryEntry {
                id: "bt:4".into(),
                name: "AirPods Pro".into(),
                kind: BatteryDeviceKind::Headphones,
                percent: Some(88),
                charging: false,
                pc_power: None,
            },
            BatteryEntry {
                id: "bt:5".into(),
                name: "BT Stylus".into(),
                kind: BatteryDeviceKind::Bluetooth,
                percent: Some(40),
                charging: false,
                pc_power: None,
            },
        ],
    };
    let mut bat_plugged = BatteriesPayload::default();
    bat_plugged.devices[0].pc_power = Some(crate::batteries::PcPowerDetail {
        ac_connected: Some(true), remaining_secs: None,
    });
    let forecast = [
        Some(crate::weather::HourlyForecast { temperature: 32, icon: WeatherIcon::PartlyCloudyDay }),
        Some(crate::weather::HourlyForecast { temperature: 30, icon: WeatherIcon::Cloudy }),
        Some(crate::weather::HourlyForecast { temperature: 27, icon: WeatherIcon::ClearNight }),
    ];

    let wx_ready = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("Ho Chi Minh City".into()),
        units: WeatherUnits::Celsius,
        offline: false,
        reading: Some(WeatherReading {
            city: "Ho Chi Minh City".into(),
            temperature: 31,
            high: Some(34),
            low: Some(26),
            units: WeatherUnits::Celsius,
            weather_code: 2,
            condition: "Partly cloudy".into(),
            icon: WeatherIcon::PartlyCloudyDay,
            updated_at: "14:28".into(),
            forecast,
            feels_like: None,
            days: [None; 4],
        }),
    };
    let wx_offline = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("Hà Nội".into()),
        units: WeatherUnits::Celsius,
        offline: true,
        reading: Some(WeatherReading {
            city: "Hà Nội".into(),
            temperature: 22,
            high: Some(25),
            low: Some(19),
            units: WeatherUnits::Celsius,
            weather_code: 61,
            condition: "Light rain".into(),
            icon: WeatherIcon::Rain,
            updated_at: "14:30".into(),
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
        }),
    };
    let wx_loading = WeatherPayload {
        status: WeatherStatus::Loading,
        configured_city: Some("Đà Nẵng".into()),
        units: WeatherUnits::Celsius,
        offline: false,
        reading: None,
    };
    let wx_no_city = WeatherPayload::default();
    let wx_snow = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("Reykjavík".into()),
        units: WeatherUnits::Celsius,
        offline: false,
        reading: Some(WeatherReading {
            city: "Reykjavík".into(),
            temperature: -4,
            high: Some(-1),
            low: Some(-8),
            units: WeatherUnits::Celsius,
            weather_code: 85,
            condition: "Snow showers".into(),
            icon: WeatherIcon::Snow,
            updated_at: "09:10".into(),
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
        }),
    };
    let wx_unavail = WeatherPayload {
        status: WeatherStatus::Unavailable,
        configured_city: Some("Ho Chi Minh City".into()),
        units: WeatherUnits::Celsius,
        offline: true,
        reading: None,
    };
    let wx_night_no_footer = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("Tokyo".into()),
        units: WeatherUnits::Celsius,
        offline: false,
        reading: Some(WeatherReading {
            city: "Tokyo".into(),
            temperature: 18,
            high: None,
            low: None,
            units: WeatherUnits::Celsius,
            weather_code: 0,
            condition: "Clear".into(),
            icon: WeatherIcon::ClearNight,
            updated_at: "22:00".into(),
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
        }),
    };
    let wx_storm_offline = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("London".into()),
        units: WeatherUnits::Celsius,
        offline: true,
        reading: Some(WeatherReading {
            city: "London".into(),
            temperature: 14,
            high: Some(16),
            low: Some(9),
            units: WeatherUnits::Celsius,
            weather_code: 95,
            condition: "Thunderstorm".into(),
            icon: WeatherIcon::Thunderstorm,
            updated_at: "08:15".into(),
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
        }),
    };
    let wx_fog = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("San Francisco".into()),
        units: WeatherUnits::Fahrenheit,
        offline: false,
        reading: Some(WeatherReading {
            city: "San Francisco".into(),
            temperature: 59,
            high: Some(64),
            low: Some(52),
            units: WeatherUnits::Fahrenheit,
            weather_code: 45,
            condition: "Fog".into(),
            icon: WeatherIcon::Fog,
            updated_at: "07:45".into(),
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
        }),
    };

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            let label_style = dark_glass.text.widget_mono_detail;
            let dark_label = rgb(0xD4, 0xD4, 0xCE);
            let light_label = rgb(0x2B, 0x2B, 0x29);
            let dark_bg = rgb(0x2A, 0x2C, 0x30);
            let light_bg = rgb(0xCE, 0xD1, 0xD6);

            p.draw_text(
                &format!(
                    "NATIVE DESKTOP WIDGETS GALLERY (CLOCK · SYSTEM · BATTERIES · WEATHER) · {}% ({dpi} DPI)",
                    dpi * 100 / 96
                ),
                Rect::new(16.0, 12.0, 1036.0, 18.0),
                label_style,
                dark_label,
                TextOptions::default(),
            )?;

            // --- Column 0: DARK · GLASS ---
            p.fill_rounded_rect(Rect::new(16.0, 38.0, 336.0, 1246.0), 12.0, dark_bg)?;
            p.draw_text("DARK · GLASS", Rect::new(24.0, 46.0, 320.0, 16.0), label_style, dark_label, TextOptions::default())?;
            let mut y = 68.0;
            y += paint_clock_card(p, &dark_glass, Point::new(24.0, y), "12:59 PM", "Friday, 11 December")?.height + 14.0;
            y += paint_system_card(p, &dark_glass, Point::new(24.0, y), &sys_active)?.height + 14.0;
            y += paint_batteries_card(p, &dark_glass, Point::new(24.0, y), &bat_four)?.height + 14.0;
            y += paint_weather_card(p, &dark_glass, Point::new(24.0, y), &wx_ready)?.height + 14.0;
            y += paint_weather_card(p, &dark_glass, Point::new(24.0, y), &wx_offline)?.height + 14.0;
            y += paint_weather_card(p, &dark_glass, Point::new(24.0, y), &wx_loading)?.height + 14.0;
            paint_weather_card(p, &dark_glass, Point::new(24.0, y), &wx_no_city)?;

            // --- Column 1: LIGHT · GLASS ---
            p.fill_rounded_rect(Rect::new(366.0, 38.0, 336.0, 1246.0), 12.0, light_bg)?;
            p.draw_text("LIGHT · GLASS", Rect::new(374.0, 46.0, 320.0, 16.0), label_style, light_label, TextOptions::default())?;
            let mut y = 68.0;
            y += paint_clock_card(p, &light_glass, Point::new(374.0, y), "00:05", "Wednesday, 30 September")?.height + 14.0;
            y += paint_system_card(p, &light_glass, Point::new(374.0, y), &sys_initial)?.height + 14.0;
            y += paint_batteries_card(p, &light_glass, Point::new(374.0, y), &bat_six)?.height + 14.0;
            y += paint_weather_card(p, &light_glass, Point::new(374.0, y), &wx_snow)?.height + 14.0;
            y += paint_weather_card(p, &light_glass, Point::new(374.0, y), &wx_unavail)?.height + 14.0;
            paint_weather_card(p, &light_glass, Point::new(374.0, y), &wx_night_no_footer)?;

            // --- Column 2 Top: DARK · SOLID ---
            p.fill_rounded_rect(Rect::new(716.0, 38.0, 336.0, 498.0), 12.0, dark_bg)?;
            p.draw_text("DARK · SOLID", Rect::new(724.0, 46.0, 320.0, 16.0), label_style, dark_label, TextOptions::default())?;
            let mut y = 68.0;
            y += paint_clock_card(p, &dark_solid, Point::new(724.0, y), "23:59", "Sunday, 1 January")?.height + 14.0;
            y += paint_system_card(p, &dark_solid, Point::new(724.0, y), &sys_high)?.height + 14.0;
            paint_batteries_card(p, &dark_solid, Point::new(724.0, y), &bat_plugged)?;

            // --- Column 2 Bottom: LIGHT · SOLID ---
            p.fill_rounded_rect(Rect::new(716.0, 550.0, 336.0, 734.0), 12.0, light_bg)?;
            p.draw_text("LIGHT · SOLID", Rect::new(724.0, 558.0, 320.0, 16.0), label_style, light_label, TextOptions::default())?;
            let mut y = 580.0;
            y += paint_weather_card(p, &light_solid, Point::new(724.0, y), &wx_storm_offline)?.height + 14.0;
            y += paint_weather_card(p, &light_solid, Point::new(724.0, y), &wx_fog)?.height + 14.0;

            // Compact card showcasing all 10 weather line icons in 2 rows of 5
            let icons_card = Rect::new(724.0, y, spacing::WIDGET_W, 128.0);
            p.fill_and_stroke_rounded_rect(
                icons_card,
                radii::WIDGET_CARD,
                light_solid.palette.surface(),
                light_solid.palette.line,
            )?;
            let all_wx_icons = [
                WeatherIcon::ClearDay,
                WeatherIcon::ClearNight,
                WeatherIcon::PartlyCloudyDay,
                WeatherIcon::PartlyCloudyNight,
                WeatherIcon::Cloudy,
                WeatherIcon::Fog,
                WeatherIcon::Drizzle,
                WeatherIcon::Rain,
                WeatherIcon::Snow,
                WeatherIcon::Thunderstorm,
            ];
            for (i, icon) in all_wx_icons.iter().enumerate() {
                let col = (i % 5) as f32;
                let row = (i / 5) as f32;
                let ix = icons_card.x + 24.0 + col * 58.0;
                let iy = icons_card.y + 18.0 + row * 48.0;
                p.draw_icon(
                    weather_icon_glyph(*icon),
                    Rect::new(ix, iy, 40.0, 40.0),
                    light_solid.palette.ink,
                )?;
            }

            Ok(())
        },
    )?;

    Ok(out_path)
}

fn draw_widgets2_states_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    let sheet_w = 736.0;
    let sheet_h = 872.0;
    let out_path = gallery_dir().join(filename);
    let cover = sample_cover_art();

    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);

    // Now Playing states
    let np_playing = MediaPayload {
        status: PlaybackState::Playing,
        title: "Chiều Hôm Ấy — Acoustic Live".into(),
        artist: "JayKii".into(),
        app_name: "YouTube Music".into(),
        source_app_id: "MSEdge".into(),
        position_ms: 84_000,
        duration_ms: 225_000,
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: true,
            can_play_pause: true,
            can_next: true,
            can_seek: false,
        },
        art_revision: 1,
        cover_art: None,
    };
    let np_paused_no_art = MediaPayload {
        status: PlaybackState::Paused,
        title: "Midnight Rain — Extended Acoustic Live Version".into(),
        artist: "Very Long Artist Name".into(),
        app_name: "Spotify".into(),
        source_app_id: "Spotify".into(),
        position_ms: 112_000,
        duration_ms: 198_000,
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: false,
            can_play_pause: true,
            can_next: true,
            can_seek: false,
        },
        art_revision: 2,
        cover_art: None,
    };
    let np_hours = MediaPayload {
        status: PlaybackState::Playing,
        title: "Late Night Mixtape Vol. 4".into(),
        artist: String::new(),
        app_name: "Spotify".into(),
        source_app_id: "Spotify".into(),
        position_ms: 3_725_000, // 1:02:05
        duration_ms: 6_300_000, // 1:45:00
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: true,
            can_play_pause: true,
            can_next: false,
            can_seek: false,
        },
        art_revision: 3,
        cover_art: None,
    };
    let np_unknown_dur_disabled = MediaPayload {
        status: PlaybackState::Paused,
        title: "Podcasts".into(),
        artist: String::new(),
        app_name: String::new(),
        source_app_id: "Podcasts".into(),
        position_ms: 42_000,
        duration_ms: 0,
        playback_rate: 1.0,
        controls: MediaControls {
            can_previous: false,
            can_play_pause: false,
            can_next: false,
            can_seek: false,
        },
        art_revision: 4,
        cover_art: None,
    };

    // Focus timer states
    let pom_focus_idle = PomodoroPayload {
        phase: PomodoroPhase::Focus,
        round: 1,
        total_rounds: 4,
        status: PomodoroStatus::Idle,
        remaining_ms: 25 * 60 * 1000,
        phase_duration_ms: 25 * 60 * 1000,
        show_in_island: true,
        island_visible: false,
    };
    let pom_focus_running = PomodoroPayload {
        phase: PomodoroPhase::Focus,
        round: 2,
        total_rounds: 4,
        status: PomodoroStatus::Running,
        remaining_ms: (18 * 60 + 42) * 1000,
        phase_duration_ms: 25 * 60 * 1000,
        show_in_island: true,
        island_visible: true,
    };
    let pom_break_paused = PomodoroPayload {
        phase: PomodoroPhase::Break,
        round: 2,
        total_rounds: 4,
        status: PomodoroStatus::Paused,
        remaining_ms: (3 * 60 + 15) * 1000,
        phase_duration_ms: 5 * 60 * 1000,
        show_in_island: true,
        island_visible: false,
    };
    let pom_long_break_finished = PomodoroPayload {
        phase: PomodoroPhase::LongBreak,
        round: 4,
        total_rounds: 4,
        status: PomodoroStatus::Finished,
        remaining_ms: 15 * 60 * 1000,
        phase_duration_ms: 15 * 60 * 1000,
        show_in_island: true,
        island_visible: true,
    };

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            let label_style = dark_glass.text.widget_mono_detail;
            let dark_label = rgb(0xD4, 0xD4, 0xCE);
            let light_label = rgb(0x2B, 0x2B, 0x29);
            let dark_bg = rgb(0x2A, 0x2C, 0x30);
            let light_bg = rgb(0xCE, 0xD1, 0xD6);

            p.draw_text(
                &format!(
                    "NATIVE DESKTOP WIDGETS 2 GALLERY (NOW PLAYING · FOCUS TIMER) · {}% ({dpi} DPI)",
                    dpi * 100 / 96
                ),
                Rect::new(16.0, 12.0, 704.0, 18.0),
                label_style,
                dark_label,
                TextOptions::default(),
            )?;

            let quadrants = [
                (
                    16.0f32,
                    38.0f32,
                    &dark_glass,
                    dark_bg,
                    dark_label,
                    "DARK · GLASS — PLAYING / FOCUS IDLE",
                    NowPlayingPaintInput {
                        media: &np_playing,
                        cover_art: Some(&cover),
                        display_position_ms: np_playing.position_ms,
                        hovered_button: Some(MediaAction::PlayPause),
                    },
                    &pom_focus_idle,
                    None,
                ),
                (
                    376.0f32,
                    38.0f32,
                    &light_glass,
                    light_bg,
                    light_label,
                    "LIGHT · GLASS — PAUSED NO ART / RUNNING",
                    NowPlayingPaintInput {
                        media: &np_paused_no_art,
                        cover_art: None,
                        display_position_ms: np_paused_no_art.position_ms,
                        hovered_button: Some(MediaAction::Next),
                    },
                    &pom_focus_running,
                    Some(PomodoroButton::Toggle),
                ),
                (
                    16.0f32,
                    454.0f32,
                    &dark_solid,
                    dark_bg,
                    dark_label,
                    "DARK · SOLID — HOURS NEXT-OFF / BREAK PAUSED",
                    NowPlayingPaintInput {
                        media: &np_hours,
                        cover_art: Some(&cover),
                        display_position_ms: np_hours.position_ms,
                        hovered_button: Some(MediaAction::Previous),
                    },
                    &pom_break_paused,
                    Some(PomodoroButton::Reset),
                ),
                (
                    376.0f32,
                    454.0f32,
                    &light_solid,
                    light_bg,
                    light_label,
                    "LIGHT · SOLID — ALL DISABLED / LONG BREAK",
                    NowPlayingPaintInput {
                        media: &np_unknown_dur_disabled,
                        cover_art: None,
                        display_position_ms: np_unknown_dur_disabled.position_ms,
                        hovered_button: None,
                    },
                    &pom_long_break_finished,
                    Some(PomodoroButton::Skip),
                ),
            ];

            for (px, py, theme, bg, lbl_col, heading, np_input, pom_payload, pom_hover) in
                quadrants
            {
                p.fill_rounded_rect(Rect::new(px, py, 344.0, 400.0), 12.0, bg)?;
                p.draw_text(
                    heading,
                    Rect::new(px + 12.0, py + 8.0, 320.0, 16.0),
                    label_style,
                    lbl_col,
                    TextOptions::default(),
                )?;
                let mut cy = py + 32.0;
                cy += paint_now_playing_card(p, theme, Point::new(px + 12.0, cy), &np_input)?.height
                    + 14.0;
                paint_pomodoro_card(p, theme, Point::new(px + 12.0, cy), pom_payload, pom_hover)?;
            }

            Ok(())
        },
    )?;

    Ok(out_path)
}

fn gallery_notes(items: &[(&str, bool)], available: bool, max_items: usize) -> NotesPayload {
    let items: Vec<NoteItem> = items
        .iter()
        .enumerate()
        .map(|(i, (text, done))| NoteItem {
            id: format!("n{i}"),
            text: (*text).to_string(),
            done: *done,
        })
        .collect();
    NotesPayload {
        available,
        open_count: items.iter().filter(|i| !i.done).count(),
        items,
        max_items,
        max_text_chars: MAX_NOTE_TEXT_CHARS,
    }
}

/// Notes card states: empty, few rows with done rows and a hovered remove button, a scrolled
/// list past 6 rows, the focused field with a save hint, the limit placeholder and unavailable.
fn draw_notes_states_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    let out_path = gallery_dir().join(filename);
    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);

    let empty = gallery_notes(&[], true, MAX_NOTES_ITEMS);
    let few = gallery_notes(
        &[
            ("Mua cà phê sữa đá", false),
            ("Gửi báo cáo tuần cho anh Tuấn", true),
            ("<img src=x onerror=alert(1)> stays plain text", false),
        ],
        true,
        MAX_NOTES_ITEMS,
    );
    let many_texts = [
        ("Đặt vé tàu Hà Nội – Huế", true),
        ("Trả tiền điện tháng 12", true),
        ("Gọi thợ sửa máy lạnh", false),
        ("Đọc xong chương 4", false),
        ("Review PR native Notes card", false),
        ("Mua quà sinh nhật cho mẹ, nhớ gói giấy màu đỏ và viết thiệp thật dài", false),
        ("Dọn dẹp thư mục Downloads", true),
        ("Đi chợ: rau muống, cá, trứng", false),
        ("Lên lịch họp nhóm thứ Hai", false),
    ];
    let many = gallery_notes(&many_texts, true, MAX_NOTES_ITEMS);
    let focused = gallery_notes(&[("Học từ vựng tiếng Anh", false), ("Chạy bộ 5 km", true)], true, MAX_NOTES_ITEMS);
    let at_limit = gallery_notes(&[("Một", false), ("Hai", true), ("Ba", false)], true, 3);
    let unavailable = gallery_notes(&[], false, MAX_NOTES_ITEMS);

    let view = |payload, scroll, hovered, field_focused, field_empty, hint| NotesCardView {
        payload,
        scroll,
        hovered,
        field_focused,
        field_empty,
        hint,
        size: None,
    };
    let left = [
        ("EMPTY", view(&empty, 0.0, None, false, true, None)),
        ("FEW ROWS · DONE · HOVER REMOVE", view(&few, 0.0, Some(NotesHit::Remove(2)), false, true, None)),
        ("9 ROWS · SCROLLED 40PX", view(&many, 40.0, Some(NotesHit::Toggle(4)), false, true, None)),
    ];
    let right = [
        ("FIELD FOCUSED · SAVE HINT", view(&focused, 0.0, None, true, true, Some(NotesHint::SaveFailed))),
        ("AT LIMIT (3) · HOVER ROW", view(&at_limit, 0.0, Some(NotesHit::Toggle(1)), false, true, None)),
        ("UNAVAILABLE", view(&unavailable, 0.0, None, false, true, None)),
    ];
    let column_h = |col: &[(&str, NotesCardView<'_>)]| -> f32 {
        col.iter()
            .map(|(_, v)| 18.0 + notes_card_height(v.payload, v.hint.is_some()) + 12.0)
            .sum::<f32>()
    };
    let sheet_w = 736.0;
    let sheet_h = 36.0 + 12.0 + column_h(&left).max(column_h(&right)) + 16.0;
    // 125% PNG height must be a whole pixel count.
    let sheet_h = (sheet_h / 4.0).ceil() * 4.0;

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x1E, 0x20, 0x24),
        &out_path,
        |p| {
            let label_style = dark_glass.text.widget_mono_detail;
            let dark_label = rgb(0xD4, 0xD4, 0xCE);
            let light_label = rgb(0x2B, 0x2B, 0x29);
            p.draw_text(
                &format!("NATIVE NOTES CARD GALLERY · {}% ({dpi} DPI)", dpi * 100 / 96),
                Rect::new(16.0, 12.0, 704.0, 18.0),
                label_style,
                dark_label,
                TextOptions::default(),
            )?;
            for (x, theme, bg, label_color, col) in [
                (16.0f32, &dark_glass, rgb(0x2A, 0x2C, 0x30), dark_label, &left),
                (376.0f32, &light_solid, rgb(0xCE, 0xD1, 0xD6), light_label, &right),
            ] {
                p.fill_rounded_rect(Rect::new(x, 36.0, 344.0, sheet_h - 52.0), 12.0, bg)?;
                let mut y = 44.0;
                for (heading, v) in col.iter() {
                    p.draw_text(
                        heading,
                        Rect::new(x + 12.0, y, 320.0, 16.0),
                        label_style,
                        label_color,
                        TextOptions::default(),
                    )?;
                    y += 18.0;
                    y += paint_notes_card(p, theme, Point::new(x + 12.0, y), v)?.height + 12.0;
                }
            }
            Ok(())
        },
    )?;
    Ok(out_path)
}

/// Edit Widgets mode: dashed accent border, bottom-right grip, a card at the 100% and 125% steps,
/// a freely resized Notes card and the Done button.
fn draw_edit_mode_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    use crate::ui::widgets::{clock_card_height, paint_edit_overlay};
    let out_path = gallery_dir().join(filename);
    let theme = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let notes = gallery_notes(
        &[
            ("Đặt vé tàu Hà Nội – Huế", true),
            ("Gọi thợ sửa máy lạnh", false),
            ("Review PR Edit Widgets mode", false),
            ("Đọc xong chương 4", false),
            ("Dọn dẹp thư mục Downloads", true),
            ("Đi chợ: rau muống, cá, trứng", false),
            ("Lên lịch họp nhóm thứ Hai", false),
        ],
        true,
        MAX_NOTES_ITEMS,
    );
    let notes_size = Size::new(424.0, 248.0);
    let clock_h = clock_card_height();
    let sheet_w = 800.0;
    let row1_y = 36.0 + 18.0 + 28.0 + 16.0;
    let row2_y = row1_y + 18.0 + clock_h * 1.25 + 16.0;
    let sheet_h = ((row2_y + 18.0 + notes_size.height + 16.0) / 4.0).ceil() * 4.0;

    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(0x2A, 0x2C, 0x30),
        &out_path,
        |p| {
            let label_style = theme.text.widget_mono_detail;
            let label = rgb(0xD4, 0xD4, 0xCE);
            let heading = |text: &str, x: f32, y: f32| {
                p.draw_text(text, Rect::new(x, y, 420.0, 16.0), label_style, label, TextOptions::default())
            };
            heading(
                &format!("EDIT WIDGETS MODE · {}% ({dpi} DPI)", dpi * 100 / 96),
                16.0,
                12.0,
            )?;
            heading("DONE BUTTON (TOP OF WORK AREA) · HOVER", 16.0, 36.0)?;
            p.with_offset_scale(Point::new(16.0, 54.0), 1.0, |p| {
                crate::edit_mode::paint_done_button(p, &theme, false)
            })?;
            p.with_offset_scale(Point::new(96.0, 54.0), 1.0, |p| {
                crate::edit_mode::paint_done_button(p, &theme, true)
            })?;

            for (x, step) in [(16.0f32, 1.0f32), (360.0, 1.25)] {
                heading(&format!("CLOCK · SCALE {}%", (step * 100.0) as u32), x, row1_y)?;
                p.with_offset_scale(Point::new(x, row1_y + 18.0), step, |p| {
                    let size = paint_clock_card(p, &theme, Point::default(), "14:28", "Saturday, 12 December")?;
                    paint_edit_overlay(p, &theme, size)
                })?;
            }

            heading("NOTES · FREE SIZE 424 × 248 (8PX GRID)", 16.0, row2_y)?;
            p.with_offset_scale(Point::new(16.0, row2_y + 18.0), 1.0, |p| {
                let view = NotesCardView {
                    payload: &notes,
                    scroll: 0.0,
                    hovered: None,
                    field_focused: false,
                    field_empty: true,
                    hint: None,
                    size: Some(notes_size),
                };
                let size = paint_notes_card(p, &theme, Point::default(), &view)?;
                paint_edit_overlay(p, &theme, size)
            })?;
            Ok(())
        },
    )?;
    Ok(out_path)
}

fn draw_zen_rail_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::bar::paint_bar_scene_with_chips;
    use crate::config::LayoutMode;
    use crate::rail::{chip_content, paint_card, RailChip};
    let out_path = gallery_dir().join(filename);
    let mut cfg = MarginConfig::default();
    cfg.widgets.layout_mode = LayoutMode::ZenRail;
    let weather = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: Some("Hà Nội".into()),
        reading: Some(WeatherReading {
            city: "Hà Nội".into(),
            temperature: 31,
            high: Some(33),
            low: Some(26),
            units: WeatherUnits::Celsius,
            weather_code: 2,
            condition: "Partly cloudy".into(),
            icon: WeatherIcon::PartlyCloudyDay,
            updated_at: "14:20".into(),
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
        }),
        ..WeatherPayload::default()
    };
    let stats = SystemStatsPayload {
        cpu_percent: Some(12),
        ram_used_bytes: 13 << 30,
        ram_total_bytes: 32 << 30,
        ram_percent: 41,
        ..SystemStatsPayload::default()
    };
    let bats = |percent: Option<u8>| BatteriesPayload {
        devices: vec![BatteryEntry {
            id: "pc".into(),
            name: "This PC".into(),
            kind: BatteryDeviceKind::Pc,
            percent,
            charging: false,
            pc_power: None,
        }],
    };
    let with_battery = bats(Some(84));
    let desktop = bats(None);
    let chips_for = |b: &BatteriesPayload| -> Vec<(RailChip, crate::rail::ChipContent)> {
        RailChip::ALL
            .into_iter()
            .map(|c| (c, chip_content(c, &weather, &stats, b)))
            .collect()
    };
    let laptop_chips = chips_for(&with_battery);
    let desktop_chips = chips_for(&desktop);
    let dark = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light = Theme::new(ColorMode::Light, Material::Solid, 38);
    let sheet_w = 880.0;
    let sheet_h = 636.0;

    DibSurface::render_to_png(gfx.clone(), sheet_w, sheet_h, dpi, rgb(0x2A, 0x2C, 0x30), &out_path, |p| {
        let label_style = dark.text.widget_mono_detail;
        let label = rgb(0xD4, 0xD4, 0xCE);
        let heading = |text: &str, x: f32, y: f32| {
            p.draw_text(text, Rect::new(x, y, 600.0, 16.0), label_style, label, TextOptions::default())
        };
        heading(&format!("ZEN RAIL · {}% ({dpi} DPI)", dpi * 100 / 96), 16.0, 12.0)?;

        heading("TOP BAR · DARK GLASS · LAPTOP (BATTERY 84%) · WEATHER CARD OPEN", 16.0, 36.0)?;
        p.with_offset_scale(Point::new(16.0, 54.0), 1.0, |bp| {
            paint_bar_scene_with_chips(
                bp, &dark, &cfg, BarEdge::Top, Size::new(848.0, 38.0), "14:28", None, false, &laptop_chips, false, None,
            )
            .map(|_| ())
        })?;
        // The card opens under its chip (right-aligned to the bar end, like the tooltip).
        p.with_offset_scale(Point::new(480.0, 98.0), 1.0, |cp| {
            paint_card(cp, &dark, RailChip::Weather, &weather, &stats, &with_battery).map(|_| ())
        })?;

        heading("BOTTOM BAR · LIGHT SOLID · DESKTOP (PLUG, NO BATTERY)", 16.0, 330.0)?;
        p.with_offset_scale(Point::new(16.0, 348.0), 1.0, |bp| {
            paint_bar_scene_with_chips(
                bp, &light, &cfg, BarEdge::Bottom, Size::new(848.0, 38.0), "14:28", None, false, &desktop_chips, false, None,
            )
            .map(|_| ())
        })?;

        heading("SIDE BARS", 16.0, 400.0)?;
        for (x, edge, theme) in [(16.0f32, BarEdge::Left, &dark), (70.0, BarEdge::Right, &light)] {
            p.with_offset_scale(Point::new(x, 418.0), 1.0, |bp| {
                paint_bar_scene_with_chips(
                    bp, theme, &cfg, edge, Size::new(38.0, 202.0), "14:28", None, false, &laptop_chips[..2], false, None,
                )
                .map(|_| ())
            })?;
        }
        heading("LEFT/RIGHT: ICON OVER VALUE · SYSTEM CARD (FROM CPU · RAM CHIP)", 140.0, 400.0)?;
        p.with_offset_scale(Point::new(140.0, 418.0), 1.0, |cp| {
            paint_card(cp, &light, RailChip::System, &weather, &stats, &with_battery).map(|_| ())
        })?;
        Ok(())
    })?;
    Ok(out_path)
}

fn draw_settings_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::settings::{
        city_list_rect, city_matches, edit_rect, kind, layout_settings, page_control_state,
        paint_backdrop, paint_city_row, paint_clarity_slider, paint_control, paint_desktop_preview,
        paint_shortcut_pill, paint_wallpaper_sample, settings_theme,
        text_value, Ctl, Kind, Page, HEIGHT, MIN_WIDTH, WIDTH,
    };
    let out_path = gallery_dir().join(filename);
    let mut dark = MarginConfig::default();
    dark.widgets.layout_mode = crate::config::LayoutMode::ZenRail;
    dark.widgets.rail.batteries = false;
    dark.widgets.audio_visualizer = true;
    dark.dock.monitor = crate::config::DockMonitor::Active;
    dark.wallpaper.mode = crate::config::WallpaperMode::InkShader;
    dark.wallpaper.shader_preset = crate::config::WallpaperPreset::InkEmbers;
    let mut light = MarginConfig::default();
    light.appearance.mode = ColorMode::Light;
    light.widgets.weather.city = Some("Ho Chi Minh City".into());
    light.general.autostart = true;
    let sheet_w = WIDTH * 2.0 + 48.0;
    let rows = Page::ALL.len().div_ceil(2);
    let sheet_h = (HEIGHT + 16.0) * rows as f32 + 16.0;
    DibSurface::render_to_png(
        gfx.clone(),
        sheet_w,
        sheet_h,
        dpi,
        rgb(42, 42, 46),
        &out_path,
        |p| {
            for (i, page) in Page::ALL.into_iter().enumerate() {
                let cfg = if page == Page::Shortcuts {
                    &light
                } else {
                    &dark
                };
                let theme = settings_theme(cfg);
                let width = if page == Page::Appearance {
                    MIN_WIDTH
                } else {
                    WIDTH
                };
                let layout = layout_settings(page, width, HEIGHT);
                let x = 16.0 + (i % 2) as f32 * (WIDTH + 16.0);
                let y = 16.0 + (i / 2) as f32 * (HEIGHT + 16.0);
                // Shortcuts page: the launcher pill is recording and the city dropdown is open.
                let field = (page == Page::Shortcuts).then_some(Ctl::City);
                p.with_offset_scale(Point::new(x, y), 1.0, |wp| {
                    if page == Page::Wallpaper {
                        return paint_wallpaper_sample(wp, cfg, cfg.wallpaper.clone(), crate::wallpaper::VideoStatus::Unselected, HEIGHT);
                    }
                    wp.fill_rect(layout.size, theme.palette.solid)?;
                    paint_backdrop(wp, &theme, &layout, "", field)?;
                    paint_desktop_preview(wp, &theme, &layout, cfg)?;
                    for &(ctl, r) in &layout.controls {
                        if kind(ctl) == Kind::Shortcut {
                            paint_shortcut_pill(
                                wp,
                                &theme,
                                r,
                                &text_value(ctl, cfg),
                                ctl == Ctl::LauncherHotkey,
                                false,
                                ctl == Ctl::DockHotkey,
                            )?;
                        } else if kind(ctl) == Kind::Slider {
                            paint_clarity_slider(wp, &theme, r, cfg.appearance.glass_clarity,
                                page_control_state(ctl, cfg, false, page).enabled, false, false)?;
                        } else if kind(ctl) == Kind::Text {
                            wp.draw_text(
                                &text_value(ctl, cfg),
                                edit_rect(r),
                                theme.text.widget_body,
                                theme.palette.ink,
                                TextOptions {
                                    valign: VertAlign::Center,
                                    ..TextOptions::single_line()
                                },
                            )?;
                        } else {
                            let st = page_control_state(ctl, cfg, false, page);
                            paint_control(
                                wp,
                                &theme,
                                ctl,
                                r,
                                st,
                                ctl == Ctl::Rail("weather"),
                                false,
                            )?;
                        }
                    }
                    if let (Page::Shortcuts, Some(city)) = (page, layout.rect_of(Ctl::City)) {
                        let rows = city_matches("ha");
                        let list = city_list_rect(city, rows.len());
                        for (i, name) in rows.iter().enumerate() {
                            let row = Rect::new(list.x, list.y + i as f32 * (list.height / rows.len() as f32), list.width, list.height / rows.len() as f32);
                            paint_city_row(wp, &theme, row, name, i == 1, i, rows.len())?;
                        }
                    }
                    Ok(())
                })?;
            }
            Ok(())
        },
    )?;
    Ok(out_path)
}

fn draw_launcher_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::ui::panels::search::{paint_launcher_panel, PanelView, RowView, INDEXING, NO_MATCH, PANEL_W};
    let out_path = gallery_dir().join(filename);
    let icons = [
        sample_app_icon(32, 0x3B, 0x82, 0xF6),
        sample_app_icon(32, 0x22, 0xA0, 0x6B),
        sample_app_icon(32, 0xE0, 0x40, 0x2F),
        sample_app_icon(32, 0x8B, 0x5C, 0xF6),
    ];
    let names: [(&str, &str); 10] = [
        ("Visual Studio Code", "App"),
        ("Codex", "App"),
        ("Bộ gõ Tiếng Việt – Cài đặt nâng cao cho UniKey và các kiểu gõ Telex, VNI", "App"),
        ("Calculator", "Store"),
        ("Command Prompt", "App"),
        ("Control Panel", "App"),
        ("Cortana", "Store"),
        ("Clock", "Store"),
        ("Color Picker", "App"),
        ("Character Map", "App"),
    ];
    let rows = |n: usize, skip_icon: bool| -> Vec<RowView<'_>> {
        names
            .iter()
            .take(n)
            .enumerate()
            .map(|(i, (name, tag))| RowView {
                name,
                tag,
                icon: if skip_icon && i == 4 { None } else { Some(&*icons[i % icons.len()]) },
            })
            .collect()
    };
    let full = rows(8, true);
    let three = rows(3, false);
    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    let panels: [(f32, f32, &Theme, PanelView<'_>, &str); 5] = [
        (16.0, 54.0, &dark_glass, PanelView { query: "co", rows: &full, selected_slot: Some(2), state: NO_MATCH, failed: None }, "DARK GLASS · QUERY \"co\" · ROW 3 SELECTED · 8 VISIBLE, MORE SCROLL · ICON MISSING ON ROW 5"),
        (580.0, 54.0, &light_solid, PanelView { query: "", rows: &three, selected_slot: Some(0), state: NO_MATCH, failed: Some("Calculator") }, "LIGHT SOLID · EMPTY QUERY (MOST USED FIRST) · FAILED LAUNCH"),
        (580.0, 54.0 + 213.0 + 34.0, &dark_solid, PanelView { query: "xyzzy", rows: &[], selected_slot: None, state: NO_MATCH, failed: None }, "DARK SOLID · NO MATCH"),
        (580.0, 54.0 + 213.0 + 34.0 + 101.0 + 34.0, &light_glass, PanelView { query: "", rows: &[], selected_slot: None, state: INDEXING, failed: None }, "LIGHT GLASS · BEFORE THE FIRST INDEX"),
        (16.0, 54.0 + 381.0 + 34.0, &dark_glass, PanelView { query: "tieng viet", rows: &three[2..], selected_slot: Some(0), state: NO_MATCH, failed: None }, "DARK GLASS · ACCENT-FREE QUERY MATCHES \"TIẾNG VIỆT\""),
    ];
    let sheet_w = 16.0 + PANEL_W + 24.0 + PANEL_W + 16.0;
    let bar_y: f32 = 54.0 + 381.0 + 34.0 + 101.0 + 34.0;
    let sheet_h = ((bar_y + 18.0 + 46.0 + 16.0) / 4.0).ceil() * 4.0;

    DibSurface::render_to_png(gfx.clone(), sheet_w, sheet_h, dpi, rgb(0x2A, 0x2C, 0x30), &out_path, |p| {
        let label = rgb(0xD4, 0xD4, 0xCE);
        let mono = dark_glass.text.widget_mono_detail;
        let heading = |p: &Painter<'_>, text: &str, x: f32, y: f32| {
            p.draw_text(text, Rect::new(x, y, PANEL_W, 16.0), mono, label, TextOptions { ellipsis: true, ..TextOptions::single_line() })
        };
        heading(p, &format!("APP LAUNCHER · {}% ({dpi} DPI) · 540PX PANEL", dpi * 100 / 96), 16.0, 12.0)?;
        for (x, y, theme, view, title) in &panels {
            heading(p, title, *x, y - 18.0)?;
            p.with_offset_scale(Point::new(*x, *y), 1.0, |p| paint_launcher_panel(p, theme, view))?;
        }
        heading(p, "BAR SEARCH BUTTON · TOP BAR (DARK GLASS), LEFT BAR (LIGHT SOLID)", 16.0, bar_y)?;
        for (x, theme) in [(16.0f32, &dark_glass), (60.0, &light_solid)] {
            p.with_offset_scale(Point::new(x, bar_y + 18.0), 1.0, |p| {
                crate::bar::paint_launcher_button(p, theme, Rect::new(0.0, 0.0, 28.0, 28.0), 10.0)
            })?;
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// The Dock preview popup: cards, titles and the `×` (hovered card, and the `×` hovered).
fn draw_dock_preview_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::dock_preview::{grid, paint_cards, Hit};
    let out_path = gallery_dir().join(filename);
    let (cells, size) = grid(3);
    let titles: Vec<String> = ["Inbox - Mail", "Quarterly plan.xlsx", "A very long window title that must be cut with an ellipsis"].map(String::from).to_vec();
    let themes = [Theme::new(ColorMode::Dark, Material::Solid, 38), Theme::new(ColorMode::Light, Material::Solid, 38)];
    let hovers = [Some(Hit::Close(1)), Some(Hit::Card(0))];
    let sheet_w = size.width + 32.0;
    let sheet_h = (size.height + 40.0) * 2.0 + 48.0;
    DibSurface::render_to_png(gfx.clone(), sheet_w, sheet_h, dpi, rgb(0x2A, 0x2C, 0x30), &out_path, |p| {
        let mono = themes[0].text.widget_mono_detail;
        p.draw_text(&format!("DOCK PREVIEW · {}% · TITLE + × ABOVE THE THUMBNAIL (DWM DRAWS THE BOXES)", dpi * 100 / 96), Rect::new(16.0, 12.0, sheet_w - 32.0, 16.0), mono, rgb(0xD4, 0xD4, 0xCE), TextOptions { ellipsis: true, ..TextOptions::single_line() })?;
        for (i, theme) in themes.iter().enumerate() {
            let y = 40.0 + (size.height + 40.0) * i as f32;
            p.with_offset_scale(Point::new(16.0, y), 1.0, |p| {
                p.fill_rounded_rect(Rect::new(0.0, 0.0, size.width, size.height), 12.0, theme.palette.solid)?;
                for c in &cells {
                    p.fill_rounded_rect(c.thumb, 6.0, theme.palette.surface())?;
                }
                paint_cards(p, theme, &cells, &titles, hovers[i], size)
            })?;
        }
        Ok(())
    })?;
    Ok(out_path)
}

fn draw_dock_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::dock::{layout_dock, paint_dock, ItemView, DOCK_H};
    let out_path = gallery_dir().join(filename);
    let icons = [
        sample_app_icon(40, 0x3B, 0x82, 0xF6),
        sample_app_icon(40, 0x22, 0xA0, 0x6B),
        sample_app_icon(40, 0xE0, 0x40, 0x2F),
        sample_app_icon(40, 0x8B, 0x5C, 0xF6),
        sample_app_icon(40, 0xE8, 0x96, 0x2B),
        sample_app_icon(40, 0x14, 0xB8, 0xA6),
    ];
    let items = |n: usize, active: Option<usize>, missing: Option<usize>| -> Vec<ItemView<'_>> {
        (0..n)
            .map(|i| ItemView {
                icon: if missing == Some(i) { None } else { Some(&*icons[i % icons.len()]) },
                // Not running, one window, or 2-3 windows (dots); the active one is always running.
                windows: if active == Some(i) { 2 } else { [0, 1, 0, 1, 3, 1, 2][i % 7] },
                active: active == Some(i),
                glow: Some(crate::active_window::extract_dominant_color(&icons[i % icons.len()])),
                flash: false,
            })
            .collect()
    };
    let dark_glass = Theme::new(ColorMode::Dark, Material::Glass, 38);
    let light_solid = Theme::new(ColorMode::Light, Material::Solid, 38);
    let dark_solid = Theme::new(ColorMode::Dark, Material::Solid, 38);
    let light_glass = Theme::new(ColorMode::Light, Material::Glass, 38);
    type DockRow<'a> = (&'a Theme, Vec<ItemView<'a>>, usize, Option<usize>, &'a str);
    let rows: [DockRow<'_>; 5] = [
        (&dark_glass, items(7, Some(4), None), 3, None, "DARK GLASS · 3 PINNED | 4 RUNNING · ACTIVE: ACCENT DOTS + GLOW (ICON 5)"),
        (&light_solid, items(7, Some(1), None), 3, Some(5), "LIGHT SOLID · HOVER RAISES ICON 6 BY 2PX (TOOLTIP IS THE BAR TOOLTIP)"),
        (&dark_solid, items(4, None, Some(2)), 4, None, "DARK SOLID · PINNED ONLY, NOTHING ACTIVE · ICON MISSING (PLACEHOLDER)"),
        (&light_glass, items(3, Some(0), None), 0, None, "LIGHT GLASS · RUNNING ONLY (NO PINNED APPS, NO DIVIDER)"),
        (&dark_glass, items(1, Some(0), None), 1, None, "DARK GLASS · ONE APP: 52 X 52"),
    ];
    let sheet_w = 640.0;
    let row_h = 18.0 + DOCK_H + 34.0;
    let sheet_h = ((44.0 + row_h * rows.len() as f32) / 4.0).ceil() * 4.0;
    DibSurface::render_to_png(gfx.clone(), sheet_w, sheet_h, dpi, rgb(0x2A, 0x2C, 0x30), &out_path, |p| {
        let label = rgb(0xD4, 0xD4, 0xCE);
        let mono = dark_glass.text.widget_mono_detail;
        let heading = |p: &Painter<'_>, text: &str, x: f32, y: f32| {
            p.draw_text(text, Rect::new(x, y, sheet_w - 32.0, 16.0), mono, label, TextOptions { ellipsis: true, ..TextOptions::single_line() })
        };
        heading(p, &format!("APP DOCK · {}% ({dpi} DPI) · 52PX TALL, RADIUS 14, 32PX ICONS 6PX APART", dpi * 100 / 96), 16.0, 12.0)?;
        for (i, (theme, views, pinned, hover, title)) in rows.iter().enumerate() {
            let y = 44.0 + row_h * i as f32;
            heading(p, title, 16.0, y)?;
            let w = crate::dock::add_trailing(layout_dock(true, *pinned, views.len() - pinned), false, true).width;
            if i == 0 {
                p.with_offset_scale(Point::new((sheet_w - 132.0) / 2.0, y + 18.0), 1.0, |p| {
                    crate::ui::visualizer::paint_preview(p, **theme)
                })?;
            }
            let top = y + if i == 0 { 48.0 } else { 18.0 };
            p.with_offset_scale(Point::new(((sheet_w - w) / 2.0).round(), top), 1.0, |p| {
                paint_dock(p, theme, true, views, *pinned, *hover, true)?;
                if i == 1 {
                    p.stroke_proximity_border(Rect::new(0.0, 0.0, w, DOCK_H), 14.0, Point::new(w * 0.8, 5.0), theme.palette.ink)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Calendar tab: a day with a reminder and an event.
fn draw_calendar_tab_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::ui::panels::calendar;
    let out_path = gallery_dir().join(filename);
    let today = crate::date_input::from_parts(2026, 12, 14, 0, 0).unwrap() / 86_400;
    let reminders: Vec<crate::reminders::Reminder> = serde_json::from_value(serde_json::json!([
        { "title": "Stand-up with the team", "due": today * 86_400 + 34_200, "delivered": false },
        { "title": "Pay rent", "due": (today + 3) * 86_400 + 64_800, "delivered": false },
    ])).unwrap();
    let events = [crate::ics::Event { start: today * 86_400 + 50_400, title: "Design review".into(), all_day: false }];
    DibSurface::render_to_png(gfx.clone(), 1100.0, 480.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            p.with_offset_scale(Point::new(5.0 + 550.0 * column as f32, 5.0), 1.0, |p| {
                p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, 470.0), 14.0, theme.palette.solid)?;
                let mut hits = crate::ui::window::HitMap::default();
                calendar::paint(p, &mut hits, &theme, &calendar::Input {
                    today, selected: today, year: 2026, month: 12, events: &events, reminders: &reminders,
                    field_open: false, feed_mode: false, note: "", save_feed: false,
                })
            })?;
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Notes & Todo tab: open tasks with due days and an unfolded done task.
fn draw_todo_tab_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::ui::panels::notes_todo::{self, Input, Row};
    let out_path = gallery_dir().join(filename);
    let row = |key, text: &str, done, due: Option<(&str, bool)>| Row { key, text: text.into(), done, due: due.map(|(d, late)| (d.into(), late)) };
    let input = Input {
        notes_mode: false,
        rows: vec![
            row(0, "Pay rent", false, Some(("Yesterday", true))),
            row(1, "Send the design review notes to the team before the afternoon call", false, Some(("Tomorrow", false))),
            row(2, "Buy milk", false, None),
            row(3, "Book flights", true, None),
        ],
        done_open: true,
        field_open: false,
        error: false,
        offset: 0,
    };
    DibSurface::render_to_png(gfx.clone(), 1100.0, 480.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            p.with_offset_scale(Point::new(5.0 + 550.0 * column as f32, 5.0), 1.0, |p| {
                p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, 470.0), 14.0, theme.palette.solid)?;
                notes_todo::paint(p, &mut crate::ui::window::HitMap::default(), &theme, &input)
            })?;
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Clipboard and File Shelf tabs with content.
fn draw_keep_tabs_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::ui::panels::{clipboard, shelf};
    let out_path = gallery_dir().join(filename);
    let card = |index, caption: &str, kind, pinned| clipboard::Card { index, caption: caption.into(), kind, pinned };
    let clips = clipboard::Input {
        cards: vec![
            card(0, "Meeting moved to 3pm, bring the printed plan and the two sketches", clipboard::Kind::Text, true),
            card(1, "https://github.com/Rover1218/PixelPerch", clipboard::Kind::Link, false),
            card(2, "Image", clipboard::Kind::Image, false),
            card(3, "cargo build --release", clipboard::Kind::Text, false),
            card(4, "Xin chào, hẹn gặp lại vào thứ Sáu", clipboard::Kind::Text, false),
        ],
        kind: clipboard::Kind::All,
        searching: false,
        confirm: false,
    };
    let tile = |name: &str, folder, gone| shelf::Tile { name: name.into(), folder, gone };
    let files = shelf::Input {
        tiles: vec![tile("Quarterly report final.docx", false, false), tile("Screenshots", true, false), tile("old-build.zip", false, true)],
        offset: 0,
        count: 3,
        moving: false,
    };
    DibSurface::render_to_png(gfx.clone(), 1100.0, 960.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            for row in 0..2 {
                p.with_offset_scale(Point::new(5.0 + 550.0 * column as f32, 5.0 + 478.0 * row as f32), 1.0, |p| {
                    p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, 470.0), 14.0, theme.palette.solid)?;
                    let mut hits = crate::ui::window::HitMap::default();
                    if row == 0 {
                        clipboard::paint(p, &mut hits, &theme, &clips)
                    } else {
                        shelf::paint(p, &mut hits, &theme, &files)
                    }
                })?;
            }
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Quick Controls, Task Manager, Screen Time and Tools tabs with content.
fn draw_system_tabs_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::ui::panels::system;
    let out_path = gallery_dir().join(filename);
    let controls = system::Controls {
        volume: Some(0.62), muted: false, output: "Speakers (Realtek Audio)".into(), brightness: Some(80),
        radios: [Some(true), Some(false), Some(true)],
    };
    let task = |name: &str, cpu, mb: usize, terminable| system::Task { name: name.into(), cpu, ram: mb * 1_048_576, terminable };
    let tasks = system::Tasks {
        cpu: 23.0,
        memory: (9 << 30, 16 << 30),
        rows: vec![task("chrome.exe", 11.2, 1840, true), task("Code.exe", 6.4, 920, true), task("System", 1.1, 12, false), task("Spotify.exe", 0.4, 310, true)],
        confirm: Some("Code.exe (8124)".into()),
        status: String::new(),
    };
    let usage = system::Usage {
        week: false,
        apps: vec![("Code".into(), 205), ("chrome".into(), 126), ("WindowsTerminal".into(), 48), ("Spotify".into(), 9)],
        days: [320, 410, 280, 0, 150, 90, 388],
        today: crate::date_input::from_parts(2026, 12, 14, 0, 0).unwrap() / 86_400,
    };
    let tools = system::Tools { hotkey: "Ctrl+Alt+F9".into(), editing: false, preview: true, status: "Shortcut saved".into() };
    DibSurface::render_to_png(gfx.clone(), 1100.0, 1916.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            for row in 0..4 {
                p.with_offset_scale(Point::new(5.0 + 550.0 * column as f32, 5.0 + 478.0 * row as f32), 1.0, |p| {
                    // The fitted heights of `system::height`; the tools sample shows a status line.
                    p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, [380.0, 470.0, 470.0, 408.0][row]), 14.0, theme.palette.solid)?;
                    let mut hits = crate::ui::window::HitMap::default();
                    match row {
                        0 => system::paint_controls(p, &mut hits, &theme, &controls),
                        1 => system::paint_tasks(p, &mut hits, &theme, &tasks),
                        2 => system::paint_usage(p, &mut hits, &theme, &usage),
                        _ => system::paint_tools(p, &mut hits, &theme, &tools),
                    }
                })?;
            }
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Quick Controls inline sub-views: Wi-Fi list (connected/saved/failed/unsaved), Wi-Fi Location
/// permission prompt, and Bluetooth paired devices list in Dark and Light.
fn draw_quick_controls_subviews_gallery(
    gfx: &std::rc::Rc<Graphics>,
    dpi: u32,
    filename: &str,
) -> Result<PathBuf> {
    use crate::batteries::{BatteryDeviceKind, PairedBluetoothDevice};
    use crate::quick_controls::{BtListState, WifiListState, WifiNetwork};
    use crate::ui::panels::system;
    let out_path = gallery_dir().join(filename);
    let wifi_ready = WifiListState::Ready {
        networks: vec![
            WifiNetwork { ssid: "Home-5G".into(), profile_name: Some("Home-5G".into()), signal: 92, connected: true, secured: true },
            WifiNetwork { ssid: "Office-Corp".into(), profile_name: Some("Office-Profile".into()), signal: 74, connected: false, secured: true },
            WifiNetwork { ssid: "Studio-Guest".into(), profile_name: Some("Studio-Guest".into()), signal: 58, connected: false, secured: true },
            WifiNetwork { ssid: "CoffeeShop".into(), profile_name: None, signal: 44, connected: false, secured: false },
        ],
        scanning: true,
        connecting_profile: None,
        failed_profile: Some("Studio-Guest".into()),
    };
    let bt_ready = BtListState::Ready(vec![
        PairedBluetoothDevice { id: "bt:1".into(), name: "WF-1000XM5".into(), kind: BatteryDeviceKind::Headphones, connected: true, battery_percent: Some(85) },
        PairedBluetoothDevice { id: "bt:2".into(), name: "MX Master 3S".into(), kind: BatteryDeviceKind::Mouse, connected: true, battery_percent: Some(15) },
        PairedBluetoothDevice { id: "bt:3".into(), name: "HHKB Hybrid".into(), kind: BatteryDeviceKind::Keyboard, connected: false, battery_percent: None },
    ]);
    DibSurface::render_to_png(gfx.clone(), 1100.0, 1438.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            for row in 0..3 {
                p.with_offset_scale(Point::new(5.0 + 550.0 * column as f32, 5.0 + 478.0 * row as f32), 1.0, |p| {
                    p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, 470.0), 14.0, theme.palette.solid)?;
                    let mut hits = crate::ui::window::HitMap::default();
                    match row {
                        0 => system::paint_wifi_subview(p, &mut hits, &theme, Some(true), &wifi_ready, 0),
                        1 => system::paint_wifi_subview(p, &mut hits, &theme, Some(true), &WifiListState::LocationDenied, 0),
                        _ => system::paint_bt_subview(p, &mut hits, &theme, Some(true), &bt_ready, 0),
                    }
                })?;
            }
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Widgets tab: forecast with an idle timer, and no city with a running one.
fn draw_widgets_tab_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::ui::panels::tiles;
    use crate::weather::{DayForecast, WeatherIcon};
    let out_path = gallery_dir().join(filename);
    let day = |weekday, high, low, icon| Some(DayForecast { weekday, high, low, icon });
    let ready = WeatherPayload {
        status: WeatherStatus::Ready,
        configured_city: None,
        units: WeatherUnits::Celsius,
        offline: false,
        reading: Some(WeatherReading {
            city: "Ho Chi Minh City".into(),
            temperature: 31,
            high: Some(33),
            low: Some(25),
            units: WeatherUnits::Celsius,
            weather_code: 2,
            condition: "Partly cloudy".into(),
            icon: WeatherIcon::PartlyCloudyDay,
            updated_at: "13:00".into(),
            forecast: [None; 3],
            feels_like: Some(36),
            days: [
                day(2, 32, 25, WeatherIcon::Rain),
                day(3, 31, 24, WeatherIcon::Thunderstorm),
                day(4, 33, 25, WeatherIcon::ClearDay),
                day(5, 30, 24, WeatherIcon::Cloudy),
            ],
        }),
    };
    let drives = [
        tiles::Drive { letter: 'C', used: 0.82, free_gb: 84.0 },
        tiles::Drive { letter: 'D', used: 0.35, free_gb: 612.0 },
    ];
    let cases = [
        (ready, tiles::Timer::Idle),
        (WeatherPayload::default(), tiles::Timer::start(25, 0)),
    ];
    DibSurface::render_to_png(gfx.clone(), 1100.0, 960.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            for (row, (weather, timer)) in cases.iter().enumerate() {
                let origin = Point::new(5.0 + 550.0 * column as f32, 5.0 + 478.0 * row as f32);
                p.with_offset_scale(origin, 1.0, |p| {
                    p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, crate::ui::panel::PanelId::Widgets.height()), 14.0, theme.palette.solid)?;
                    let mut hits = crate::ui::window::HitMap::default();
                    tiles::paint(p, &mut hits, &theme, &tiles::Input { weather, drives: &drives, timer: *timer, now_ms: 510_000 })
                })?;
            }
        }
        Ok(())
    })?;
    Ok(out_path)
}

/// Music tab states: playing with lyrics, paused without any, and idle, dark and light.
fn draw_music_tab_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::lyrics::{Lyric, LyricWindow};
    use crate::ui::panels::music;
    let out_path = gallery_dir().join(filename);
    let cover = sample_cover_art();
    let media = |status, title: &str| MediaPayload {
        status,
        title: title.to_string(),
        artist: "Sample Artist".to_string(),
        app_name: "Spotify".to_string(),
        source_app_id: "Spotify.exe".to_string(),
        position_ms: 84_000,
        duration_ms: 225_000,
        playback_rate: 1.0,
        controls: MediaControls { can_previous: true, can_play_pause: true, can_next: true, can_seek: true },
        art_revision: 1,
        cover_art: None,
    };
    let playing = media(PlaybackState::Playing, "Chiều Hôm Ấy — một tên bài hát rất dài để cắt bớt");
    let paused = media(PlaybackState::Paused, "Midnight Rain");
    let idle = idle_media_payload();
    let last = music::Last { title: "Midnight Rain".into(), artist: "Sample Artist".into(), art: None };
    let places = vec!["Spotify".to_string(), "YouTube Music".to_string(), "YouTube".to_string()];
    let settled_lyric = Lyric::Lines(LyricWindow {
        track_id: 1,
        index: Some(2),
        prev2: "Phố xá dần yên".into(),
        prev: "Gió thu khẽ lay bên thềm".into(),
        current: "Và đêm buông xuống giữa lòng thành phố".into(),
        next: "Từng ánh đèn lên rực sáng phía chân trời".into(),
    });
    let wrapped_mid_scroll = Lyric::Lines(LyricWindow {
        track_id: 2,
        index: Some(3),
        prev2: "Một chiều mưa bay qua phố cũ".into(),
        prev: "Và đêm buông xuống".into(),
        current: "Một câu hát thật dài sẽ tự động xuống dòng tối đa hai dòng để không bao giờ bị cắt mất lời".into(),
        next: "Từng ánh đèn lên".into(),
    });
    let cases = [
        (&playing, settled_lyric, Some((0.62, false)), None),
        (&playing, wrapped_mid_scroll, Some((0.62, false)), Some(0.45)),
        (&paused, Lyric::Missing, Some((0.4, true)), None),
        (&idle, Lyric::Off, None, None),
    ];
    let card_h = crate::ui::panel::PanelId::Music.height();
    let row_step = card_h + 10.0;
    DibSurface::render_to_png(gfx.clone(), 1100.0, row_step * cases.len() as f32 + 10.0, dpi, rgb(0x1E, 0x20, 0x24), &out_path, |p| {
        for (column, mode) in [ColorMode::Dark, ColorMode::Light].into_iter().enumerate() {
            let theme = Theme::new(mode, Material::Solid, 38);
            for (row, (media, lyric, volume, scroll_t)) in cases.iter().enumerate() {
                let origin = Point::new(5.0 + 550.0 * column as f32, 5.0 + row_step * row as f32);
                p.with_offset_scale(origin, 1.0, |p| {
                    p.fill_rounded_rect(Rect::new(0.0, 0.0, 540.0, card_h), 14.0, theme.palette.solid)?;
                    let mut hits = crate::ui::window::HitMap::default();
                    music::paint(p, &mut hits, &theme, &music::Input {
                        media,
                        art: (media.status != PlaybackState::Idle).then_some(&cover),
                        position_ms: 84_000,
                        lyric: lyric.clone(),
                        volume: *volume,
                        output_label: "Speakers",
                        last: Some(&last),
                        places: &places,
                        now_ms: 500,
                        animate: true,
                        lyric_progress_override: *scroll_t,
                    })
                })?;
            }
        }
        Ok(())
    })?;
    Ok(out_path)
}

fn draw_dashboard_gallery(gfx: &std::rc::Rc<Graphics>, dpi: u32, filename: &str) -> Result<PathBuf> {
    use crate::batteries::PcPowerDetail;
    use crate::config::DashboardTab;
    use crate::ui::dashboard::{self, Readings, Section, Sections, View, PREFERRED_SIZE};
    use crate::ui::notes_card::NotesCardState;
    use crate::ui::tokens::{with_composition_paint, with_test_transparency};
    use crate::weather::DayForecast;

    let output = gallery_dir().join(filename);
    let context = Readings {
        time_text: "09:41 AM".into(),
        date_text: "Tuesday, 15 December".into(),
        weather: Some(WeatherPayload {
            status: WeatherStatus::Ready, configured_city: Some("Hanoi".into()),
            units: WeatherUnits::Celsius, offline: false,
            reading: Some(WeatherReading {
                city: "Hanoi".into(), temperature: 23, high: Some(27), low: Some(20),
                units: WeatherUnits::Celsius, weather_code: 2, condition: "Partly cloudy".into(),
                icon: WeatherIcon::PartlyCloudyDay, updated_at: "09:41".into(),
                forecast: [None; 3], feels_like: Some(22),
                days: std::array::from_fn(|i| Some(DayForecast {
                    weekday: (i + 1) as u8, high: 24 + i as i32, low: 17, icon: WeatherIcon::PartlyCloudyDay,
                })),
            }),
        }),
        media: Some(crate::media::NativeMediaSnapshot {
            payload: MediaPayload {
                status: PlaybackState::Playing,
                title: "A Walk".into(),
                artist: "Tycho".into(),
                app_name: "Spotify".into(),
                source_app_id: "Spotify.exe".into(),
                position_ms: 82_000,
                duration_ms: 316_000,
                playback_rate: 1.0,
                controls: MediaControls {
                    can_previous: true,
                    can_play_pause: true,
                    can_next: true,
                    can_seek: false,
                },
                cover_art: None,
                art_revision: 0,
            },
            cover_art_image: None,
            art_included: false,
        }),
        pomodoro: Some(PomodoroPayload {
            phase: PomodoroPhase::Focus,
            status: PomodoroStatus::Idle,
            remaining_ms: 25 * 60 * 1000,
            phase_duration_ms: 25 * 60 * 1000,
            round: 1,
            total_rounds: 4,
            show_in_island: false,
            island_visible: false,
        }),
        system: Some(SystemStatsPayload {
            cpu_percent: Some(12), ram_used_bytes: 13 * 1024_u64.pow(3),
            ram_total_bytes: 32 * 1024_u64.pow(3), ram_percent: 41,
            cpu_history: (0..crate::system_stats::CPU_HISTORY_LEN).map(|i| (i * 17 % 46 + 12) as u8).collect(),
            ram_standby_bytes: Some(6 * 1024_u64.pow(3)),
        }),
        power: Some(BatteriesPayload { devices: vec![BatteryEntry {
            id: "pc".into(), name: "This PC".into(), kind: BatteryDeviceKind::Pc,
            percent: Some(74), charging: false,
            pc_power: Some(PcPowerDetail { ac_connected: Some(false), remaining_secs: Some(7200) }),
        }] }),
    };
    let mut notes = NotesCardState::new(gallery_notes(
        &[("H\u{1ecd}p nh\u{00f3}m l\u{00fa}c 10:30", false), ("Review widget layout", true), ("Send release notes", false)],
        true, MAX_NOTES_ITEMS,
    ));
    let mut sections = Sections::default();
    for section in Section::ALL {
        sections.insert(section);
    }
    let modes = [
        (ColorMode::Dark, Material::Glass, "Dark Glass"),
        (ColorMode::Dark, Material::Solid, "Dark Solid"),
        (ColorMode::Light, Material::Glass, "Light Glass"),
        (ColorMode::Light, Material::Solid, "Light Solid"),
    ];
    with_test_transparency(true, || DibSurface::render_to_png(
        gfx.clone(), 1984.0, 3616.0, dpi, rgb(32, 32, 36), &output, |p| {
            for (index, (mode, material, label)) in modes.into_iter().enumerate() {
                let row = index as f32 * 904.0;
                let theme = Theme::new(mode, material, 38);
                p.fill_rect(Rect::new(0.0, row, 1984.0, 904.0), theme.palette.solid_layer())?;
                p.draw_text(label, Rect::new(16.0, row + 8.0, 500.0, 20.0),
                    theme.text.widget_body, theme.palette.ink, TextOptions::single_line())?;
                let cases = [
                    (16.0, 32.0, "Dashboard / Overview", View::Canvas, DashboardTab::Overview),
                    (672.0, 32.0, "Dashboard / Focus", View::Canvas, DashboardTab::Focus),
                    (1328.0, 32.0, "Dashboard / System", View::Canvas, DashboardTab::System),
                    (16.0, 468.0, "Zen Rail / Weather", View::Compact(Section::Weather), DashboardTab::Overview),
                    (416.0, 468.0, "Zen Rail / System", View::Compact(Section::System), DashboardTab::System),
                    (816.0, 468.0, "Zen Rail / Power", View::Compact(Section::Power), DashboardTab::System),
                    (1216.0, 468.0, "Zen Rail / Expanded", View::Expanded, DashboardTab::Overview),
                ];
                for (x, y, title, view, tab) in cases {
                    p.draw_text(title, Rect::new(x, row + y, 350.0, 18.0), theme.text.widget_mono_detail,
                        theme.palette.muted, TextOptions::single_line())?;
                    let size = view.fit(PREFERRED_SIZE, PREFERRED_SIZE);
                    let layout = dashboard::layout(size, view, tab, sections);
                    notes.set_size(layout.section(Section::Notes).map(|r| Size::new(r.width, r.height)));
                    p.with_offset_scale(Point::new(x, row + y + 20.0), 1.0, |p| {
                        let render = || dashboard::paint(p, &theme, &layout, view, tab, sections, &context, &notes, None, false, false);
                        if material == Material::Glass { with_composition_paint(render) } else { render() }
                    })?;
                }
            }
            Ok(())
        },
    ))?;
    Ok(output)
}

#[test]
fn offscreen_gallery_writes_dashboard_at_100_and_125_dpi() {
    let gfx = Graphics::new().expect("create graphics for Dashboard gallery");
    for (dpi, width, height, filename) in [
        (96, 1984, 3616, "dashboard-100.png"),
        (120, 2480, 4520, "dashboard-125.png"),
    ] {
        let path = draw_dashboard_gallery(&gfx, dpi, filename).expect("render Dashboard gallery");
        let bytes = std::fs::read(path).expect("read Dashboard gallery");
        let image = gfx.decode_image(&bytes).expect("decode Dashboard gallery PNG");
        assert_eq!((image.width, image.height), (width, height));
    }
}

#[test]
fn offscreen_gallery_writes_notification_station_matrix() {
    use crate::config::GlassEffect;
    use crate::island::{paint_notification_island, NotificationPaint};
    use crate::notification_feed::{Entry, TICKS_PER_SECOND};
    use crate::notification_listener::{now_seconds, Status};
    use crate::ui::panel::PanelId;
    use crate::ui::panels::notifications::gallery_panel;
    use crate::ui::tokens::with_test_transparency;
    use crate::ui::window::HitMap;

    let gfx = Graphics::new().expect("notification gallery graphics");
    let now = now_seconds();
    let sample = |id, source: &str, title: &str, content: &str, minutes: i64| {
        let mut entry = Entry::new(id, format!("Gallery.App{id}"), source, title, content,
            (now - minutes * 60) * TICKS_PER_SECOND);
        entry.unread = id <= 2;
        entry
    };
    let examples = [
        sample(1, "Example Chat", "Minh Anh · Margin Design",
            "Mình vừa cập nhật bản Ink cho Notifications. Rê chuột để đọc thêm vài dòng rồi mở nội dung đầy đủ trong Island.\n\nKen xem giúp preview ở chế độ Frosted và Solid để chốt bản thử trên màn phụ.", 0),
        sample(2, "Example Browser", "Bản review đã sẵn sàng", "Có bản xem trước mới cho màn phụ.", 5),
        sample(3, "Calendar", "Review giao diện Margin", "Cuộc hẹn bắt đầu lúc 18:00.", 38),
        sample(4, "Mail", "Ghi chú về bản Ink", "Có đề xuất cho nền sáng và lựa chọn chất liệu.", 120),
        sample(5, "Example Chat", "Kiểm tra trên màn phụ", "Thử cuộn danh sách và quay lại hàng đã mở.", 121),
        sample(6, "Calendar", "Demo cuối ngày", "Xem lại các thay đổi đã duyệt trước buổi demo.", 1440),
        sample(7, "Mail", "Một dòng tiêu đề dài để kiểm tra dấu ba chấm", "Mục này nằm dưới vùng nhìn thấy ban đầu.", 1560),
    ];
    let variants = [
        ("frosted", Material::Glass, GlassEffect::Frosted),
        ("liquid", Material::Glass, GlassEffect::Liquid),
        ("solid", Material::Solid, GlassEffect::Frosted),
    ];
    let tabs = [PanelId::Music, PanelId::Search, PanelId::Widgets, PanelId::Calendar,
        PanelId::Notifications, PanelId::Tools];

    for (dpi, scale) in [(96, "100"), (120, "125")] {
        for (mode, mode_name) in [(ColorMode::Dark, "dark"), (ColorMode::Light, "light")] {
            for (material_name, material, glass) in variants {
                let mut cfg = MarginConfig::default();
                cfg.appearance.material = material;
                cfg.appearance.mode = mode;
                cfg.appearance.glass_effect = glass;
                let theme = Theme::from_config(&cfg);
                let file = gallery_dir().join(format!("notifications-{mode_name}-{material_name}-{scale}.png"));
                with_test_transparency(true, || {
                    DibSurface::render_to_png(gfx.clone(), 1692.0, 1564.0, dpi,
                        theme.palette.solid_layer(), &file, |p| {
                        p.draw_text(&format!("Island Notifications  /  {mode_name} · {material_name} · {scale}%"),
                            Rect::new(18.0, 7.0, 650.0, 22.0), theme.text.widget_body, theme.palette.ink,
                            TextOptions::single_line())?;
                        let cells = [
                            ("Loading", Status::Loading, false, false),
                            ("Empty", Status::Ready, false, false),
                            ("Permission needed", Status::PermissionNeeded { denied: false }, false, false),
                            ("Access denied", Status::PermissionNeeded { denied: true }, false, false),
                            ("Unavailable", Status::Unavailable, false, false),
                            ("Error", Status::Error, false, false),
                            ("Notifications list", Status::Ready, true, false),
                            ("Notification details", Status::Ready, true, true),
                        ];
                        let backdrop = |p: &Painter<'_>| -> Result<()> {
                            // Offscreen Ink tint proof. Live backdrop sampling is exercised by the composition tests.
                            p.fill_rect(Rect::new(0.0, 0.0, 540.0, 470.0), theme.palette.solid_layer())?;
                            for i in 0..8 {
                                p.fill_rect(Rect::new(i as f32 * 90.0, 74.0 + i as f32 * 18.0, 88.0, 470.0),
                                    theme.palette.line)?;
                            }
                            Ok(())
                        };
                        let caption = |p: &Painter<'_>, title: &str, x: f32, y: f32| {
                            p.draw_text(title, Rect::new(x, y, 530.0, 21.0), theme.text.widget_mono_detail,
                                theme.palette.text_muted, TextOptions::single_line())
                        };
                        for (index, (label, status, populated, detail)) in cells.into_iter().enumerate() {
                            let x = 18.0 + (index % 3) as f32 * 558.0;
                            let y = 33.0 + (index / 3) as f32 * 507.0;
                            caption(p, label, x, y)?;
                            p.with_offset_scale(Point::new(x, y + 22.0), 1.0, |p| {
                                p.with_clip(Rect::new(0.0, 0.0, 540.0, 470.0), |p| {
                                    backdrop(p)?;
                                    let rect = Rect::new(0.0, 0.0, 540.0, 470.0);
                                    p.fill_rounded_rect(rect, 14.0, theme.palette.glass_panel_surface(material == Material::Glass))?;
                                    p.stroke_rounded_rect(rect, 14.0, 1.0, theme.palette.line)?;
                                    for (i, tab) in tabs.iter().enumerate() {
                                        p.draw_glyph(tab.glyph(), Rect::new(162.0 + i as f32 * 36.0, 4.0, 36.0, 24.0),
                                            15.0, if *tab == PanelId::Notifications { theme.palette.ink } else { theme.palette.text_muted })?;
                                    }
                                    p.fill_rounded_rect(Rect::new(322.0, 29.0, 4.0, 4.0), 2.0, theme.palette.accent)?;
                                    gallery_panel(p, &theme, status, if populated { examples.to_vec() } else { vec![] }, detail)
                                })
                            })?;
                        }
                        let x = 18.0 + 2.0 * 558.0;
                        let y = 33.0 + 2.0 * 507.0;
                        caption(p, "Island toast and hover", x, y)?;
                        p.with_offset_scale(Point::new(x, y + 22.0), 1.0, |p| {
                            p.with_clip(Rect::new(0.0, 0.0, 540.0, 470.0), |p| {
                                backdrop(p)?;
                                for (expanded, rect, radius) in [
                                    (false, Rect::new(135.0, 16.0, 270.0, 34.0), 13.0),
                                    (true, Rect::new(90.0, 99.0, 360.0, 160.0), 22.0),
                                ] {
                                    paint_notification_island(p, &mut HitMap::default(), &theme, &examples[0], None,
                                        NotificationPaint {
                                            rect, radius, expanded, flat_top: true,
                                            comp_blur: material == Material::Glass, interactive: false,
                                        }, &tabs)?;
                                }
                                Ok(())
                            })
                        })
                    })
                }).expect("write notification gallery PNG");
                let bytes = std::fs::read(&file).expect("read notification gallery PNG");
                let image = gfx.decode_image(&bytes).expect("decode notification gallery PNG");
                assert_eq!((image.width, image.height), (1692 * dpi / 96, 1564 * dpi / 96));
            }
        }
    }
}

#[test]
fn offscreen_gallery_writes_100_and_125_sample_sheets_and_verifies_fonts() {
    let gfx = Graphics::new().expect("Graphics::new failed");
    for (dpi, suffix) in [(96, "100"), (120, "125")] {
        use crate::config::{WallpaperMode, WallpaperPreset};
        use crate::settings::{paint_compact_dock_sample, paint_wallpaper_sample, HEIGHT, MIN_WIDTH, WIDTH};
        use crate::wallpaper::VideoStatus;
        let dock_sheet = gallery_dir().join(format!("settings-dock-layout-{suffix}.png"));
        DibSurface::render_to_png(gfx.clone(), WIDTH + MIN_WIDTH + 48.0, HEIGHT + 32.0,
            dpi, rgb(42, 42, 46), &dock_sheet, |p| {
                let cfg = MarginConfig::default();
                p.with_offset_scale(Point::new(16.0, 16.0), 1.0, |p| {
                    paint_compact_dock_sample(p, &cfg, WIDTH, HEIGHT, false)
                })?;
                p.with_offset_scale(Point::new(WIDTH + 32.0, 16.0), 1.0, |p| {
                    paint_compact_dock_sample(p, &cfg, MIN_WIDTH, 500.0, true)
                })
            }).expect("Dock Settings layout PNG failed");
        let output = gallery_dir().join(format!("settings-wallpaper-{suffix}.png"));
        DibSurface::render_to_png(gfx.clone(), WIDTH * 2.0 + 48.0, HEIGHT * 2.0 + 48.0,
            dpi, rgb(42, 42, 46), &output, |p| {
                let cfg = MarginConfig::default();
                for (index, (mode, status, height)) in [
                    (WallpaperMode::Video, VideoStatus::Unselected, HEIGHT),
                    (WallpaperMode::Video, VideoStatus::Undecodable, HEIGHT),
                    (WallpaperMode::InkShader, VideoStatus::Unselected, HEIGHT),
                    (WallpaperMode::Video, VideoStatus::Ready, 520.0),
                ].into_iter().enumerate() {
                    let mut selected = cfg.wallpaper.clone();
                    selected.mode = mode;
                    selected.shader_preset = WallpaperPreset::Topographic;
                    if status != VideoStatus::Unselected { selected.video_path = "desktop-loop.mp4".into(); }
                    let x = 16.0 + (index % 2) as f32 * (WIDTH + 16.0);
                    let y = 16.0 + (index / 2) as f32 * (HEIGHT + 16.0);
                    p.with_offset_scale(Point::new(x, y), 1.0, |p| paint_wallpaper_sample(p, &cfg, selected, status, height))?;
                }
                Ok(())
            }).expect("Wallpaper Settings PNG failed");
    }

    // Verify PNG generation at both 100% (96 DPI) and 125% (120 DPI).
    let png_100 = render_sample_sheet(&gfx, 96, "sample-sheet-100.png").expect("100% PNG failed");
    let png_125 = render_sample_sheet(&gfx, 120, "sample-sheet-125.png").expect("125% PNG failed");
    let bar_100 =
        draw_bar_pill_edge_gallery(&gfx, 96, "bar-pill-states-100.png").expect("100% bar PNG failed");
    let bar_125 =
        draw_bar_pill_edge_gallery(&gfx, 120, "bar-pill-states-125.png").expect("125% bar PNG failed");
    let bar_tray_100 =
        draw_bar_tray_gallery(&gfx, 96, "bar-tray-100.png").expect("100% tray PNG failed");
    let bar_tray_125 =
        draw_bar_tray_gallery(&gfx, 120, "bar-tray-125.png").expect("125% tray PNG failed");
    draw_audio_gallery(&gfx, 96, "bar-audio-100.png").expect("100% audio PNG failed");
    draw_audio_gallery(&gfx, 120, "bar-audio-125.png").expect("125% audio PNG failed");
    let island_100 = draw_island_states_gallery(&gfx, 96, "island-states-100.png")
        .expect("100% island PNG failed");
    draw_music_tab_gallery(&gfx, 96, "music-tab-100.png").expect("100% music tab PNG failed");
    draw_music_tab_gallery(&gfx, 120, "music-tab-125.png").expect("125% music tab PNG failed");
    draw_calendar_tab_gallery(&gfx, 96, "calendar-tab-100.png").expect("100% calendar tab PNG failed");
    draw_calendar_tab_gallery(&gfx, 120, "calendar-tab-125.png").expect("125% calendar tab PNG failed");
    draw_todo_tab_gallery(&gfx, 96, "todo-tab-100.png").expect("100% todo tab PNG failed");
    draw_todo_tab_gallery(&gfx, 120, "todo-tab-125.png").expect("125% todo tab PNG failed");
    draw_keep_tabs_gallery(&gfx, 96, "keep-tabs-100.png").expect("100% keep tabs PNG failed");
    draw_keep_tabs_gallery(&gfx, 120, "keep-tabs-125.png").expect("125% keep tabs PNG failed");
    draw_system_tabs_gallery(&gfx, 96, "system-tabs-100.png").expect("100% system tabs PNG failed");
    draw_system_tabs_gallery(&gfx, 120, "system-tabs-125.png").expect("125% system tabs PNG failed");
    draw_quick_controls_subviews_gallery(&gfx, 96, "quick-controls-subviews-100.png")
        .expect("100% quick controls subviews PNG failed");
    draw_quick_controls_subviews_gallery(&gfx, 120, "quick-controls-subviews-125.png")
        .expect("125% quick controls subviews PNG failed");
    draw_widgets_tab_gallery(&gfx, 96, "widgets-tab-100.png").expect("100% widgets tab PNG failed");
    draw_widgets_tab_gallery(&gfx, 120, "widgets-tab-125.png").expect("125% widgets tab PNG failed");
    let island_125 = draw_island_states_gallery(&gfx, 120, "island-states-125.png")
        .expect("125% island PNG failed");
    let island_notch_100 = draw_island_notch_gallery(&gfx, 96, "island-notch-100.png")
        .expect("100% island notch PNG failed");
    let island_notch_125 = draw_island_notch_gallery(&gfx, 120, "island-notch-125.png")
        .expect("125% island notch PNG failed");
    crate::ui::tokens::with_test_transparency(false, || {
        draw_island_states_gallery(&gfx, 96, "island-dense-glass-100.png").expect("100% denser Glass PNG");
        draw_island_states_gallery(&gfx, 120, "island-dense-glass-125.png").expect("125% denser Glass PNG");
    });
    let widgets_100 = draw_widgets_states_gallery(&gfx, 96, "widgets-states-100.png")
        .expect("100% widgets PNG failed");
    let widgets_125 = draw_widgets_states_gallery(&gfx, 120, "widgets-states-125.png")
        .expect("125% widgets PNG failed");
    let widgets2_100 = draw_widgets2_states_gallery(&gfx, 96, "widgets2-states-100.png")
        .expect("100% widgets2 PNG failed");
    let widgets2_125 = draw_widgets2_states_gallery(&gfx, 120, "widgets2-states-125.png")
        .expect("125% widgets2 PNG failed");
    let notes_100 =
        draw_notes_states_gallery(&gfx, 96, "notes-states-100.png").expect("100% notes PNG failed");
    let notes_125 =
        draw_notes_states_gallery(&gfx, 120, "notes-states-125.png").expect("125% notes PNG failed");
    let edit_100 =
        draw_edit_mode_gallery(&gfx, 96, "edit-mode-100.png").expect("100% edit mode PNG failed");
    let edit_125 =
        draw_edit_mode_gallery(&gfx, 120, "edit-mode-125.png").expect("125% edit mode PNG failed");
    let zen_100 = draw_zen_rail_gallery(&gfx, 96, "zen-rail-100.png").expect("100% zen rail PNG failed");
    let zen_125 = draw_zen_rail_gallery(&gfx, 120, "zen-rail-125.png").expect("125% zen rail PNG failed");
    let settings_100 =
        draw_settings_gallery(&gfx, 96, "settings-100.png").expect("100% settings PNG failed");
    let settings_125 =
        draw_settings_gallery(&gfx, 120, "settings-125.png").expect("125% settings PNG failed");
    let launcher_100 = draw_launcher_gallery(&gfx, 96, "launcher-100.png").expect("100% launcher PNG failed");
    let launcher_125 = draw_launcher_gallery(&gfx, 120, "launcher-125.png").expect("125% launcher PNG failed");
    let dock_100 = draw_dock_gallery(&gfx, 96, "dock-100.png").expect("100% dock PNG failed");
    let dock_125 = draw_dock_gallery(&gfx, 120, "dock-125.png").expect("125% dock PNG failed");
    draw_dock_preview_gallery(&gfx, 96, "dock-preview-100.png").expect("100% dock preview PNG failed");
    draw_dock_preview_gallery(&gfx, 120, "dock-preview-125.png").expect("125% dock preview PNG failed");
    let settings_sheet_h = {
        let bytes = std::fs::read(&settings_100).expect("settings PNG must exist");
        gfx.decode_image(&bytes).expect("decode settings PNG").height
    };
    let edit_sheet_h = {
        let bytes = std::fs::read(&edit_100).expect("edit mode PNG must exist");
        gfx.decode_image(&bytes).expect("decode edit mode PNG").height
    };
    let notes_sheet_h = {
        let bytes = std::fs::read(&notes_100).expect("notes PNG must exist");
        gfx.decode_image(&bytes).expect("decode notes PNG").height
    };

    for (path, expected_w, expected_h) in [
        (&png_100, 800u32, 1096u32),
        (&png_125, 1000u32, 1370u32),
        (&bar_100, 880u32, 620u32),
        (&bar_125, 1100u32, 775u32),
        (&bar_tray_100, 624u32, 220u32),
        (&bar_tray_125, 780u32, 275u32),
        (&island_100, 880u32, 896u32),
        (&island_125, 1100u32, 1120u32),
        (&island_notch_100, 880u32, 592u32),
        (&island_notch_125, 1100u32, 740u32),
        (&widgets_100, 1068u32, 1300u32),
        (&widgets_125, 1335u32, 1625u32),
        (&widgets2_100, 736u32, 872u32),
        (&widgets2_125, 920u32, 1090u32),
        (&notes_100, 736u32, notes_sheet_h),
        (&notes_125, 920u32, notes_sheet_h * 5 / 4),
        (&edit_100, 800u32, edit_sheet_h),
        (&edit_125, 1000u32, edit_sheet_h * 5 / 4),
        (&zen_100, 880u32, 636u32),
        (&zen_125, 1100u32, 795u32),
        (&settings_100, (crate::settings::WIDTH * 2.0 + 48.0) as u32, settings_sheet_h),
        (&settings_125, ((crate::settings::WIDTH * 2.0 + 48.0) * 1.25) as u32, settings_sheet_h * 5 / 4),
        (&launcher_100, 1136u32, 684u32),
        (&launcher_125, 1420u32, 855u32),
        (&dock_100, 640u32, 564u32),
        (&dock_125, 800u32, 705u32),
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
