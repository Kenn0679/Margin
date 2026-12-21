use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, Interface, Result, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, ERROR_SUCCESS, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    REG_ROUTINE_FLAGS, RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationElement3,
    IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_InvokePatternId, UIA_LegacyIAccessiblePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VK_A, VK_LWIN,
};
use windows::Win32::UI::Shell::{
    SHGetKnownFolderPath, Shell_NotifyIconGetRect, KF_FLAG_DONT_VERIFY, NOTIFYICONIDENTIFIER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, FindWindowW, GetClassNameW, PostMessageW, ShowWindowAsync,
    SW_HIDE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use crate::app::AppHandle;
use crate::config::BarEdge;
use crate::rail::{ChipAnchor, DismissHooks};
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::ImageData;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{DpiScale, Point, Rect, Size};
use crate::{bar, logger, rail};

const WIDTH: f32 = 240.0;
const RADIUS: f32 = 14.0;
const INSET: f32 = 12.0;
const CELL_W: f32 = (WIDTH - 2.0 * INSET) / COLUMNS as f32;
const CELL_H: f32 = 36.0;
const COLUMNS: usize = 4;
const MAX_VISIBLE_ROWS: usize = 6;
const FIRST_ITEM_HIT: u32 = 2;
const XAML_BRIDGE: PCWSTR = w!("Windows.UI.Composition.DesktopWindowContentBridge");
static OVERFLOW_QUERY: Mutex<()> = Mutex::new(());
static BRIDGE: OnceLock<mpsc::Sender<Msg>> = OnceLock::new();
/// Explorer can still be starting at logon or after a restart: an empty scan is retried after
/// 1, 2, 4, 8, 16 and 32 seconds, then left until the drawer opens.
const SCAN_RETRIES: u32 = 6;
const RESTART_SETTLE: Duration = Duration::from_secs(2);
/// The drawer draws icons 20 DIP wide, so 40 px covers 200% scaling; larger snapshots are
/// averaged down before they are cached.
const ICON_PIXELS: u32 = 40;

/// Unit direction the tray chevron points: away from the bar toward the popover while closed,
/// turned 180 degrees back toward the bar while open.
pub(crate) fn chevron_direction(edge: BarEdge, open: bool) -> (f32, f32) {
    let (x, y) = match edge {
        BarEdge::Top => (0.0, 1.0),
        BarEdge::Bottom => (0.0, -1.0),
        BarEdge::Left => (1.0, 0.0),
        BarEdge::Right => (-1.0, 0.0),
    };
    if open {
        (-x, -y)
    } else {
        (x, y)
    }
}

pub(crate) fn paint_toggle(
    p: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    edge: BarEdge,
    open: bool,
) -> Result<()> {
    let pal = &theme.palette;
    p.fill_rounded_rect(rect, 10.0, pal.surface())?;
    if open {
        p.fill_rounded_rect(rect, 10.0, crate::ui::tokens::with_alpha(pal.accent, 0.12))?;
    }
    p.stroke_rounded_rect(rect, 10.0, 1.0, if open { pal.accent } else { pal.line })?;
    let (dx, dy) = chevron_direction(edge, open);
    let c = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let peak = Point::new(c.x + dx * 2.5, c.y + dy * 2.5);
    let arm = |side: f32| {
        Point::new(
            c.x - dx * 1.5 - dy * 4.0 * side,
            c.y - dy * 1.5 + dx * 4.0 * side,
        )
    };
    p.draw_line(arm(1.0), peak, 1.4, pal.ink)?;
    p.draw_line(peak, arm(-1.0), 1.4, pal.ink)
}

pub(crate) fn quick_settings() {
    let inputs = [
        (VK_LWIN, KEYBD_EVENT_FLAGS(0)),
        (VK_A, KEYBD_EVENT_FLAGS(0)),
        (VK_A, KEYEVENTF_KEYUP),
        (VK_LWIN, KEYEVENTF_KEYUP),
    ]
    .map(|(key, flags)| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
    if unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } != inputs.len() as u32 {
        logger::warn("bar: Windows Quick Settings shortcut could not be sent");
    }
}

#[derive(Clone)]
pub(crate) struct TrayIcon {
    pub label: String,
    pub bitmap: Option<Arc<ImageData>>,
}

struct View {
    icons: Option<Vec<TrayIcon>>,
    /// Which published list `icons` is, so a click still finds its item after a refresh.
    epoch: u32,
    first_row: usize,
    rows: usize,
    footer_height: f32,
    hover: Option<usize>,
}

fn cell(index: usize) -> Rect {
    Rect::new(
        INSET + (index % COLUMNS) as f32 * CELL_W,
        INSET + (index / COLUMNS) as f32 * CELL_H,
        CELL_W,
        CELL_H,
    )
}

fn wrapped_label() -> TextOptions {
    TextOptions {
        align: TextAlign::Center,
        valign: VertAlign::Center,
        wrap: true,
        ..Default::default()
    }
}

fn label_style() -> crate::ui::tokens::TypeStyle {
    TypeStyle::inter(FontWeight::Regular, 11.5, 1.2)
}

impl View {
    fn footer_top(&self) -> f32 {
        INSET + self.rows as f32 * CELL_H + 4.0
    }

    fn size(&self) -> Size {
        Size::new(WIDTH, self.footer_top() + self.footer_height)
    }

    fn visible_icons(&self) -> &[TrayIcon] {
        let icons = self.icons.as_deref().unwrap_or_default();
        let start = (self.first_row * COLUMNS).min(icons.len());
        &icons[start..(start + self.rows * COLUMNS).min(icons.len())]
    }

    fn icon_at(&self, pos: Point) -> Option<usize> {
        self.visible_icons()
            .iter()
            .enumerate()
            .find_map(|(slot, _)| {
                let r = cell(slot);
                (pos.x >= r.x && pos.x < r.x + r.width && pos.y >= r.y && pos.y < r.y + r.height)
                    .then_some(self.first_row * COLUMNS + slot)
            })
    }
}

fn paint(p: &Painter<'_>, theme: &Theme, view: &View, mut hits: Option<&mut HitMap>) -> Result<()> {
    let size = view.size();
    let panel = Rect::from_size(size.width, size.height);
    let pal = &theme.palette;
    p.fill_rounded_rect(panel, RADIUS, crate::ui::panels::search::launcher_fill(pal))?;
    p.stroke_rounded_rect(panel, RADIUS, 1.0, pal.line)?;
    if let Some(hits) = hits.as_deref_mut() {
        hits.push_rounded(1, panel, RADIUS, CursorKind::Arrow);
    }

    let icons = view.visible_icons();
    if icons.is_empty() {
        let message = if view.icons.is_none() {
            "Loading tray icons…"
        } else {
            "No tray icons available"
        };
        return p.draw_text(message, panel, label_style(), pal.muted, wrapped_label());
    }

    for (slot, icon) in icons.iter().enumerate() {
        let index = view.first_row * COLUMNS + slot;
        let r = cell(slot);
        if view.hover == Some(index) {
            p.fill_rounded_rect(
                Rect::new(r.x + 3.0, r.y + 2.0, r.width - 6.0, r.height - 4.0),
                8.0,
                pal.line,
            )?;
        }
        let side = 20.0;
        let image_rect = Rect::new(
            r.x + (r.width - side) / 2.0,
            r.y + (r.height - side) / 2.0,
            side,
            side,
        );
        if let Some(bitmap) = &icon.bitmap {
            p.draw_image(bitmap, image_rect, 0.0)?;
        } else {
            let initial = icon
                .label
                .chars()
                .find(|c| c.is_alphanumeric())
                .unwrap_or('•');
            p.stroke_rounded_rect(image_rect, 5.0, 1.0, pal.line)?;
            p.draw_text(
                &initial.to_string(),
                image_rect,
                label_style(),
                pal.ink,
                wrapped_label(),
            )?;
        }
        if let Some(hits) = hits.as_deref_mut() {
            hits.push_rounded(FIRST_ITEM_HIT + index as u32, r, 0.0, CursorKind::Hand);
        }
    }
    let y = view.footer_top();
    p.draw_line(
        Point::new(INSET, y),
        Point::new(WIDTH - INSET, y),
        1.0,
        pal.line,
    )?;
    if let Some(icon) = view.hover.and_then(|i| view.icons.as_ref()?.get(i)) {
        p.draw_text(
            &icon.label,
            Rect::new(
                INSET,
                y + 5.0,
                WIDTH - 2.0 * INSET,
                view.footer_height - 10.0,
            ),
            label_style(),
            pal.muted,
            wrapped_label(),
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn paint_preview(p: &Painter<'_>, theme: &Theme, icons: Vec<TrayIcon>) -> Result<()> {
    let view = View {
        rows: icons.len().div_ceil(COLUMNS),
        icons: Some(icons),
        epoch: 0,
        first_row: 0,
        footer_height: 42.0,
        hover: Some(2),
    };
    paint(p, theme, &view, None)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Single,
    Double,
    ContextMenu,
}

/// A clickable item: the published list it belongs to and its position in that list.
type Item = (u32, usize);

enum Input {
    Left { item: Item, when: Instant },
    Right(Item),
    Flush,
}

enum Msg {
    Input(Input),
    /// The pointer moved onto an item: re-read its tooltip.
    Hover(Item),
    Refresh,
    ExplorerRestarted,
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Click(Item, Action),
    Hover(Item),
    Scan,
}

struct ClickSequence {
    interval: Duration,
    pending: Option<(Item, Instant)>,
}

impl ClickSequence {
    fn flush(&mut self, dispatch: &mut impl FnMut(Item, Action)) {
        if let Some((item, _)) = self.pending.take() {
            dispatch(item, Action::Single);
        }
    }

    fn input(&mut self, input: Input, dispatch: &mut impl FnMut(Item, Action)) {
        if let Input::Left { item, when } = input {
            if self.pending.is_some_and(|(previous, first)| {
                previous == item && when.saturating_duration_since(first) <= self.interval
            }) {
                self.pending = None;
                dispatch(item, Action::Double);
            } else {
                self.flush(dispatch);
                self.pending = Some((item, when));
            }
        } else {
            self.flush(dispatch);
            if let Input::Right(item) = input {
                dispatch(item, Action::ContextMenu);
            }
        }
    }
}

/// The worker loop. It blocks while idle: a scan runs only when asked for, or as a retry after
/// `handle` returns false for one (nothing found).
fn dispatch_tray_input(
    inbox: mpsc::Receiver<Msg>,
    interval: Duration,
    retry: Duration,
    mut handle: impl FnMut(Event) -> bool,
) {
    let mut clicks = ClickSequence {
        interval,
        pending: None,
    };
    let mut scan_at: Option<Instant> = None;
    let mut retries = 0;
    loop {
        let click_wait = clicks
            .pending
            .map(|(_, first)| interval.saturating_sub(first.elapsed()));
        let scan_wait = scan_at.map(|at| at.saturating_duration_since(Instant::now()));
        let message = match click_wait.into_iter().chain(scan_wait).min() {
            Some(wait) => inbox.recv_timeout(wait),
            None => inbox
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        let mut dispatch = |item, action| {
            handle(Event::Click(item, action));
        };
        match message {
            Ok(Msg::Input(input)) => clicks.input(input, &mut dispatch),
            Ok(Msg::Hover(item)) => {
                handle(Event::Hover(item));
                continue;
            }
            Ok(Msg::Refresh) => {
                retries = 0;
                scan_at = Some(Instant::now());
            }
            Ok(Msg::ExplorerRestarted) => {
                retries = 0;
                scan_at = Some(Instant::now() + RESTART_SETTLE);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if clicks
                    .pending
                    .is_some_and(|(_, first)| first.elapsed() >= interval)
                {
                    clicks.flush(&mut dispatch);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                clicks.flush(&mut dispatch);
                break;
            }
        }
        if scan_at.is_some_and(|at| at <= Instant::now()) {
            scan_at = None;
            if !handle(Event::Scan) && retries < SCAN_RETRIES {
                scan_at = Some(Instant::now() + retry * (1 << retries));
                retries += 1;
            }
        }
    }
}

struct Popup {
    view: Rc<RefCell<View>>,
    theme: Theme,
    inputs: mpsc::Sender<Msg>,
}

impl Popup {
    fn send(&self, input: Input) {
        let _ = self.inputs.send(Msg::Input(input));
    }
}

impl WindowHandler for Popup {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(
        &mut self,
        p: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let view = self.view.borrow();
        if ctx.has_composition_backdrop() {
            let size = view.size();
            let panel = Rect::from_size(size.width, size.height);
            if self.theme.palette.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(panel, RADIUS);
            }
            ctx.set_region_spec(panel, RADIUS, None);
        }
        paint(p, &self.theme, &view, Some(hits))
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let index = |id: u32| id.checked_sub(FIRST_ITEM_HIT).map(|i| i as usize);
        let hover = match event {
            PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => index(id),
            PointerEvent::HoverLeave { .. } => None,
            PointerEvent::Click { id, .. } => {
                let epoch = self.view.borrow().epoch;
                self.send(index(id).map_or(Input::Flush, |index| Input::Left {
                    item: (epoch, index),
                    when: Instant::now(),
                }));
                return;
            }
            _ => return,
        };
        let mut view = self.view.borrow_mut();
        if view.hover != hover {
            if let Some(index) = hover {
                let _ = self.inputs.send(Msg::Hover((view.epoch, index)));
            }
            view.hover = hover;
            ctx.request_redraw();
        }
    }

    fn on_context_menu(&mut self, mut pt: POINT, ctx: &mut WindowCtx<'_>) {
        if unsafe { ScreenToClient(ctx.hwnd, &mut pt) }.as_bool() {
            let pos = Point::new(ctx.dpi.px_to_dip(pt.x), ctx.dpi.px_to_dip(pt.y));
            let view = self.view.borrow();
            if let Some(index) = view.icon_at(pos) {
                self.send(Input::Right((view.epoch, index)));
            }
        }
    }

    fn on_wheel(&mut self, delta: i32, _: u32, ctx: &mut WindowCtx<'_>) {
        let mut view = self.view.borrow_mut();
        let rows = view
            .icons
            .as_ref()
            .map_or(0, |icons| icons.len().div_ceil(COLUMNS));
        let step = (delta / 120).unsigned_abs().max(1) as usize;
        let next = if delta < 0 {
            view.first_row + step
        } else {
            view.first_row.saturating_sub(step)
        };
        let next = next.min(rows.saturating_sub(view.rows));
        if next != view.first_row {
            self.send(Input::Flush);
            view.first_row = next;
            view.hover = None;
            ctx.request_redraw();
        }
    }
}

struct Open {
    window: SurfaceWindow,
    view: Rc<RefCell<View>>,
    dismiss: DismissHooks,
    /// Where it opened from; `monitor_bounds` picks the chevron that shows the open state.
    anchor: ChipAnchor,
    material: crate::config::Material,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// The last published list and its epoch, so the drawer opens already filled.
    static CACHE: RefCell<(u32, Option<Vec<TrayIcon>>)> = const { RefCell::new((0, None)) };
}

pub(crate) fn any_open() -> bool {
    OPEN.with(|slot| slot.borrow().is_some())
}

/// Requests a coalesced repaint for an open System Tray drawer when using Glass (main thread).
pub(crate) fn redraw_glass() -> bool {
    OPEN.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(open) = guard.as_ref() else {
            return false;
        };
        if open.material == crate::config::Material::Glass {
            open.window.request_redraw();
            true
        } else {
            false
        }
    })
}

pub(crate) fn close() {
    let prior = OPEN.with(|o| o.borrow_mut().take());
    if prior.is_some() {
        drop(prior);
        bar::redraw_all_bars();
    }
}

/// True while the popover is open from the bar on the monitor with these bounds.
pub(crate) fn open_on(monitor_bounds: RECT) -> bool {
    OPEN.with(|o| {
        o.try_borrow().is_ok_and(|op| {
            op.as_ref()
                .is_some_and(|op| op.anchor.monitor_bounds == monitor_bounds)
        })
    })
}

fn place(anchor: ChipAnchor, size: Size) -> RECT {
    let dpi = DpiScale::from_dpi(anchor.dpi);
    bar::compute_tooltip_rect(
        anchor.chip_rect,
        anchor.edge,
        (dpi.dip_to_px(size.width), dpi.dip_to_px(size.height)),
        anchor.monitor_bounds,
        dpi,
    )
}

pub(crate) fn toggle(anchor: ChipAnchor, theme: Theme) {
    if OPEN.with(|o| o.borrow().is_some()) {
        close();
        return;
    }
    rail::dismiss_open_popovers();
    let Some(gfx) = crate::ui::surface::shared_graphics() else {
        return;
    };
    let inputs = BRIDGE.get().cloned();
    let (epoch, mut icons) = CACHE.with(|cache| cache.borrow().clone());
    if inputs.is_none() {
        icons.get_or_insert_with(Vec::new); // No worker: nothing will ever arrive.
    }
    let view = Rc::new(RefCell::new(View {
        icons: None,
        epoch,
        first_row: 0,
        rows: 1,
        footer_height: 24.0,
        hover: None,
    }));
    if let Some(icons) = icons {
        fill(&mut view.borrow_mut(), anchor, epoch, icons);
    }
    let inputs = inputs.unwrap_or_else(|| mpsc::channel().0);
    let size = view.borrow().size();
    let rect = place(anchor, size);
    let cfg = WindowConfig {
        title: "Margin System Tray".into(),
        mode: WindowMode::Topmost,
        position_px: POINT {
            x: rect.left,
            y: rect.top,
        },
        logical_size: size,
        dpi: anchor.dpi,
        visible: true,
    };
    let window =
        match SurfaceWindow::create_for_material(theme.palette.material, gfx, cfg, || Popup {
            view: view.clone(),
            theme,
            inputs: inputs.clone(),
        }) {
            Ok(window) => window,
            Err(error) => {
                logger::warn(format!("system tray: cannot open popover: {error}"));
                return;
            }
        };
    crate::overlay::refresh_z_order(window.hwnd());
    let dismiss = DismissHooks::new(rect, anchor.chip_rect, close);
    OPEN.with(|o| {
        *o.borrow_mut() = Some(Open {
            window,
            view,
            dismiss,
            anchor,
            material: theme.palette.material,
        })
    });
    bar::redraw_all_bars();
    notify(Msg::Refresh);
}

/// Starts the tray worker and its first scan, so the drawer has icons before it is first opened.
pub(crate) fn init() {
    let (tx, rx) = mpsc::channel();
    match std::thread::Builder::new()
        .name("margin-tray-bridge".into())
        .spawn(move || run_bridge(rx))
    {
        Ok(_) => {
            let _ = BRIDGE.set(tx);
            notify(Msg::Refresh);
        }
        Err(error) => logger::warn(format!("system tray: cannot start bridge: {error}")),
    }
}

/// `TaskbarCreated`: Explorer rebuilt its notification area.
pub(crate) fn explorer_restarted() {
    notify(Msg::ExplorerRestarted);
}

fn notify(message: Msg) {
    if let Some(bridge) = BRIDGE.get() {
        let _ = bridge.send(message);
    }
}

/// Puts a published list into a drawer view and sizes it for the anchor's monitor.
fn fill(view: &mut View, anchor: ChipAnchor, epoch: u32, icons: Vec<TrayIcon>) {
    let footer = crate::ui::surface::shared_graphics().map_or(34.0_f32, |gfx| {
        icons.iter().fold(34.0_f32, |height, icon| {
            let text_height = gfx
                .fonts
                .measure(
                    &icon.label,
                    label_style(),
                    wrapped_label(),
                    WIDTH - 2.0 * INSET,
                    180.0,
                )
                .map_or(0.0, |(_, h)| h);
            height.max(text_height.ceil() + 12.0)
        })
    });
    let dpi = DpiScale::from_dpi(anchor.dpi);
    let monitor_h = dpi.px_to_dip(anchor.monitor_bounds.bottom - anchor.monitor_bounds.top);
    let room = ((monitor_h - footer - 64.0) / CELL_H).floor() as usize;
    let total = icons.len().div_ceil(COLUMNS);
    view.rows = total.clamp(1, room.clamp(1, MAX_VISIBLE_ROWS));
    view.first_row = view.first_row.min(total.saturating_sub(view.rows));
    if view.epoch != epoch {
        view.hover = None;
    }
    view.epoch = epoch;
    view.footer_height = footer;
    view.icons = Some(icons);
}

/// Main thread: caches a scan result and updates the drawer if it is open.
fn receive_icons(epoch: u32, icons: Vec<TrayIcon>) {
    CACHE.with(|cache| *cache.borrow_mut() = (epoch, Some(icons.clone())));
    OPEN.with(|o| {
        let open = o.borrow();
        let Some(op) = open.as_ref() else {
            return;
        };
        let size = {
            let mut view = op.view.borrow_mut();
            fill(&mut view, op.anchor, epoch, icons);
            view.size()
        };
        let rect = place(op.anchor, size);
        op.dismiss.set_card_rect(rect);
        op.window.sync_bounds_dip(
            POINT {
                x: rect.left,
                y: rect.top,
            },
            size,
            op.anchor.dpi,
            true,
        );
        op.window.request_redraw();
    });
}

struct ComApartment;

impl ComApartment {
    fn enter() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

const SINGLE_CLICK: [(u32, usize); 2] = [(WM_LBUTTONDOWN, 1), (WM_LBUTTONUP, 0)];
const DOUBLE_CLICK: [(u32, usize); 4] = [
    (WM_LBUTTONDOWN, 1),
    (WM_LBUTTONUP, 0),
    (WM_LBUTTONDBLCLK, 1),
    (WM_LBUTTONUP, 0),
];
const RIGHT_CLICK: [(u32, usize); 2] = [(WM_RBUTTONDOWN, 2), (WM_RBUTTONUP, 0)];

fn post_tray_clicks(hwnd: HWND, coord: LPARAM, messages: &[(u32, usize)]) -> Result<()> {
    for &(msg, flags) in messages {
        unsafe { PostMessageW(hwnd, msg, WPARAM(flags), coord)? };
    }
    Ok(())
}

struct Target {
    element: IUIAutomationElement,
    toolbar: Option<HWND>,
}

impl Target {
    fn click(&self, action: Action) -> Result<()> {
        match action {
            Action::Double => self.post_clicks(&DOUBLE_CLICK).or_else(|_| self.invoke()),
            Action::Single => self.invoke().or_else(|_| self.post_clicks(&SINGLE_CLICK)),
            Action::ContextMenu if self.toolbar.is_some() => self.post_clicks(&RIGHT_CLICK),
            Action::ContextMenu => unsafe {
                self.element
                    .cast::<IUIAutomationElement3>()?
                    .ShowContextMenu()
            },
        }
    }

    fn native_target(&self) -> Option<HWND> {
        // A XAML bridge HWND is a container. Explorer can accept a posted mouse message
        // there without delivering it to the icon. Use the toolbar or the icon's own HWND.
        self.toolbar.or_else(|| unsafe {
            self.element
                .CurrentNativeWindowHandle()
                .ok()
                .filter(|hwnd| !hwnd.is_invalid())
        })
    }

    fn post_clicks(&self, messages: &[(u32, usize)]) -> Result<()> {
        let hwnd = self
            .native_target()
            .ok_or(windows::Win32::Foundation::E_NOINTERFACE)?;
        unsafe {
            let r = self.element.CurrentBoundingRectangle()?;
            let mut pt = POINT {
                x: r.left + (r.right - r.left) / 2,
                y: r.top + (r.bottom - r.top) / 2,
            };
            if r.left >= r.right || r.top >= r.bottom {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            if !ScreenToClient(hwnd, &mut pt).as_bool() {
                return Err(windows::core::Error::from_win32());
            }
            let coord = LPARAM((u32::from(pt.x as u16) | (u32::from(pt.y as u16) << 16)) as isize);
            post_tray_clicks(hwnd, coord, messages)
        }
    }

    fn invoke(&self) -> Result<()> {
        unsafe {
            match self
                .element
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            {
                Ok(invoke) => invoke.Invoke(),
                Err(_) => self
                    .element
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                        UIA_LegacyIAccessiblePatternId,
                    )?
                    .DoDefaultAction(),
            }
        }
    }

    fn label(&self) -> String {
        let name = unsafe { self.element.CurrentName() }
            .unwrap_or_default()
            .to_string();
        let help = unsafe { self.element.CurrentHelpText() }
            .unwrap_or_default()
            .to_string();
        let label = name.trim();
        if norm(&help).len() > norm(label).len() && norm(&help).contains(&norm(label)) {
            help.trim().to_owned()
        } else if !label.is_empty() {
            label.to_owned()
        } else {
            "Tray icon".into()
        }
    }
}

/// Main thread: applies one re-read tooltip to the cache and the open drawer.
fn receive_label((epoch, index): Item, label: String) {
    let (cached_epoch, icons) = CACHE.with(|cache| cache.borrow().clone());
    let Some(mut icons) = icons.filter(|_| cached_epoch == epoch) else {
        return;
    };
    if let Some(icon) = icons.get_mut(index) {
        icon.label = label;
        receive_icons(epoch, icons);
    }
}

/// The worker's UI Automation targets. The previous list is kept so that a click made just
/// before a refresh still reaches the icon the user saw.
struct Targets<T> {
    epoch: u32,
    labels: Vec<String>,
    current: Vec<T>,
    previous: Vec<T>,
}

impl<T> Targets<T> {
    fn new() -> Self {
        Self {
            epoch: 0,
            labels: Vec::new(),
            current: Vec::new(),
            previous: Vec::new(),
        }
    }

    /// Replaces the targets; the epoch advances only when positions could now mean other icons.
    fn replace(&mut self, labels: Vec<String>, targets: Vec<T>) -> u32 {
        if labels == self.labels {
            self.current = targets;
        } else {
            self.previous = std::mem::replace(&mut self.current, targets);
            self.labels = labels;
            self.epoch += 1;
        }
        self.epoch
    }

    /// Records a re-read tooltip of the current list; true when it changed.
    fn relabel(&mut self, (epoch, index): Item, label: &str) -> bool {
        match self.labels.get_mut(index) {
            Some(old) if epoch == self.epoch && old != label => {
                *old = label.to_owned();
                true
            }
            _ => false,
        }
    }

    fn get(&self, (epoch, index): Item) -> Option<&T> {
        match self.epoch.checked_sub(epoch) {
            Some(0) => self.current.get(index),
            Some(1) => self.previous.get(index),
            _ => None,
        }
    }
}

/// Reads the notification area and publishes it; false when Explorer exposed nothing.
fn scan(ui: &IUIAutomation, targets: &mut Targets<Target>) -> bool {
    let started = Instant::now();
    let found = enumerate(ui);
    let bitmaps = icon_bitmaps();
    let icons: Vec<TrayIcon> = found
        .iter()
        .map(|target| {
            let label = target.label();
            let bitmap = bitmap_for(&label, &bitmaps);
            TrayIcon { label, bitmap }
        })
        .collect();
    logger::info(format!(
        "system tray: {} icons in {} ms",
        icons.len(),
        started.elapsed().as_millis()
    ));
    let any = !icons.is_empty();
    let labels = icons.iter().map(|icon| icon.label.clone()).collect();
    let epoch = targets.replace(labels, found);
    let _ = AppHandle.run_on_main_thread(move || receive_icons(epoch, icons));
    any
}

fn run_bridge(inbox: mpsc::Receiver<Msg>) {
    let bridge = ComApartment::enter().and_then(|apartment| {
        let ui: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        Ok((apartment, ui))
    });
    let (_apartment, ui) = match bridge {
        Ok(value) => value,
        Err(error) => {
            logger::warn(format!("system tray: Explorer bridge unavailable: {error}"));
            for message in inbox {
                if matches!(message, Msg::Refresh) {
                    let _ = AppHandle.run_on_main_thread(|| receive_icons(0, Vec::new()));
                }
            }
            return;
        }
    };
    let mut targets = Targets::new();
    let interval = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
    dispatch_tray_input(inbox, interval, Duration::from_secs(1), |event| {
        match event {
            Event::Scan => return scan(&ui, &mut targets),
            Event::Hover(item) => {
                // One element's live name: no tree walk, no event subscription.
                if let Some(label) = targets.get(item).map(Target::label) {
                    if targets.relabel(item, &label) {
                        let _ = AppHandle.run_on_main_thread(move || receive_label(item, label));
                    }
                }
            }
            Event::Click(item, action) => {
                if let Some(Err(error)) = targets.get(item).map(|target| target.click(action)) {
                    logger::warn(format!(
                        "system tray: Explorer rejected tray action: {error}"
                    ));
                }
            }
        }
        true
    });
}

fn descendants(ui: &IUIAutomation, hwnd: HWND) -> Result<Vec<IUIAutomationElement>> {
    unsafe {
        let root = ui.ElementFromHandle(hwnd)?;
        let condition = ui.CreateTrueCondition()?;
        let elements = root.FindAll(TreeScope_Descendants, &condition)?;
        Ok((0..elements.Length()?)
            .filter_map(|index| elements.GetElement(index).ok())
            .collect())
    }
}

fn bridge_host(parent: HWND) -> Option<HWND> {
    unsafe { FindWindowExW(parent, None, XAML_BRIDGE, None).ok() }
}

fn overflow_host() -> Option<HWND> {
    unsafe { FindWindowW(w!("TopLevelWindowForOverflowXamlIsland"), None).ok() }
}

fn enumerate(ui: &IUIAutomation) -> Vec<Target> {
    let Ok(taskbar) = (unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    let promoted_host = bridge_host(taskbar);
    let promoted = promoted_host
        .and_then(|hwnd| descendants(ui, hwnd).ok())
        .unwrap_or_default();
    let overflow = {
        // The XAML host is lazy. Invoke its own chevron by HWND even when Shell_TrayWnd is hidden.
        // Only dismiss the native overflow if Margin opened it.
        let _query = OVERFLOW_QUERY.lock().unwrap_or_else(|p| p.into_inner());
        overflow_host().or_else(|| open_overflow(ui, &promoted))
    };
    let hidden_host = overflow.and_then(bridge_host);
    let hidden = hidden_host
        .and_then(|hwnd| descendants(ui, hwnd).ok())
        .unwrap_or_default();
    for element in promoted.into_iter().chain(hidden) {
        if unsafe { element.CurrentAutomationId() }.is_ok_and(|id| id == "NotifyItemIcon") {
            targets.push(Target {
                element,
                toolbar: None,
            });
        }
    }

    let legacy = unsafe {
        [
            FindWindowExW(taskbar, None, w!("TrayNotifyWnd"), None),
            FindWindowW(w!("NotifyIconOverflowWindow"), None),
        ]
    };
    for root in legacy.into_iter().flatten() {
        for toolbar in legacy_toolbars(root) {
            for element in descendants(ui, toolbar).unwrap_or_default() {
                if unsafe { element.CurrentControlType() }
                    .is_ok_and(|kind| kind == UIA_ButtonControlTypeId)
                    && !targets.iter().any(|t| {
                        unsafe { ui.CompareElements(&t.element, &element) }
                            .is_ok_and(|same| same.as_bool())
                    })
                {
                    targets.push(Target {
                        element,
                        toolbar: Some(toolbar),
                    });
                }
            }
        }
    }
    targets
}

fn open_overflow(ui: &IUIAutomation, elements: &[IUIAutomationElement]) -> Option<HWND> {
    let chevron = elements.iter().find(|element| unsafe {
        if !element
            .CurrentAutomationId()
            .is_ok_and(|id| id == "SystemTrayIcon")
        {
            return false;
        }
        if element
            .CurrentName()
            .is_ok_and(|name| name == "Show Hidden Icons")
        {
            return true;
        }
        // Localized Explorer builds expose the same chevron glyph in the button's child text.
        let Ok(condition) = ui.CreateTrueCondition() else {
            return false;
        };
        let Ok(children) = element.FindAll(TreeScope_Descendants, &condition) else {
            return false;
        };
        (0..children.Length().unwrap_or(0)).any(|i| {
            children
                .GetElement(i)
                .and_then(|child| child.CurrentName())
                .is_ok_and(|name| name == "\u{e971}")
        })
    })?;
    unsafe {
        chevron
            .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
            .ok()?
            .Invoke()
            .ok()?
    };
    for _ in 0..20 {
        if let Some(hwnd) = overflow_host() {
            // A hidden overflow bridge keeps supplying its automation tree.
            unsafe {
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
            }
            return Some(hwnd);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

fn legacy_toolbars(root: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let mut classname = [0; 32];
        let len = GetClassNameW(hwnd, &mut classname) as usize;
        if String::from_utf16_lossy(&classname[..len]) == "ToolbarWindow32" {
            (*(data.0 as *mut Vec<HWND>)).push(hwnd);
        }
        BOOL(1)
    }
    let mut children = Vec::new();
    unsafe {
        let _ = EnumChildWindows(
            root,
            Some(collect),
            LPARAM((&mut children as *mut Vec<HWND>) as isize),
        );
    }
    children
}

// UI Automation supplies current, actionable items. Explorer's per-user PNG snapshots supply
// artwork only. Never create an actionable item or choose a click target from a registry record.
struct TrayBitmap {
    labels: Vec<String>,
    bitmap: Arc<ImageData>,
}

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn registry_value(
    root: HKEY,
    name: PCWSTR,
    field: PCWSTR,
    flags: REG_ROUTINE_FLAGS,
) -> Option<Vec<u8>> {
    let mut len = 0;
    unsafe {
        if RegGetValueW(root, name, field, flags, None, None, Some(&mut len)) != ERROR_SUCCESS
            || len == 0
            || len > 128 * 1024
        {
            return None;
        }
        let mut bytes = vec![0; len as usize];
        if RegGetValueW(
            root,
            name,
            field,
            flags,
            None,
            Some(bytes.as_mut_ptr().cast()),
            Some(&mut len),
        ) != ERROR_SUCCESS
        {
            return None;
        }
        bytes.truncate(len as usize);
        Some(bytes)
    }
}

fn registry_string(root: HKEY, name: PCWSTR, field: PCWSTR) -> Option<String> {
    let bytes = registry_value(root, name, field, RRF_RT_REG_SZ)?;
    let units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16(&units).ok()
}

fn parse_guid(text: &str) -> Option<GUID> {
    if !text.starts_with('{') || !text.ends_with('}') {
        return None;
    }
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe { CLSIDFromString(PCWSTR(text.as_ptr())).ok() }
}

fn executable_path(path: &str) -> Option<String> {
    if !path.starts_with('{') {
        return Some(path.to_owned());
    }
    let (prefix, tail) = path.split_once("}\\")?;
    let guid = parse_guid(&format!("{prefix}}}"))?;
    let folder = unsafe { SHGetKnownFolderPath(&guid, KF_FLAG_DONT_VERIFY, None).ok()? };
    let text = unsafe { folder.to_string().ok() };
    unsafe { CoTaskMemFree(Some(folder.0.cast())) };
    Some(Path::new(&text?).join(tail).to_string_lossy().into_owned())
}

fn icon_bitmaps() -> Vec<TrayBitmap> {
    let mut root = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\NotifyIconSettings"),
            0,
            KEY_READ,
            &mut root,
        )
    } != ERROR_SUCCESS
    {
        return Vec::new();
    }
    let root = RegistryKey(root);
    let Ok(wic): Result<IWICImagingFactory> =
        (unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) })
    else {
        return Vec::new();
    };
    let mut icons = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        if unsafe {
            RegEnumKeyExW(
                root.0,
                index,
                PWSTR(name.as_mut_ptr()),
                &mut len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        } != ERROR_SUCCESS
        {
            break;
        }
        let name = PCWSTR(name.as_ptr());
        if let Some(guid) = registry_string(root.0, name, w!("IconGuid"))
            .and_then(|text| parse_guid(&text))
            .filter(|guid| *guid != GUID::zeroed())
        {
            let id = NOTIFYICONIDENTIFIER {
                cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
                guidItem: guid,
                ..Default::default()
            };
            if unsafe { Shell_NotifyIconGetRect(&id) }.is_err() {
                continue;
            }
        }
        let Some(bytes) = registry_value(root.0, name, w!("IconSnapshot"), RRF_RT_REG_BINARY)
        else {
            continue;
        };
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.len() < 24 {
            continue;
        }
        // Explorer snapshots are small. Bound decoded size even if a registry record is corrupt.
        if [16, 20]
            .into_iter()
            .any(|i| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) > 512)
        {
            continue;
        }
        let Ok(bitmap) = crate::ui::surface::decode_wic_image(&wic, &bytes) else {
            continue;
        };
        let mut labels = Vec::new();
        if let Some(tooltip) = registry_string(root.0, name, w!("InitialTooltip")) {
            labels.push(norm(&tooltip));
        }
        if let Some(exe) = registry_string(root.0, name, w!("ExecutablePath")) {
            if let Some(stem) = Path::new(&exe).file_stem().and_then(|s| s.to_str()) {
                labels.push(norm(stem));
            }
            if let Some(folder) = Path::new(&exe)
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
            {
                labels.push(norm(folder));
            }
            if let Some(description) = executable_path(&exe)
                .and_then(|path| crate::active_window::query_file_description(&path))
            {
                labels.push(norm(&description));
            }
        }
        labels.retain(|label| {
            label.len() >= 3 && !matches!(label.as_str(), "system32" | "windows" | "programs")
        });
        icons.push(TrayBitmap {
            labels,
            bitmap: Arc::new(shrink(bitmap, ICON_PIXELS)),
        });
    }
    icons
}

/// Area-averages premultiplied pixels so that neither side exceeds `max`.
fn shrink(image: ImageData, max: u32) -> ImageData {
    let side = image.width.max(image.height);
    if side <= max {
        return image;
    }
    let (w, h) = (image.width as usize, image.height as usize);
    let width = (image.width * max / side).max(1) as usize;
    let height = (image.height * max / side).max(1) as usize;
    let mut pbgra = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let columns = x * w / width..(x + 1) * w / width;
            let rows = y * h / height..(y + 1) * h / height;
            let count = columns.len() * rows.len();
            let mut sum = [0usize; 4];
            for source_y in rows {
                for source_x in columns.clone() {
                    let at = (source_y * w + source_x) * 4;
                    for (total, byte) in sum.iter_mut().zip(&image.pbgra[at..at + 4]) {
                        *total += usize::from(*byte);
                    }
                }
            }
            pbgra.extend(sum.map(|total| (total / count) as u8));
        }
    }
    ImageData {
        width: width as u32,
        height: height as u32,
        pbgra,
    }
}

fn norm(label: &str) -> String {
    label
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn bitmap_for(label: &str, bitmaps: &[TrayBitmap]) -> Option<Arc<ImageData>> {
    let heading = label.split_once(" - ").map(|(heading, _)| norm(heading));
    let label = norm(label);
    let padded = format!(" {label} ");
    bitmaps
        .iter()
        .filter_map(|icon| {
            let score = icon
                .labels
                .iter()
                .filter(|alias| {
                    padded.contains(&format!(" {alias} "))
                        || heading.as_ref().is_some_and(|title| {
                            title.contains(' ')
                                && alias
                                    .strip_prefix(title)
                                    .is_some_and(|tail| tail.starts_with(' '))
                        })
                })
                .map(|alias| alias.len())
                .max()?;
            Some((score, &icon.bitmap))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, bitmap)| bitmap.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chevron_points_toward_the_popover_when_closed_and_back_at_the_bar_when_open() {
        for (edge, closed) in [
            (BarEdge::Top, (0.0, 1.0)),
            (BarEdge::Bottom, (0.0, -1.0)),
            (BarEdge::Left, (1.0, 0.0)),
            (BarEdge::Right, (-1.0, 0.0)),
        ] {
            assert_eq!(chevron_direction(edge, false), closed, "{edge:?} closed");
            assert_eq!(
                chevron_direction(edge, true),
                (-closed.0, -closed.1),
                "{edge:?} open"
            );
        }
    }

    fn clicks_from(rx: mpsc::Receiver<Msg>, interval: Duration) -> Vec<(usize, Action)> {
        let mut actions = Vec::new();
        dispatch_tray_input(rx, interval, Duration::from_secs(1), |event| {
            if let Event::Click((_, index), action) = event {
                actions.push((index, action));
            }
            true
        });
        actions
    }

    #[test]
    fn worker_scans_on_request_retries_an_empty_scan_then_goes_idle() {
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut scans = 0;
            dispatch_tray_input(
                rx,
                Duration::from_millis(5),
                Duration::from_millis(1),
                |event| {
                    assert_eq!(event, Event::Scan);
                    scans += 1;
                    scans >= 3 // Explorer is ready at the third attempt.
                },
            );
            scans
        });
        tx.send(Msg::Refresh).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        tx.send(Msg::Refresh).unwrap(); // The drawer opening: exactly one more scan.
        std::thread::sleep(Duration::from_millis(200));
        drop(tx);
        assert_eq!(worker.join().unwrap(), 4);
    }

    #[test]
    fn hover_reads_one_tooltip_without_breaking_a_pending_click() {
        let (tx, rx) = mpsc::channel();
        let when = Instant::now();
        let left = |when| Msg::Input(Input::Left { item: (0, 1), when });
        tx.send(left(when)).unwrap();
        tx.send(Msg::Hover((0, 1))).unwrap();
        tx.send(left(when + Duration::from_millis(90))).unwrap();
        drop(tx);
        let mut events = Vec::new();
        dispatch_tray_input(
            rx,
            Duration::from_millis(500),
            Duration::from_secs(1),
            |event| {
                events.push(event);
                true
            },
        );
        assert_eq!(
            events,
            [Event::Hover((0, 1)), Event::Click((0, 1), Action::Double)]
        );
    }

    #[test]
    fn a_changed_tooltip_is_recorded_once_and_keeps_the_epoch() {
        let mut targets = Targets::new();
        let epoch = targets.replace(vec!["WARP Connected".into()], vec![1]);
        assert!(!targets.relabel((epoch, 0), "WARP Connected"));
        assert!(targets.relabel((epoch, 0), "WARP Disconnected"));
        assert!(!targets.relabel((epoch - 1, 0), "stale list"));
        assert_eq!(
            targets.replace(vec!["WARP Disconnected".into()], vec![2]),
            epoch
        );
    }

    #[test]
    fn large_snapshots_are_averaged_down_and_small_ones_are_untouched() {
        let image = |width: u32, height: u32, pbgra: Vec<u8>| ImageData {
            width,
            height,
            pbgra,
        };
        let small = shrink(image(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]), 2);
        assert_eq!((small.width, small.height), (2, 1));
        assert_eq!(small.pbgra, [1, 2, 3, 4, 5, 6, 7, 8]);
        let pixels = [[0u8; 4], [100; 4], [200; 4], [100; 4]].concat();
        let halved = shrink(image(4, 1, pixels), 2);
        assert_eq!((halved.width, halved.height), (2, 1));
        assert_eq!(halved.pbgra, [50, 50, 50, 50, 150, 150, 150, 150]);
        let large = shrink(image(256, 256, vec![255; 256 * 256 * 4]), ICON_PIXELS);
        assert_eq!((large.width, large.height), (40, 40));
        assert!(large.pbgra.len() == 40 * 40 * 4 && large.pbgra.iter().all(|b| *b == 255));
    }

    #[test]
    fn refresh_keeps_a_click_on_the_list_the_user_saw() {
        let list = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mut targets = Targets::new();
        let first = targets.replace(list(&["a", "b"]), vec![1, 2]);
        assert_eq!(targets.replace(list(&["a", "b"]), vec![3, 4]), first);
        assert_eq!(
            targets.get((first, 1)),
            Some(&4),
            "same list: fresh element"
        );
        let second = targets.replace(list(&["new", "a", "b"]), vec![5, 6, 7]);
        assert_ne!(second, first);
        assert_eq!(targets.get((first, 1)), Some(&4));
        assert_eq!(targets.get((second, 1)), Some(&6));
        targets.replace(list(&["a"]), vec![8]);
        assert_eq!(targets.get((first, 0)), None, "two lists ago is gone");
    }

    #[test]
    fn same_item_within_double_click_time_dispatches_one_native_double_click() {
        let interval = Duration::from_millis(500);
        let t = Instant::now();
        let (tx, rx) = mpsc::channel();
        for (index, delay) in [(3, 0), (3, 220), (2, 240), (4, 300), (4, 900)] {
            tx.send(Msg::Input(Input::Left {
                item: (0, index),
                when: t + Duration::from_millis(delay),
            }))
            .unwrap();
        }
        tx.send(Msg::Input(Input::Right((0, 1)))).unwrap();
        drop(tx);
        let actions = clicks_from(rx, interval);
        assert_eq!(
            actions,
            [
                (3, Action::Double),
                (2, Action::Single),
                (4, Action::Single),
                (4, Action::Single),
                (1, Action::ContextMenu),
            ]
        );
        assert_eq!(
            DOUBLE_CLICK,
            [
                (WM_LBUTTONDOWN, 1),
                (WM_LBUTTONUP, 0),
                (WM_LBUTTONDBLCLK, 1),
                (WM_LBUTTONUP, 0),
            ]
        );
    }

    #[test]
    fn native_forwarder_posts_the_four_messages_in_order() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE,
            WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let coord = LPARAM(0x000b_000c);
        let posted = post_tray_clicks(hwnd, coord, &DOUBLE_CLICK);
        let mut msg = MSG::default();
        let mut received = Vec::new();
        while unsafe {
            PeekMessageW(&mut msg, hwnd, WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, PM_REMOVE).as_bool()
        } {
            received.push((msg.message, msg.wParam.0, msg.lParam));
        }
        let _ = unsafe { DestroyWindow(hwnd) };
        posted.unwrap();
        assert_eq!(
            received,
            [
                (WM_LBUTTONDOWN, 1, coord),
                (WM_LBUTTONUP, 0, coord),
                (WM_LBUTTONDBLCLK, 1, coord),
                (WM_LBUTTONUP, 0, coord),
            ]
        );
    }

    #[test]
    fn tray_actions_keep_drawer_open_and_chevron_still_toggles_it() {
        use crate::config::{ColorMode, Material};
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 1024,
            bottom: 800,
        };
        let trigger = RECT {
            left: 200,
            top: 4,
            right: 224,
            bottom: 28,
        };
        let card = RECT {
            left: 200,
            top: 34,
            right: 440,
            bottom: 130,
        };
        let anchor = ChipAnchor {
            chip_rect: trigger,
            edge: BarEdge::Top,
            monitor_bounds: bounds,
            dpi: 96,
        };
        let theme = Theme::new(ColorMode::Dark, Material::Glass, 38);
        let install = || {
            let view = Rc::new(RefCell::new(View {
                icons: Some(vec![TrayIcon {
                    label: "Test icon".into(),
                    bitmap: None,
                }]),
                epoch: 0,
                first_row: 0,
                rows: 1,
                footer_height: 34.0,
                hover: None,
            }));
            let (inputs, rx) = mpsc::channel();
            let (window, dismiss) = rail::test_popover(
                card,
                trigger,
                Popup {
                    view: view.clone(),
                    theme,
                    inputs,
                },
            );
            let hwnd = window.hwnd();
            OPEN.with(|o| {
                *o.borrow_mut() = Some(Open {
                    window,
                    view,
                    dismiss,
                    anchor,
                    material: theme.palette.material,
                })
            });
            (hwnd, rx)
        };
        let (hwnd, rx) = install();
        rail::click_test_popover(hwnd, 30, 26);
        assert!(open_on(bounds));
        rail::click_test_popover(hwnd, 30, 26);
        assert!(open_on(bounds));
        toggle(anchor, theme);
        assert!(!open_on(bounds));
        assert_eq!(
            clicks_from(rx, Duration::from_secs(1)),
            [(0, Action::Double)]
        );

        let (hwnd, rx) = install();
        rail::click_test_popover(hwnd, 30, 26);
        assert!(open_on(bounds));
        assert!(!rail::press_dismisses(
            POINT { x: 230, y: 60 },
            card,
            trigger
        ));
        assert!(!rail::press_dismisses(
            POINT { x: 210, y: 15 },
            card,
            trigger
        ));
        assert!(rail::press_dismisses(POINT { x: 10, y: 10 }, card, trigger));
        close(); // Shared Escape and outside-press callback.
        assert!(!open_on(bounds));
        assert_eq!(
            clicks_from(rx, Duration::from_secs(1)),
            [(0, Action::Single)]
        );
    }

    #[test]
    fn hiding_another_monitors_bar_keeps_the_drawer_open() {
        let monitor = |name: &str, left: i32| {
            let bounds = RECT {
                left,
                top: -32000,
                right: left + 1920,
                bottom: -30920,
            };
            crate::monitor::MonitorInfo {
                name: name.into(),
                bounds,
                work: bounds,
                dpi: 96,
                is_primary: false,
            }
        };
        let payload = crate::config::ConfigPayload {
            config: crate::config::MarginConfig::default(),
            user_css: String::new(),
            error: None,
            revision: 1,
            primary_edge: BarEdge::Top,
        };
        let (here, there) = (monitor("TRAY_HERE", -32000), monitor("TRAY_THERE", -30080));
        let here_bar = bar::create_bar_window(&here, BarEdge::Top, &payload).unwrap();
        let there_bar = bar::create_bar_window(&there, BarEdge::Top, &payload).unwrap();
        let view = Rc::new(RefCell::new(View {
            icons: None,
            epoch: 0,
            first_row: 0,
            rows: 1,
            footer_height: 24.0,
            hover: None,
        }));
        let (inputs, _rx) = mpsc::channel();
        let theme = Theme::from_config(&payload.config);
        let (window, dismiss) = rail::test_popover(
            here.bounds,
            here.bounds,
            Popup {
                view: view.clone(),
                theme,
                inputs,
            },
        );
        OPEN.with(|o| {
            *o.borrow_mut() = Some(Open {
                window,
                view,
                dismiss,
                anchor: ChipAnchor {
                    chip_rect: here.bounds,
                    edge: BarEdge::Top,
                    monitor_bounds: here.bounds,
                    dpi: 96,
                },
                material: theme.palette.material,
            })
        });
        bar::set_bar_shown(there_bar, false, 0);
        bar::hide_bar_window(there_bar);
        assert!(
            open_on(here.bounds),
            "the other monitor's bar closed the drawer"
        );
        bar::set_bar_shown(here_bar, false, 0);
        assert!(
            !open_on(here.bounds),
            "the drawer must close with its own bar"
        );
        bar::destroy_bar_window(here_bar);
        bar::destroy_bar_window(there_bar);
    }

    #[test]
    #[ignore = "requires a live Windows Explorer notification area"]
    fn live_explorer_dispatches_double_click_or_uia_fallback_to_fixture_icon() {
        use windows::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
        };
        use windows::Win32::UI::WindowsAndMessaging::*;
        const CALLBACK: u32 = WM_APP + 41;
        const LABEL: &str = "Margin double-click verification";
        thread_local! {
            static EVENTS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        }
        unsafe extern "system" fn fixture(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            if msg == CALLBACK {
                EVENTS.with(|events| events.borrow_mut().push(lp.0 as u32));
                return windows::Win32::Foundation::LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        struct Fixture(NOTIFYICONDATAW);
        impl Drop for Fixture {
            fn drop(&mut self) {
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &self.0);
                    let _ = DestroyWindow(self.0.hWnd);
                }
            }
        }
        let _apartment = ComApartment::enter().unwrap();
        let ui: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap() };
        let icon = unsafe {
            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
                .unwrap()
                .into();
            let class = w!("MarginTrayClickFixture");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(fixture),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                class,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                instance,
                None,
            )
            .unwrap();
            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: CALLBACK,
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap(),
                ..Default::default()
            };
            for (unit, utf16) in nid.szTip.iter_mut().zip(LABEL.encode_utf16()) {
                *unit = utf16;
            }
            let icon = Fixture(nid);
            assert!(Shell_NotifyIconW(NIM_ADD, &icon.0).as_bool());
            icon
        };
        let until = Instant::now() + Duration::from_secs(3);
        let target = loop {
            if let Some(target) = enumerate(&ui)
                .into_iter()
                .find(|target| target.label().contains(LABEL))
            {
                break target;
            }
            assert!(
                Instant::now() < until,
                "Explorer did not expose the fixture icon"
            );
            std::thread::sleep(Duration::from_millis(60));
        };
        let native = target.native_target().is_some();
        let (tx, rx) = mpsc::channel();
        let when = Instant::now();
        for delta in [Duration::ZERO, Duration::from_millis(90)] {
            tx.send(Msg::Input(Input::Left {
                item: (0, 0),
                when: when + delta,
            }))
            .unwrap();
        }
        drop(tx);
        for (index, action) in clicks_from(rx, Duration::from_millis(500)) {
            assert_eq!((index, action), (0, Action::Double));
            target.click(action).unwrap();
        }
        let expected = if native {
            vec![WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP]
        } else {
            vec![WM_LBUTTONDOWN, WM_LBUTTONUP]
        };
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, icon.0.hWnd, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            let events = EVENTS.with(|events| events.borrow().clone());
            if events
                .windows(expected.len())
                .any(|received| received == expected)
            {
                println!("Explorer fixture received {events:?}, native target={native}");
                return;
            }
            assert!(
                Instant::now() < until,
                "Explorer did not deliver {expected:?}, received {events:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "requires a live Windows Explorer notification area"]
    fn live_explorer_snapshot() {
        let _apartment = ComApartment::enter().unwrap();
        let ui: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap() };
        let targets = enumerate(&ui);
        let bitmaps = icon_bitmaps();
        let mut matched = 0;
        for target in &targets {
            let label = target.label();
            let bitmap = bitmap_for(&label, &bitmaps).is_some();
            matched += usize::from(bitmap);
            println!("{label}: bitmap={bitmap}");
        }
        println!("{} Explorer bitmaps, {matched} matched", bitmaps.len());
        assert!(!targets.is_empty());
        assert!(matched > 0);
    }
}
