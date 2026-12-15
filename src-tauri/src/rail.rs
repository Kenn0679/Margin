//! Zen Rail layout: compact bar chips for Weather, CPU/RAM and Battery, and the card a chip opens.
//!
//! In `layout_mode = "zen_rail"` no desktop cards are shown. The bar puts one chip per enabled
//! entry in its end zone, before the clock. Clicking a chip opens that widget's card as a small
//! topmost popup next to the chip; only one is open at a time. Clicking the chip again, clicking
//! anywhere outside the card or pressing Esc closes it. The outside-click and Esc hooks are
//! low-level input hooks installed only while a card is open.
//!
//! The card itself lives on the main thread. The hooks run on their own small thread with its own
//! message loop, so a busy main thread can never delay the system's mouse and keyboard input.
//! They never act inline: they post the close through `run_on_main_thread` with the generation
//! of the card they saw, so a stale close never shuts a card that was opened after it.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use crate::app::AppHandle;
use windows::core::Result;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_USER, WM_XBUTTONDOWN,
};

use crate::batteries::BatteriesPayload;
use crate::config::{BarEdge, WidgetsConfig};
use crate::logger;
use crate::system_stats::SystemStatsPayload;
use crate::ui::dashboard::{self, Section, Sections, View};
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::tokens::{BarMetrics, Theme};
use crate::ui::widgets::{
    batteries_card_height, format_cpu_percent, format_temperature, paint_weather_card,
    system_card_height, weather_card_height,
    weather_icon_glyph, CARD_RADIUS,
};
use crate::ui::window::{
    CursorKind, HitMap, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler, WindowMode,
};
use crate::ui::{DpiScale, Point, Rect, Size};
use crate::weather::WeatherPayload;
use crate::widgets::WidgetId;

/// Icon size inside a chip and the gap between icon and value.
pub const CHIP_ICON: f32 = 14.0;
pub const CHIP_ICON_GAP: f32 = 6.0;
/// Line height of one stacked value line on a left/right bar.
pub const CHIP_SIDE_LINE: f32 = 14.0;
#[allow(dead_code)]
const HIT_POPUP_CARD: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RailChip {
    Weather,
    System,
    Batteries,
}

impl RailChip {
    pub const ALL: [RailChip; 3] = [RailChip::Weather, RailChip::System, RailChip::Batteries];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Weather => "weather",
            Self::System => "system",
            Self::Batteries => "batteries",
        }
    }

    pub(crate) const fn section(self) -> Section {
        match self {
            Self::Weather => Section::Weather,
            Self::System => Section::System,
            Self::Batteries => Section::Power,
        }
    }

    pub(crate) const fn expanded_tab(self) -> crate::config::DashboardTab {
        match self {
            Self::Weather => crate::config::DashboardTab::Overview,
            Self::System | Self::Batteries => crate::config::DashboardTab::System,
        }
    }

    /// Bar hit-map id of this chip (the bar's own ids are 1..=3).
    pub const fn hit_id(self) -> u32 {
        match self {
            Self::Weather => 10,
            Self::System => 11,
            Self::Batteries => 12,
        }
    }

    pub fn from_hit(id: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.hit_id() == id)
    }
}

/// Chips shown in the bar for this config, in their fixed order.
pub fn active_chips(cfg: &WidgetsConfig) -> Vec<RailChip> {
    RailChip::ALL
        .into_iter()
        .filter(|c| cfg.rail_chip_active(c.key()))
        .collect()
}

/// What a chip shows: an optional icon, the one-line value (top/bottom bars) and the stacked
/// value lines (left/right bars).
#[derive(Debug, Clone, PartialEq)]
pub struct ChipContent {
    pub icon: Option<Icon>,
    pub text: String,
    pub stacked: Vec<String>,
}

pub fn chip_content(
    chip: RailChip,
    weather: &WeatherPayload,
    stats: &SystemStatsPayload,
    batteries: &BatteriesPayload,
) -> ChipContent {
    match chip {
        RailChip::Weather => {
            let reading = weather.reading.as_ref();
            let text = format_temperature(reading.map(|r| r.temperature));
            ChipContent {
                icon: Some(reading.map_or(Icon::WeatherCloudy, |r| weather_icon_glyph(r.icon))),
                stacked: vec![text.clone()],
                text,
            }
        }
        RailChip::System => {
            let cpu = format_cpu_percent(stats.cpu_percent);
            let ram = if stats.ram_total_bytes == 0 {
                "--%".to_string()
            } else {
                format!("{}%", stats.ram_percent.min(100))
            };
            ChipContent {
                icon: None,
                text: format!("CPU {cpu} · RAM {ram}"),
                stacked: vec![cpu, ram],
            }
        }
        RailChip::Batteries => {
            let pc = batteries.devices.first();
            let ac = pc
                .and_then(|d| d.pc_power)
                .and_then(|p| p.ac_connected);
            match (pc.and_then(|d| d.percent), ac) {
                (Some(p), _) => {
                    let text = format!("{}%", p.min(100));
                    ChipContent {
                        icon: Some(Icon::Battery),
                        stacked: vec![text.clone()],
                        text,
                    }
                }
                (None, Some(true)) => ChipContent {
                    icon: Some(Icon::Plug),
                    text: String::new(),
                    stacked: Vec::new(),
                },
                (None, _) => ChipContent {
                    icon: Some(Icon::Battery),
                    text: "--".to_string(),
                    stacked: vec!["--".to_string()],
                },
            }
        }
    }
}

/// Chip contents from the live samplers (main thread).
pub fn live_chip_contents(cfg: &WidgetsConfig) -> Vec<(RailChip, ChipContent)> {
    let chips = active_chips(cfg);
    if chips.is_empty() {
        return Vec::new();
    }
    let weather = crate::weather::current_payload();
    let stats = crate::system_stats::current_payload();
    let batteries = crate::batteries::current_payload();
    chips
        .into_iter()
        .map(|c| (c, chip_content(c, &weather, &stats, &batteries)))
        .collect()
}

/// Length of a chip along the bar. `text_extent` is the value's width on a top/bottom bar; on a
/// left/right bar the height comes from the number of stacked lines instead.
pub fn chip_main_len(side: bool, m: &BarMetrics, content: &ChipContent, text_extent: f32) -> f32 {
    let icon = if content.icon.is_some() { CHIP_ICON } else { 0.0 };
    let len = if side {
        let lines = content.stacked.len() as f32 * CHIP_SIDE_LINE;
        let gap = if icon > 0.0 && lines > 0.0 { CHIP_ICON_GAP } else { 0.0 };
        icon + gap + lines + m.module_pad_y * 2.0
    } else {
        let has_text = !content.text.is_empty();
        let gap = if icon > 0.0 && has_text { CHIP_ICON_GAP } else { 0.0 };
        icon + gap + if has_text { text_extent } else { 0.0 } + m.module_pad_x * 2.0
    };
    len.ceil().max(m.module_thickness)
}

/// Measures and returns each chip's main-axis length for [`crate::bar::layout_bar`].
pub fn measure_chips(
    painter: &Painter<'_>,
    theme: &Theme,
    side: bool,
    chips: &[(RailChip, ChipContent)],
) -> Vec<(RailChip, f32)> {
    chips
        .iter()
        .map(|(chip, content)| {
            let w = if side || content.text.is_empty() {
                0.0
            } else {
                painter
                    .measure_text(
                        &content.text,
                        theme.text.widget_mono_stat,
                        TextOptions::single_line(),
                        400.0,
                        theme.bar.module_thickness,
                    )
                    .map(|(w, _)| w)
                    .unwrap_or(content.text.chars().count() as f32 * 7.0)
            };
            (*chip, chip_main_len(side, &theme.bar, content, w))
        })
        .collect()
}

/// Paints one chip: a bar module with the icon and the value in JetBrains Mono 11.5px; icon over
/// value on a left/right bar.
pub fn paint_chip(
    painter: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    radius: f32,
    side: bool,
    content: &ChipContent,
) -> Result<()> {
    let pal = &theme.palette;
    painter.fill_and_stroke_rounded_rect(rect, radius, pal.surface(), pal.line)?;
    let style = theme.text.widget_mono_stat;
    let centered = TextOptions {
        align: TextAlign::Center,
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    if side {
        let icon = if content.icon.is_some() { CHIP_ICON } else { 0.0 };
        let lines = content.stacked.len() as f32 * CHIP_SIDE_LINE;
        let gap = if icon > 0.0 && lines > 0.0 { CHIP_ICON_GAP } else { 0.0 };
        let mut y = rect.y + (rect.height - icon - gap - lines) * 0.5;
        if let Some(i) = content.icon {
            let x = rect.x + (rect.width - CHIP_ICON) * 0.5;
            painter.draw_icon(i, Rect::new(x, y, CHIP_ICON, CHIP_ICON), pal.ink)?;
            y += CHIP_ICON + gap;
        }
        for line in &content.stacked {
            painter.draw_text(line, Rect::new(rect.x, y, rect.width, CHIP_SIDE_LINE), style, pal.ink, centered)?;
            y += CHIP_SIDE_LINE;
        }
        return Ok(());
    }
    let icon = if content.icon.is_some() { CHIP_ICON } else { 0.0 };
    let gap = if icon > 0.0 && !content.text.is_empty() { CHIP_ICON_GAP } else { 0.0 };
    let mut x = rect.x + theme.bar.module_pad_x;
    if content.text.is_empty() {
        x = rect.x + (rect.width - icon) * 0.5;
    }
    if let Some(i) = content.icon {
        let y = rect.y + (rect.height - CHIP_ICON) * 0.5;
        painter.draw_icon(i, Rect::new(x, y, CHIP_ICON, CHIP_ICON), pal.ink)?;
        x += CHIP_ICON + gap;
    }
    if !content.text.is_empty() {
        let w = (rect.right() - theme.bar.module_pad_x - x).max(0.0);
        painter.draw_text(
            &content.text,
            Rect::new(x, rect.y, w, rect.height),
            style,
            pal.ink,
            TextOptions {
                valign: VertAlign::Center,
                ..TextOptions::single_line()
            },
        )?;
    }
    Ok(())
}

/// Logical size of the card a chip opens.
pub fn card_size(chip: RailChip, batteries: &BatteriesPayload) -> Size {
    let h = match chip {
        RailChip::Weather => weather_card_height(),
        RailChip::System => system_card_height(),
        RailChip::Batteries => batteries_card_height(batteries.devices.len()),
    };
    let width = match chip {
        RailChip::Weather => crate::widgets::WEATHER_LOGICAL_WIDTH as f32,
        RailChip::System => crate::widgets::SYSTEM_LOGICAL_WIDTH as f32,
        RailChip::Batteries => crate::widgets::BATTERIES_LOGICAL_WIDTH as f32,
    };
    Size::new(width, h)
}

/// Paints the card a chip opens (the same card Canvas shows on the desktop).
#[cfg(test)]
pub fn paint_card(
    painter: &Painter<'_>,
    theme: &Theme,
    chip: RailChip,
    weather: &WeatherPayload,
    stats: &SystemStatsPayload,
    batteries: &BatteriesPayload,
) -> Result<Size> {
    match chip {
        RailChip::Weather => paint_weather_card(painter, theme, Point::default(), weather),
        RailChip::System => crate::ui::widgets::paint_system_card(painter, theme, Point::default(), stats),
        RailChip::Batteries => crate::ui::widgets::paint_batteries_card(painter, theme, Point::default(), batteries),
    }
}

/// True when a press at `pt` should close the open card: outside both the card and its chip
/// (a press on the chip itself is left to the chip's click, which toggles the card).
#[cfg(test)]
pub(crate) fn press_dismisses(pt: POINT, card: RECT, chip: RECT) -> bool {
    outside_popover(pt, card, std::slice::from_ref(&chip))
}

fn outside_popover(pt: POINT, card: RECT, triggers: &[RECT]) -> bool {
    let inside = |r: RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
    !inside(card) && !triggers.iter().copied().any(inside)
}

// ---------------------------------------------------------------------------
// Live popup (main thread only)
// ---------------------------------------------------------------------------

static APP: OnceLock<AppHandle> = OnceLock::new();

#[derive(Default)]
struct PopupMotion {
    prior_cpu: Option<SystemStatsPayload>,
    cpu: SystemStatsPayload,
    prior_charge: Option<u8>,
    charge: Option<u8>,
}

impl PopupMotion {
    fn update(&mut self, chip: RailChip, batteries: &BatteriesPayload) -> bool {
        match chip {
            RailChip::System => {
                let next = crate::system_stats::current_payload();
                if self.cpu.cpu_percent == next.cpu_percent && self.cpu.cpu_history == next.cpu_history {
                    return false;
                }
                self.prior_cpu = Some(std::mem::replace(&mut self.cpu, next));
                true
            }
            RailChip::Batteries => {
                let next = batteries.devices.first().and_then(|device| {
                    crate::ui::widgets::clamp_battery_percent(device.percent)
                });
                if next == self.charge {
                    return false;
                }
                self.prior_charge = Some(self.charge.unwrap_or(0));
                self.charge = next;
                true
            }
            RailChip::Weather => false,
        }
    }
}

#[allow(dead_code)]
struct PopupHandler {
    chip: RailChip,
    theme: Theme,
    motion: std::rc::Rc<RefCell<PopupMotion>>,
    cursor: Option<Point>,
}

impl WindowHandler for PopupHandler {
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        use crate::ui::widgets::{paint_power_meter, paint_system_meter, TELEMETRY_ANIMATION};
        let motion = self.motion.borrow();
        let progress = ctx.animations.eased_progress(TELEMETRY_ANIMATION, std::time::Instant::now());
        let size = match self.chip {
            RailChip::Weather => paint_weather_card(painter, &self.theme, Point::default(), &crate::weather::current_payload()),
            RailChip::System => paint_system_meter(
                painter, &self.theme, Point::default(), &crate::system_stats::current_payload(),
                motion.prior_cpu.as_ref().map(|from| (from, progress)),
            ),
            RailChip::Batteries => paint_power_meter(
                painter, &self.theme, Point::default(), &crate::batteries::current_payload(),
                motion.prior_charge.map(|from| (from, progress)),
            ),
        }?;
        let rect = Rect::from_size(size.width, size.height);
        if ctx.has_composition_backdrop() {
            if self.theme.palette.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(rect, CARD_RADIUS);
            }
            ctx.set_region_spec(rect, CARD_RADIUS, None);
        }
        if let Some(cursor) = self.cursor {
            painter.stroke_proximity_border(rect, CARD_RADIUS, cursor, self.theme.palette.ink)?;
        }
        hits.push_rounded(HIT_POPUP_CARD, rect, CARD_RADIUS, CursorKind::Arrow);
        Ok(())
    }

    fn on_pointer(&mut self, event: crate::ui::window::PointerEvent, ctx: &mut WindowCtx<'_>) {
        use crate::ui::window::PointerEvent;
        let next = match event {
            PointerEvent::HoverEnter { pos, .. } | PointerEvent::HoverMove { pos, .. } => {
                let distance = pos.x.min(pos.y).min(ctx.logical_size.width - pos.x).min(ctx.logical_size.height - pos.y);
                (distance < 42.0).then_some(pos)
            }
            PointerEvent::HoverLeave { .. } => None,
            _ => return,
        };
        if next != self.cursor {
            self.cursor = next;
            ctx.request_redraw();
        }
    }
}

/// Where a chip sits on screen, so the card can be placed and re-placed beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipAnchor {
    pub chip_rect: RECT,
    pub edge: BarEdge,
    pub monitor_bounds: RECT,
    pub dpi: u32,
}

struct Open {
    chip: RailChip,
    anchor: ChipAnchor,
    window: SurfaceWindow,
    dismiss: DismissHooks,
    motion: std::rc::Rc<RefCell<PopupMotion>>,
}

struct DashboardPopup {
    chip: RailChip,
    anchor: ChipAnchor,
    owner: isize,
    monitor: String,
    view: View,
    theme: Theme,
    surface: dashboard::Surface,
    dismiss: DismissHooks,
}

thread_local! {
    static DASHBOARD_OPEN: RefCell<Option<DashboardPopup>> = const { RefCell::new(None) };
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    static DISMISS_WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

type PopupRects = Arc<Mutex<(RECT, Vec<RECT>)>>;

struct Watch {
    rects: PopupRects,
    active: std::sync::Arc<AtomicBool>,
    close: fn(),
    escape_only: bool,
    pointer_only: bool,
    notes_composing: Option<Arc<AtomicBool>>,
}

/// Outside-click and Escape handling shared by the bar's non-activating popovers.
pub(crate) struct DismissHooks {
    thread: u32,
    rects: PopupRects,
    active: std::sync::Arc<AtomicBool>,
}

impl DismissHooks {
    pub(crate) fn new(card: RECT, anchor: RECT, close: fn()) -> Self {
        Self::install(card, vec![anchor], close, false, false, None)
    }

    pub(crate) fn escape_only(close: fn()) -> Self {
        Self::install(RECT::default(), Vec::new(), close, true, false, None)
    }

    pub(crate) fn pointer_only(card: RECT, close: fn()) -> Self {
        Self::install(card, vec![card], close, false, true, None)
    }

    fn install(
        card: RECT, triggers: Vec<RECT>, close: fn(), escape_only: bool, pointer_only: bool,
        notes_composing: Option<Arc<AtomicBool>>,
    ) -> Self {
        let rects = Arc::new(Mutex::new((card, triggers)));
        let active = Arc::new(AtomicBool::new(true));
        let thread = spawn_hook_thread(Watch {
            rects: rects.clone(), active: active.clone(), close, escape_only, pointer_only, notes_composing,
        });
        if thread == 0 {
            logger::warn("bar: popover input hooks unavailable");
        }
        Self { thread, rects, active }
    }

    fn set_triggers(&self, triggers: Vec<RECT>) {
        self.rects.lock().unwrap_or_else(|p| p.into_inner()).1 = triggers;
    }

    pub(crate) fn set_card_rect(&self, card: RECT) {
        self.rects.lock().unwrap_or_else(|p| p.into_inner()).0 = card;
    }
}

/// Popover triggers are mutually exclusive. The outside-press hook also observes clicks on
/// other triggers, but it posts asynchronously, so close the previous panel before opening.
pub(crate) fn dismiss_open_popovers() {
    close();
    crate::systray::close();
    crate::audio_popup::close();
}

#[cfg(test)]
pub(crate) fn test_popover(
    card: RECT,
    anchor: RECT,
    handler: impl WindowHandler + 'static,
) -> (SurfaceWindow, DismissHooks) {
    let cfg = WindowConfig {
        title: "Margin popover test".into(),
        mode: WindowMode::Topmost,
        position_px: POINT { x: card.left, y: card.top },
        logical_size: Size::new((card.right - card.left) as f32, (card.bottom - card.top) as f32),
        dpi: 96,
        visible: false,
    };
    let window = SurfaceWindow::create_layered(crate::ui::surface::shared_graphics().unwrap(), cfg, handler)
        .expect("create test popover");
    let dismiss = DismissHooks {
        thread: 0,
        active: std::sync::Arc::new(AtomicBool::new(true)),
        rects: Arc::new(Mutex::new((card, vec![anchor]))),
    };
    (window, dismiss)
}

#[cfg(test)]
pub(crate) fn click_test_popover(hwnd: windows::Win32::Foundation::HWND, x: i32, y: i32) {
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONUP};
    let pos = LPARAM(((y << 16) | x) as isize);
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), pos);
        SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), pos);
    }
}

impl Drop for DismissHooks {
    fn drop(&mut self) {
        self.active.store(false, Ordering::SeqCst);
        if self.thread != 0 {
            let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    }
}

pub fn init(app: AppHandle) {
    let _ = APP.set(app);
}

fn place(chip: RailChip, anchor: &ChipAnchor) -> (POINT, Size, RECT) {
    let scale = DpiScale::from_dpi(anchor.dpi);
    let size = card_size(chip, &crate::batteries::current_payload());
    let size_px = (scale.dip_to_px(size.width), scale.dip_to_px(size.height));
    let rect = crate::bar::compute_tooltip_rect(
        anchor.chip_rect,
        anchor.edge,
        size_px,
        anchor.monitor_bounds,
        scale,
    );
    (POINT { x: rect.left, y: rect.top }, size, rect)
}

/// Posts [`toggle`] to the main thread, so the card window is never created inside the bar's
/// own pointer callback.
pub fn request_toggle(chip: RailChip, owner: isize, anchor: ChipAnchor, theme: Theme) {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(move || toggle(chip, owner, anchor, theme));
    }
}

fn dashboard_place(view: View, anchor: ChipAnchor) -> (POINT, Size, RECT) {
    let monitors = crate::monitor::enumerate_monitors();
    let work = monitors.iter().find(|m| m.bounds == anchor.monitor_bounds)
        .map_or(anchor.monitor_bounds, crate::widgets::effective_work_area);
    place_dashboard_in(view, anchor, work)
}

fn place_dashboard_in(view: View, anchor: ChipAnchor, work: RECT) -> (POINT, Size, RECT) {
    let scale = DpiScale::from_dpi(anchor.dpi);
    let gap = scale.dip_to_px(crate::ui::tokens::spacing::TOOLTIP_GAP);
    let margin = scale.dip_to_px(5.0);
    let mut inner = work;
    // Leave enough room for the existing popover positioning helper's margins.
    match anchor.edge {
        BarEdge::Top => inner.top = inner.top.max(anchor.chip_rect.bottom + gap - margin),
        BarEdge::Bottom => inner.bottom = inner.bottom.min(anchor.chip_rect.top - gap + margin),
        BarEdge::Left => inner.left = inner.left.max(anchor.chip_rect.right + gap - margin),
        BarEdge::Right => inner.right = inner.right.min(anchor.chip_rect.left - gap + margin),
    }
    if inner.right - inner.left <= margin * 2 || inner.bottom - inner.top <= margin * 2 {
        inner = work;
    }
    let size = view.fit(dashboard::PREFERRED_SIZE, Size::new(
        scale.px_to_dip(inner.right - inner.left - margin * 2),
        scale.px_to_dip(inner.bottom - inner.top - margin * 2),
    ));
    let rect = crate::bar::compute_tooltip_rect(anchor.chip_rect, anchor.edge,
        (scale.dip_to_px(size.width), scale.dip_to_px(size.height)), inner, scale);
    (POINT { x: rect.left, y: rect.top }, size, rect)
}

fn anchor_monitor(anchor: ChipAnchor) -> String {
    crate::monitor::enumerate_monitors().into_iter().find(|m| m.bounds == anchor.monitor_bounds)
        .map_or_else(String::new, |monitor| monitor.name)
}

pub(crate) fn dashboard_provider_source() -> Option<(String, u8)> {
    DASHBOARD_OPEN.with(|slot| slot.borrow().as_ref().map(|popup| {
        (popup.monitor.clone(), popup.surface.provider_mask())
    }))
}

fn update_dashboard_popup(popup: &mut DashboardPopup, sections: Sections) {
    popup.monitor = anchor_monitor(popup.anchor);
    let (pos, size, rect) = dashboard_place(popup.view, popup.anchor);
    popup.dismiss.set_card_rect(rect);
    popup.surface.update(popup.theme, popup.view, sections);
    popup.surface.set_bounds(pos, size, popup.anchor.dpi);
}

fn same_trigger(open: (isize, RailChip), selected: (isize, RailChip)) -> bool {
    open == selected
}

fn toggle_dashboard(chip: RailChip, owner: isize, theme: Theme, sections: Sections) {
    let (anchor, triggers) = crate::bar::dashboard_anchors(owner, chip);
    let Some(anchor) = anchor else { return; };
    if DASHBOARD_OPEN.with(|slot| slot.borrow().as_ref().is_some_and(|p| same_trigger((p.owner, p.chip), (owner, chip)))) {
        close();
        return;
    }
    let view = View::Compact(chip.section());
    let reused = DASHBOARD_OPEN.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(popup) = slot.as_mut().filter(|popup| popup.theme.palette.material == theme.palette.material) else {
            return false;
        };
        popup.chip = chip;
        popup.anchor = anchor;
        popup.owner = owner;
        popup.dismiss.set_triggers(triggers.clone());
        popup.view = view;
        popup.theme = theme;
        update_dashboard_popup(popup, sections);
        true
    });
    if reused {
        crate::widgets::sync_dashboard_subscribers_on_main_thread();
        return;
    }

    dismiss_open_popovers();
    create_dashboard_popup(chip, owner, anchor, triggers, theme, view, sections);
}

fn create_dashboard_popup(
    chip: RailChip, owner: isize, anchor: ChipAnchor, triggers: Vec<RECT>, theme: Theme,
    view: View, sections: Sections,
) {
    let (pos, size, rect) = dashboard_place(view, anchor);
    let cfg = WindowConfig {
        title: "Margin Zen Rail Dashboard".into(), mode: WindowMode::Topmost,
        position_px: pos, logical_size: size, dpi: anchor.dpi, visible: true,
    };
    match dashboard::Surface::create(theme, cfg, view, sections) {
        Ok(Some(surface)) => {
            crate::overlay::refresh_z_order(surface.window.hwnd());
            let dismiss = DismissHooks::install(rect, triggers, close, false, false, Some(surface.notes_composition()));
            DASHBOARD_OPEN.with(|slot| *slot.borrow_mut() = Some(DashboardPopup {
                chip, anchor, owner, monitor: anchor_monitor(anchor), view, theme, surface, dismiss,
            }));
            crate::widgets::sync_dashboard_subscribers_on_main_thread();
        }
        Ok(None) => {}
        Err(error) => logger::warn(format!("rail: Dashboard popup failed: {error}")),
    }
}

pub(crate) fn request_dashboard_anchor_refresh() {
    if DASHBOARD_OPEN.with(|slot| slot.try_borrow().is_ok_and(|slot| slot.is_some())) {
        let _ = AppHandle.run_on_main_thread(refresh_dashboard_anchor);
    }
}

pub(crate) fn refresh_dashboard_anchor() {
    let target = DASHBOARD_OPEN.with(|slot| slot.borrow().as_ref().map(|p| (p.owner, p.chip)));
    let Some((owner, chip)) = target else { return; };
    let (anchor, triggers) = crate::bar::dashboard_anchors(owner, chip);
    let Some(anchor) = anchor else {
        close();
        return;
    };
    DASHBOARD_OPEN.with(|slot| {
        if let Some(popup) = slot.borrow_mut().as_mut() {
            popup.dismiss.set_triggers(triggers);
            if popup.anchor != anchor {
                popup.anchor = anchor;
                update_dashboard_popup(popup, Sections::from_config(&crate::config::current_payload().config.widgets));
            }
        }
    });
    crate::widgets::sync_dashboard_subscribers_on_main_thread();
}

pub(crate) fn toggle_dashboard_expanded(window: usize) {
    let config = crate::config::current_payload().config;
    DASHBOARD_OPEN.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(popup) = slot.as_mut().filter(|popup| popup.surface.window.hwnd().0 as usize == window) else {
            return;
        };
        popup.view = if popup.view == View::Expanded {
            View::Compact(popup.chip.section())
        } else {
            popup.surface.set_tab(popup.chip.expanded_tab());
            View::Expanded
        };
        update_dashboard_popup(popup, Sections::from_config(&config.widgets));
    });
    crate::widgets::sync_dashboard_subscribers_on_main_thread();
}

/// Opens `chip`'s card beside the chip, or closes it when it is already open.
fn toggle(chip: RailChip, owner: isize, _anchor: ChipAnchor, theme: Theme) {
    let config = crate::config::current_payload().config;
    if !config.widgets.rail_chip_active(chip.key()) {
        return;
    }
    toggle_dashboard(chip, owner, theme, Sections::from_config(&config.widgets));
}

/// Closes the open card, if any (main thread).
pub fn close() {
    let old = OPEN.with(|o| o.borrow_mut().take());
    let dashboard = DASHBOARD_OPEN.with(|o| o.borrow_mut().take());
    drop(old);
    if dashboard.is_some() {
        drop(dashboard);
        crate::widgets::sync_dashboard_subscribers_on_main_thread();
    }
}

/// The chip whose card is open, for the bar's pressed look and tests.
pub fn open_chip() -> Option<RailChip> {
    OPEN.with(|o| o.borrow().as_ref().map(|op| op.chip))
        .or_else(|| DASHBOARD_OPEN.with(|o| o.borrow().as_ref().map(|op| op.chip)))
}

pub(crate) fn on_notes_changed(payload: crate::notes::NotesPayload) {
    DASHBOARD_OPEN.with(|slot| {
        if let Some(popup) = slot.borrow().as_ref().filter(|popup| popup.surface.provider_mask() & WidgetId::Notes.bit() != 0) {
            popup.surface.update_notes(payload);
        }
    });
}

fn post_close(watch: &Watch) {
    let active = watch.active.clone();
    let close = watch.close;
    let _ = AppHandle.run_on_main_thread(move || {
        if active.load(Ordering::SeqCst) {
            close();
        }
    });
}

/// Sampler data changed: repaint the bars' chips and the open card, re-placing it when its
/// height changed (main thread).
pub fn on_data_changed(id: WidgetId) {
    crate::ui::dashboard::on_data_changed(id);
    crate::bar::redraw_rail_chips();
    DASHBOARD_OPEN.with(|slot| {
        if let Some(popup) = slot.borrow().as_ref().filter(|popup| popup.surface.provider_mask() & id.bit() != 0) {
            popup.surface.window.request_redraw();
        }
    });
    OPEN.with(|o| {
        let guard = o.borrow();
        let Some(op) = guard.as_ref().filter(|op| op.chip.section().widget() == id) else { return };
        if op.motion.borrow_mut().update(op.chip, &crate::batteries::current_payload()) {
            use crate::ui::widgets::{TELEMETRY_ANIMATION, TELEMETRY_DURATION};
            op.window.start_transition(TELEMETRY_ANIMATION, TELEMETRY_DURATION, std::time::Instant::now());
        }
        let (pos, size, rect) = place(op.chip, &op.anchor);
        op.window.sync_bounds_dip(pos, size, op.anchor.dpi, true);
        op.dismiss.set_card_rect(rect);
    });
}

/// Config reloaded: close the card when its chip is gone (Canvas, chip or widget off) (main thread).
pub fn apply_config(config: &crate::config::MarginConfig) {
    let cfg = &config.widgets;
    if cfg.mode == crate::config::DesktopMode::Off {
        close();
        crate::widgets::sync_dashboard_subscribers_on_main_thread();
        return;
    }
    crate::widgets::sync_dashboard_subscribers_on_main_thread();
    let Some(chip) = open_chip() else { return; };
    let target = DASHBOARD_OPEN.with(|slot| slot.borrow().as_ref().map(|p| (p.owner, p.view, p.theme)));
    if !cfg.rail_chip_active(chip.key()) || target.is_none() {
        close();
        return;
    }
    let Some((owner, view, old_theme)) = target else { return; };
    let (anchor, triggers) = crate::bar::dashboard_anchors(owner, chip);
    let Some(anchor) = anchor else { close(); return; };
    let theme = Theme::from_config(config);
    let sections = Sections::from_config(cfg);
    if theme.palette.material != old_theme.palette.material {
        close();
        create_dashboard_popup(chip, owner, anchor, triggers, theme, view, sections);
    } else {
        DASHBOARD_OPEN.with(|slot| {
            if let Some(popup) = slot.borrow_mut().as_mut() {
                popup.theme = theme;
                popup.anchor = anchor;
                popup.dismiss.set_triggers(triggers);
                update_dashboard_popup(popup, sections);
            }
        });
        crate::widgets::sync_dashboard_subscribers_on_main_thread();
    }
}

pub(crate) fn on_bar_hidden(owner: isize) {
    let should_close = DASHBOARD_OPEN.with(|slot| slot.borrow().as_ref().is_some_and(|p| p.owner == owner))
        || OPEN.with(|slot| slot.borrow().is_some());
    if should_close {
        close();
    } else {
        refresh_dashboard_anchor();
    }
}

/// Starts a thread that installs both low-level hooks and pumps messages until `WM_QUIT`.
/// Returns its thread id once the hooks are in, or 0 when they could not be installed.
fn spawn_hook_thread(watch: Watch) -> u32 {
    let (tx, rx) = mpsc::channel::<u32>();
    let spawned = std::thread::Builder::new()
        .name("margin-popover-hooks".to_string())
        .spawn(move || unsafe {
            let mut msg = MSG::default();
            // Create this thread's message queue before anyone can post WM_QUIT to it.
            let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
            let hinst = GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
            let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), hinst, 0);
            let key = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook_proc), hinst, 0);
            let (mouse, key) = match (mouse, key) {
                (Ok(m), Ok(k)) => (m, k),
                (m, k) => {
                    for h in [m, k].into_iter().flatten() {
                        let _ = UnhookWindowsHookEx(h);
                    }
                    let _ = tx.send(0);
                    return;
                }
            };
            DISMISS_WATCH.with(|slot| *slot.borrow_mut() = Some(watch));
            let _ = tx.send(GetCurrentThreadId());
            // Low-level hooks are called through this loop; it ends on WM_QUIT.
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(mouse);
            let _ = UnhookWindowsHookEx(key);
        });
    if spawned.is_err() {
        return 0;
    }
    rx.recv().unwrap_or(0)
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        if let Some(info) = (lparam.0 as *const MSLLHOOKSTRUCT).as_ref() {
            DISMISS_WATCH.with(|slot| {
                if let Some(watch) = slot.borrow().as_ref() {
                    let rects = watch.rects.lock().unwrap_or_else(|p| p.into_inner());
                    if !watch.escape_only && outside_popover(info.pt, rects.0, &rects.1) {
                        post_close(watch);
                    }
                }
            });
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn key_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        if let Some(info) = (lparam.0 as *const KBDLLHOOKSTRUCT).as_ref() {
            if info.vkCode == VK_ESCAPE.0 as u32 {
                let handled = DISMISS_WATCH.with(|slot| {
                    slot.borrow().as_ref().is_some_and(|watch| {
                        if watch.pointer_only || !watch.active.load(Ordering::SeqCst)
                            || watch.notes_composing.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed))
                        {
                            return false;
                        }
                        post_close(watch);
                        if !watch.escape_only {
                            let _ = AppHandle.run_on_main_thread(crate::overlay::dismiss);
                        }
                        !watch.escape_only
                    })
                });
                if handled {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batteries::{BatteryDeviceKind, BatteryEntry};
    use crate::config::LayoutMode;
    use crate::weather::{WeatherIcon, WeatherReading, WeatherStatus};

    fn weather(temp: Option<i32>) -> WeatherPayload {
        WeatherPayload {
            status: if temp.is_some() { WeatherStatus::Ready } else { WeatherStatus::Loading },
            reading: temp.map(|t| WeatherReading {
                city: "Ho Chi Minh City".into(),
                temperature: t,
                high: None,
                low: None,
                units: crate::config::WeatherUnits::Celsius,
                weather_code: 2,
                condition: "Partly cloudy".into(),
                icon: WeatherIcon::PartlyCloudyDay,
                updated_at: "14:00".into(),
                forecast: [None; 3],
                feels_like: None,
                days: [None; 4],
            }),
            ..WeatherPayload::default()
        }
    }

    fn batteries(percent: Option<u8>) -> BatteriesPayload {
        BatteriesPayload {
            devices: vec![BatteryEntry {
                id: "pc".into(),
                name: "This PC".into(),
                kind: BatteryDeviceKind::Pc,
                percent,
                charging: false,
                pc_power: None,
            }],
        }
    }

    fn stats(cpu: Option<u8>, ram: u8, total: u64) -> SystemStatsPayload {
        SystemStatsPayload {
            cpu_percent: cpu,
            ram_used_bytes: total / 2,
            ram_total_bytes: total,
            ram_percent: ram,
            ..SystemStatsPayload::default()
        }
    }

    #[test]
    fn chips_follow_layout_mode_and_switches_in_fixed_order() {
        let mut cfg = WidgetsConfig::default();
        assert!(active_chips(&cfg).is_empty());
        cfg.mode = crate::config::DesktopMode::ZenRail;
        cfg.layout_mode = LayoutMode::ZenRail;
        assert_eq!(active_chips(&cfg), RailChip::ALL.to_vec());
        cfg.rail.weather = false;
        assert_eq!(active_chips(&cfg), vec![RailChip::System, RailChip::Batteries]);
        for c in RailChip::ALL {
            assert_eq!(RailChip::from_hit(c.hit_id()), Some(c));
            assert!(c.hit_id() > 3, "must not collide with bar hit ids");
        }
        assert_eq!(RailChip::from_hit(3), None);
    }

    #[test]
    fn chip_values_match_design_and_degrade_safely() {
        let w = chip_content(RailChip::Weather, &weather(Some(31)), &stats(None, 0, 0), &batteries(None));
        assert_eq!(w.text, "31°");
        assert_eq!(w.icon, Some(Icon::WeatherPartlyCloudyDay));
        let w0 = chip_content(RailChip::Weather, &weather(None), &stats(None, 0, 0), &batteries(None));
        assert_eq!(w0.text, "--°");

        let s = chip_content(RailChip::System, &weather(None), &stats(Some(12), 41, 16 << 30), &batteries(None));
        assert_eq!(s.text, "CPU 12% · RAM 41%");
        assert_eq!(s.icon, None);
        assert_eq!(s.stacked, vec!["12%", "41%"]);
        let s0 = chip_content(RailChip::System, &weather(None), &stats(None, 0, 0), &batteries(None));
        assert_eq!(s0.text, "CPU --% · RAM --%");

        let b = chip_content(RailChip::Batteries, &weather(None), &stats(None, 0, 0), &batteries(Some(84)));
        assert_eq!((b.icon, b.text.as_str()), (Some(Icon::Battery), "84%"));
        let unknown = chip_content(RailChip::Batteries, &weather(None), &stats(None, 0, 0), &batteries(None));
        assert_eq!((unknown.icon, unknown.text.as_str()), (Some(Icon::Battery), "--"));
        assert_eq!(unknown.stacked, vec!["--"]);
    }

    #[test]
    fn chip_length_math_on_horizontal_and_side_bars() {
        let m = BarMetrics::from_bar_height(38);
        let w = ChipContent { icon: Some(Icon::WeatherCloudy), text: "31°".into(), stacked: vec!["31°".into()] };
        // pad 11 + icon 14 + gap 6 + text 20 + pad 11 = 62
        assert_eq!(chip_main_len(false, &m, &w, 20.0), 62.0);
        let sys = ChipContent { icon: None, text: "CPU 12% · RAM 41%".into(), stacked: vec!["12%".into(), "41%".into()] };
        assert_eq!(chip_main_len(false, &m, &sys, 100.4), 123.0);
        // Side: pad_y*2 + two 14px lines, no icon.
        assert_eq!(chip_main_len(true, &m, &sys, 0.0), (28.0 + m.module_pad_y * 2.0).ceil().max(28.0));
        // Side: icon over one line.
        assert_eq!(chip_main_len(true, &m, &w, 0.0), (14.0 + 6.0 + 14.0 + m.module_pad_y * 2.0).ceil());
        // A plug alone is never thinner than a square module.
        let plug = ChipContent { icon: Some(Icon::Plug), text: String::new(), stacked: vec![] };
        assert_eq!(chip_main_len(false, &m, &plug, 0.0), 36.0);
        assert_eq!(chip_main_len(true, &m, &plug, 0.0), m.module_thickness.max((14.0 + m.module_pad_y * 2.0).ceil()));
    }

    #[test]
    fn dashboard_stays_inside_the_chips_work_area_on_each_edge() {
        let monitor = RECT { left: -1600, top: 80, right: -400, bottom: 980 };
        let work = RECT { left: -1580, top: 112, right: -430, bottom: 940 };
        let anchors = [
            (BarEdge::Top, RECT { left: -560, top: 85, right: -470, bottom: 110 }),
            (BarEdge::Bottom, RECT { left: -560, top: 944, right: -470, bottom: 972 }),
            (BarEdge::Left, RECT { left: -1590, top: 600, right: -1540, bottom: 680 }),
            (BarEdge::Right, RECT { left: -455, top: 600, right: -405, bottom: 680 }),
        ];
        for (edge, chip_rect) in anchors {
            for view in [View::Compact(Section::System), View::Expanded] {
                let (_, size, rect) = place_dashboard_in(view, ChipAnchor {
                    chip_rect, edge, monitor_bounds: monitor, dpi: 120,
                }, work);
                assert!(rect.left >= work.left && rect.right <= work.right);
                assert!(rect.top >= work.top && rect.bottom <= work.bottom);
                assert!(match edge {
                    BarEdge::Top => rect.top >= chip_rect.bottom,
                    BarEdge::Bottom => rect.bottom <= chip_rect.top,
                    BarEdge::Left => rect.left >= chip_rect.right,
                    BarEdge::Right => rect.right <= chip_rect.left,
                });
                assert_eq!(DpiScale::from_dpi(120).dip_to_px(size.width), rect.right - rect.left);
            }
        }
    }

    #[test]
    fn switch_between_chips_keeps_press_inside_without_treating_it_as_the_same_trigger() {
        let card = RECT { left: 100, top: 40, right: 450, bottom: 300 };
        let weather = RECT { left: 300, top: 0, right: 340, bottom: 30 };
        let system = RECT { left: -160, top: 0, right: -90, bottom: 30 };
        assert!(!outside_popover(POINT { x: -130, y: 10 }, card, &[weather, system]));
        assert!(!outside_popover(POINT { x: 380, y: 140 }, card, &[weather, system]));
        assert!(outside_popover(POINT { x: 50, y: 10 }, card, &[weather, system]));
        assert!(same_trigger((10, RailChip::Weather), (10, RailChip::Weather)));
        assert!(!same_trigger((10, RailChip::Weather), (10, RailChip::System)));
        assert!(!same_trigger((10, RailChip::Weather), (20, RailChip::Weather)));
    }

    #[test]
    fn outside_press_dismisses_but_card_and_chip_presses_do_not() {
        let card = RECT { left: 100, top: 40, right: 420, bottom: 200 };
        let chip = RECT { left: 300, top: 5, right: 360, bottom: 33 };
        assert!(!press_dismisses(POINT { x: 150, y: 100 }, card, chip));
        assert!(!press_dismisses(POINT { x: 310, y: 10 }, card, chip));
        assert!(press_dismisses(POINT { x: 10, y: 10 }, card, chip));
        assert!(press_dismisses(POINT { x: 420, y: 100 }, card, chip), "right edge is outside");
    }

    #[test]
    fn power_chip_distinguishes_battery_desktop_ac_and_unknown() {
        use crate::batteries::{BatteryDeviceKind, BatteryEntry, PcPowerDetail};
        let wx = WeatherPayload::default();
        let sys = SystemStatsPayload::default();
        let make_bat = |percent: Option<u8>, ac: Option<bool>| BatteriesPayload {
            devices: vec![BatteryEntry {
                id: "pc".into(),
                name: "This PC".into(),
                kind: BatteryDeviceKind::Pc,
                percent,
                charging: ac == Some(true),
                pc_power: Some(PcPowerDetail {
                    ac_connected: ac,
                    remaining_secs: None,
                }),
            }],
        };

        let laptop = chip_content(RailChip::Batteries, &wx, &sys, &make_bat(Some(74), Some(false)));
        assert_eq!(laptop.icon, Some(Icon::Battery));
        assert_eq!(laptop.text, "74%");

        let desktop_ac = chip_content(RailChip::Batteries, &wx, &sys, &make_bat(None, Some(true)));
        assert_eq!(desktop_ac.icon, Some(Icon::Plug));
        assert!(desktop_ac.text.is_empty(), "desktop AC shows plug icon with no percent");

        let unknown = chip_content(RailChip::Batteries, &wx, &sys, &make_bat(None, None));
        assert_eq!(unknown.icon, Some(Icon::Battery));
        assert_eq!(unknown.text, "--");

        assert_eq!(RailChip::Weather.expanded_tab(), crate::config::DashboardTab::Overview);
        assert_eq!(RailChip::System.expanded_tab(), crate::config::DashboardTab::System);
        assert_eq!(RailChip::Batteries.expanded_tab(), crate::config::DashboardTab::System);
    }

    #[test]
    fn card_sizes_match_the_canvas_cards() {
        assert_eq!(card_size(RailChip::System, &batteries(None)).width, 272.0);
        assert_eq!(
            card_size(RailChip::Weather, &batteries(None)).height,
            weather_card_height()
        );
        assert_eq!(
            card_size(RailChip::Batteries, &batteries(Some(50))).height,
            batteries_card_height(1)
        );
    }
}
