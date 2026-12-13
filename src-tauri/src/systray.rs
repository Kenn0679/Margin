use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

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
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VK_A, VK_LWIN,
};
use windows::Win32::UI::Shell::{
    SHGetKnownFolderPath, Shell_NotifyIconGetRect, KF_FLAG_DONT_VERIFY, NOTIFYICONIDENTIFIER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, FindWindowW, GetClassNameW, PostMessageW, ShowWindowAsync,
    SW_HIDE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use crate::app::AppHandle;
use crate::rail::{ChipAnchor, DismissHooks};
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::ImageData;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, LayeredWindow, PointerEvent, WindowConfig, WindowCtx, WindowHandler,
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

pub(crate) fn paint_toggle(p: &Painter<'_>, theme: &Theme, rect: Rect) -> Result<()> {
    p.fill_rounded_rect(rect, 10.0, theme.palette.surface)?;
    p.stroke_rounded_rect(rect, 10.0, 1.0, theme.palette.line)?;
    let x = rect.x + rect.width / 2.0;
    let y = rect.y + rect.height / 2.0;
    let peak = Point::new(x, y - 2.5);
    p.draw_line(Point::new(x - 4.0, y + 1.5), peak, 1.4, theme.palette.ink)?;
    p.draw_line(peak, Point::new(x + 4.0, y + 1.5), 1.4, theme.palette.ink)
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
    p.fill_rounded_rect(panel, RADIUS, pal.surface)?;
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
        first_row: 0,
        footer_height: 42.0,
        hover: Some(2),
    };
    paint(p, theme, &view, None)
}

#[derive(Clone, Copy)]
struct Action {
    index: usize,
    right: bool,
}

struct Popup {
    view: Rc<RefCell<View>>,
    theme: Theme,
    actions: mpsc::Sender<Action>,
    generation: u64,
}

impl Popup {
    fn activate(&self, index: usize, right: bool) {
        let actions = self.actions.clone();
        let generation = self.generation;
        let _ = AppHandle.run_on_main_thread(move || {
            if is_current(generation) {
                close();
                let _ = actions.send(Action { index, right });
            }
        });
    }
}

impl WindowHandler for Popup {
    fn paint(
        &mut self,
        p: &mut Painter<'_>,
        hits: &mut HitMap,
        _: &mut WindowCtx<'_>,
    ) -> Result<()> {
        paint(p, &self.theme, &self.view.borrow(), Some(hits))
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let index = |id: u32| id.checked_sub(FIRST_ITEM_HIT).map(|i| i as usize);
        let hover = match event {
            PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => index(id),
            PointerEvent::HoverLeave { .. } => None,
            PointerEvent::Click { id, .. } => {
                if let Some(i) = index(id) {
                    self.activate(i, false);
                }
                return;
            }
            _ => return,
        };
        let mut view = self.view.borrow_mut();
        if view.hover != hover {
            view.hover = hover;
            ctx.request_redraw();
        }
    }

    fn on_context_menu(&mut self, mut pt: POINT, ctx: &mut WindowCtx<'_>) {
        if unsafe { ScreenToClient(ctx.hwnd, &mut pt) }.as_bool() {
            let pos = Point::new(ctx.dpi.px_to_dip(pt.x), ctx.dpi.px_to_dip(pt.y));
            if let Some(index) = self.view.borrow().icon_at(pos) {
                self.activate(index, true);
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
            view.first_row = next;
            view.hover = None;
            ctx.request_redraw();
        }
    }
}

struct Open {
    generation: u64,
    window: LayeredWindow,
    view: Rc<RefCell<View>>,
    dismiss: DismissHooks,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn is_current(generation: u64) -> bool {
    OPEN.with(|o| {
        o.borrow()
            .as_ref()
            .is_some_and(|op| op.generation == generation)
    })
}

pub(crate) fn close() {
    let prior = OPEN.with(|o| o.borrow_mut().take());
    drop(prior);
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
    rail::close();
    let Some(gfx) = crate::ui::surface::shared_graphics() else {
        return;
    };
    let generation = GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    let (tx, rx) = mpsc::channel();
    let view = Rc::new(RefCell::new(View {
        icons: None,
        first_row: 0,
        rows: 1,
        footer_height: 24.0,
        hover: None,
    }));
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
    let window = match LayeredWindow::create(
        gfx,
        cfg,
        Popup {
            view: view.clone(),
            theme,
            actions: tx,
            generation,
        },
    ) {
        Ok(window) => window,
        Err(error) => {
            logger::warn(format!("system tray: cannot open popover: {error}"));
            return;
        }
    };
    let dismiss = DismissHooks::new(rect, anchor.chip_rect, close);
    OPEN.with(|o| {
        *o.borrow_mut() = Some(Open {
            generation,
            window,
            view,
            dismiss,
        })
    });
    if let Err(error) = std::thread::Builder::new()
        .name("margin-tray-bridge".into())
        .spawn(move || run_bridge(generation, anchor, rx))
    {
        logger::warn(format!("system tray: cannot start bridge: {error}"));
        receive_icons(generation, anchor, Vec::new());
    }
}

fn receive_icons(generation: u64, anchor: ChipAnchor, icons: Vec<TrayIcon>) {
    OPEN.with(|o| {
        let open = o.borrow();
        let Some(op) = open.as_ref().filter(|op| op.generation == generation) else {
            return;
        };
        let size = {
            let mut view = op.view.borrow_mut();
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
            view.rows = icons
                .len()
                .div_ceil(COLUMNS)
                .clamp(1, room.clamp(1, MAX_VISIBLE_ROWS));
            view.footer_height = footer;
            view.icons = Some(icons);
            view.size()
        };
        let rect = place(anchor, size);
        op.dismiss.set_card_rect(rect);
        op.window.sync_bounds_dip(
            POINT {
                x: rect.left,
                y: rect.top,
            },
            size,
            anchor.dpi,
            true,
        );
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

struct Target {
    element: IUIAutomationElement,
    toolbar: Option<HWND>,
}

impl Target {
    fn click(&self, right: bool) -> Result<()> {
        unsafe {
            if let Some(toolbar) = self.toolbar {
                if !right && self.invoke().is_ok() {
                    return Ok(());
                }
                let r = self.element.CurrentBoundingRectangle()?;
                let mut pt = POINT {
                    x: r.left + (r.right - r.left) / 2,
                    y: r.top + (r.bottom - r.top) / 2,
                };
                if r.left >= r.right
                    || r.top >= r.bottom
                    || !ScreenToClient(toolbar, &mut pt).as_bool()
                {
                    return Err(windows::core::Error::from_win32());
                }
                let coord = LPARAM(((pt.x as u16 as u32) | ((pt.y as u16 as u32) << 16)) as isize);
                let (down, up, flag) = if right {
                    (WM_RBUTTONDOWN, WM_RBUTTONUP, 2)
                } else {
                    (WM_LBUTTONDOWN, WM_LBUTTONUP, 1)
                };
                PostMessageW(toolbar, down, WPARAM(flag), coord)?;
                PostMessageW(toolbar, up, WPARAM(0), coord)
            } else if right {
                self.element
                    .cast::<IUIAutomationElement3>()?
                    .ShowContextMenu()
            } else {
                self.invoke()
            }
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

fn run_bridge(generation: u64, anchor: ChipAnchor, actions: mpsc::Receiver<Action>) {
    let bridge = ComApartment::enter().and_then(|apartment| {
        let ui: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let targets = enumerate(&ui);
        let bitmaps = icon_bitmaps();
        let icons = targets
            .iter()
            .map(|target| {
                let label = target.label();
                let bitmap = bitmap_for(&label, &bitmaps);
                TrayIcon { label, bitmap }
            })
            .collect();
        Ok((apartment, targets, icons))
    });
    let (apartment, targets, icons) = match bridge {
        Ok(value) => value,
        Err(error) => {
            logger::warn(format!("system tray: Explorer bridge unavailable: {error}"));
            let _ =
                AppHandle.run_on_main_thread(move || receive_icons(generation, anchor, Vec::new()));
            return;
        }
    };
    let _ = AppHandle.run_on_main_thread(move || receive_icons(generation, anchor, icons));
    if let Ok(action) = actions.recv() {
        if let Some(target) = targets.get(action.index) {
            if let Err(error) = target.click(action.right) {
                logger::warn(format!(
                    "system tray: Explorer rejected tray action: {error}"
                ));
            }
        }
    }
    drop(targets);
    drop(apartment);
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
    let promoted = bridge_host(taskbar)
        .and_then(|hwnd| descendants(ui, hwnd).ok())
        .unwrap_or_default();
    let overflow = {
        // The XAML host is lazy. Invoke its own chevron by HWND even when Shell_TrayWnd is hidden.
        // Only dismiss the native overflow if Margin opened it.
        let _query = OVERFLOW_QUERY.lock().unwrap_or_else(|p| p.into_inner());
        overflow_host().or_else(|| open_overflow(ui, &promoted))
    };
    let hidden = overflow
        .and_then(bridge_host)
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
            bitmap: Arc::new(bitmap),
        });
    }
    icons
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
