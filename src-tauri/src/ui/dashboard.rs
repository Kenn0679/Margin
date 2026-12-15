//! Geometry shared by the Canvas dashboard and the Zen Rail dashboard popover.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{atomic::AtomicBool, Arc},
};

use windows::core::Result;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, IsWindow, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};

use crate::config::{DashboardPlacement, WidgetPosition};
use crate::monitor::MonitorInfo;
use crate::widgets::WidgetId;

use super::draw::{Icon, Painter};
use super::fonts::TextOptions;
use super::notes_card::{
    decode_notes_hit, paint_notes_content, populate_notes_hits, scroll_after_wheel_in,
    NotesCardState, NotesFieldHost, NotesHit, NOTES_FIELD_TIMER_ID,
};
use super::tokens::{FontWeight, Theme, TypeStyle};
use super::window::{
    CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler,
};
use super::{widgets, DpiScale, Point, Rect, Size};

pub(crate) const PREFERRED_SIZE: Size = Size::new(848.0, 400.0);
pub(crate) const MIN_SIZE: Size = Size::new(640.0, 320.0);
const SHORT_SIZE: Size = Size::new(384.0, 232.0);
const PADDING: f32 = 16.0;
const TELEMETRY_HEIGHT: f32 = 80.0;
const POPUP_ACTION_HEIGHT: f32 = 28.0;
const HIT_FRAME: u32 = 1;
const HIT_RESIZE: u32 = 2;
const HIT_EXPAND: u32 = 3;
const RESIZE_HANDLE: f32 = 21.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    Weather,
    System,
    Power,
    Notes,
}

impl Section {
    pub(crate) const ALL: [Self; 4] = [Self::Weather, Self::System, Self::Power, Self::Notes];

    const fn index(self) -> usize {
        match self {
            Self::Weather => 0,
            Self::System => 1,
            Self::Power => 2,
            Self::Notes => 3,
        }
    }

    pub(crate) const fn widget(self) -> WidgetId {
        match self {
            Self::Weather => WidgetId::Weather,
            Self::System => WidgetId::System,
            Self::Power => WidgetId::Batteries,
            Self::Notes => WidgetId::Notes,
        }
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
        let mut sections = Self::default();
        for section in Section::ALL {
            if cfg.is_widget_enabled(section.widget().key()) {
                sections.insert(section);
            }
        }
        sections
    }

    pub(crate) fn provider_mask(self, view: View) -> u8 {
        Section::ALL
            .into_iter()
            .filter(|&section| {
                self.contains(section)
                    && !matches!(view, View::Compact(selected) if selected != section)
            })
            .fold(0, |mask, section| mask | section.widget().bit())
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
    pub(crate) action: Option<Rect>,
    pub(crate) dividers: Vec<Rect>,
    sections: [Option<Rect>; 4],
}

impl Layout {
    fn set(&mut self, section: Section, rect: Rect) {
        self.sections[section.index()] = Some(rect);
    }

    pub(crate) fn section(&self, section: Section) -> Option<Rect> {
        self.sections[section.index()]
    }
}

pub(crate) fn layout(size: Size, view: View, visible: Sections) -> Layout {
    let frame = Rect::from_size(size.width, size.height);
    let pad = PADDING.min(size.width.min(size.height) * 0.10);
    let mut body = frame.inset(pad, pad);
    let mut out = Layout {
        frame,
        action: None,
        dividers: Vec::new(),
        sections: [None; 4],
    };
    if view != View::Canvas {
        let height = POPUP_ACTION_HEIGHT.min(body.height * 0.20);
        let width = 100.0_f32.min(body.width);
        out.action = Some(Rect::new(body.right() - width, body.y, width, height));
        body.y += height;
        body.height -= height;
    }
    if let View::Compact(section) = view {
        if visible.contains(section) {
            out.set(section, body);
        }
        return out;
    }

    let notes = visible.contains(Section::Notes);
    let weather = visible.contains(Section::Weather);
    let system = visible.contains(Section::System);
    let power = visible.contains(Section::Power);
    let left = weather || system || power;
    let mut content = body;
    if left && notes {
        content.width = body.width * 0.62;
        let seam = content.right();
        out.dividers.push(Rect::new(seam, body.y, 1.0, body.height));
        let x = (seam + pad).min(body.right());
        out.set(
            Section::Notes,
            Rect::new(x, body.y, body.right() - x, body.height),
        );
        content.width = (content.width - pad).max(0.0);
    } else if notes {
        out.set(Section::Notes, body);
    }

    let telemetry = system || power;
    let strip_h = TELEMETRY_HEIGHT.min(content.height * 0.45);
    let split = content.bottom() - strip_h;
    if weather {
        let height = if telemetry {
            (split - content.y - pad).max(0.0)
        } else {
            content.height
        };
        out.set(
            Section::Weather,
            Rect::new(content.x, content.y, content.width, height),
        );
    }
    if telemetry {
        let (y, h) = if weather {
            out.dividers
                .push(Rect::new(content.x, split, content.width, 1.0));
            (split + pad.min(strip_h), (strip_h - pad).max(0.0))
        } else {
            (content.y, content.height)
        };
        if system && power {
            let mid = content.x + content.width * 0.60;
            let gap = pad.min(content.width * 0.20);
            out.set(
                Section::System,
                Rect::new(content.x, y, mid - content.x - gap, h),
            );
            out.dividers.push(Rect::new(mid, y, 1.0, h));
            out.set(
                Section::Power,
                Rect::new(mid + gap, y, content.right() - mid - gap, h),
            );
        } else {
            let section = if system {
                Section::System
            } else {
                Section::Power
            };
            out.set(section, Rect::new(content.x, y, content.width, h));
        }
    }
    out
}

pub(crate) struct Readings {
    pub(crate) weather: Option<crate::weather::WeatherPayload>,
    pub(crate) system: Option<crate::system_stats::SystemStatsPayload>,
    pub(crate) power: Option<crate::batteries::BatteriesPayload>,
}

impl Readings {
    fn live(geometry: &Layout) -> Self {
        Self {
            weather: geometry
                .section(Section::Weather)
                .map(|_| crate::weather::current_payload()),
            system: geometry
                .section(Section::System)
                .map(|_| crate::system_stats::current_payload()),
            power: geometry
                .section(Section::Power)
                .map(|_| crate::batteries::current_payload()),
        }
    }
}

pub(crate) fn paint(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    view: View,
    readings: &Readings,
    notes: &NotesCardState,
    hovered: Option<u32>,
) -> Result<()> {
    let pal = &theme.palette;
    let frame = geometry.frame;
    painter.fill_and_stroke_rounded_rect(frame, 16.0, pal.surface(), pal.line)?;
    for &rule in &geometry.dividers {
        painter.fill_rect(rule, pal.line)?;
    }
    for section in Section::ALL {
        let Some(rect) = geometry
            .section(section)
            .filter(|r| r.width > 0.0 && r.height > 0.0)
        else {
            continue;
        };
        painter.with_rounded_clip(rect, 0.0, |p| match section {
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
                    .min(1.6);
                p.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                    widgets::paint_weather_content(p, theme, Point::default(), data, false)?;
                    Ok(())
                })
            }
            Section::System => {
                let Some(data) = &readings.system else {
                    return Ok(());
                };
                if matches!(view, View::Compact(_)) {
                    let scale = compact_scale(
                        rect,
                        crate::widgets::SYSTEM_LOGICAL_WIDTH,
                        widgets::system_card_height(),
                    );
                    p.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                        widgets::paint_system_content(
                            p,
                            theme,
                            Point::default(),
                            data,
                            None,
                            false,
                        )?;
                        Ok(())
                    })?;
                } else {
                    paint_system_strip(p, theme, rect, data)?;
                }
                Ok(())
            }
            Section::Power => {
                let Some(data) = &readings.power else {
                    return Ok(());
                };
                if matches!(view, View::Compact(_)) {
                    let scale = compact_scale(
                        rect,
                        crate::widgets::BATTERIES_LOGICAL_WIDTH,
                        widgets::batteries_card_height(data.devices.len()),
                    );
                    p.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                        widgets::paint_power_content(
                            p,
                            theme,
                            Point::default(),
                            data,
                            None,
                            false,
                        )?;
                        Ok(())
                    })?;
                } else {
                    paint_power_strip(p, theme, rect, data)?;
                }
                Ok(())
            }
            Section::Notes => {
                paint_notes_content(
                    p,
                    theme,
                    Point::new(rect.x, rect.y),
                    &notes.view(hovered),
                    false,
                )?;
                Ok(())
            }
        })?;
    }
    if let Some(action) = geometry.action {
        painter.fill_and_stroke_rounded_rect(action, 8.0, pal.solid_layer(), pal.line)?;
        let label = if view == View::Expanded {
            "Collapse"
        } else {
            "Expand"
        };
        painter.draw_text(
            label,
            action.inset(8.0, 0.0),
            theme.text.widget_body,
            pal.ink,
            TextOptions::single_line(),
        )?;
    }
    Ok(())
}

fn compact_scale(rect: Rect, width: f64, height: f32) -> f32 {
    (rect.width / width as f32)
        .min(rect.height / height)
        .min(1.0)
}

fn paint_system_strip(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    stats: &crate::system_stats::SystemStatsPayload,
) -> Result<()> {
    let pal = &theme.palette;
    let width = rect.width * 0.5;
    let one = TextOptions::single_line();
    let mono = TypeStyle::mono(13.0, 1.15);
    let cpu = format!("CPU {}", widgets::format_cpu_percent(stats.cpu_percent));
    let ram = if stats.ram_total_bytes > 0 {
        format!("RAM {}%", stats.ram_percent)
    } else {
        "RAM —".into()
    };
    painter.draw_text(
        &cpu,
        Rect::new(rect.x, rect.y, width, 22.0),
        mono,
        pal.ink,
        one,
    )?;
    painter.draw_text(
        &ram,
        Rect::new(rect.x + width, rect.y, width, 22.0),
        mono,
        pal.ink,
        one,
    )?;
    let graph = Rect::new(rect.x, rect.y + 26.0, (width - 8.0).max(0.0), 15.0);
    let step = graph.width / (crate::system_stats::CPU_HISTORY_LEN - 1) as f32;
    for (index, &value) in stats
        .cpu_history
        .iter()
        .rev()
        .take(crate::system_stats::CPU_HISTORY_LEN)
        .enumerate()
    {
        let point = Point::new(
            graph.right() - index as f32 * step,
            graph.bottom() - graph.height * f32::from(value.min(100)) / 100.0,
        );
        painter.fill_circle(point, 1.0, pal.accent)?;
    }
    painter.draw_progress_line(
        Rect::new(rect.x + width, rect.y + 32.0, (width - 4.0).max(0.0), 4.0),
        f32::from(stats.ram_percent.min(100)) / 100.0,
        pal.line,
        pal.muted,
    )
}

fn paint_power_strip(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    batteries: &crate::batteries::BatteriesPayload,
) -> Result<()> {
    let pal = &theme.palette;
    let pc = batteries.devices.first();
    let ac = pc
        .and_then(|device| device.pc_power)
        .and_then(|power| power.ac_connected);
    let percent = widgets::clamp_battery_percent(pc.and_then(|device| device.percent));
    let (icon, caption) = match ac {
        Some(true) => (Icon::Plug, "Plugged in"),
        Some(false) => (Icon::Battery, "On battery"),
        None => (Icon::Battery, "Power"),
    };
    let one = TextOptions::single_line();
    painter.draw_icon(icon, Rect::new(rect.x, rect.y + 2.0, 16.0, 16.0), pal.ink)?;
    let readout = percent.map_or_else(|| "—".into(), |value| format!("{value}%"));
    painter.draw_text(
        &readout,
        Rect::new(rect.x + 22.0, rect.y, (rect.width - 22.0).max(0.0), 22.0),
        TypeStyle::mono(13.0, 1.15),
        pal.ink,
        one,
    )?;
    painter.draw_text(
        caption,
        Rect::new(rect.x, rect.y + 23.0, rect.width, 18.0),
        TypeStyle::inter(FontWeight::Regular, 11.5, 1.15),
        pal.muted,
        one,
    )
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
    sections: Sections,
    notes: NotesCardState,
    hovered: Option<u32>,
    editing: bool,
    size: Size,
    drag: Option<Drag>,
    notes_composing: Arc<AtomicBool>,
}

impl State {
    fn layout(&self) -> Layout {
        layout(self.size, self.view, self.sections)
    }

    fn notes_rect(&self) -> Option<Rect> {
        self.layout()
            .section(Section::Notes)
            .filter(|r| !self.editing && r.width >= 120.0 && r.height >= 124.0)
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
        let Some(gfx) = super::surface::shared_graphics() else {
            return Ok(None);
        };
        let size = config.logical_size;
        let state = Rc::new(RefCell::new(State {
            theme,
            view,
            sections,
            notes: NotesCardState::new(crate::notes::current_payload()),
            hovered: None,
            editing: false,
            size,
            drag: None,
            notes_composing: Arc::new(AtomicBool::new(false)),
        }));
        let window =
            SurfaceWindow::create_for_material(theme.palette.material, gfx, config, || Handler {
                state: state.clone(),
            })?;
        Ok(Some(Self { window, state }))
    }

    pub(crate) fn provider_mask(&self) -> u8 {
        let state = self.state.borrow();
        state.sections.provider_mask(state.view)
    }

    pub(crate) fn notes_composition(&self) -> Arc<AtomicBool> {
        self.state.borrow().notes_composing.clone()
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
        let entered_notes = state.layout().section(Section::Notes).is_none();
        state.theme = theme;
        state.view = view;
        state.sections = sections;
        if entered_notes && state.layout().section(Section::Notes).is_some() {
            state.notes.set_payload(crate::notes::current_payload());
        }
        state.sync_notes();
        self.window.request_redraw();
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.state.borrow_mut().notes.field = None;
    }
}

struct Handler {
    state: Rc<RefCell<State>>,
}

impl WindowHandler for Handler {
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.size = ctx.logical_size;
        let geometry = state.layout();
        if let Some(notes) = geometry.section(Section::Notes) {
            let size = Some(Size::new(notes.width, notes.height));
            if state.notes.size != size {
                state.notes.set_size(size);
            }
        }
        if state.view != View::Canvas || state.editing {
            let cursor = if state.editing {
                CursorKind::Move
            } else {
                CursorKind::Arrow
            };
            hits.push_rounded(HIT_FRAME, geometry.frame, 16.0, cursor);
        }
        if let Some(action) = geometry.action {
            hits.push_rounded(HIT_EXPAND, action, 8.0, CursorKind::Hand);
        }
        if state.editing {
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
        let readings = Readings::live(&geometry);
        paint(
            painter,
            &state.theme,
            &geometry,
            state.view,
            &readings,
            &state.notes,
            state.hovered,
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
            PointerEvent::HoverEnter { id, .. } if decode_notes_hit(id).is_some() => {
                self.state.borrow_mut().hovered = Some(id);
                ctx.request_redraw();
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
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(ctx.hwnd, timer) };
            self.state.borrow_mut().sync_notes();
            ctx.request_redraw();
        }
    }
}

struct Canvas {
    surface: Surface,
    material: crate::config::Material,
    monitor: String,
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
    use super::window::WindowMode;
    let cfg = crate::config::current_payload().config;
    let sections = Sections::from_config(&cfg.widgets);
    if !cfg.widgets.cards_shown()
        || !cfg.widgets.dashboard.enabled
        || sections == Sections::default()
    {
        close_canvas();
        return;
    }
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
        CANVAS.with(|slot| {
            if let Some(canvas) = slot.borrow_mut().as_mut() {
                canvas.monitor = monitor;
                crate::widgets::bind_owner_on_main_thread(canvas.surface.window.hwnd(), host.hwnd);
                if !visible {
                    canvas.surface.state.borrow_mut().notes.field = None;
                }
                canvas.surface.window.set_visible(visible);
                canvas.surface.set_bounds(pos, size, dpi);
                canvas.surface.set_editing(editing);
                canvas.surface.update(theme, View::Canvas, sections);
            }
        });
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
    match Surface::create(theme, config, View::Canvas, sections) {
        Ok(Some(surface)) => {
            crate::widgets::bind_owner_on_main_thread(surface.window.hwnd(), host.hwnd);
            surface.set_editing(editing);
            CANVAS.with(|slot| {
                *slot.borrow_mut() = Some(Canvas {
                    surface,
                    material: theme.palette.material,
                    monitor,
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
        let layout = layout(size, View::Canvas, sections(&Section::ALL));
        let weather = layout.section(Section::Weather).unwrap();
        let notes = layout.section(Section::Notes).unwrap();
        let power = layout.section(Section::Power).unwrap();
        assert!(weather.right() < notes.x && weather.bottom() < power.y);
        assert!(notes.bottom() <= layout.frame.bottom());
    }

    #[test]
    fn opening_switching_and_collapsing_uses_one_mask_per_surface() {
        let enabled = sections(&[
            Section::Weather,
            Section::System,
            Section::Notes,
            Section::Notes,
        ]);
        assert_eq!(
            enabled.provider_mask(View::Compact(Section::System)),
            WidgetId::System.bit()
        );
        assert_eq!(enabled.provider_mask(View::Compact(Section::Power)), 0);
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
        let compact = layout(SHORT_SIZE, View::Compact(Section::System), enabled);
        assert!(compact.action.is_some());
        assert!(compact.section(Section::System).is_some());
        assert!(compact.section(Section::Notes).is_none());
        let expanded = layout(PREFERRED_SIZE, View::Expanded, enabled);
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
            (
                name,
                initial.left,
                initial.top,
                initial.right - initial.left,
                dpi
            ),
            (secondary.name.clone(), 2020, 100, 1000, 120)
        );
        let (name, _, size, dpi) =
            canvas_placement(Some(&saved), std::slice::from_ref(&primary)).unwrap();
        assert_eq!(
            (name, size, dpi),
            (primary.name.clone(), Size::new(800.0, 360.0), 96)
        );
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
    fn notes_anchor_tracks_expansion_and_available_bounds() {
        let parts = sections(&Section::ALL);
        let state = |view, size| State {
            theme: Theme::from_config(&crate::config::MarginConfig::default()),
            view,
            sections: parts,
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
        };
        assert!(state(View::Compact(Section::System), SHORT_SIZE)
            .notes_rect()
            .is_none());
        for size in [MIN_SIZE, PREFERRED_SIZE] {
            let anchor = state(View::Expanded, size).notes_rect().unwrap();
            assert!(anchor.right() <= size.width && anchor.bottom() <= size.height);
        }
    }
}
