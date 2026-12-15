//! Geometry shared by the Canvas dashboard and the Zen Rail dashboard popover.

use std::{cell::RefCell, rc::Rc};

use windows::core::Result;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use super::draw::{Icon, Painter};
use super::fonts::TextOptions;
use super::notes_card::{
    decode_notes_hit, layout_notes_card_in, paint_notes_content, populate_notes_hits,
    scroll_after_wheel_in, NotesCardState, NotesFieldHost, NotesHit, NOTES_FIELD_TIMER_ID,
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

    const fn key(self) -> &'static str {
        match self {
            Self::Weather => "weather",
            Self::System => "system",
            Self::Power => "batteries",
            Self::Notes => "notes",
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
            if cfg.is_widget_enabled(section.key()) {
                sections.insert(section);
            }
        }
        sections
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
    let mut out = Layout { frame, action: None, dividers: Vec::new(), sections: [None; 4] };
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
        out.set(Section::Notes, Rect::new(x, body.y, body.right() - x, body.height));
        content.width = (content.width - pad).max(0.0);
    } else if notes {
        out.set(Section::Notes, body);
    }

    let telemetry = system || power;
    let strip_h = TELEMETRY_HEIGHT.min(content.height * 0.45);
    let split = content.bottom() - strip_h;
    if weather {
        let height = if telemetry { (split - content.y - pad).max(0.0) } else { content.height };
        out.set(Section::Weather, Rect::new(content.x, content.y, content.width, height));
    }
    if telemetry {
        let (y, h) = if weather {
            out.dividers.push(Rect::new(content.x, split, content.width, 1.0));
            (split + pad.min(strip_h), (strip_h - pad).max(0.0))
        } else {
            (content.y, content.height)
        };
        if system && power {
            let mid = content.x + content.width * 0.60;
            let gap = pad.min(content.width * 0.20);
            out.set(Section::System, Rect::new(content.x, y, mid - content.x - gap, h));
            out.dividers.push(Rect::new(mid, y, 1.0, h));
            out.set(Section::Power, Rect::new(mid + gap, y, content.right() - mid - gap, h));
        } else {
            let section = if system { Section::System } else { Section::Power };
            out.set(section, Rect::new(content.x, y, content.width, h));
        }
    }
    out
}

pub(crate) fn paint(
    painter: &Painter<'_>,
    theme: &Theme,
    geometry: &Layout,
    view: View,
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
        let Some(rect) = geometry.section(section).filter(|r| r.width > 0.0 && r.height > 0.0) else {
            continue;
        };
        painter.with_rounded_clip(rect, 0.0, |p| {
            match section {
                Section::Weather => {
                    let data = crate::weather::current_payload();
                    let base = Size::new(crate::widgets::WEATHER_LOGICAL_WIDTH as f32, widgets::weather_card_height());
                    let scale = (rect.width / base.width).min(rect.height / base.height).min(1.6);
                    p.with_offset_scale(Point::new(rect.x, rect.y), scale, |p| {
                        widgets::paint_weather_content(p, theme, Point::default(), &data, false)?;
                        Ok(())
                    })
                }
                Section::System => {
                    let data = crate::system_stats::current_payload();
                    if matches!(view, View::Compact(_)) {
                        widgets::paint_system_content(p, theme, Point::new(rect.x, rect.y), &data, None, false)?;
                    } else {
                        paint_system_strip(p, theme, rect, &data)?;
                    }
                    Ok(())
                }
                Section::Power => {
                    let data = crate::batteries::current_payload();
                    if matches!(view, View::Compact(_)) {
                        widgets::paint_power_content(p, theme, Point::new(rect.x, rect.y), &data, None, false)?;
                    } else {
                        paint_power_strip(p, theme, rect, &data)?;
                    }
                    Ok(())
                }
                Section::Notes => {
                    paint_notes_content(p, theme, Point::new(rect.x, rect.y), &notes.view(hovered), false)?;
                    Ok(())
                }
            }
        })?;
    }
    if let Some(action) = geometry.action {
        painter.fill_and_stroke_rounded_rect(action, 8.0, pal.solid_layer(), pal.line)?;
        let label = if view == View::Expanded { "Collapse" } else { "Expand" };
        painter.draw_text(label, action.inset(8.0, 0.0), theme.text.widget_body, pal.ink, TextOptions::single_line())?;
    }
    Ok(())
}

fn paint_system_strip(
    painter: &Painter<'_>, theme: &Theme, rect: Rect, stats: &crate::system_stats::SystemStatsPayload,
) -> Result<()> {
    let pal = &theme.palette;
    let width = rect.width * 0.5;
    let one = TextOptions::single_line();
    let mono = TypeStyle::mono(13.0, 1.15);
    let cpu = format!("CPU {}", widgets::format_cpu_percent(stats.cpu_percent));
    let ram = if stats.ram_total_bytes > 0 { format!("RAM {}%", stats.ram_percent) } else { "RAM —".into() };
    painter.draw_text(&cpu, Rect::new(rect.x, rect.y, width, 22.0), mono, pal.ink, one)?;
    painter.draw_text(&ram, Rect::new(rect.x + width, rect.y, width, 22.0), mono, pal.ink, one)?;
    let graph = Rect::new(rect.x, rect.y + 26.0, (width - 8.0).max(0.0), 15.0);
    let step = graph.width / (crate::system_stats::CPU_HISTORY_LEN - 1) as f32;
    for (index, &value) in stats.cpu_history.iter().rev().take(crate::system_stats::CPU_HISTORY_LEN).enumerate() {
        let point = Point::new(graph.right() - index as f32 * step, graph.bottom() - graph.height * f32::from(value.min(100)) / 100.0);
        painter.fill_circle(point, 1.0, pal.accent)?;
    }
    painter.draw_progress_line(
        Rect::new(rect.x + width, rect.y + 32.0, (width - 4.0).max(0.0), 4.0),
        f32::from(stats.ram_percent.min(100)) / 100.0, pal.line, pal.muted,
    )
}

fn paint_power_strip(
    painter: &Painter<'_>, theme: &Theme, rect: Rect, batteries: &crate::batteries::BatteriesPayload,
) -> Result<()> {
    let pal = &theme.palette;
    let pc = batteries.devices.first();
    let ac = pc.and_then(|device| device.pc_power).and_then(|power| power.ac_connected);
    let percent = widgets::clamp_battery_percent(pc.and_then(|device| device.percent));
    let (icon, caption) = match ac {
        Some(true) => (Icon::Plug, "Plugged in"),
        Some(false) => (Icon::Battery, "On battery"),
        None => (Icon::Battery, "Power"),
    };
    let one = TextOptions::single_line();
    painter.draw_icon(icon, Rect::new(rect.x, rect.y + 2.0, 16.0, 16.0), pal.ink)?;
    let readout = percent.map_or_else(|| "—".into(), |value| format!("{value}%"));
    painter.draw_text(&readout, Rect::new(rect.x + 22.0, rect.y, (rect.width - 22.0).max(0.0), 22.0),
        TypeStyle::mono(13.0, 1.15), pal.ink, one)?;
    painter.draw_text(caption, Rect::new(rect.x, rect.y + 23.0, rect.width, 18.0),
        TypeStyle::inter(FontWeight::Regular, 11.5, 1.15), pal.muted, one)
}

struct State {
    theme: Theme,
    view: View,
    sections: Sections,
    notes: NotesCardState,
    hovered: Option<u32>,
    editing: bool,
    size: Size,
}

impl State {
    fn layout(&self) -> Layout {
        layout(self.size, self.view, self.sections)
    }

    fn notes_rect(&self) -> Option<Rect> {
        self.layout().section(Section::Notes)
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
                    Rect::new(rect.x + input.x, rect.y + input.y, input.width, input.height),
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
        theme: Theme, config: WindowConfig, view: View, sections: Sections,
    ) -> Result<Option<Self>> {
        let Some(gfx) = super::surface::shared_graphics() else { return Ok(None); };
        let size = config.logical_size;
        let state = Rc::new(RefCell::new(State {
            theme, view, sections, notes: NotesCardState::new(crate::notes::current_payload()),
            hovered: None, editing: false, size,
        }));
        let window = SurfaceWindow::create_for_material(theme.palette.material, gfx, config, || {
            Handler { state: state.clone() }
        })?;
        Ok(Some(Self { window, state }))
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
        state.editing = editing;
        state.sync_notes();
        self.window.request_redraw();
    }

    pub(crate) fn update(&self, theme: Theme, view: View, sections: Sections) {
        let mut state = self.state.borrow_mut();
        if state.theme != theme {
            if let Some(field) = &state.notes.field {
                field.shared.set_theme(&theme);
            }
        }
        state.theme = theme;
        state.view = view;
        state.sections = sections;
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
    fn paint(&mut self, painter: &Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.size = ctx.logical_size;
        let geometry = state.layout();
        if let Some(notes) = geometry.section(Section::Notes) {
            let size = Some(Size::new(notes.width, notes.height));
            if state.notes.size != size {
                state.notes.set_size(size);
            }
        }
        if state.view != View::Canvas {
            hits.push_rounded(HIT_FRAME, geometry.frame, 16.0, CursorKind::Arrow);
        }
        if let Some(rect) = state.notes_rect() {
            let notes = &state.notes;
            populate_notes_hits(hits, Point::new(rect.x, rect.y), &notes.payload,
                notes.scroll, notes.hint().is_some(), notes.size, true, HIT_FRAME);
        }
        if ctx.has_composition_backdrop() {
            ctx.set_backdrop_shape(geometry.frame, 16.0);
            ctx.set_region_spec(geometry.frame, 16.0, None);
        }
        paint(painter, &state.theme, &geometry, state.view, &state.notes, state.hovered)
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        match event {
            PointerEvent::HoverEnter { id, .. } if decode_notes_hit(id).is_some() => {
                self.state.borrow_mut().hovered = Some(id);
                ctx.request_redraw();
            }
            PointerEvent::HoverLeave { .. } => {
                if self.state.borrow_mut().hovered.take().is_some() { ctx.request_redraw(); }
            }
            PointerEvent::Click { id, .. } => {
                let Some(hit) = decode_notes_hit(id) else { return; };
                let mut state = self.state.borrow_mut();
                if state.notes_rect().is_none() { return; }
                match hit {
                    NotesHit::Field => {
                        if state.notes.field.is_none() {
                            state.notes.field = NotesFieldHost::create(
                                ctx.hwnd, &state.theme, ctx.dpi.dpi(),
                                Box::new(|text| crate::notes::add_item(text).map(|_| ())),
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
                        let item = state.notes.payload.items.get(index).map(|item| item.id.clone());
                        drop(state);
                        if let Some(item) = item {
                            let result = match hit {
                                NotesHit::Toggle(_) => crate::notes::toggle_item(item),
                                _ => crate::notes::remove_item(item),
                            };
                            if let Ok(payload) = result { self.state.borrow_mut().notes.set_payload(payload); }
                        }
                    }
                }
                ctx.request_redraw();
            }
            _ => {}
        }
    }

    fn on_wheel(&mut self, delta: i32, hit: u32, ctx: &mut WindowCtx<'_>) {
        if decode_notes_hit(hit).is_none() { return; }
        let mut state = self.state.borrow_mut();
        let notes = &mut state.notes;
        notes.scroll = scroll_after_wheel_in(notes.scroll, delta, notes.payload.items.len(), notes.list_view_h());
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
}

thread_local! {
    static CANVAS: RefCell<Option<Canvas>> = const { RefCell::new(None) };
}

pub(crate) fn close_canvas() {
    let previous = CANVAS.with(|slot| slot.borrow_mut().take());
    drop(previous);
}

fn canvas_placement(
    saved: Option<&crate::config::DashboardPlacement>,
    monitors: &[crate::monitor::MonitorInfo],
) -> Option<(String, RECT, Size, u32)> {
    let monitor = saved.and_then(|saved| monitors.iter().find(|m| m.name == saved.position.monitor))
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first())?;
    let work = crate::widgets::effective_work_area(monitor);
    let dpi = DpiScale::from_dpi(monitor.dpi);
    let available = Size::new(dpi.px_to_dip(work.right - work.left), dpi.px_to_dip(work.bottom - work.top));
    let requested = saved.map_or(PREFERRED_SIZE, |p| Size::new(p.width as f32, p.height as f32));
    let size = View::Canvas.fit(requested, available);
    let (x, y) = saved.filter(|p| p.position.monitor == monitor.name)
        .map_or((16.0, 16.0), |p| (f64::from(p.position.x), f64::from(p.position.y)));
    let (x, y) = crate::widgets::clamp_logical_to_work_area(x, y, size.width.into(), size.height.into(), monitor);
    let left = work.left + (x as f32 * dpi.factor()).round() as i32;
    let top = work.top + (y as f32 * dpi.factor()).round() as i32;
    let rect = RECT {
        left, top,
        right: left + dpi.dip_to_px(size.width),
        bottom: top + dpi.dip_to_px(size.height),
    };
    Some((monitor.name.clone(), rect, size, monitor.dpi))
}

pub(crate) fn refresh_canvas() {
    use super::window::WindowMode;
    let cfg = crate::config::current_payload().config;
    let sections = Sections::from_config(&cfg.widgets);
    if !cfg.widgets.cards_shown() || !cfg.widgets.dashboard.enabled || sections == Sections::default() {
        close_canvas();
        return;
    }
    let monitors = crate::monitor::enumerate_monitors();
    let Some((monitor, rect, size, dpi)) = canvas_placement(cfg.widgets.dashboard.placement.as_ref(), &monitors) else {
        close_canvas();
        return;
    };
    let editing = crate::edit_mode::is_active();
    let visible = editing || !crate::appbar::is_monitor_fullscreen(&monitor);
    let theme = Theme::from_config(&cfg);
    let pos = POINT { x: rect.left, y: rect.top };
    let reusable = CANVAS.with(|slot| slot.borrow().as_ref().is_some_and(|canvas| {
        canvas.material == theme.palette.material && unsafe { IsWindow(canvas.surface.window.hwnd()).as_bool() }
    }));
    if reusable {
        CANVAS.with(|slot| {
            if let Some(canvas) = slot.borrow().as_ref() {
                canvas.surface.window.set_visible(visible);
                canvas.surface.set_bounds(pos, size, dpi);
                canvas.surface.set_editing(editing);
                canvas.surface.update(theme, View::Canvas, sections);
            }
        });
        return;
    }
    close_canvas();
    let Some(host) = (unsafe { crate::widgets::find_desktop_shell_host() }) else { return; };
    let config = WindowConfig {
        title: "Margin Dashboard".into(), mode: WindowMode::DesktopPinned, position_px: pos,
        logical_size: size, dpi, visible,
    };
    match Surface::create(theme, config, View::Canvas, sections) {
        Ok(Some(surface)) => {
            crate::widgets::bind_owner_on_main_thread(surface.window.hwnd(), host.hwnd);
            surface.set_editing(editing);
            CANVAS.with(|slot| *slot.borrow_mut() = Some(Canvas { surface, material: theme.palette.material }));
        }
        Ok(None) => {}
        Err(error) => crate::logger::warn(format!("dashboard: create Canvas surface: {error}")),
    }
}

pub(crate) fn on_data_changed() {
    CANVAS.with(|slot| {
        if let Some(canvas) = slot.borrow().as_ref() {
            canvas.surface.window.request_redraw();
        }
    });
}

pub(crate) fn on_notes_changed(payload: crate::notes::NotesPayload) {
    CANVAS.with(|slot| {
        if let Some(canvas) = slot.borrow().as_ref() {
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
        assert_eq!(View::Canvas.fit(Size::new(20.0, 20.0), PREFERRED_SIZE), MIN_SIZE);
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

    #[test]
    fn notes_anchor_tracks_expansion_and_available_bounds() {
        let parts = sections(&Section::ALL);
        let state = |view, size| State {
            theme: Theme::from_config(&crate::config::MarginConfig::default()),
            view, sections: parts, notes: NotesCardState::new(crate::notes::NotesPayload {
                available: true, items: Vec::new(), open_count: 0, max_items: 200,
                max_text_chars: 240,
            }),
            hovered: None, editing: false, size,
        };
        assert!(state(View::Compact(Section::System), SHORT_SIZE).notes_rect().is_none());
        for size in [MIN_SIZE, PREFERRED_SIZE] {
            let anchor = state(View::Expanded, size).notes_rect().unwrap();
            assert!(anchor.right() <= size.width && anchor.bottom() <= size.height);
        }
    }
}
