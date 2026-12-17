//! Three-tab Ink Dashboard (`Overview`, `Focus`, `System`) shared by the pinned desktop
//! Dashboard surface and the Zen Rail chip popover.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{atomic::AtomicBool, Arc},
};

use windows::core::Result;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, IsWindow, KillTimer, SetTimer, SetWindowPos, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE,
};

use crate::bar::current_local_time;
use crate::config::{DashboardPlacement, DashboardTab, DesktopMode, WidgetPosition};
use crate::island::{format_media_subtitle, format_media_title, format_pomodoro_phase, format_pomodoro_time};
use crate::media::{MediaAction, PlaybackState};
use crate::monitor::MonitorInfo;
use crate::pomodoro::{PomodoroAction, PomodoroStatus};
use crate::widgets::WidgetId;

use super::draw::{Icon, Painter};
use super::fonts::{TextAlign, TextOptions, VertAlign};
use super::notes_card::{
    decode_notes_hit, paint_notes_content, populate_notes_hits, scroll_after_wheel_in,
    NotesCardState, NotesFieldHost, NotesHit, NOTES_FIELD_TIMER_ID,
};
use super::tokens::{with_alpha, FontWeight, Theme, TypeStyle};
use super::window::{
    CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler,
};
use super::{widgets, DpiScale, Point, Rect, Size};

pub(crate) const PREFERRED_SIZE: Size = Size::new(640.0, 400.0);
pub(crate) const MIN_SIZE: Size = Size::new(640.0, 320.0);
const SHORT_SIZE: Size = Size::new(384.0, 232.0);
const PADDING: f32 = 16.0;
const HEADER_HEIGHT: f32 = 34.0;
const STRIP_HEIGHT: f32 = 44.0;
const POPUP_ACTION_HEIGHT: f32 = 28.0;
const RESIZE_HANDLE: f32 = 21.0;
const CLOCK_MINUTE_TIMER_ID: usize = 6401;

const HIT_FRAME: u32 = 1;
const HIT_RESIZE: u32 = 2;
const HIT_EXPAND: u32 = 3;
const HIT_TAB_OVERVIEW: u32 = 10;
const HIT_TAB_FOCUS: u32 = 11;
const HIT_TAB_SYSTEM: u32 = 12;
const HIT_EDIT_TOGGLE: u32 = 13;
const HIT_MOVE_RESIZE: u32 = 14;
const HIT_FOCUS_JUMP: u32 = 15;
const HIT_MEDIA_PREV: u32 = 20;
const HIT_MEDIA_PLAY: u32 = 21;
const HIT_MEDIA_NEXT: u32 = 22;
const HIT_POMO_TOGGLE: u32 = 25;
const HIT_POMO_RESET: u32 = 26;
const HIT_POMO_SKIP: u32 = 27;
const HIT_SECTION_BASE: u32 = 40;
const HIT_OVERVIEW_NOTE_BASE: u32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Clock,
    Weather,
    NowPlaying,
    FocusTimer,
    Notes,
    System,
    Power,
}

impl Section {
    pub(crate) const ALL: [Self; 7] = [
        Self::Clock,
        Self::Weather,
        Self::NowPlaying,
        Self::FocusTimer,
        Self::Notes,
        Self::System,
        Self::Power,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Clock => 0,
            Self::Weather => 1,
            Self::NowPlaying => 2,
            Self::FocusTimer => 3,
            Self::Notes => 4,
            Self::System => 5,
            Self::Power => 6,
        }
    }

    pub(crate) const fn config_key(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Weather => "weather",
            Self::NowPlaying => "now_playing",
            Self::FocusTimer => "focus_timer",
            Self::Notes => "notes",
            Self::System => "system",
            Self::Power => "batteries",
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Clock => "Clock",
            Self::Weather => "Weather",
            Self::NowPlaying => "Now Playing",
            Self::FocusTimer => "Focus Timer",
            Self::Notes => "Notes",
            Self::System => "System",
            Self::Power => "Power",
        }
    }

    pub(crate) const fn widget(self) -> WidgetId {
        match self {
            Self::Clock => WidgetId::Clock,
            Self::Weather => WidgetId::Weather,
            Self::NowPlaying => WidgetId::NowPlaying,
            Self::FocusTimer => WidgetId::Pomodoro,
            Self::Notes => WidgetId::Notes,
            Self::System => WidgetId::System,
            Self::Power => WidgetId::Batteries,
        }
    }

    fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View {
    Canvas,
    Compact(Section),
    Expanded,
}

impl View {
    pub(crate) fn fit(self, requested: Size, available: Size) -> Size {
        let (want, min) = match self {
            Self::Canvas => (requested, MIN_SIZE),
            Self::Compact(_) => (SHORT_SIZE, SHORT_SIZE),
            Self::Expanded => (PREFERRED_SIZE, MIN_SIZE),
        };
        Size::new(
            want.width.max(min.width).min(available.width.max(1.0)),
            want.height.max(min.height).min(available.height.max(1.0)),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sections(u8);

impl Sections {
    pub(crate) fn from_config(cfg: &crate::config::WidgetsConfig) -> Self {
        let s = cfg.dashboard.sections;
        let mut out = Self::default();
        if s.clock {
            out.insert(Section::Clock);
        }
        if s.weather {
            out.insert(Section::Weather);
        }
        if s.now_playing {
            out.insert(Section::NowPlaying);
        }
        if s.focus_timer {
            out.insert(Section::FocusTimer);
        }
        if s.notes {
            out.insert(Section::Notes);
        }
        if s.system {
            out.insert(Section::System);
        }
        if s.batteries {
            out.insert(Section::Power);
        }
        out
    }

    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) fn provider_mask(self, view: View) -> u8 {
        match view {
            View::Compact(selected) => selected.widget().bit(),
            View::Canvas | View::Expanded => Section::ALL
                .into_iter()
                .filter(|&section| self.contains(section))
                .fold(0, |mask, section| mask | section.widget().bit()),
        }
    }

    pub(crate) fn insert(&mut self, section: Section) {
        self.0 |= 1 << section.index();
    }

    pub(crate) fn contains(self, section: Section) -> bool {
        self.0 & (1 << section.index()) != 0
    }
}

#[derive(Debug)]
pub(crate) struct Layout {
    pub(crate) frame: Rect,
    pub(crate) header: Option<Rect>,
    pub(crate) tabs: [Option<(DashboardTab, Rect)>; 3],
    pub(crate) edit_button: Option<Rect>,
    pub(crate) action: Option<Rect>,
    pub(crate) empty_cta: Option<Rect>,
    pub(crate) body: Rect,
    pub(crate) telemetry_strip: Option<Rect>,
    pub(crate) dividers: Vec<Rect>,
    sections: [Option<Rect>; 7],
}

impl Layout {
    fn set(&mut self, section: Section, rect: Rect) {
        self.sections[section.index()] = Some(rect);
    }

    pub(crate) fn section(&self, section: Section) -> Option<Rect> {
        self.sections[section.index()]
    }
}

pub(crate) fn layout(size: Size, view: View, tab: DashboardTab, visible: Sections) -> Layout {
    let frame = Rect::from_size(size.width, size.height);
    let pad = PADDING.min(size.width.min(size.height) * 0.08);
    let mut body = frame.inset(pad, pad);
    let mut out = Layout {
        frame,
        header: None,
        tabs: [None; 3],
        edit_button: None,
        action: None,
        empty_cta: None,
        body,
        telemetry_strip: None,
        dividers: Vec::new(),
        sections: [None; 7],
    };

    if let View::Compact(section) = view {
        let action_h = POPUP_ACTION_HEIGHT.min(body.height * 0.22);
        let action_w = 100.0_f32.min(body.width);
        out.action = Some(Rect::new(body.right() - action_w, body.y, action_w, action_h));
        body.y += action_h + 4.0;
        body.height = (body.height - action_h - 4.0).max(0.0);
        out.body = body;
        out.set(section, body);
        return out;
    }

    // Tabbed header bar (Overview / Focus / System + Edit or Collapse button; NO min/max/close).
    let header_h = HEADER_HEIGHT.min(body.height * 0.20);
    let header = Rect::new(body.x, body.y, body.width, header_h);
    out.header = Some(header);
    let tab_specs = [
        (DashboardTab::Overview, 78.0f32),
        (DashboardTab::Focus, 60.0f32),
        (DashboardTab::System, 68.0f32),
    ];
    let mut tx = header.x;
    for (idx, (t, w)) in tab_specs.into_iter().enumerate() {
        let tw = w.min((header.right() - tx - 92.0).max(36.0));
        out.tabs[idx] = Some((t, Rect::new(tx, header.y, tw, header_h - 2.0)));
        tx += tw + 10.0;
    }
    if view == View::Canvas {
        let btn_w = 28.0;
        out.edit_button = Some(Rect::new(
            header.right() - btn_w,
            header.y + (header_h - 24.0).max(0.0) * 0.5,
            btn_w,
            24.0,
        ));
    } else {
        let btn_w = 88.0_f32.min(body.width * 0.30);
        out.action = Some(Rect::new(
            header.right() - btn_w,
            header.y + (header_h - 24.0).max(0.0) * 0.5,
            btn_w,
            24.0,
        ));
    }
    out.dividers
        .push(Rect::new(body.x, header.bottom(), body.width, 1.0));
    body.y = header.bottom() + 10.0;
    body.height = (frame.bottom() - pad - body.y).max(0.0);
    out.body = body;

    if visible.is_empty() {
        let cta_w = 148.0_f32.min(body.width);
        let cta_h = 34.0;
        out.empty_cta = Some(Rect::new(
            body.x + (body.width - cta_w) * 0.5,
            body.y + (body.height * 0.48 - cta_h * 0.5).max(0.0),
            cta_w,
            cta_h,
        ));
        return out;
    }

    let has_telemetry = visible.contains(Section::System) || visible.contains(Section::Power);

    match tab {
        DashboardTab::Overview => {
            let mut content = body;
            if has_telemetry && content.height > STRIP_HEIGHT + 60.0 {
                let strip_y = content.bottom() - STRIP_HEIGHT;
                out.dividers
                    .push(Rect::new(content.x, strip_y, content.width, 1.0));
                out.telemetry_strip = Some(Rect::new(
                    content.x,
                    strip_y + 8.0,
                    content.width,
                    (STRIP_HEIGHT - 8.0).max(0.0),
                ));
                content.height = (strip_y - content.y - 10.0).max(0.0);
            }

            let top_on = visible.contains(Section::Clock) || visible.contains(Section::Weather);
            let mid_on = visible.contains(Section::NowPlaying)
                || visible.contains(Section::FocusTimer)
                || visible.contains(Section::Notes);

            let (top_rect, mid_rect) = if top_on && mid_on {
                let top_h = (content.height * 0.44).clamp(84.0, 128.0);
                let seam_y = content.y + top_h;
                out.dividers
                    .push(Rect::new(content.x, seam_y, content.width, 1.0));
                (
                    Some(Rect::new(content.x, content.y, content.width, top_h - 8.0)),
                    Some(Rect::new(
                        content.x,
                        seam_y + 10.0,
                        content.width,
                        (content.bottom() - (seam_y + 10.0)).max(0.0),
                    )),
                )
            } else if top_on {
                (Some(content), None)
            } else if mid_on {
                (None, Some(content))
            } else {
                (None, None)
            };

            if let Some(tr) = top_rect {
                let c = visible.contains(Section::Clock);
                let w = visible.contains(Section::Weather);
                if c && w {
                    let split = tr.x + tr.width * 0.56;
                    out.set(Section::Clock, Rect::new(tr.x, tr.y, split - tr.x - 12.0, tr.height));
                    out.dividers.push(Rect::new(split, tr.y, 1.0, tr.height));
                    out.set(
                        Section::Weather,
                        Rect::new(split + 14.0, tr.y, (tr.right() - split - 14.0).max(0.0), tr.height),
                    );
                } else if c {
                    out.set(Section::Clock, tr);
                } else if w {
                    out.set(Section::Weather, tr);
                }
            }

            if let Some(mr) = mid_rect {
                let np = visible.contains(Section::NowPlaying);
                let ft = visible.contains(Section::FocusTimer);
                let nt = visible.contains(Section::Notes);
                let left_on = np || ft;
                let left_rect = if left_on && nt {
                    let split = mr.x + mr.width * 0.56;
                    out.dividers.push(Rect::new(split, mr.y, 1.0, mr.height));
                    out.set(
                        Section::Notes,
                        Rect::new(split + 14.0, mr.y, (mr.right() - split - 14.0).max(0.0), mr.height),
                    );
                    Some(Rect::new(mr.x, mr.y, split - mr.x - 12.0, mr.height))
                } else if left_on {
                    Some(mr)
                } else {
                    if nt {
                        out.set(Section::Notes, mr);
                    }
                    None
                };
                if let Some(lr) = left_rect {
                    if np && ft {
                        let ft_h = 34.0_f32.min(lr.height * 0.42);
                        let np_h = (lr.height - ft_h - 8.0).max(0.0);
                        out.set(Section::NowPlaying, Rect::new(lr.x, lr.y, lr.width, np_h));
                        out.dividers
                            .push(Rect::new(lr.x, lr.y + np_h + 3.0, lr.width, 1.0));
                        out.set(
                            Section::FocusTimer,
                            Rect::new(lr.x, lr.y + np_h + 8.0, lr.width, ft_h),
                        );
                    } else if np {
                        out.set(Section::NowPlaying, lr);
                    } else if ft {
                        out.set(Section::FocusTimer, lr);
                    }
                }
            }
        }
        DashboardTab::Focus => {
            let mut content = body;
            if has_telemetry && content.height > STRIP_HEIGHT + 80.0 {
                let strip_y = content.bottom() - STRIP_HEIGHT;
                out.dividers
                    .push(Rect::new(content.x, strip_y, content.width, 1.0));
                out.telemetry_strip = Some(Rect::new(
                    content.x,
                    strip_y + 8.0,
                    content.width,
                    (STRIP_HEIGHT - 8.0).max(0.0),
                ));
                content.height = (strip_y - content.y - 10.0).max(0.0);
            }
            let ft = visible.contains(Section::FocusTimer);
            let nt = visible.contains(Section::Notes);
            if ft && nt {
                let split = content.x + content.width * 0.46;
                out.set(
                    Section::FocusTimer,
                    Rect::new(content.x, content.y, split - content.x - 14.0, content.height),
                );
                out.dividers
                    .push(Rect::new(split, content.y, 1.0, content.height));
                out.set(
                    Section::Notes,
                    Rect::new(
                        split + 14.0,
                        content.y,
                        (content.right() - split - 14.0).max(0.0),
                        content.height,
                    ),
                );
            } else if ft {
                out.set(Section::FocusTimer, content);
            } else if nt {
                out.set(Section::Notes, content);
            }
        }
        DashboardTab::System => {
            // No repeated telemetry strip at the bottom of the System tab.
            let sys = visible.contains(Section::System);
            let pwr = visible.contains(Section::Power);
            if sys && pwr {
                let top_h = (body.height * 0.56).max(96.0);
                let seam_y = body.y + top_h;
                out.set(
                    Section::System,
                    Rect::new(body.x, body.y, body.width, (top_h - 8.0).max(0.0)),
                );
                out.dividers
                    .push(Rect::new(body.x, seam_y, body.width, 1.0));
                let bot_y = seam_y + 12.0;
                let bot_h = (body.bottom() - bot_y).max(0.0);
                let split = body.x + body.width * 0.62;
                out.dividers.push(Rect::new(split, bot_y, 1.0, bot_h));
                out.set(
                    Section::Power,
                    Rect::new(split + 14.0, bot_y, (body.right() - split - 14.0).max(0.0), bot_h),
                );
            } else if sys {
                out.set(Section::System, body);
            } else if pwr {
                out.set(Section::Power, body);
            }
        }
    }

    out
}

pub(crate) struct Readings {
    pub(crate) time_text: String,
    pub(crate) date_text: String,
    pub(crate) weather: Option<crate::weather::WeatherPayload>,
    pub(crate) media: Option<crate::media::NativeMediaSnapshot>,
    pub(crate) pomodoro: Option<crate::pomodoro::PomodoroPayload>,
    pub(crate) system: Option<crate::system_stats::SystemStatsPayload>,
    pub(crate) power: Option<crate::batteries::BatteriesPayload>,
}

impl Readings {
    fn live(view: View, sections: Sections) -> Self {
        let now = current_local_time();
        let want = |s: Section| sections.contains(s) || view == View::Compact(s);
        Self {
            time_text: widgets::format_widget_clock_time(&now),
            date_text: widgets::format_widget_date(&now),
            weather: want(Section::Weather).then(crate::weather::current_payload),
            media: want(Section::NowPlaying).then(crate::media::current_native_snapshot),
            pomodoro: want(Section::FocusTimer).then(crate::pomodoro::current_payload),
            system: want(Section::System).then(crate::system_stats::current_payload),
            power: want(Section::Power).then(crate::batteries::current_payload),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    view: View,
    tab: DashboardTab,
    visible: Sections,
    readings: &Readings,
    notes: &NotesCardState,
    hovered: Option<u32>,
    section_picker_open: bool,
    editing: bool,
) -> Result<()> {
    let pal = &theme.palette;
    painter.fill_and_stroke_rounded_rect(geometry.frame, 16.0, pal.surface(), pal.line)?;
    for &rule in &geometry.dividers {
        painter.fill_rect(rule, pal.line)?;
    }

    if let View::Compact(section) = view {
        if let Some(rect) = geometry
            .section(section)
            .filter(|r| r.width > 0.0 && r.height > 0.0)
        {
            painter.with_rounded_clip(rect, 0.0, |p| paint_compact_section(p, theme, section, rect, readings, notes, hovered))?;
        }
        if let Some(action) = geometry.action {
            paint_action_pill(painter, theme, action, "Expand", hovered == Some(HIT_EXPAND))?;
        }
        return Ok(());
    }

    // Header tabs (Overview / Focus / System) + right-side Edit / Collapse button.
    for (tab_id, rect) in geometry.tabs.into_iter().flatten() {
        let label = match tab_id {
            DashboardTab::Overview => "Overview",
            DashboardTab::Focus => "Focus",
            DashboardTab::System => "System",
        };
        let active = tab_id == tab;
        let hit_id = tab_hit_id(tab_id);
        let color = if active || hovered == Some(hit_id) {
            pal.ink
        } else {
            pal.muted
        };
        painter.draw_text(
            label,
            rect,
            TypeStyle::inter(
                if active {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Medium
                },
                13.0,
                1.2,
            ),
            color,
            TextOptions {
                align: TextAlign::Center,
                valign: VertAlign::Center,
                ..TextOptions::single_line()
            },
        )?;
        if active {
            painter.fill_rect(
                Rect::new(rect.x + 4.0, rect.bottom(), (rect.width - 8.0).max(0.0), 2.0),
                pal.accent,
            )?;
        }
    }

    if let Some(btn) = geometry.edit_button {
        let fill = if section_picker_open || editing {
            with_alpha(pal.accent, 0.16)
        } else if hovered == Some(HIT_EDIT_TOGGLE) {
            pal.solid_layer()
        } else {
            with_alpha(pal.ink, 0.0)
        };
        let border = if section_picker_open || editing {
            pal.accent
        } else {
            pal.line
        };
        painter.fill_and_stroke_rounded_rect(btn, 6.0, fill, border)?;
        let glyph_color = if section_picker_open || editing {
            pal.accent
        } else {
            pal.ink
        };
        painter.draw_icon(
            Icon::More,
            Rect::new(btn.x + (btn.width - 14.0) * 0.5, btn.y + (btn.height - 14.0) * 0.5, 14.0, 14.0),
            glyph_color,
        )?;
    }

    if let Some(action) = geometry.action {
        paint_action_pill(painter, theme, action, "Collapse", hovered == Some(HIT_EXPAND))?;
    }

    if visible.is_empty() {
        paint_empty_state(painter, theme, geometry, hovered, section_picker_open)?;
        return Ok(());
    }

    if section_picker_open && view == View::Canvas {
        paint_inline_section_picker(painter, theme, geometry.body, visible, hovered, editing)?;
        return Ok(());
    }

    match tab {
        DashboardTab::Overview => paint_overview_tab(painter, theme, geometry, visible, readings, notes, hovered)?,
        DashboardTab::Focus => paint_focus_tab(painter, theme, geometry, visible, readings, notes, hovered)?,
        DashboardTab::System => paint_system_tab(painter, theme, geometry, visible, readings)?,
    }

    if let Some(strip) = geometry.telemetry_strip {
        paint_telemetry_strip(painter, theme, strip, visible, readings)?;
    }

    Ok(())
}

fn tab_hit_id(tab: DashboardTab) -> u32 {
    match tab {
        DashboardTab::Overview => HIT_TAB_OVERVIEW,
        DashboardTab::Focus => HIT_TAB_FOCUS,
        DashboardTab::System => HIT_TAB_SYSTEM,
    }
}

fn paint_action_pill(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    label: &str,
    hovered: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let fill = if hovered {
        with_alpha(pal.ink, 0.12)
    } else {
        pal.solid_layer()
    };
    painter.fill_and_stroke_rounded_rect(rect, 8.0, fill, pal.line)?;
    painter.draw_text(
        label,
        rect.inset(8.0, 0.0),
        theme.text.widget_body,
        pal.ink,
        TextOptions {
            align: TextAlign::Center,
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )
}

fn paint_compact_section(
    painter: &Painter<'_>,
    theme: &Theme,
    section: Section,
    rect: Rect,
    readings: &Readings,
    notes: &NotesCardState,
    hovered: Option<u32>,
) -> Result<()> {
    match section {
        Section::Weather => {
            let Some(data) = &readings.weather else {
                return Ok(());
            };
            let base = Size::new(
                crate::widgets::WEATHER_LOGICAL_WIDTH as f32,
                widgets::weather_card_height(),
            );
            let scale = (rect.width / base.width)
                .min(rect.height / base.height)
                .min(1.4);
            painter.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                widgets::paint_weather_content(p, theme, Point::default(), data, false)?;
                Ok(())
            })
        }
        Section::System => {
            let Some(data) = &readings.system else {
                return Ok(());
            };
            let scale = compact_scale(
                rect,
                crate::widgets::SYSTEM_LOGICAL_WIDTH,
                widgets::system_card_height(),
            );
            painter.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                widgets::paint_system_content(p, theme, Point::default(), data, None, false)?;
                Ok(())
            })
        }
        Section::Power => {
            let Some(data) = &readings.power else {
                return Ok(());
            };
            let scale = compact_scale(
                rect,
                crate::widgets::BATTERIES_LOGICAL_WIDTH,
                widgets::batteries_card_height(data.devices.len()),
            );
            painter.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                widgets::paint_power_content(p, theme, Point::default(), data, None, false)?;
                Ok(())
            })
        }
        Section::Notes => {
            paint_notes_content(
                painter,
                theme,
                Point::new(rect.x, rect.y),
                &notes.view(hovered),
                false,
            )?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn paint_empty_state(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    hovered: Option<u32>,
    picker_open: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let body = geometry.body;
    if picker_open {
        return paint_inline_section_picker(painter, theme, body, Sections::default(), hovered, false);
    }
    let center_opts = TextOptions {
        align: TextAlign::Center,
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    let cta = geometry.empty_cta.unwrap_or(Rect::new(
        body.x + (body.width - 148.0) * 0.5,
        body.y + body.height * 0.5,
        148.0,
        34.0,
    ));
    painter.draw_text(
        "All Dashboard sections are off",
        Rect::new(body.x, (cta.y - 54.0).max(body.y), body.width, 24.0),
        TypeStyle::inter(FontWeight::SemiBold, 15.0, 1.25),
        pal.ink,
        center_opts,
    )?;
    painter.draw_text(
        "Turn sections back on right here.",
        Rect::new(body.x, (cta.y - 28.0).max(body.y), body.width, 20.0),
        TypeStyle::inter(FontWeight::Regular, 12.5, 1.25),
        pal.muted,
        center_opts,
    )?;
    let fill = if hovered == Some(HIT_EDIT_TOGGLE) {
        with_alpha(pal.accent, 0.88)
    } else {
        pal.accent
    };
    painter.fill_rounded_rect(cta, 8.0, fill)?;
    painter.draw_text(
        "Edit Dashboard",
        cta,
        TypeStyle::inter(FontWeight::SemiBold, 12.5, 1.2),
        pal.on_accent,
        center_opts,
    )
}

fn inline_picker_pills(body: Rect) -> (Vec<(Section, Rect)>, Rect) {
    let pill_w = 132.0f32;
    let pill_h = 30.0f32;
    let gap = 8.0f32;
    let cols = ((body.width + gap) / (pill_w + gap)).floor().max(1.0) as usize;
    let mut pills = Vec::with_capacity(Section::ALL.len());
    let start_y = body.y + 34.0;
    for (idx, section) in Section::ALL.into_iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let x = body.x + col as f32 * (pill_w + gap);
        let y = start_y + row as f32 * (pill_h + gap);
        pills.push((section, Rect::new(x, y, pill_w, pill_h)));
    }
    let rows = Section::ALL.len().div_ceil(cols);
    let move_btn = Rect::new(
        body.x,
        start_y + rows as f32 * (pill_h + gap) + 12.0,
        148.0,
        32.0,
    );
    (pills, move_btn)
}

fn paint_inline_section_picker(
    painter: &Painter<'_>,
    theme: &Theme,
    body: Rect,
    visible: Sections,
    hovered: Option<u32>,
    editing: bool,
) -> Result<()> {
    let pal = &theme.palette;
    painter.draw_text(
        "EDIT DASHBOARD SECTIONS",
        Rect::new(body.x, body.y + 4.0, body.width, 18.0),
        TypeStyle::inter(FontWeight::SemiBold, 11.0, 1.2),
        pal.muted,
        TextOptions::single_line(),
    )?;
    let (pills, move_btn) = inline_picker_pills(body);
    for (idx, (section, rect)) in pills.into_iter().enumerate() {
        let on = visible.contains(section);
        let hit_id = HIT_SECTION_BASE + idx as u32;
        let fill = if on {
            with_alpha(pal.accent, 0.16)
        } else if hovered == Some(hit_id) {
            pal.solid_layer()
        } else {
            with_alpha(pal.ink, 0.04)
        };
        let border = if on { pal.accent } else { pal.line };
        painter.fill_and_stroke_rounded_rect(rect, 8.0, fill, border)?;
        let dot_color = if on { pal.accent } else { pal.line };
        painter.fill_circle(Point::new(rect.x + 14.0, rect.y + rect.height * 0.5), 3.5, dot_color)?;
        painter.draw_text(
            section.label(),
            Rect::new(rect.x + 24.0, rect.y, rect.width - 30.0, rect.height),
            TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
            if on { pal.ink } else { pal.muted },
            TextOptions {
                valign: VertAlign::Center,
                ..TextOptions::single_line()
            },
        )?;
    }

    let move_fill = if editing {
        pal.accent
    } else if hovered == Some(HIT_MOVE_RESIZE) {
        with_alpha(pal.ink, 0.12)
    } else {
        pal.solid_layer()
    };
    let move_text = if editing { pal.on_accent } else { pal.ink };
    painter.fill_and_stroke_rounded_rect(move_btn, 8.0, move_fill, if editing { pal.accent } else { pal.line })?;
    painter.draw_text(
        if editing { "Done moving" } else { "Move / Resize" },
        move_btn,
        TypeStyle::inter(FontWeight::SemiBold, 12.0, 1.2),
        move_text,
        TextOptions {
            align: TextAlign::Center,
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )
}

fn paint_overview_tab(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    _visible: Sections,
    readings: &Readings,
    notes: &NotesCardState,
    hovered: Option<u32>,
) -> Result<()> {
    let pal = &theme.palette;

    if let Some(rect) = geometry.section(Section::Clock) {
        painter.with_rounded_clip(rect, 0.0, |p| {
            let time_size = if readings.time_text.len() > 6 { 38.0 } else { 44.0 };
            p.draw_text(
                &readings.time_text,
                Rect::new(rect.x, rect.y + 4.0, rect.width, 52.0),
                TypeStyle::inter(FontWeight::Bold, time_size, 1.05),
                pal.ink,
                TextOptions::single_line(),
            )?;
            p.draw_text(
                &readings.date_text,
                Rect::new(rect.x, rect.y + 58.0, rect.width, 22.0),
                TypeStyle::inter(FontWeight::Regular, 13.0, 1.2),
                pal.muted,
                TextOptions::single_line(),
            )
        })?;
    }

    if let Some(rect) = geometry.section(Section::Weather) {
        if let Some(wx) = &readings.weather {
            painter.with_rounded_clip(rect, 0.0, |p| paint_overview_weather(p, theme, rect, wx))?;
        }
    }

    if let Some(rect) = geometry.section(Section::NowPlaying) {
        painter.with_rounded_clip(rect, 0.0, |p| {
            paint_overview_media(p, theme, rect, readings.media.as_ref(), hovered)
        })?;
    }

    if let Some(rect) = geometry.section(Section::FocusTimer) {
        if let Some(pomo) = &readings.pomodoro {
            painter.with_rounded_clip(rect, 0.0, |p| {
                paint_overview_focus_row(p, theme, rect, pomo, hovered == Some(HIT_FOCUS_JUMP))
            })?;
        }
    }

    if let Some(rect) = geometry.section(Section::Notes) {
        painter.with_rounded_clip(rect, 0.0, |p| {
            paint_overview_notes(p, theme, rect, notes, hovered)
        })?;
    }

    Ok(())
}

fn paint_overview_weather(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    wx: &crate::weather::WeatherPayload,
) -> Result<()> {
    let pal = &theme.palette;
    let one = TextOptions::single_line();
    let Some(reading) = &wx.reading else {
        painter.draw_text(
            "Weather",
            Rect::new(rect.x, rect.y + 6.0, rect.width, 20.0),
            TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
            pal.muted,
            one,
        )?;
        painter.draw_text(
            "Set city in Settings",
            Rect::new(rect.x, rect.y + 30.0, rect.width, 22.0),
            TypeStyle::inter(FontWeight::Regular, 12.5, 1.2),
            pal.muted,
            one,
        )?;
        return Ok(());
    };
    painter.draw_text(
        &reading.city,
        Rect::new(rect.x, rect.y + 4.0, rect.width - 44.0, 18.0),
        TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
        pal.muted,
        one,
    )?;
    let temp = format!("{}°", reading.temperature);
    painter.draw_text(
        &temp,
        Rect::new(rect.x, rect.y + 22.0, rect.width - 48.0, 40.0),
        TypeStyle::inter(FontWeight::Bold, 32.0, 1.05),
        pal.ink,
        one,
    )?;
    let icon = weather_icon_glyph(reading.icon);
    painter.draw_icon(
        icon,
        Rect::new(rect.right() - 40.0, rect.y + 18.0, 36.0, 36.0),
        pal.ink,
    )?;
    let range = match (reading.low, reading.high) {
        (Some(lo), Some(hi)) => format!("{lo}° – {hi}° · {}", reading.condition),
        _ => reading.condition.clone(),
    };
    painter.draw_text(
        &range,
        Rect::new(rect.x, rect.y + 62.0, rect.width, 18.0),
        TypeStyle::inter(FontWeight::Regular, 12.0, 1.2),
        pal.muted,
        one,
    )
}

fn weather_icon_glyph(icon: crate::weather::WeatherIcon) -> Icon {
    use crate::weather::WeatherIcon;
    match icon {
        WeatherIcon::ClearDay => Icon::WeatherClearDay,
        WeatherIcon::ClearNight => Icon::WeatherClearNight,
        WeatherIcon::PartlyCloudyDay => Icon::WeatherPartlyCloudyDay,
        WeatherIcon::PartlyCloudyNight => Icon::WeatherPartlyCloudyNight,
        WeatherIcon::Cloudy => Icon::WeatherCloudy,
        WeatherIcon::Fog => Icon::WeatherFog,
        WeatherIcon::Drizzle => Icon::WeatherDrizzle,
        WeatherIcon::Rain => Icon::WeatherRain,
        WeatherIcon::Snow => Icon::WeatherSnow,
        WeatherIcon::Thunderstorm => Icon::WeatherThunderstorm,
    }
}

fn overview_media_buttons(rect: Rect) -> (Rect, Rect, Rect) {
    let sz = 26.0;
    let gap = 4.0;
    let y = rect.y + (rect.height - sz).max(0.0) * 0.5;
    let next = Rect::new(rect.right() - sz, y, sz, sz);
    let play = Rect::new(next.x - gap - sz, y, sz, sz);
    let prev = Rect::new(play.x - gap - sz, y, sz, sz);
    (prev, play, next)
}

fn paint_overview_media(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    media: Option<&crate::media::NativeMediaSnapshot>,
    hovered: Option<u32>,
) -> Result<()> {
    let pal = &theme.palette;
    let art_sz = 38.0_f32.min(rect.height);
    let art = Rect::new(rect.x, rect.y + (rect.height - art_sz) * 0.5, art_sz, art_sz);
    if let Some(img) = media.and_then(|m| m.cover_art_image.as_ref()) {
        painter.draw_image(img, art, 8.0)?;
    } else {
        painter.fill_and_stroke_rounded_rect(art, 8.0, pal.solid_layer(), pal.line)?;
    }

    let (prev_r, play_r, next_r) = overview_media_buttons(rect);
    let text_x = art.right() + 10.0;
    let text_w = (prev_r.x - text_x - 8.0).max(0.0);
    let payload = media.map(|m| &m.payload);
    let active = payload.is_some_and(|p| p.status != PlaybackState::Idle);
    let title = if active {
        format_media_title(payload.unwrap())
    } else {
        "Nothing playing".to_owned()
    };
    let subtitle = if active {
        let p = payload.unwrap();
        format_media_subtitle(&p.title, &p.artist, &p.app_name)
    } else {
        "Start a player to control media".to_owned()
    };
    let one = TextOptions::single_line();
    painter.draw_text(
        &title,
        Rect::new(text_x, art.y + 1.0, text_w, 19.0),
        TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
        if active { pal.ink } else { pal.muted },
        one,
    )?;
    painter.draw_text(
        &subtitle,
        Rect::new(text_x, art.y + 20.0, text_w, 17.0),
        TypeStyle::inter(FontWeight::Regular, 11.5, 1.2),
        pal.muted,
        one,
    )?;

    let playing = payload.is_some_and(|p| p.status == PlaybackState::Playing);
    for (btn_rect, icon, hit_id) in [
        (prev_r, Icon::Prev, HIT_MEDIA_PREV),
        (play_r, if playing { Icon::Pause } else { Icon::Play }, HIT_MEDIA_PLAY),
        (next_r, Icon::Next, HIT_MEDIA_NEXT),
    ] {
        let fill = if hovered == Some(hit_id) && active {
            with_alpha(pal.ink, 0.12)
        } else {
            pal.solid_layer()
        };
        painter.fill_and_stroke_rounded_rect(btn_rect, 6.0, fill, pal.line)?;
        painter.draw_icon(
            icon,
            Rect::new(btn_rect.x + 6.0, btn_rect.y + 6.0, 14.0, 14.0),
            if active { pal.ink } else { pal.muted },
        )?;
    }
    Ok(())
}

fn paint_overview_focus_row(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    pomo: &crate::pomodoro::PomodoroPayload,
    hovered: bool,
) -> Result<()> {
    let pal = &theme.palette;
    if hovered {
        painter.fill_rounded_rect(rect, 6.0, with_alpha(pal.ink, 0.06))?;
    }
    let valign = TextOptions {
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    painter.draw_text(
        format_pomodoro_phase(pomo.phase),
        Rect::new(rect.x + 4.0, rect.y, rect.width * 0.5, rect.height),
        TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
        pal.ink,
        valign,
    )?;
    let time = format!("{}  ›", format_pomodoro_time(pomo.remaining_ms));
    painter.draw_text(
        &time,
        Rect::new(rect.x + rect.width * 0.45, rect.y, rect.width * 0.55 - 4.0, rect.height),
        TypeStyle::mono(13.0, 1.2),
        if pomo.status == PomodoroStatus::Running {
            pal.accent
        } else {
            pal.ink
        },
        TextOptions {
            align: TextAlign::End,
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )
}

fn overview_open_note_indices(notes: &NotesCardState) -> Vec<usize> {
    notes
        .payload
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.done)
        .take(4)
        .map(|(idx, _)| idx)
        .collect()
}

fn paint_overview_notes(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    notes: &NotesCardState,
    hovered: Option<u32>,
) -> Result<()> {
    let pal = &theme.palette;
    painter.draw_text(
        "NOTES",
        Rect::new(rect.x, rect.y, rect.width, 18.0),
        TypeStyle::inter(FontWeight::SemiBold, 11.0, 1.2),
        pal.muted,
        TextOptions::single_line(),
    )?;
    let open = overview_open_note_indices(notes);
    if open.is_empty() {
        painter.draw_text(
            "No open tasks",
            Rect::new(rect.x, rect.y + 24.0, rect.width, 20.0),
            TypeStyle::inter(FontWeight::Regular, 12.5, 1.2),
            pal.muted,
            TextOptions::single_line(),
        )?;
        return Ok(());
    }
    let mut y = rect.y + 22.0;
    for (slot, item_idx) in open.into_iter().enumerate() {
        if y + 22.0 > rect.bottom() {
            break;
        }
        let item = &notes.payload.items[item_idx];
        let row = Rect::new(rect.x, y, rect.width, 22.0);
        let hit_id = HIT_OVERVIEW_NOTE_BASE + slot as u32;
        if hovered == Some(hit_id) {
            painter.fill_rounded_rect(row, 4.0, with_alpha(pal.ink, 0.06))?;
        }
        let box_r = Rect::new(row.x + 1.0, row.y + 4.0, 14.0, 14.0);
        painter.stroke_rounded_rect(box_r, 3.0, 1.0, pal.muted)?;
        painter.draw_text(
            &item.text,
            Rect::new(box_r.right() + 8.0, row.y, (row.width - 24.0).max(0.0), row.height),
            TypeStyle::inter(FontWeight::Regular, 12.5, 1.2),
            pal.ink,
            TextOptions {
                valign: VertAlign::Center,
                ellipsis: true,
                ..TextOptions::single_line()
            },
        )?;
        y += 24.0;
    }
    Ok(())
}

fn focus_timer_buttons(rect: Rect) -> (Rect, Rect, Rect) {
    let primary_w = 148.0_f32.min(rect.width);
    let primary = Rect::new(
        rect.x + (rect.width - primary_w) * 0.5,
        rect.y + 132.0,
        primary_w,
        36.0,
    );
    let sec_w = 68.0_f32.min((rect.width - 8.0) * 0.5);
    let sec_y = primary.bottom() + 10.0;
    let total_w = sec_w * 2.0 + 8.0;
    let reset = Rect::new(rect.x + (rect.width - total_w) * 0.5, sec_y, sec_w, 26.0);
    let skip = Rect::new(reset.right() + 8.0, sec_y, sec_w, 26.0);
    (primary, reset, skip)
}

fn paint_focus_tab(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    _visible: Sections,
    readings: &Readings,
    notes: &NotesCardState,
    hovered: Option<u32>,
) -> Result<()> {
    let pal = &theme.palette;

    if let Some(rect) = geometry.section(Section::FocusTimer) {
        if let Some(pomo) = &readings.pomodoro {
            painter.with_rounded_clip(rect, 0.0, |p| {
                let header = format!(
                    "{} · Round {}/4",
                    format_pomodoro_phase(pomo.phase),
                    pomo.round
                );
                p.draw_text(
                    &header,
                    Rect::new(rect.x, rect.y + 8.0, rect.width, 20.0),
                    TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
                    pal.muted,
                    TextOptions {
                        align: TextAlign::Center,
                        ..TextOptions::single_line()
                    },
                )?;
                p.draw_text(
                    &format_pomodoro_time(pomo.remaining_ms),
                    Rect::new(rect.x, rect.y + 48.0, rect.width, 64.0),
                    TypeStyle::mono(48.0, 1.05),
                    pal.ink,
                    TextOptions {
                        align: TextAlign::Center,
                        valign: VertAlign::Center,
                        ..TextOptions::single_line()
                    },
                )?;
                let (primary, reset, skip) = focus_timer_buttons(rect);
                let running = pomo.status == PomodoroStatus::Running;
                let fill = if hovered == Some(HIT_POMO_TOGGLE) {
                    with_alpha(pal.accent, 0.88)
                } else {
                    pal.accent
                };
                p.fill_rounded_rect(primary, 8.0, fill)?;
                p.draw_text(
                    if running { "Pause" } else { "Start" },
                    primary,
                    TypeStyle::inter(FontWeight::SemiBold, 13.5, 1.2),
                    pal.on_accent,
                    TextOptions {
                        align: TextAlign::Center,
                        valign: VertAlign::Center,
                        ..TextOptions::single_line()
                    },
                )?;
                for (btn, label, hit_id) in [
                    (reset, "Reset", HIT_POMO_RESET),
                    (skip, "Skip", HIT_POMO_SKIP),
                ] {
                    if btn.bottom() <= rect.bottom() {
                        paint_action_pill(p, theme, btn, label, hovered == Some(hit_id))?;
                    }
                }
                Ok(())
            })?;
        }
    }

    if let Some(rect) = geometry.section(Section::Notes) {
        painter.with_rounded_clip(rect, 0.0, |p| {
            paint_notes_content(
                p,
                theme,
                Point::new(rect.x, rect.y),
                &notes.view(hovered),
                false,
            )?;
            Ok(())
        })?;
    }

    Ok(())
}

fn paint_system_tab(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    visible: Sections,
    readings: &Readings,
) -> Result<()> {
    let pal = &theme.palette;
    let one = TextOptions::single_line();

    if let Some(sys_rect) = geometry.section(Section::System) {
        if let Some(stats) = &readings.system {
            let pwr_on = visible.contains(Section::Power);
            let cpu_rect = if pwr_on {
                sys_rect
            } else {
                Rect::new(sys_rect.x, sys_rect.y, sys_rect.width, (sys_rect.height * 0.58).max(96.0))
            };
            let ram_rect = if pwr_on {
                let pwr = geometry.section(Section::Power).unwrap_or(sys_rect);
                Rect::new(sys_rect.x, pwr.y, (pwr.x - sys_rect.x - 28.0).max(0.0), pwr.height)
            } else {
                let y = cpu_rect.bottom() + 14.0;
                painter.fill_rect(Rect::new(sys_rect.x, y - 8.0, sys_rect.width, 1.0), pal.line)?;
                Rect::new(sys_rect.x, y, sys_rect.width, (sys_rect.bottom() - y).max(0.0))
            };

            // CPU readout + full dotted graph with 100% / 50% / 0% gridlines.
            painter.draw_text(
                "CPU",
                Rect::new(cpu_rect.x, cpu_rect.y + 4.0, 120.0, 18.0),
                TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
                pal.muted,
                one,
            )?;
            painter.draw_text(
                &widgets::format_cpu_percent(stats.cpu_percent),
                Rect::new(cpu_rect.x, cpu_rect.y + 26.0, 120.0, 44.0),
                TypeStyle::inter(FontWeight::Bold, 34.0, 1.05),
                pal.ink,
                one,
            )?;

            let graph = Rect::new(
                cpu_rect.x + 128.0,
                cpu_rect.y + 10.0,
                (cpu_rect.width - 170.0).max(40.0),
                (cpu_rect.height - 22.0).max(40.0),
            );
            for (frac, label) in [(0.0f32, "100%"), (0.5, "50%"), (1.0, "0%")] {
                let y = graph.y + graph.height * frac;
                painter.draw_line(
                    Point::new(graph.x, y),
                    Point::new(graph.right(), y),
                    1.0,
                    with_alpha(pal.line, 0.7),
                )?;
                painter.draw_text(
                    label,
                    Rect::new(graph.right() + 6.0, y - 7.0, 36.0, 14.0),
                    TypeStyle::mono(10.0, 1.1),
                    pal.muted,
                    one,
                )?;
            }
            paint_cpu_dots(painter, graph, &stats.cpu_history, pal.accent, 2.0)?;

            // RAM readout + segmented bar.
            painter.draw_text(
                "RAM",
                Rect::new(ram_rect.x, ram_rect.y, ram_rect.width, 18.0),
                TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
                pal.muted,
                one,
            )?;
            let ram_pct = if stats.ram_total_bytes > 0 {
                format!("{}%", stats.ram_percent)
            } else {
                "—".into()
            };
            painter.draw_text(
                &ram_pct,
                Rect::new(ram_rect.x, ram_rect.y + 22.0, 96.0, 34.0),
                TypeStyle::inter(FontWeight::Bold, 26.0, 1.05),
                pal.ink,
                one,
            )?;
            let bar_r = Rect::new(
                ram_rect.x + 98.0,
                ram_rect.y + 32.0,
                (ram_rect.width - 104.0).max(40.0),
                14.0,
            );
            paint_ram_segments(painter, bar_r, stats.ram_percent, pal.muted, pal.line)?;
            painter.draw_text(
                &widgets::format_ram_summary(
                    stats.ram_used_bytes,
                    stats.ram_total_bytes,
                    stats.ram_percent,
                ),
                Rect::new(ram_rect.x, ram_rect.y + 60.0, ram_rect.width, 18.0),
                TypeStyle::mono(11.5, 1.2),
                pal.muted,
                one,
            )?;
        }
    }

    if let Some(pwr_rect) = geometry.section(Section::Power) {
        if let Some(bat) = &readings.power {
            let (icon, readout, caption) = power_summary(bat);
            painter.draw_icon(icon, Rect::new(pwr_rect.x, pwr_rect.y + 2.0, 16.0, 16.0), pal.ink)?;
            painter.draw_text(
                "Power",
                Rect::new(pwr_rect.x + 22.0, pwr_rect.y, (pwr_rect.width - 22.0).max(0.0), 18.0),
                TypeStyle::inter(FontWeight::Medium, 12.5, 1.2),
                pal.muted,
                one,
            )?;
            painter.draw_text(
                &readout,
                Rect::new(pwr_rect.x, pwr_rect.y + 24.0, pwr_rect.width, 34.0),
                TypeStyle::inter(FontWeight::Bold, 24.0, 1.05),
                pal.ink,
                one,
            )?;
            painter.draw_text(
                caption,
                Rect::new(pwr_rect.x, pwr_rect.y + 60.0, pwr_rect.width, 18.0),
                TypeStyle::inter(FontWeight::Regular, 12.0, 1.2),
                pal.muted,
                one,
            )?;
        }
    }

    Ok(())
}

fn paint_telemetry_strip(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    visible: Sections,
    readings: &Readings,
) -> Result<()> {
    let pal = &theme.palette;
    let sys = visible.contains(Section::System);
    let pwr = visible.contains(Section::Power);
    let valign = TextOptions {
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };

    if sys && pwr {
        let w_cpu = rect.width * 0.38;
        let w_ram = rect.width * 0.38;
        let cpu_r = Rect::new(rect.x, rect.y, w_cpu - 10.0, rect.height);
        let ram_r = Rect::new(rect.x + w_cpu + 10.0, rect.y, w_ram - 20.0, rect.height);
        let pwr_r = Rect::new(rect.x + w_cpu + w_ram + 10.0, rect.y, (rect.width - w_cpu - w_ram - 10.0).max(0.0), rect.height);
        painter.fill_rect(Rect::new(rect.x + w_cpu, rect.y + 4.0, 1.0, (rect.height - 8.0).max(0.0)), pal.line)?;
        painter.fill_rect(Rect::new(rect.x + w_cpu + w_ram, rect.y + 4.0, 1.0, (rect.height - 8.0).max(0.0)), pal.line)?;
        if let Some(stats) = &readings.system {
            paint_strip_cpu(painter, theme, cpu_r, stats, valign)?;
            paint_strip_ram(painter, theme, ram_r, stats, valign)?;
        }
        if let Some(bat) = &readings.power {
            paint_strip_power(painter, theme, pwr_r, bat, valign)?;
        }
    } else if sys {
        let half = rect.width * 0.5;
        painter.fill_rect(Rect::new(rect.x + half, rect.y + 4.0, 1.0, (rect.height - 8.0).max(0.0)), pal.line)?;
        if let Some(stats) = &readings.system {
            paint_strip_cpu(painter, theme, Rect::new(rect.x, rect.y, half - 10.0, rect.height), stats, valign)?;
            paint_strip_ram(painter, theme, Rect::new(rect.x + half + 10.0, rect.y, half - 10.0, rect.height), stats, valign)?;
        }
    } else if pwr {
        if let Some(bat) = &readings.power {
            paint_strip_power(painter, theme, rect, bat, valign)?;
        }
    }
    Ok(())
}

fn paint_strip_cpu(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    stats: &crate::system_stats::SystemStatsPayload,
    valign: TextOptions,
) -> Result<()> {
    let pal = &theme.palette;
    let label = format!("CPU {}", widgets::format_cpu_percent(stats.cpu_percent));
    painter.draw_text(
        &label,
        Rect::new(rect.x, rect.y, 76.0, rect.height),
        TypeStyle::mono(12.0, 1.15),
        pal.ink,
        valign,
    )?;
    let graph = Rect::new(rect.x + 80.0, rect.y + 6.0, (rect.width - 82.0).max(0.0), (rect.height - 12.0).max(4.0));
    paint_cpu_dots(painter, graph, &stats.cpu_history, pal.accent, 1.2)
}

fn paint_strip_ram(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    stats: &crate::system_stats::SystemStatsPayload,
    valign: TextOptions,
) -> Result<()> {
    let pal = &theme.palette;
    let label = if stats.ram_total_bytes > 0 {
        format!("RAM {}%", stats.ram_percent)
    } else {
        "RAM —".into()
    };
    painter.draw_text(
        &label,
        Rect::new(rect.x, rect.y, 76.0, rect.height),
        TypeStyle::mono(12.0, 1.15),
        pal.ink,
        valign,
    )?;
    let bar = Rect::new(
        rect.x + 80.0,
        rect.y + (rect.height - 10.0) * 0.5,
        (rect.width - 82.0).max(0.0),
        10.0,
    );
    paint_ram_segments(painter, bar, stats.ram_percent, pal.muted, pal.line)
}

fn paint_strip_power(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    bat: &crate::batteries::BatteriesPayload,
    valign: TextOptions,
) -> Result<()> {
    let pal = &theme.palette;
    let (icon, readout, _) = power_summary(bat);
    painter.draw_icon(
        icon,
        Rect::new(rect.x, rect.y + (rect.height - 16.0) * 0.5, 16.0, 16.0),
        pal.ink,
    )?;
    painter.draw_text(
        &readout,
        Rect::new(rect.x + 22.0, rect.y, (rect.width - 22.0).max(0.0), rect.height),
        TypeStyle::mono(12.0, 1.15),
        pal.ink,
        valign,
    )
}

fn paint_cpu_dots(
    painter: &Painter<'_>,
    graph: Rect,
    history: &[u8],
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    radius: f32,
) -> Result<()> {
    if graph.width <= 2.0 || graph.height <= 2.0 {
        return Ok(());
    }
    let count = crate::system_stats::CPU_HISTORY_LEN.max(2);
    let step = graph.width / (count - 1) as f32;
    for (index, &value) in history.iter().rev().take(count).enumerate() {
        let point = Point::new(
            graph.right() - index as f32 * step,
            graph.bottom() - graph.height * f32::from(value.min(100)) / 100.0,
        );
        painter.fill_circle(point, radius, color)?;
    }
    Ok(())
}

fn paint_ram_segments(
    painter: &Painter<'_>,
    rect: Rect,
    percent: u8,
    fill: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    empty: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
) -> Result<()> {
    if rect.width <= 4.0 || rect.height <= 2.0 {
        return Ok(());
    }
    const SEGMENTS: usize = 12;
    let gap = 2.0;
    let seg_w = ((rect.width - gap * (SEGMENTS - 1) as f32) / SEGMENTS as f32).max(2.0);
    let filled = ((f32::from(percent.min(100)) / 100.0) * SEGMENTS as f32).round() as usize;
    for i in 0..SEGMENTS {
        let x = rect.x + i as f32 * (seg_w + gap);
        let r = Rect::new(x, rect.y, seg_w, rect.height);
        painter.fill_rounded_rect(r, 1.5, if i < filled { fill } else { empty })?;
    }
    Ok(())
}

fn power_summary(batteries: &crate::batteries::BatteriesPayload) -> (Icon, String, &'static str) {
    let pc = batteries.devices.first();
    let ac = pc
        .and_then(|device| device.pc_power)
        .and_then(|power| power.ac_connected);
    let percent = widgets::clamp_battery_percent(pc.and_then(|device| device.percent));
    match (percent, ac) {
        (Some(value), Some(true)) => (Icon::Plug, format!("{value}%"), "Plugged In"),
        (Some(value), Some(false)) => (Icon::Battery, format!("{value}%"), "On battery"),
        (Some(value), None) => (Icon::Battery, format!("{value}%"), "Power"),
        (None, Some(true)) => (Icon::Plug, "Plugged In".into(), "AC power"),
        (None, Some(false)) => (Icon::Battery, "—".into(), "On battery"),
        (None, None) => (Icon::Battery, "—".into(), "No reading"),
    }
}

fn compact_scale(rect: Rect, width: f64, height: f32) -> f32 {
    (rect.width / width as f32)
        .min(rect.height / height)
        .min(1.0)
}

struct Drag {
    start: POINT,
    origin: POINT,
    monitor: String,
    anchor: Point,
    size: Size,
    preferred: Size,
    dpi: u32,
    resize: bool,
    moved: bool,
}

struct State {
    theme: Theme,
    view: View,
    tab: DashboardTab,
    sections: Sections,
    section_picker_open: bool,
    notes: NotesCardState,
    hovered: Option<u32>,
    editing: bool,
    size: Size,
    drag: Option<Drag>,
    notes_composing: Arc<AtomicBool>,
    clock_timer_armed: bool,
}

impl State {
    fn layout(&self) -> Layout {
        layout(self.size, self.view, self.tab, self.sections)
    }

    fn notes_rect(&self) -> Option<Rect> {
        if self.editing || self.section_picker_open || self.sections.is_empty() {
            return None;
        }
        if matches!(self.view, View::Canvas | View::Expanded) && self.tab != DashboardTab::Focus {
            return None;
        }
        self.layout()
            .section(Section::Notes)
            .filter(|r| r.width >= 120.0 && r.height >= 124.0)
    }

    fn sync_notes(&mut self) {
        let rect = self.notes_rect();
        let size = rect.map(|r| Size::new(r.width, r.height));
        if size != self.notes.size {
            self.notes.set_size(size);
        }
        if let Some(rect) = rect {
            if let Some(field) = &self.notes.field {
                let (input, show) = self.notes.field_placement();
                field.shared.place_over_card(
                    Rect::new(
                        rect.x + input.x,
                        rect.y + input.y,
                        input.width,
                        input.height,
                    ),
                    show && input.bottom() <= rect.height,
                );
            }
        } else {
            self.notes.field = None;
        }
    }

    fn sync_clock_timer(&mut self, hwnd: windows::Win32::Foundation::HWND) {
        let want = matches!(self.view, View::Canvas | View::Expanded)
            && self.tab == DashboardTab::Overview
            && self.sections.contains(Section::Clock)
            && !self.section_picker_open;
        if !want {
            if self.clock_timer_armed {
                unsafe {
                    let _ = KillTimer(hwnd, CLOCK_MINUTE_TIMER_ID);
                }
                self.clock_timer_armed = false;
            }
            return;
        }
        let delay = widgets::ms_until_next_widget_minute(&current_local_time());
        if unsafe { SetTimer(hwnd, CLOCK_MINUTE_TIMER_ID, delay, None) } != 0 {
            self.clock_timer_armed = true;
        }
    }
}

pub(crate) struct Surface {
    pub(crate) window: SurfaceWindow,
    state: Rc<RefCell<State>>,
}

impl Surface {
    pub(crate) fn create(
        theme: Theme,
        config: WindowConfig,
        view: View,
        sections: Sections,
    ) -> Result<Option<Self>> {
        Self::create_with_tab(theme, config, view, DashboardTab::Overview, sections)
    }

    pub(crate) fn create_with_tab(
        theme: Theme,
        config: WindowConfig,
        view: View,
        tab: DashboardTab,
        sections: Sections,
    ) -> Result<Option<Self>> {
        let Some(gfx) = super::surface::shared_graphics() else {
            return Ok(None);
        };
        let size = config.logical_size;
        let state = Rc::new(RefCell::new(State {
            theme,
            view,
            tab,
            sections,
            section_picker_open: false,
            notes: NotesCardState::new(crate::notes::current_payload()),
            hovered: None,
            editing: false,
            size,
            drag: None,
            notes_composing: Arc::new(AtomicBool::new(false)),
            clock_timer_armed: false,
        }));
        let window =
            SurfaceWindow::create_for_material(theme.palette.material, gfx, config, || Handler {
                state: state.clone(),
            })?;
        state.borrow_mut().sync_clock_timer(window.hwnd());
        Ok(Some(Self { window, state }))
    }

    pub(crate) fn provider_mask(&self) -> u8 {
        let state = self.state.borrow();
        state.sections.provider_mask(state.view)
    }

    pub(crate) fn notes_composition(&self) -> Arc<AtomicBool> {
        self.state.borrow().notes_composing.clone()
    }

    pub(crate) fn set_tab(&self, tab: DashboardTab) {
        let mut state = self.state.borrow_mut();
        if state.tab != tab {
            state.tab = tab;
            state.sync_notes();
            state.sync_clock_timer(self.window.hwnd());
            drop(state);
            self.window.request_redraw();
        }
    }

    pub(crate) fn update_notes(&self, payload: crate::notes::NotesPayload) {
        let mut state = self.state.borrow_mut();
        state.notes.set_payload(payload);
        state.sync_notes();
        self.window.request_redraw();
    }

    pub(crate) fn set_bounds(&self, pos: POINT, size: Size, dpi: u32) {
        self.state.borrow_mut().size = size;
        self.window.sync_bounds_dip(pos, size, dpi, true);
        self.state.borrow_mut().sync_notes();
    }

    pub(crate) fn set_editing(&self, editing: bool) {
        let mut state = self.state.borrow_mut();
        let changed = state.editing != editing;
        state.editing = editing;
        if !editing {
            state.drag = None;
        }
        state.sync_notes();
        drop(state);
        if changed {
            unsafe {
                let _ = SetWindowPos(
                    self.window.hwnd(),
                    super::window::pinned_insert_after(editing),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            self.window.request_redraw();
        }
    }

    pub(crate) fn update(&self, theme: Theme, view: View, sections: Sections) {
        let mut state = self.state.borrow_mut();
        if state.theme != theme {
            if let Some(field) = &state.notes.field {
                field.shared.set_theme(&theme);
            }
        }
        let entered_notes = state.notes_rect().is_none();
        state.theme = theme;
        state.view = view;
        state.sections = sections;
        if entered_notes && state.notes_rect().is_some() {
            state.notes.set_payload(crate::notes::current_payload());
        }
        state.sync_notes();
        state.sync_clock_timer(self.window.hwnd());
        self.window.request_redraw();
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.notes.field = None;
        if state.clock_timer_armed {
            unsafe {
                let _ = KillTimer(self.window.hwnd(), CLOCK_MINUTE_TIMER_ID);
            }
            state.clock_timer_armed = false;
        }
    }
}

struct Handler {
    state: Rc<RefCell<State>>,
}

impl WindowHandler for Handler {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.size = ctx.logical_size;
        let geometry = state.layout();
        if let Some(notes) = state.notes_rect() {
            let size = Some(Size::new(notes.width, notes.height));
            if state.notes.size != size {
                state.notes.set_size(size);
            }
        }

        // Frame hit region (for edit drag or popup hit capture).
        if state.view != View::Canvas || state.editing {
            let cursor = if state.editing {
                CursorKind::Move
            } else {
                CursorKind::Arrow
            };
            hits.push_rounded(HIT_FRAME, geometry.frame, 16.0, cursor);
        }

        // Header tabs and Edit/Collapse buttons (interactive even outside Edit mode).
        if !state.editing {
            for (tab_id, rect) in geometry.tabs.into_iter().flatten() {
                hits.push_rect(tab_hit_id(tab_id), rect, CursorKind::Hand);
            }
            if let Some(btn) = geometry.edit_button {
                hits.push_rounded(HIT_EDIT_TOGGLE, btn, 6.0, CursorKind::Hand);
            }
            if let Some(action) = geometry.action {
                hits.push_rounded(HIT_EXPAND, action, 8.0, CursorKind::Hand);
            }
            if state.sections.is_empty() && !state.section_picker_open {
                if let Some(cta) = geometry.empty_cta {
                    hits.push_rounded(HIT_EDIT_TOGGLE, cta, 8.0, CursorKind::Hand);
                }
            }
            if state.section_picker_open && state.view == View::Canvas {
                let (pills, move_btn) = inline_picker_pills(geometry.body);
                for (idx, (_, rect)) in pills.into_iter().enumerate() {
                    hits.push_rounded(HIT_SECTION_BASE + idx as u32, rect, 8.0, CursorKind::Hand);
                }
                hits.push_rounded(HIT_MOVE_RESIZE, move_btn, 8.0, CursorKind::Hand);
            } else if !state.sections.is_empty() {
                match state.tab {
                    DashboardTab::Overview if state.view != View::Compact(Section::Weather) => {
                        if let Some(np) = geometry.section(Section::NowPlaying) {
                            let (prev_r, play_r, next_r) = overview_media_buttons(np);
                            hits.push_rounded(HIT_MEDIA_PREV, prev_r, 6.0, CursorKind::Hand);
                            hits.push_rounded(HIT_MEDIA_PLAY, play_r, 6.0, CursorKind::Hand);
                            hits.push_rounded(HIT_MEDIA_NEXT, next_r, 6.0, CursorKind::Hand);
                        }
                        if let Some(ft) = geometry.section(Section::FocusTimer) {
                            hits.push_rounded(HIT_FOCUS_JUMP, ft, 6.0, CursorKind::Hand);
                        }
                        if let Some(nt) = geometry.section(Section::Notes) {
                            let open = overview_open_note_indices(&state.notes);
                            let mut y = nt.y + 22.0;
                            for slot in 0..open.len() {
                                if y + 22.0 > nt.bottom() {
                                    break;
                                }
                                hits.push_rect(
                                    HIT_OVERVIEW_NOTE_BASE + slot as u32,
                                    Rect::new(nt.x, y, nt.width, 22.0),
                                    CursorKind::Hand,
                                );
                                y += 24.0;
                            }
                        }
                    }
                    DashboardTab::Focus => {
                        if let Some(ft) = geometry.section(Section::FocusTimer) {
                            let (primary, reset, skip) = focus_timer_buttons(ft);
                            hits.push_rounded(HIT_POMO_TOGGLE, primary, 8.0, CursorKind::Hand);
                            if reset.bottom() <= ft.bottom() {
                                hits.push_rounded(HIT_POMO_RESET, reset, 8.0, CursorKind::Hand);
                            }
                            if skip.bottom() <= ft.bottom() {
                                hits.push_rounded(HIT_POMO_SKIP, skip, 8.0, CursorKind::Hand);
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else {
            let rect = Rect::new(
                state.size.width - RESIZE_HANDLE,
                state.size.height - RESIZE_HANDLE,
                RESIZE_HANDLE,
                RESIZE_HANDLE,
            );
            hits.push_rect(HIT_RESIZE, rect, CursorKind::ResizeNwse);
        }

        if let Some(rect) = state.notes_rect() {
            let notes = &state.notes;
            populate_notes_hits(
                hits,
                Point::new(rect.x, rect.y),
                &notes.payload,
                notes.scroll,
                notes.hint().is_some(),
                notes.size,
                true,
                HIT_FRAME,
            );
        }

        if ctx.has_composition_backdrop() {
            ctx.set_backdrop_shape(geometry.frame, 16.0);
            ctx.set_region_spec(geometry.frame, 16.0, None);
        }

        let readings = Readings::live(state.view, state.sections);
        paint(
            painter,
            &state.theme,
            &geometry,
            state.view,
            state.tab,
            state.sections,
            &readings,
            &state.notes,
            state.hovered,
            state.section_picker_open,
            state.editing,
        )?;
        if state.editing {
            widgets::paint_edit_overlay(painter, &state.theme, state.size)?;
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        match event {
            PointerEvent::MouseDown {
                id: id @ (HIT_FRAME | HIT_RESIZE),
                pos,
            } if self.state.borrow().editing => {
                let mut cursor = POINT::default();
                let mut rect = RECT::default();
                if unsafe {
                    GetCursorPos(&mut cursor).and_then(|()| GetWindowRect(ctx.hwnd, &mut rect))
                }
                .is_err()
                {
                    return;
                }
                let Some(monitor) = crate::monitor::monitor_for_window(ctx.hwnd) else {
                    return;
                };
                let mut state = self.state.borrow_mut();
                let preferred = saved_size(
                    crate::config::current_payload()
                        .config
                        .widgets
                        .dashboard
                        .placement
                        .as_ref(),
                );
                state.drag = Some(Drag {
                    start: cursor,
                    origin: POINT {
                        x: rect.left,
                        y: rect.top,
                    },
                    monitor: monitor.name,
                    anchor: pos,
                    size: state.size,
                    preferred,
                    dpi: ctx.dpi.dpi(),
                    resize: id == HIT_RESIZE,
                    moved: false,
                });
            }
            PointerEvent::MouseUp { .. } if self.state.borrow().drag.is_some() => queue_drag(true),
            PointerEvent::HoverEnter { id, .. } => {
                let mut state = self.state.borrow_mut();
                if state.hovered != Some(id) {
                    state.hovered = Some(id);
                    ctx.request_redraw();
                }
            }
            PointerEvent::HoverLeave { .. } => {
                if self.state.borrow_mut().hovered.take().is_some() {
                    ctx.request_redraw();
                }
            }
            PointerEvent::Click { id: HIT_EXPAND, .. } => {
                let window = ctx.hwnd.0 as usize;
                let _ = crate::app::AppHandle
                    .run_on_main_thread(move || crate::rail::toggle_dashboard_expanded(window));
            }
            PointerEvent::Click {
                id: id @ (HIT_TAB_OVERVIEW | HIT_TAB_FOCUS | HIT_TAB_SYSTEM),
                ..
            } => {
                let next = match id {
                    HIT_TAB_OVERVIEW => DashboardTab::Overview,
                    HIT_TAB_FOCUS => DashboardTab::Focus,
                    _ => DashboardTab::System,
                };
                let mut state = self.state.borrow_mut();
                state.section_picker_open = false;
                if state.tab != next {
                    state.tab = next;
                    state.sync_notes();
                    state.sync_clock_timer(ctx.hwnd);
                }
                ctx.request_redraw();
            }
            PointerEvent::Click { id: HIT_FOCUS_JUMP, .. } => {
                let mut state = self.state.borrow_mut();
                state.tab = DashboardTab::Focus;
                state.sync_notes();
                state.sync_clock_timer(ctx.hwnd);
                ctx.request_redraw();
            }
            PointerEvent::Click { id: HIT_EDIT_TOGGLE, .. } => {
                let mut state = self.state.borrow_mut();
                state.section_picker_open = !state.section_picker_open;
                state.sync_notes();
                state.sync_clock_timer(ctx.hwnd);
                ctx.request_redraw();
            }
            PointerEvent::Click { id: HIT_MOVE_RESIZE, .. } => {
                self.state.borrow_mut().section_picker_open = false;
                crate::edit_mode::request_toggle();
            }
            PointerEvent::Click {
                id: id @ (HIT_MEDIA_PREV | HIT_MEDIA_PLAY | HIT_MEDIA_NEXT),
                ..
            } => {
                let action = match id {
                    HIT_MEDIA_PREV => MediaAction::Previous,
                    HIT_MEDIA_PLAY => MediaAction::PlayPause,
                    _ => MediaAction::Next,
                };
                let snap = crate::media::current_native_snapshot();
                let expected = (!snap.payload.source_app_id.is_empty())
                    .then_some(snap.payload.source_app_id);
                crate::media::send_control(action, expected);
            }
            PointerEvent::Click {
                id: id @ (HIT_POMO_TOGGLE | HIT_POMO_RESET | HIT_POMO_SKIP),
                ..
            } => {
                let action = match id {
                    HIT_POMO_TOGGLE => PomodoroAction::Toggle,
                    HIT_POMO_RESET => PomodoroAction::Reset,
                    _ => PomodoroAction::Skip,
                };
                crate::pomodoro::handle_action(action);
            }
            PointerEvent::Click { id, .. }
                if (HIT_SECTION_BASE..HIT_SECTION_BASE + Section::ALL.len() as u32).contains(&id) =>
            {
                if let Some(section) = Section::from_index((id - HIT_SECTION_BASE) as usize) {
                    let next_on = !self.state.borrow().sections.contains(section);
                    let key = section.config_key();
                    let _ = crate::config::update_config_key("widgets.dashboard.sections", key, next_on);
                }
            }
            PointerEvent::Click { id, .. }
                if (HIT_OVERVIEW_NOTE_BASE..HIT_OVERVIEW_NOTE_BASE + 8).contains(&id) =>
            {
                let slot = (id - HIT_OVERVIEW_NOTE_BASE) as usize;
                let item_id = {
                    let state = self.state.borrow();
                    overview_open_note_indices(&state.notes)
                        .get(slot)
                        .and_then(|&idx| state.notes.payload.items.get(idx))
                        .map(|item| item.id.clone())
                };
                if let Some(item_id) = item_id {
                    if let Ok(payload) = crate::notes::toggle_item(item_id) {
                        self.state.borrow_mut().notes.set_payload(payload);
                        ctx.request_redraw();
                    }
                }
            }
            PointerEvent::Click { id, .. } => {
                let Some(hit) = decode_notes_hit(id) else {
                    return;
                };
                let mut state = self.state.borrow_mut();
                if state.notes_rect().is_none() {
                    return;
                }
                match hit {
                    NotesHit::Field => {
                        if state.notes.field.is_none() {
                            state.notes.field = NotesFieldHost::create_with_composition(
                                ctx.hwnd,
                                &state.theme,
                                ctx.dpi.dpi(),
                                Box::new(|text| crate::notes::add_item(text).map(|_| ())),
                                Some(state.notes_composing.clone()),
                            );
                        }
                        let field = state.notes.field.as_ref().map(|field| field.shared.clone());
                        if let Some(field) = field {
                            state.sync_notes();
                            drop(state);
                            field.begin_input();
                        }
                    }
                    NotesHit::Toggle(index) | NotesHit::Remove(index) => {
                        let item = state
                            .notes
                            .payload
                            .items
                            .get(index)
                            .map(|item| item.id.clone());
                        drop(state);
                        if let Some(item) = item {
                            let result = match hit {
                                NotesHit::Toggle(_) => crate::notes::toggle_item(item),
                                _ => crate::notes::remove_item(item),
                            };
                            if let Ok(payload) = result {
                                self.state.borrow_mut().notes.set_payload(payload);
                            }
                        }
                    }
                }
                ctx.request_redraw();
            }
            _ => {}
        }
    }

    fn on_mouse_move(&mut self, _: Point) {
        if self.state.borrow().drag.is_some() {
            queue_drag(false);
        }
    }

    fn on_capture_changed(&mut self, _: &mut WindowCtx<'_>) {
        if self.state.borrow().drag.is_some() {
            queue_drag(true);
        }
    }

    fn on_wheel(&mut self, delta: i32, hit: u32, ctx: &mut WindowCtx<'_>) {
        if decode_notes_hit(hit).is_none() {
            return;
        }
        let mut state = self.state.borrow_mut();
        let notes = &mut state.notes;
        notes.scroll = scroll_after_wheel_in(
            notes.scroll,
            delta,
            notes.payload.items.len(),
            notes.list_view_h(),
        );
        ctx.request_redraw();
    }

    fn on_dpi_changed(&mut self, _: super::DpiScale, ctx: &mut WindowCtx<'_>) {
        let mut state = self.state.borrow_mut();
        state.size = ctx.logical_size;
        state.sync_notes();
    }

    fn on_timer(&mut self, timer: usize, ctx: &mut WindowCtx<'_>) {
        if timer == NOTES_FIELD_TIMER_ID {
            let _ = unsafe { KillTimer(ctx.hwnd, timer) };
            self.state.borrow_mut().sync_notes();
            ctx.request_redraw();
        } else if timer == CLOCK_MINUTE_TIMER_ID {
            self.state.borrow_mut().sync_clock_timer(ctx.hwnd);
            ctx.request_redraw();
        }
    }
}

struct Canvas {
    surface: Surface,
    material: crate::config::Material,
    monitor: String,
    default_tab: DashboardTab,
}

pub(crate) fn provider_source() -> Option<(String, u8)> {
    CANVAS.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|canvas| (canvas.monitor.clone(), canvas.surface.provider_mask()))
    })
}

thread_local! {
    static CANVAS: RefCell<Option<Canvas>> = const { RefCell::new(None) };
    static CANVAS_RECONCILING: Cell<bool> = const { Cell::new(false) };
    static CANVAS_RECONCILE_PENDING: Cell<bool> = const { Cell::new(false) };
}

fn run_canvas_reconcile(mut step: impl FnMut()) {
    if CANVAS_RECONCILING.with(Cell::get) {
        CANVAS_RECONCILE_PENDING.with(|pending| pending.set(true));
        return;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            CANVAS_RECONCILING.with(|active| active.set(false));
        }
    }
    CANVAS_RECONCILING.with(|active| active.set(true));
    let _guard = Guard;
    loop {
        CANVAS_RECONCILE_PENDING.with(|pending| pending.set(false));
        step();
        if !CANVAS_RECONCILE_PENDING.with(Cell::get) {
            break;
        }
    }
}

pub(crate) fn close_canvas() {
    let previous = CANVAS.with(|slot| slot.borrow_mut().take());
    drop(previous);
}

fn queue_drag(finish: bool) {
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
        let (x, y) = (cursor.x, cursor.y);
        let _ = crate::app::AppHandle.run_on_main_thread(move || step_drag(POINT { x, y }, finish));
    }
}

fn usable_area(monitor: &MonitorInfo) -> RECT {
    let work = crate::widgets::effective_work_area(monitor);
    crate::dock::clear_of_dock(work, &monitor.name)
}

fn available_size(rect: RECT, dpi: DpiScale) -> Size {
    Size::new(
        dpi.px_to_dip(rect.right - rect.left),
        dpi.px_to_dip(rect.bottom - rect.top),
    )
}

fn step_drag(cursor: POINT, finish: bool) {
    let monitors = crate::monitor::enumerate_monitors();
    let mut placement = None;
    CANVAS.with(|slot| {
        let canvas = slot.borrow();
        let Some(canvas) = canvas.as_ref() else {
            return;
        };
        let mut state = canvas.surface.state.borrow_mut();
        let Some(drag) = state.drag.as_mut() else {
            return;
        };
        drag.moved |= crate::widgets::exceeds_drag_threshold(drag.start, cursor, drag.dpi);
        if drag.moved {
            let alt = unsafe { GetKeyState(i32::from(VK_MENU.0)) } < 0;
            if let Some((saved, rect, size, dpi)) = drag_frame(drag, cursor, &monitors, alt, finish)
            {
                drop(state);
                canvas.surface.set_bounds(
                    POINT {
                        x: rect.left,
                        y: rect.top,
                    },
                    size,
                    dpi,
                );
                state = canvas.surface.state.borrow_mut();
                placement = Some(saved);
            }
        }
        if finish {
            state.drag = None;
        }
    });
    if finish {
        if let Some(placement) = placement {
            if let Err(error) = crate::config::save_dashboard_placement(&placement) {
                crate::logger::warn(format!("dashboard: save Canvas placement: {error}"));
            }
            refresh_canvas();
        }
    }
}

fn drag_frame(
    drag: &Drag,
    cursor: POINT,
    monitors: &[MonitorInfo],
    alt: bool,
    finish: bool,
) -> Option<(DashboardPlacement, RECT, Size, u32)> {
    let monitor = if drag.resize {
        monitors
            .iter()
            .find(|monitor| monitor.name == drag.monitor)?
    } else {
        crate::widgets::monitor_at_point(monitors, cursor)?
    };
    let dpi = DpiScale::from_dpi(monitor.dpi);
    let area = crate::widgets::effective_work_area(monitor);
    let clear = usable_area(monitor);
    let mut requested = drag.preferred;
    let point = if drag.resize {
        let snap = |value: f32| {
            if alt {
                value
            } else {
                crate::widgets::snap_to_grid(value.into()) as f32
            }
        };
        requested = Size::new(
            snap(drag.size.width + dpi.px_to_dip(cursor.x - drag.start.x)),
            snap(drag.size.height + dpi.px_to_dip(cursor.y - drag.start.y)),
        );
        drag.origin
    } else {
        cursor
    };
    let mut available = available_size(clear, dpi);
    if drag.resize {
        available.width = available.width.min(
            dpi.px_to_dip(clear.right - drag.origin.x)
                .max(MIN_SIZE.width),
        );
        available.height = available.height.min(
            dpi.px_to_dip(clear.bottom - drag.origin.y)
                .max(MIN_SIZE.height),
        );
    }
    let size = View::Canvas.fit(requested, available);
    let (left, top) = if drag.resize {
        (
            point.x.clamp(
                clear.left,
                (clear.right - dpi.dip_to_px(size.width)).max(clear.left),
            ),
            point.y.clamp(
                clear.top,
                (clear.bottom - dpi.dip_to_px(size.height)).max(clear.top),
            ),
        )
    } else {
        let frame = crate::widgets::compute_drag_frame(
            point,
            drag.anchor.x.into(),
            drag.anchor.y.into(),
            size.width.into(),
            size.height.into(),
            monitors,
            alt,
            finish,
        )?;
        (frame.rect.left, frame.rect.top)
    };
    let rect = RECT {
        left,
        top,
        right: left + dpi.dip_to_px(size.width),
        bottom: top + dpi.dip_to_px(size.height),
    };
    let saved_size = if drag.resize { size } else { requested };
    let saved = DashboardPlacement {
        position: WidgetPosition {
            monitor: monitor.name.clone(),
            x: dpi.px_to_dip(left - area.left).round() as i32,
            y: dpi.px_to_dip(top - area.top).round() as i32,
        },
        width: saved_size.width.round().clamp(MIN_SIZE.width, 32768.0) as u32,
        height: saved_size.height.round().clamp(MIN_SIZE.height, 32768.0) as u32,
    };
    Some((saved, rect, size, monitor.dpi))
}

fn saved_size(placement: Option<&DashboardPlacement>) -> Size {
    placement.map_or(PREFERRED_SIZE, |p| {
        Size::new(p.width as f32, p.height as f32)
    })
}

fn canvas_placement(
    saved: Option<&crate::config::DashboardPlacement>,
    monitors: &[crate::monitor::MonitorInfo],
) -> Option<(String, RECT, Size, u32)> {
    let monitor = saved
        .and_then(|saved| monitors.iter().find(|m| m.name == saved.position.monitor))
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first())?;
    let area = crate::widgets::effective_work_area(monitor);
    let work = usable_area(monitor);
    let dpi = DpiScale::from_dpi(monitor.dpi);
    let available = available_size(work, dpi);
    let requested = saved_size(saved);
    let size = View::Canvas.fit(requested, available);
    let (x, y) = saved
        .filter(|p| p.position.monitor == monitor.name)
        .map_or((16.0, 16.0), |p| {
            (f64::from(p.position.x), f64::from(p.position.y))
        });
    let left = (area.left + (x as f32 * dpi.factor()).round() as i32).clamp(
        work.left,
        (work.right - dpi.dip_to_px(size.width)).max(work.left),
    );
    let top = (area.top + (y as f32 * dpi.factor()).round() as i32).clamp(
        work.top,
        (work.bottom - dpi.dip_to_px(size.height)).max(work.top),
    );
    let rect = RECT {
        left,
        top,
        right: left + dpi.dip_to_px(size.width),
        bottom: top + dpi.dip_to_px(size.height),
    };
    Some((monitor.name.clone(), rect, size, monitor.dpi))
}

pub(crate) fn refresh_canvas() {
    reconcile_canvas();
    crate::widgets::sync_dashboard_subscribers_on_main_thread();
}

fn reconcile_canvas() {
    run_canvas_reconcile(reconcile_canvas_once);
}

fn reconcile_canvas_once() {
    use super::window::WindowMode;
    let cfg = crate::config::current_payload().config;
    if cfg.widgets.mode != DesktopMode::Dashboard {
        close_canvas();
        return;
    }
    let sections = Sections::from_config(&cfg.widgets);
    let monitors = crate::monitor::enumerate_monitors();
    let Some((monitor, rect, size, dpi)) =
        canvas_placement(cfg.widgets.dashboard.placement.as_ref(), &monitors)
    else {
        close_canvas();
        return;
    };
    let editing = crate::edit_mode::is_active();
    let visible = editing || !crate::appbar::is_monitor_fullscreen(&monitor);
    let theme = Theme::from_config(&cfg);
    let default_tab = cfg.widgets.dashboard.default_tab;
    let Some(host) = (unsafe { crate::widgets::find_desktop_shell_host() }) else {
        close_canvas();
        return;
    };
    let pos = POINT {
        x: rect.left,
        y: rect.top,
    };
    let reusable = CANVAS.with(|slot| {
        slot.borrow().as_ref().is_some_and(|canvas| {
            canvas.material == theme.palette.material
                && unsafe { IsWindow(canvas.surface.window.hwnd()).as_bool() }
        })
    });
    if reusable {
        let existing = CANVAS.with(|slot| slot.borrow_mut().take());
        if let Some(mut canvas) = existing {
            canvas.monitor = monitor;
            crate::widgets::bind_owner_on_main_thread(canvas.surface.window.hwnd(), host.hwnd);
            if !visible {
                canvas.surface.state.borrow_mut().notes.field = None;
            }
            if canvas.default_tab != default_tab {
                canvas.default_tab = default_tab;
                canvas.surface.set_tab(default_tab);
            }
            canvas.surface.window.set_visible(visible);
            canvas.surface.set_bounds(pos, size, dpi);
            canvas.surface.set_editing(editing);
            canvas.surface.update(theme, View::Canvas, sections);
            CANVAS.with(|slot| {
                *slot.borrow_mut() = Some(canvas);
            });
        }
        return;
    }
    close_canvas();
    let config = WindowConfig {
        title: "Margin Dashboard".into(),
        mode: WindowMode::DesktopPinned,
        position_px: pos,
        logical_size: size,
        dpi,
        visible,
    };
    match Surface::create_with_tab(theme, config, View::Canvas, default_tab, sections) {
        Ok(Some(surface)) => {
            crate::widgets::bind_owner_on_main_thread(surface.window.hwnd(), host.hwnd);
            surface.set_editing(editing);
            CANVAS.with(|slot| {
                *slot.borrow_mut() = Some(Canvas {
                    surface,
                    material: theme.palette.material,
                    monitor,
                    default_tab,
                })
            });
        }
        Ok(None) => {}
        Err(error) => crate::logger::warn(format!("dashboard: create Canvas surface: {error}")),
    }
}

pub(crate) fn on_data_changed(id: WidgetId) {
    CANVAS.with(|slot| {
        if let Some(canvas) = slot.borrow().as_ref().filter(|canvas| {
            canvas.surface.provider_mask() & id.bit() != 0
                && (crate::edit_mode::is_active()
                    || !crate::appbar::is_monitor_fullscreen(&canvas.monitor))
        }) {
            canvas.surface.window.request_redraw();
        }
    });
}

/// Requests a coalesced repaint for the pinned Dashboard when visible and using Glass (main thread).
pub(crate) fn redraw_glass() -> bool {
    CANVAS.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(canvas) = guard.as_ref() else {
            return false;
        };
        if canvas.material == crate::config::Material::Glass
            && unsafe {
                windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(
                    canvas.surface.window.hwnd(),
                )
                .as_bool()
            }
        {
            canvas.surface.window.request_redraw();
            true
        } else {
            false
        }
    })
}

pub(crate) fn on_notes_changed(payload: crate::notes::NotesPayload) {
    CANVAS.with(|slot| {
        if let Some(canvas) = slot
            .borrow()
            .as_ref()
            .filter(|canvas| canvas.surface.provider_mask() & WidgetId::Notes.bit() != 0)
        {
            canvas.surface.update_notes(payload);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections(items: &[Section]) -> Sections {
        let mut sections = Sections::default();
        for &section in items {
            sections.insert(section);
        }
        sections
    }

    #[test]
    fn minimum_only_applies_when_work_area_can_fit_it() {
        assert_eq!(
            View::Canvas.fit(Size::new(20.0, 20.0), PREFERRED_SIZE),
            MIN_SIZE
        );
        let available = Size::new(520.0, 205.0);
        let size = View::Canvas.fit(PREFERRED_SIZE, available);
        assert_eq!(size, available);
        let l = layout(size, View::Canvas, DashboardTab::Overview, sections(&Section::ALL));
        assert!(l.header.is_some());
        assert!(l.section(Section::Clock).is_some());
        assert!(l.section(Section::Weather).is_some());
    }

    #[test]
    fn switching_tabs_preserves_frame_bounds_and_omits_system_footer() {
        let all = sections(&Section::ALL);
        let ov = layout(PREFERRED_SIZE, View::Canvas, DashboardTab::Overview, all);
        let fo = layout(PREFERRED_SIZE, View::Canvas, DashboardTab::Focus, all);
        let sy = layout(PREFERRED_SIZE, View::Canvas, DashboardTab::System, all);
        assert_eq!(ov.frame, fo.frame);
        assert_eq!(fo.frame, sy.frame);
        assert!(ov.telemetry_strip.is_some());
        assert!(fo.telemetry_strip.is_some());
        assert!(sy.telemetry_strip.is_none(), "System tab must not repeat the telemetry footer strip");
    }

    #[test]
    fn empty_sections_keeps_frame_and_exposes_edit_dashboard_cta() {
        let empty = layout(PREFERRED_SIZE, View::Canvas, DashboardTab::Overview, Sections::default());
        assert_eq!(empty.frame, Rect::from_size(640.0, 400.0));
        assert!(empty.empty_cta.is_some());
        assert!(empty.telemetry_strip.is_none());
    }

    #[test]
    fn opening_switching_and_collapsing_uses_one_mask_per_surface() {
        let enabled = sections(&[Section::Weather, Section::System, Section::Notes]);
        assert_eq!(
            enabled.provider_mask(View::Compact(Section::System)),
            WidgetId::System.bit()
        );
        assert_eq!(
            enabled.provider_mask(View::Compact(Section::Power)),
            WidgetId::Batteries.bit()
        );
        assert_eq!(
            enabled.provider_mask(View::Expanded),
            WidgetId::System.bit() | WidgetId::Weather.bit() | WidgetId::Notes.bit()
        );
        assert_eq!(
            enabled.provider_mask(View::Compact(Section::Weather)),
            WidgetId::Weather.bit()
        );
    }

    #[test]
    fn compact_only_exposes_selected_section_and_expanded_keeps_disabled_sections_hidden() {
        let enabled = sections(&[Section::System, Section::Notes]);
        let compact = layout(SHORT_SIZE, View::Compact(Section::System), DashboardTab::Overview, enabled);
        assert!(compact.action.is_some());
        assert!(compact.section(Section::System).is_some());
        assert!(compact.section(Section::Notes).is_none());
        let expanded = layout(PREFERRED_SIZE, View::Expanded, DashboardTab::Focus, enabled);
        assert!(expanded.section(Section::Notes).is_some());
        assert!(expanded.section(Section::Power).is_none());
    }

    fn display(name: &str, left: i32, width: i32, dpi: u32, primary: bool) -> MonitorInfo {
        let bounds = RECT {
            left,
            top: 0,
            right: left + width,
            bottom: 1000,
        };
        MonitorInfo {
            name: name.into(),
            bounds,
            work: RECT { top: 40, ..bounds },
            dpi,
            is_primary: primary,
        }
    }

    #[test]
    fn canvas_falls_back_without_losing_saved_monitor_dips() {
        let primary = display("DASHBOARD_TEST_A", 0, 1920, 96, true);
        let mut secondary = display("DASHBOARD_TEST_B", 1920, 1600, 120, false);
        let saved = DashboardPlacement {
            position: WidgetPosition {
                monitor: secondary.name.clone(),
                x: 80,
                y: 48,
            },
            width: 800,
            height: 360,
        };
        let (name, initial, _, dpi) =
            canvas_placement(Some(&saved), &[primary.clone(), secondary.clone()]).unwrap();
        assert_eq!(
            (name, initial.left, initial.top, initial.right - initial.left, dpi),
            (secondary.name.clone(), 2020, 100, 1000, 120)
        );
        let (name, _, size, dpi) =
            canvas_placement(Some(&saved), std::slice::from_ref(&primary)).unwrap();
        assert_eq!((name, size, dpi), (primary.name.clone(), Size::new(800.0, 360.0), 96));
        assert_eq!(
            canvas_placement(Some(&saved), &[primary.clone(), secondary.clone()])
                .unwrap()
                .1,
            initial
        );

        secondary.work.right = 2500;
        let (_, changed, _, _) =
            canvas_placement(Some(&saved), &[primary, secondary.clone()]).unwrap();
        assert_eq!(changed.left, secondary.work.left);
        assert_eq!(changed.right, secondary.work.right);
    }

    #[test]
    fn default_placement_uses_primary_display_and_640x400() {
        let primary = display("PRIMARY", 0, 1920, 96, true);
        let secondary = display("SECONDARY", 1920, 1600, 120, false);
        let (name, _, size, dpi) = canvas_placement(None, &[secondary, primary.clone()]).unwrap();
        assert_eq!((name, size, dpi), (primary.name, Size::new(640.0, 400.0), 96));
    }

    #[test]
    fn dragging_across_dpi_keeps_the_anchor_and_snaps_in_target_dips() {
        let primary = display("DASHBOARD_TEST_A", 0, 1920, 96, true);
        let secondary = display("DASHBOARD_TEST_B", 1920, 1600, 120, false);
        let drag = Drag {
            start: POINT { x: 150, y: 120 },
            origin: POINT { x: 110, y: 104 },
            monitor: primary.name.clone(),
            anchor: Point::new(40.0, 16.0),
            size: PREFERRED_SIZE,
            preferred: PREFERRED_SIZE,
            dpi: 96,
            resize: false,
            moved: true,
        };
        let (saved, rect, _, dpi) = drag_frame(
            &drag,
            POINT { x: 2090, y: 140 },
            &[primary, secondary.clone()],
            false,
            true,
        )
        .unwrap();
        assert_eq!(saved.position.monitor, secondary.name);
        assert_eq!(saved.position.x, 96);
        assert_eq!(saved.position.y, 64);
        assert_eq!((rect.left, rect.top, dpi), (2040, 120, 120));
    }

    #[test]
    fn notes_anchor_only_mounts_win32_edit_on_focus_tab() {
        let parts = sections(&Section::ALL);
        let make = |view, tab, size| State {
            theme: Theme::from_config(&crate::config::MarginConfig::default()),
            view,
            tab,
            sections: parts,
            section_picker_open: false,
            notes: NotesCardState::new(crate::notes::NotesPayload {
                available: true,
                items: Vec::new(),
                open_count: 0,
                max_items: 200,
                max_text_chars: 240,
            }),
            hovered: None,
            editing: false,
            size,
            drag: None,
            notes_composing: Arc::new(AtomicBool::new(false)),
            clock_timer_armed: false,
        };
        assert!(make(View::Compact(Section::System), DashboardTab::Overview, SHORT_SIZE)
            .notes_rect()
            .is_none());
        assert!(make(View::Canvas, DashboardTab::Overview, PREFERRED_SIZE)
            .notes_rect()
            .is_none());
        for size in [MIN_SIZE, PREFERRED_SIZE] {
            let anchor = make(View::Expanded, DashboardTab::Focus, size)
                .notes_rect()
                .unwrap();
            assert!(anchor.right() <= size.width && anchor.bottom() <= size.height);
        }
    }

    #[test]
    fn reconcile_canvas_coalesces_reentrant_calls_without_refcell_panic() {
        let runs = Cell::new(0usize);
        run_canvas_reconcile(|| {
            let n = runs.get() + 1;
            runs.set(n);
            if n == 1 {
                // Simulate WM_SETTINGCHANGE re-entering reconcile_canvas() synchronously
                // while a Win32 call is in flight.
                run_canvas_reconcile(|| {
                    panic!("nested reconcile_canvas must defer instead of re-entering");
                });
            }
        });
        assert_eq!(runs.get(), 2);
        assert!(!CANVAS_RECONCILING.with(Cell::get));
        assert!(!CANVAS_RECONCILE_PENDING.with(Cell::get));
    }
}
