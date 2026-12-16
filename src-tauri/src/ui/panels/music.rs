// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's Music tab: art, titles and transport in one row, a wave
//! seek bar, two lyric lines, and a record with quick starts while idle.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use windows::core::Result;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::island::{HIT_AUDIO, HIT_BTN_NEXT, HIT_BTN_PLAY_PAUSE, HIT_BTN_PREV};
use crate::lyrics::{Lyric, LyricWindow};
use crate::media::{format_media_time, MediaAction, MediaPayload, PlaybackState};
use crate::ui::draw::{Icon, Painter};
use crate::ui::surface::ImageData;
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::tokens::{radii, with_alpha, FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::{Point, Rect};

const HIT_VOLUME: u32 = 506;
const HIT_MUTE: u32 = 507;
const HIT_LYRICS: u32 = 508;
const LYRIC_H: f32 = 74.0;
const LYRIC_GAP: f32 = 4.0;
pub const LYRIC_SCROLL_MS: u64 = 280;
const LYRIC_SEEK_JUMP_MS: u64 = 1500;
const HIT_SEEK: u32 = 510;
const HIT_PLACE: u32 = 520;

const LEFT: f32 = 16.0;
const WIDTH: f32 = 508.0;
/// The content area under the tab strip (290px panel height).
const AREA_TOP: f32 = 42.0;
const AREA_H: f32 = 240.0;
const ART: f32 = 88.0;
const SEEK_GAP: f32 = 24.0;
const CONTROLS_X: f32 = LEFT + WIDTH - 156.0;
const PLAY_R: f32 = 23.0;
const BUTTON_R: f32 = 22.0;
const VOLUME_X: f32 = CONTROLS_X + 32.0;
const VOLUME_W: f32 = LEFT + WIDTH - 10.0 - VOLUME_X;
const PRESS_MS: u64 = 260;
const WAVE_PERIOD_MS: u64 = 1400;
const WAVE_LEN: f32 = 17.0;
const WAVE_AMP: f32 = 3.2;
const DISC_R: f32 = 73.0;
const LABEL_R: f32 = 27.0;

const GLYPH_VOLUME: char = '\u{E995}';
const GLYPH_MUTED: char = '\u{E74F}';
const GLYPH_MUSIC: char = '\u{E8D6}';

/// Music apps offered while nothing plays, by their Start menu names.
const APPS: [&str; 3] = ["Spotify", "Apple Music", "Media Player"];
const SITES: [(&str, &str); 2] = [("YouTube Music", "https://music.youtube.com/"), ("YouTube", "https://www.youtube.com/")];

pub struct Input<'a> {
    pub media: &'a MediaPayload,
    pub art: Option<&'a ImageData>,
    pub position_ms: u64,
    pub lyric: Lyric,
    /// The player's own level, else the speakers' master.
    pub volume: Option<(f32, bool)>,
    pub output_label: &'a str,
    pub last: Option<&'a Last>,
    pub places: &'a [String],
    pub now_ms: u64,
    pub animate: bool,
    /// Optional fixed transition progress (`0.0..=1.0`) for deterministic gallery snapshots.
    pub lyric_progress_override: Option<f32>,
}

/// Ease-out cubic (`1 - (1 - t)^3`) for smooth line-by-line lyric scrolling.
pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Pure motion state for line-by-line lyric scrolling.
/// Scrolls smoothly (`280 ms`, ease-out cubic) on a natural 1-line advance and snaps
/// immediately on track change, seek/scrub, multi-line skip, or when animations are off.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LyricMotionState {
    track_id: Option<u64>,
    last_index: Option<usize>,
    initialized: bool,
    last_position_ms: u64,
    scroll_from_px: f32,
    started_at_ms: Option<u64>,
}

impl LyricMotionState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_animating(&self, now_ms: u64) -> bool {
        self.started_at_ms
            .is_some_and(|start| now_ms.saturating_sub(start) < LYRIC_SCROLL_MS)
    }

    /// Advances motion state and returns `(offset_y_px, eased_progress)` where
    /// `(0.0, 1.0)` means settled/snapped.
    pub fn update(
        &mut self,
        track_id: u64,
        index: Option<usize>,
        position_ms: u64,
        step_px: f32,
        now_ms: u64,
        animate: bool,
    ) -> (f32, f32) {
        if !animate || !self.initialized || self.track_id != Some(track_id) {
            self.track_id = Some(track_id);
            self.last_index = index;
            self.initialized = true;
            self.last_position_ms = position_ms;
            self.scroll_from_px = 0.0;
            self.started_at_ms = None;
            return (0.0, 1.0);
        }

        if index != self.last_index {
            let is_next_line = match (self.last_index, index) {
                (None, Some(0)) => true,
                (Some(prev), Some(next)) => next == prev.saturating_add(1),
                _ => false,
            };
            let forward_within_window = position_ms >= self.last_position_ms
                && position_ms.saturating_sub(self.last_position_ms) <= LYRIC_SEEK_JUMP_MS;
            if is_next_line && forward_within_window && step_px > 0.0 {
                self.scroll_from_px = step_px;
                self.started_at_ms = Some(now_ms);
            } else {
                self.scroll_from_px = 0.0;
                self.started_at_ms = None;
            }
            self.last_index = index;
        } else if position_ms.abs_diff(self.last_position_ms) > LYRIC_SEEK_JUMP_MS {
            self.scroll_from_px = 0.0;
            self.started_at_ms = None;
        }

        self.last_position_ms = position_ms;

        if let Some(start) = self.started_at_ms {
            let elapsed = now_ms.saturating_sub(start);
            if elapsed >= LYRIC_SCROLL_MS {
                self.started_at_ms = None;
                self.scroll_from_px = 0.0;
                (0.0, 1.0)
            } else {
                let eased = ease_out_cubic(elapsed as f32 / LYRIC_SCROLL_MS as f32);
                (self.scroll_from_px * (1.0 - eased), eased)
            }
        } else {
            (0.0, 1.0)
        }
    }
}

/// What played last, for the idle record.
#[derive(Clone)]
pub struct Last {
    pub title: String,
    pub artist: String,
    pub art: Option<Arc<ImageData>>,
}

#[derive(Clone, Copy)]
enum Drag {
    Seek(f32),
    Volume,
}

thread_local! {
    static DRAG: Cell<Option<Drag>> = const { Cell::new(None) };
    static PRESSED: Cell<Option<(u32, u64)>> = const { Cell::new(None) };
    static OUTPUT_CHIP: Cell<Rect> = const { Cell::new(Rect::new(0.0, 0.0, 0.0, 0.0)) };
    static LAST: RefCell<Option<Last>> = const { RefCell::new(None) };
    static LYRIC_MOTION: RefCell<LyricMotionState> = RefCell::new(LyricMotionState::default());
}

pub fn reset_motion() {
    LYRIC_MOTION.with(|m| m.borrow_mut().reset());
}

pub fn remember(media: &MediaPayload, art: Option<Arc<ImageData>>) {
    if media.status != PlaybackState::Idle && !media.title.is_empty() {
        LAST.with(|slot| *slot.borrow_mut() = Some(Last { title: media.title.clone(), artist: media.artist.clone(), art }));
    }
}

pub fn last() -> Option<Last> {
    LAST.with(|slot| slot.borrow().clone())
}

/// Where the output-device chip was last painted, for the audio popover.
pub fn output_chip() -> Rect {
    OUTPUT_CHIP.get()
}

/// Up to three things to start: one installed music app, then the websites.
pub fn places(installed: impl Fn(&str) -> bool) -> Vec<String> {
    APPS.iter().copied().filter(|name| installed(name)).take(1)
        .chain(SITES.iter().map(|(name, _)| *name))
        .map(str::to_owned).collect()
}

fn open_place(name: &str) {
    if let Some((_, url)) = SITES.iter().find(|(site, _)| *site == name) {
        crate::launcher::open_uri(url);
    } else if let Some(entry) = crate::launcher::snapshot()
        .and_then(|index| index.iter().find(|e| e.name.eq_ignore_ascii_case(name)).cloned())
    {
        crate::launcher::open(entry, |_| {});
    }
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn centered() -> TextOptions {
    TextOptions { align: TextAlign::Center, valign: VertAlign::Center, ..TextOptions::single_line() }
}

fn press_glow(age_ms: u64) -> Option<f32> {
    (age_ms < PRESS_MS).then(|| 1.0 - age_ms as f32 / PRESS_MS as f32)
}

/// Points of the played part: a sine that eases flat into the thumb.
fn wave(x0: f32, x1: f32, y: f32, amp: f32, phase: f32) -> Vec<Point> {
    const STEP: f32 = 1.5;
    if x1 <= x0 {
        return Vec::new();
    }
    let k = std::f32::consts::TAU / WAVE_LEN;
    (0..=((x1 - x0) / STEP).ceil() as usize)
        .map(|i| {
            let x = (x0 + i as f32 * STEP).min(x1);
            let t = ((x1 - x) / 10.0).clamp(0.0, 1.0);
            Point::new(x, y - amp * t * t * (3.0 - 2.0 * t) * ((x - x0) * k - phase).sin())
        })
        .collect()
}

/// How soon the tab must repaint: every frame while the wave moves or a
/// press fades, once a second for a still but running clock.
pub fn frame_ms(input: &Input<'_>) -> Option<u32> {
    let playing = input.media.status == PlaybackState::Playing;
    let fading = PRESSED.get().is_some_and(|(_, at)| input.now_ms.saturating_sub(at) <= PRESS_MS);
    let lyric_scrolling = input.animate
        && matches!(input.lyric, Lyric::Lines(_))
        && LYRIC_MOTION.with(|m| m.borrow().is_animating(input.now_ms));
    if input.animate && (fading || lyric_scrolling || (playing && input.media.duration_ms > 0)) {
        Some(33)
    } else {
        playing.then_some(1000)
    }
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    if input.media.status == PlaybackState::Idle {
        return paint_idle(p, hits, theme, input);
    }
    let pal = &theme.palette;
    let media = input.media;
    let playing = media.status == PlaybackState::Playing;
    let top = (AREA_TOP + (AREA_H - (ART + SEEK_GAP + 27.0 + LYRIC_H)) / 2.0).round();
    let phase = (input.animate && playing)
        .then(|| (input.now_ms % WAVE_PERIOD_MS) as f32 / WAVE_PERIOD_MS as f32 * std::f32::consts::TAU);

    // Art, dimmed while paused, with three level bars on its corner.
    let art = Rect::new(LEFT, top, ART, ART);
    p.fill_rounded_rect(art, radii::COVER_LG, pal.line)?;
    match input.art {
        Some(image) => p.draw_image(image, art, radii::COVER_LG)?,
        None => p.draw_glyph(GLYPH_MUSIC, art, 28.0, pal.text_muted)?,
    }
    if !playing {
        p.fill_rounded_rect(art, radii::COVER_LG, with_alpha(pal.solid, 0.4))?;
    }
    let badge = Rect::new(art.right() - 19.0, art.bottom() - 19.0, 24.0, 24.0);
    p.fill_rounded_rect(badge, 8.0, pal.accent)?;
    for (i, (speed, offset)) in [(1.0, 0.0), (2.0, 1.9), (3.0, 4.1)].into_iter().enumerate() {
        let level: f32 = phase.map_or(0.55, |ph| 0.625 + 0.375 * (ph * speed + offset).sin());
        let h = 13.0 * level;
        p.fill_rounded_rect(Rect::new(badge.x + 5.5 + 5.0 * i as f32, badge.y + 18.5 - h, 3.0, h), 1.5, pal.on_accent)?;
    }

    // Titles and chips.
    let tx = art.right() + 18.0;
    let tw = CONTROLS_X + 28.0 - BUTTON_R - 16.0 - tx;
    let mid = top + ART / 2.0;
    let title = if media.title.is_empty() { "Unknown title" } else { media.title.as_str() };
    p.draw_text(title, Rect::new(tx, mid - 32.0, tw, 26.0), inter(FontWeight::Bold, 18.0), pal.ink, TextOptions::single_line())?;
    let app = crate::media::friendly_app_name(&media.app_name, &media.source_app_id);
    let (second, app_chip) = if media.artist.is_empty() { (app.as_str(), "") } else { (media.artist.as_str(), app.as_str()) };
    p.draw_text(second, Rect::new(tx, mid - 5.0, tw, 20.0), inter(FontWeight::SemiBold, 13.0), pal.accent, TextOptions::single_line())?;
    let chip_style = inter(FontWeight::SemiBold, 11.0);
    let mut x = tx;
    let mut chip = |p: &Painter<'_>, label: &str, color, fill| -> Result<Option<Rect>> {
        let left = tx + tw - x;
        if label.is_empty() || left < 30.0 {
            return Ok(None);
        }
        let (w, _) = p.measure_text(label, chip_style, TextOptions::single_line(), 200.0, 18.0)?;
        let r = Rect::new(x, mid + 19.0, (w.ceil() + 14.0).min(left), 18.0);
        p.fill_rounded_rect(r, 9.0, fill)?;
        p.draw_text(label, r.inset(5.0, 0.0), chip_style, color, centered())?;
        x += r.width + 6.0;
        Ok(Some(r))
    };
    chip(p, app_chip, pal.text_muted, pal.line)?;
    if !playing {
        chip(p, "Paused", pal.accent, with_alpha(pal.accent, 0.15))?;
    }
    if let Some(r) = chip(p, input.output_label, pal.ink, pal.line)? {
        OUTPUT_CHIP.set(r);
        hits.push_rounded(HIT_AUDIO, r, 9.0, CursorKind::Hand);
    }

    // Transport.
    let cy = top + 34.0;
    let buttons = [
        (HIT_BTN_PREV, CONTROLS_X + 28.0, Icon::Prev, media.controls.can_previous),
        (HIT_BTN_PLAY_PAUSE, CONTROLS_X + 82.0, if playing { Icon::Pause } else { Icon::Play }, media.controls.can_play_pause),
        (HIT_BTN_NEXT, CONTROLS_X + 134.0, Icon::Next, media.controls.can_next),
    ];
    for (id, cx, icon, enabled) in buttons {
        let center = Point::new(cx, cy);
        if let Some(k) = PRESSED.get().filter(|(pressed, _)| *pressed == id)
            .and_then(|(_, at)| press_glow(input.now_ms.saturating_sub(at)))
        {
            p.fill_circle(center, BUTTON_R * (0.9 + 0.35 * (1.0 - k)), with_alpha(pal.ink, 0.25 * k))?;
        }
        let mut color = if enabled { pal.ink } else { pal.disabled_ink() };
        if id == HIT_BTN_PLAY_PAUSE {
            p.fill_circle(center, PLAY_R, if enabled { pal.accent } else { pal.line })?;
            if enabled {
                color = pal.on_accent;
            }
        }
        p.draw_icon(icon, Rect::new(cx - 8.0, cy - 8.0, 16.0, 16.0), color)?;
        if enabled {
            hits.push_rect(id, Rect::new(cx - BUTTON_R, cy - BUTTON_R, 2.0 * BUTTON_R, 2.0 * BUTTON_R), CursorKind::Hand);
        }
    }

    // Volume under the buttons.
    if let Some((level, muted)) = input.volume {
        let y = top + ART - 10.0;
        let icon = Rect::new(CONTROLS_X + 4.0, y - 10.0, 20.0, 20.0);
        p.draw_glyph(if muted || level == 0.0 { GLYPH_MUTED } else { GLYPH_VOLUME }, icon, 13.0, pal.text_muted)?;
        hits.push_rect(HIT_MUTE, icon, CursorKind::Hand);
        p.draw_progress_line(Rect::new(VOLUME_X, y - 2.0, VOLUME_W, 4.0), level, pal.line,
            if muted { pal.text_muted } else { pal.accent })?;
        hits.push_rect(HIT_VOLUME, Rect::new(VOLUME_X - 4.0, y - 10.0, VOLUME_W + 8.0, 20.0), CursorKind::Hand);
    }

    // Seek wave and times.
    let duration = media.duration_ms;
    let fraction = match (DRAG.get(), duration) {
        (Some(Drag::Seek(f)), _) => f,
        (_, 0) => 0.0,
        (_, d) => (input.position_ms as f32 / d as f32).clamp(0.0, 1.0),
    };
    let seek_y = top + ART + SEEK_GAP;
    let (x0, x1) = (LEFT + 1.5, LEFT + WIDTH - 1.5);
    let thumb = x0 + (x1 - x0) * fraction;
    let played = if playing { pal.accent } else { with_alpha(pal.accent, 0.63) };
    for pair in wave(x0, thumb - 6.0, seek_y, if phase.is_some() { WAVE_AMP } else { 0.0 }, phase.unwrap_or(0.0)).windows(2) {
        p.draw_line(pair[0], pair[1], 3.0, played)?;
    }
    if thumb + 6.0 < x1 {
        p.fill_rounded_rect(Rect::new(thumb + 6.0, seek_y - 1.5, x1 - thumb - 6.0, 3.0), 1.5, pal.line)?;
    }
    p.fill_rounded_rect(Rect::new(thumb - 2.0, seek_y - 8.0, 4.0, 16.0), 2.0, pal.ink)?;
    if duration > 0 && media.controls.can_seek {
        hits.push_rect(HIT_SEEK, Rect::new(LEFT, seek_y - 12.0, WIDTH, 24.0), CursorKind::Hand);
    }
    let times = Rect::new(LEFT, seek_y + 9.0, WIDTH, 18.0);
    let shown = (f64::from(fraction) * duration as f64) as u64;
    p.draw_text(&format_media_time(shown), times, theme.text.island_mono, pal.text_muted, TextOptions::single_line())?;
    if duration > 0 {
        p.draw_text(&format!("-{}", format_media_time(duration.saturating_sub(shown))), times, theme.text.island_mono,
            pal.text_muted, TextOptions { align: TextAlign::End, ..TextOptions::single_line() })?;
    }

    let y = times.y + 24.0;
    let lyric_rect = Rect::new(LEFT, y, WIDTH, LYRIC_H);
    match &input.lyric {
        Lyric::Lines(win) => paint_synced_lyrics(p, theme, lyric_rect, win, input)?,
        Lyric::Missing => {
            reset_motion();
            p.draw_text("No lyrics for this track", Rect::new(LEFT, y + 26.0, WIDTH, 18.0),
                inter(FontWeight::Regular, 12.0), pal.text_muted, centered())?;
        }
        Lyric::Waiting => {
            reset_motion();
            p.draw_text("Looking for lyrics…", Rect::new(LEFT, y + 26.0, WIDTH, 18.0),
                inter(FontWeight::Regular, 12.0), pal.text_muted, centered())?;
        }
        // Opt in: turning lyrics on sends the title and artist to a web service.
        Lyric::Off => {
            reset_motion();
            let button = Rect::new(LEFT + (WIDTH - 130.0) / 2.0, y + 14.0, 130.0, 24.0);
            p.fill_rounded_rect(button, 12.0, pal.line)?;
            p.draw_text("Show lyrics", button, inter(FontWeight::SemiBold, 12.0), pal.ink, centered())?;
            hits.push_rounded(HIT_LYRICS, button, 12.0, CursorKind::Hand);
            p.draw_text("Sends the song title and artist to lrclib.net", Rect::new(LEFT, y + 42.0, WIDTH, 16.0),
                inter(FontWeight::Regular, 10.5), pal.text_muted, centered())?;
        }
    }
    Ok(())
}

fn lerp_color(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let t = t.clamp(0.0, 1.0);
    D2D1_COLOR_F {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

fn lyric_wrap_opts() -> TextOptions {
    TextOptions {
        align: TextAlign::Center,
        valign: VertAlign::Top,
        wrap: true,
        ellipsis: true,
        ..TextOptions::default()
    }
}

fn measure_lyric_height(p: &Painter<'_>, text: &str, style: TypeStyle, max_w: f32, single_h: f32) -> f32 {
    if text.is_empty() {
        return single_h;
    }
    let max_h = single_h * 2.0;
    p.measure_text(text, style, lyric_wrap_opts(), max_w, max_h)
        .map_or(single_h, |(_, h)| h.ceil().clamp(single_h, max_h))
}

fn paint_synced_lyrics(
    p: &Painter<'_>,
    theme: &Theme,
    viewport: Rect,
    win: &LyricWindow,
    input: &Input<'_>,
) -> Result<()> {
    let pal = &theme.palette;
    let active_style = inter(FontWeight::Bold, 14.0);
    let side_style = inter(FontWeight::Regular, 12.0);
    let active_single_h = 18.0;
    let side_single_h = 15.0;

    let prev2_h = measure_lyric_height(p, &win.prev2, side_style, viewport.width, side_single_h);
    let prev_h = measure_lyric_height(p, &win.prev, side_style, viewport.width, side_single_h);
    let cur_h = measure_lyric_height(p, &win.current, active_style, viewport.width, active_single_h);
    let next_h = measure_lyric_height(p, &win.next, side_style, viewport.width, side_single_h);

    let step_px = (prev_h + cur_h) * 0.5 + LYRIC_GAP;
    let (offset_y, progress) = if let Some(override_t) = input.lyric_progress_override {
        let eased = ease_out_cubic(override_t);
        (step_px * (1.0 - eased), eased)
    } else {
        LYRIC_MOTION.with(|m| {
            m.borrow_mut().update(
                win.track_id,
                win.index,
                input.position_ms,
                step_px,
                input.now_ms,
                input.animate,
            )
        })
    };

    let mid_y = viewport.y + viewport.height * 0.5;
    let cur_y = mid_y - cur_h * 0.5 + offset_y;
    let prev_y = cur_y - LYRIC_GAP - prev_h;
    let prev2_y = prev_y - LYRIC_GAP - prev2_h;
    let next_y = cur_y + cur_h + LYRIC_GAP;

    let muted_prev = with_alpha(pal.text_muted, 0.72);
    let muted_next = with_alpha(pal.text_muted, 0.78);
    let prev2_color = with_alpha(pal.text_muted, 0.72 * (1.0 - progress));
    let prev_color = lerp_color(pal.ink, muted_prev, progress);
    let cur_color = lerp_color(muted_next, pal.ink, progress);
    let next_color = with_alpha(pal.text_muted, 0.78 * progress);
    let opts = lyric_wrap_opts();

    p.with_clip(viewport, |p| {
        if !win.prev2.is_empty() && progress < 0.99 {
            p.draw_text(&win.prev2, Rect::new(viewport.x, prev2_y, viewport.width, prev2_h), side_style, prev2_color, opts)?;
        }
        if !win.prev.is_empty() {
            p.draw_text(&win.prev, Rect::new(viewport.x, prev_y, viewport.width, prev_h), side_style, prev_color, opts)?;
        }
        if !win.current.is_empty() {
            p.draw_text(&win.current, Rect::new(viewport.x, cur_y, viewport.width, cur_h), active_style, cur_color, opts)?;
        }
        if !win.next.is_empty() {
            p.draw_text(&win.next, Rect::new(viewport.x, next_y, viewport.width, next_h), side_style, next_color, opts)?;
        }
        Ok(())
    })
}

fn paint_idle(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    let pal = &theme.palette;
    let cy = AREA_TOP + AREA_H / 2.0 - 20.0;
    let center = Point::new(LEFT + 8.0 + DISC_R, cy);
    p.fill_circle(center, DISC_R, pal.line)?;
    for groove in [0.46, 0.55, 0.64, 0.73, 0.83, 0.93, 1.0] {
        p.stroke_circle(center, DISC_R * groove, 1.0, pal.line)?;
    }
    let label = Rect::new(center.x - LABEL_R, cy - LABEL_R, 2.0 * LABEL_R, 2.0 * LABEL_R);
    match input.last.and_then(|last| last.art.as_deref()) {
        Some(image) => p.draw_image(image, label, LABEL_R)?,
        None => p.fill_circle(center, LABEL_R, pal.accent)?,
    }
    p.fill_circle(center, 3.5, pal.solid)?;
    // The arm, put aside.
    let arm = center.x + DISC_R + 17.0;
    let (top, bottom) = (cy - DISC_R + 12.0, cy + DISC_R - 34.0);
    p.fill_circle(Point::new(arm, top), 8.0, pal.line)?;
    p.fill_circle(Point::new(arm, top), 3.5, pal.text_muted)?;
    p.draw_line(Point::new(arm, top), Point::new(arm, bottom), 2.5, pal.text_muted)?;
    p.draw_line(Point::new(arm, bottom), Point::new(arm - 5.0, bottom + 14.0), 2.5, pal.text_muted)?;
    p.draw_line(Point::new(arm - 5.0, bottom + 14.0), Point::new(arm - 8.5, bottom + 24.0), 6.0, pal.text_muted)?;

    let tx = arm + 22.0;
    let tw = LEFT + WIDTH - tx;
    p.draw_text("Nothing playing", Rect::new(tx, cy - 46.0, tw, 26.0), inter(FontWeight::Bold, 18.0), pal.ink, TextOptions::single_line())?;
    let second = match input.last {
        Some(last) if !last.artist.is_empty() => format!("Last: {} · {}", last.title, last.artist),
        Some(last) => format!("Last: {}", last.title),
        None => "Whatever you start shows up here".to_owned(),
    };
    p.draw_text(&second, Rect::new(tx, cy - 16.0, tw, 20.0), inter(FontWeight::Regular, 12.0), pal.text_muted, TextOptions::single_line())?;

    let style = inter(FontWeight::SemiBold, 12.0);
    let (mut x, mut y) = (tx, cy + 18.0);
    for (i, name) in input.places.iter().enumerate() {
        let (text_w, _) = p.measure_text(name, style, TextOptions::single_line(), 200.0, 32.0)?;
        let w = (text_w.ceil() + 45.0).min(tw);
        if x + w > tx + tw {
            (x, y) = (tx, y + 40.0);
        }
        let pill = Rect::new(x, y, w, 32.0);
        p.fill_rounded_rect(pill, 16.0, pal.line)?;
        p.draw_glyph(GLYPH_MUSIC, Rect::new(x + 11.0, y + 8.0, 16.0, 16.0), 13.0, pal.text_muted)?;
        p.draw_text(name, Rect::new(x + 34.0, y, w - 40.0, 32.0), style, pal.ink, TextOptions::single_line())?;
        hits.push_rounded(HIT_PLACE + i as u32, pill, 16.0, CursorKind::Hand);
        x += w + 8.0;
    }
    Ok(())
}

fn seek_fraction(x: f32) -> f32 {
    ((x - LEFT) / WIDTH).clamp(0.0, 1.0)
}

fn set_volume_at(x: f32) {
    let value = ((x - VOLUME_X) / VOLUME_W).clamp(0.0, 1.0);
    if crate::audio_devices::snapshot().app.is_some() {
        crate::audio_devices::set_app_volume(value);
    } else {
        crate::audio_devices::set_volume(value);
    }
}

pub fn pointer(event: PointerEvent, now_ms: u64) {
    match event {
        PointerEvent::MouseDown { id: HIT_SEEK, pos } => DRAG.set(Some(Drag::Seek(seek_fraction(pos.x)))),
        PointerEvent::MouseDown { id: HIT_VOLUME, pos } => {
            DRAG.set(Some(Drag::Volume));
            set_volume_at(pos.x);
        }
        PointerEvent::MouseDown { id: id @ (HIT_BTN_PREV | HIT_BTN_PLAY_PAUSE | HIT_BTN_NEXT), .. } => {
            PRESSED.set(Some((id, now_ms)));
        }
        PointerEvent::HoverMove { pos, .. } => match DRAG.get() {
            Some(Drag::Seek(_)) => DRAG.set(Some(Drag::Seek(seek_fraction(pos.x)))),
            Some(Drag::Volume) => set_volume_at(pos.x),
            None => return,
        },
        PointerEvent::MouseUp { pos, .. } => {
            if let Some(Drag::Seek(_)) = DRAG.take() {
                let media = crate::media::current_native_snapshot().payload;
                if media.controls.can_seek {
                    let ms = (media.duration_ms as f64 * f64::from(seek_fraction(pos.x))).round() as u64;
                    crate::media::send_control(MediaAction::Seek(ms), Some(media.source_app_id));
                }
            }
        }
        PointerEvent::Click { id: HIT_LYRICS, .. } => {
            if let Err(error) = crate::config::update_config_key("island", "lyrics", true) {
                crate::logger::warn(error);
            }
            crate::lyrics::refresh(&crate::media::current_native_snapshot().payload);
        }
        PointerEvent::Click { id: HIT_MUTE, .. } => {
            let audio = crate::audio_devices::snapshot();
            if audio.app.is_some() {
                crate::audio_devices::toggle_app_mute();
            } else {
                crate::audio_devices::toggle_mute();
            }
        }
        PointerEvent::Click { id, .. } if id >= HIT_PLACE => {
            let index = crate::launcher::snapshot();
            let names = places(|name| index.as_ref().is_some_and(|i| i.iter().any(|e| e.name.eq_ignore_ascii_case(name))));
            match names.get((id - HIT_PLACE) as usize) {
                Some(name) => open_place(name),
                None => return,
            }
        }
        _ => return,
    }
    crate::island::redraw_tab();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_eases_flat_into_the_thumb() {
        let points = wave(0.0, 100.0, 10.0, 3.0, 1.0);
        assert_eq!(points.last().unwrap().x, 100.0);
        assert!((points.last().unwrap().y - 10.0).abs() < 1e-3);
        assert!(points.iter().any(|p| (p.y - 10.0).abs() > 1.0));
    }

    #[test]
    fn offers_one_installed_app_then_websites() {
        assert_eq!(places(|name| name != "Spotify"), ["Apple Music", "YouTube Music", "YouTube"]);
        assert_eq!(places(|_| false), ["YouTube Music", "YouTube"]);
    }

    #[test]
    fn lyric_motion_scrolls_smoothly_on_next_line_and_snaps_on_seek_or_track_change() {
        let mut m = LyricMotionState::default();

        // 1. Initial load snaps without animating.
        assert_eq!(m.update(1, Some(0), 1_000, 22.0, 100, true), (0.0, 1.0));
        assert!(!m.is_animating(100));

        // 2. Natural 1-line advance starts a 280 ms ease-out cubic scroll.
        let (off0, p0) = m.update(1, Some(1), 2_200, 22.0, 200, true);
        assert!((off0 - 22.0).abs() < 1e-3 && p0 == 0.0);
        assert!(m.is_animating(200));

        // Mid-scroll (140 ms -> raw t=0.5, ease_out_cubic(0.5) = 0.875).
        let (off_mid, p_mid) = m.update(1, Some(1), 2_340, 22.0, 340, true);
        assert!((p_mid - 0.875).abs() < 1e-3);
        assert!((off_mid - 22.0 * 0.125).abs() < 1e-3);
        assert!(m.is_animating(340));

        // Settled at >= 280 ms.
        assert_eq!(m.update(1, Some(1), 2_500, 22.0, 500, true), (0.0, 1.0));
        assert!(!m.is_animating(500));

        // 3. Wrapped 2-line dynamic height scrolls exact pixel distance (e.g. 38.0 px).
        let (off_wrap, _) = m.update(1, Some(2), 3_500, 38.0, 600, true);
        assert!((off_wrap - 38.0).abs() < 1e-3);

        // 4. Backward seek snaps immediately.
        assert_eq!(m.update(1, Some(1), 2_000, 22.0, 650, true), (0.0, 1.0));
        assert!(!m.is_animating(650));

        // 5. Multi-line skip (> 1 line) snaps immediately.
        assert_eq!(m.update(1, Some(4), 3_000, 22.0, 700, true), (0.0, 1.0));
        assert!(!m.is_animating(700));

        // 6. Fast-forward scrub (> 1500 ms) snaps even if next line is +1.
        assert_eq!(m.update(1, Some(5), 6_000, 22.0, 750, true), (0.0, 1.0));
        assert!(!m.is_animating(750));

        // 7. Track change snaps immediately.
        let _ = m.update(1, Some(6), 7_000, 22.0, 800, true);
        assert!(m.is_animating(800));
        assert_eq!(m.update(2, Some(0), 500, 22.0, 850, true), (0.0, 1.0));
        assert!(!m.is_animating(850));

        // 8. Windows animations off snaps immediately.
        assert_eq!(m.update(2, Some(1), 1_500, 22.0, 900, false), (0.0, 1.0));
        assert!(!m.is_animating(900));

        // 9. Reset stops any in-flight scroll cleanly.
        let _ = m.update(2, Some(2), 2_500, 22.0, 1_000, true);
        assert!(m.is_animating(1_000));
        m.reset();
        assert!(!m.is_animating(1_000));
    }
}
