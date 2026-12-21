//! Unpackaged Windows toast polling. All WinRT objects stay in the worker's STA.
use std::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{Error, HRESULT, Interface, Result, RuntimeType};
use windows::ApplicationModel::AppDisplayInfo;
use windows::Foundation::{AsyncStatus, IAsyncInfo, IAsyncOperation, Size};
use windows::Storage::Streams::{Buffer, DataReader, InputStreamOptions};
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus as Access};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
};

use crate::notification_feed::{self, Entry, Feed, Key, Options, TICKS_PER_SECOND};
use crate::ui::surface::ImageData;

const POLL: Duration = Duration::from_millis(1500);
const CANCELLED: HRESULT = HRESULT(0x800704c7_u32 as i32);
const TIMED_OUT: HRESULT = HRESULT(0x800705b4_u32 as i32);
const NOT_IMPLEMENTED: HRESULT = HRESULT(0x80004001_u32 as i32);
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Status {
    #[default]
    Loading,
    Ready,
    PermissionNeeded { denied: bool },
    Unavailable,
    Error,
}

fn permission_status(value: Access) -> Status {
    match value {
        Access::Allowed => Status::Ready,
        Access::Denied => Status::PermissionNeeded { denied: true },
        Access::Unspecified => Status::PermissionNeeded { denied: false },
        _ => Status::Unavailable,
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Command {
    RequestAccess,
    Refresh,
    Dismiss(Key),
    Clear,
}

#[derive(Default)]
pub struct View {
    pub status: Status,
    pub feed: Feed,
    pub arrival: Option<Key>,
    blocked_arrivals: usize,
    pub action_failed: bool,
    options: Options,
    icons: HashMap<String, Arc<ImageData>>,
}

impl View {
    pub(crate) fn icon(&self, entry: &Entry) -> Option<&ImageData> {
        self.icons.get(&entry.app_id).map(Arc::as_ref)
    }
}

struct Wake {
    // Win32 event handles may be signalled by any thread. Exactly one owner closes this handle.
    handle: usize,
    stop: AtomicBool,
}

impl Wake {
    fn new() -> Result<Self> {
        let handle = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Self { handle: handle.0 as usize, stop: AtomicBool::new(false) })
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.handle as *mut _)
    }

    fn signal(&self) {
        let _ = unsafe { SetEvent(self.handle()) };
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn wait(&self, duration: Duration) {
        let timeout = duration.as_millis().min(u32::MAX as u128 - 1) as u32;
        unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[self.handle()]), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle()) };
    }
}

pub struct Worker {
    wake: Arc<Wake>,
    commands: Sender<Message>,
    view: Arc<Mutex<View>>,
    join: Option<JoinHandle<()>>,
}

enum Message {
    Command(Command),
    Options(Options),
}

fn guard(view: &Mutex<View>) -> MutexGuard<'_, View> {
    view.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Worker {
    /// Call only while Notifications is enabled. The callback signals the UI without
    /// transferring notification text into the dispatcher queue.
    pub fn start(options: Options, notify: impl Fn() + Send + 'static) -> Option<Self> {
        Self::spawn(options, notify, WindowsBackend::new)
    }

    fn spawn<B>(
        options: Options,
        notify: impl Fn() + Send + 'static,
        backend: impl FnOnce() -> Result<B> + Send + 'static,
    ) -> Option<Self>
    where
        B: Backend + 'static,
    {
        let wake = Arc::new(Wake::new().ok()?);
        let (commands, messages) = mpsc::channel();
        let view = Arc::new(Mutex::new(View { options: options.clone(), ..View::default() }));
        let worker_wake = Arc::clone(&wake);
        let worker_view = Arc::clone(&view);
        let join = thread::Builder::new().name("margin-notifications".into()).spawn(move || {
            if let Ok(backend) = backend() {
                run(backend, options, &worker_wake, messages, &worker_view, &notify);
            } else {
                change(&worker_view, &worker_wake, &notify, |view| view.status = Status::Unavailable);
            }
        }).ok()?;
        Some(Self { wake, commands, view, join: Some(join) })
    }

    fn send(&self, message: Message) {
        if self.commands.send(message).is_ok() {
            self.wake.signal();
        }
    }

    pub fn command(&self, command: Command) {
        self.send(Message::Command(command));
    }

    pub fn options(&self, options: Options) {
        // Drop newly blocked content immediately, even if a WinRT operation is still finishing.
        let mut view = guard(&self.view);
        view.feed.apply_options(&options);
        view.icons.retain(|app_id, _| options.allows(app_id));
        view.arrival = None;
        options.clone_into(&mut view.options);
        drop(view);
        self.send(Message::Options(options));
    }

    pub fn inspect<T>(&self, read: impl FnOnce(&View) -> T) -> T {
        read(&guard(&self.view))
    }

    pub fn mark_read(&self, id: u32) {
        guard(&self.view).feed.mark_read(id);
    }

    pub(crate) fn take_toast_events(&self) -> (Option<Key>, usize) {
        let mut view = guard(&self.view);
        (view.arrival.take(), std::mem::take(&mut view.blocked_arrivals))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.wake.stop.store(true, Ordering::Release);
        *guard(&self.view) = View::default();
        self.wake.signal();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

trait Backend {
    type Item;
    fn access(&mut self) -> Result<Access>;
    fn request(&mut self, wake: &Wake) -> Result<Access>;
    fn list(&mut self, wake: &Wake) -> Result<Vec<(Key, Self::Item)>>;
    fn entry(&mut self, key: Key, item: Self::Item, options: &Options, wake: &Wake) -> Option<Entry>;
    fn dismiss(&mut self, key: Key) -> Result<()>;
    fn clear(&mut self) -> Result<()>;
    fn icon(&self, _app_id: &str) -> Option<Arc<ImageData>> { None }
    fn forget_icons(&mut self) {}
}

fn change(view: &Mutex<View>, wake: &Wake, notify: &impl Fn(), update: impl FnOnce(&mut View)) {
    let mut view = guard(view);
    if wake.stopped() {
        return;
    }
    update(&mut view);
    drop(view);
    notify();
}

fn status_only(view: &Mutex<View>, wake: &Wake, notify: &impl Fn(), status: Status) {
    if guard(view).status != status {
        change(view, wake, notify, |view| {
            view.status = status;
            view.feed = Feed::default();
            view.icons.clear();
            view.arrival = None;
            view.blocked_arrivals = 0;
            view.action_failed = false;
        });
    }
}

fn error_status(error: &Error) -> Status {
    if error.code() == TIMED_OUT {
        Status::Error
    } else {
        Status::Unavailable
    }
}

fn run<B: Backend>(
    mut backend: B,
    mut options: Options,
    wake: &Wake,
    messages: Receiver<Message>,
    view: &Mutex<View>,
    notify: &impl Fn(),
) {
    let mut fingerprint = None::<Vec<Key>>;
    let mut due = Instant::now();
    loop {
        if wake.stopped() {
            break;
        }
        match messages.try_recv() {
            Ok(Message::Options(updated)) => {
                options = updated;
                fingerprint = None;
                due = Instant::now();
            }
            Ok(Message::Command(Command::Refresh)) => due = Instant::now(),
            Ok(Message::Command(Command::RequestAccess)) => {
                if backend.access().ok() == Some(Access::Unspecified) {
                    let result = backend.request(wake);
                    match result {
                        Ok(Access::Allowed) => status_only(view, wake, notify, Status::Loading),
                        Ok(access) => status_only(view, wake, notify, permission_status(access)),
                        Err(error) => status_only(view, wake, notify, error_status(&error)),
                    }
                }
                due = Instant::now();
            }
            Ok(Message::Command(command @ (Command::Dismiss(_) | Command::Clear))) => {
                if backend.access().ok() == Some(Access::Allowed) {
                    let result = match command {
                        Command::Dismiss(key) => backend.dismiss(key),
                        Command::Clear => backend.clear(),
                        _ => unreachable!(),
                    };
                    change(view, wake, notify, |view| view.action_failed = result.is_err());
                }
                due = Instant::now();
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => break,
        }
        if wake.stopped() {
            break;
        }
        let now = Instant::now();
        if now < due {
            wake.wait(due - now);
            continue;
        }
        let status = backend.access().map(permission_status).unwrap_or(Status::Unavailable);
        if status != Status::Ready {
            backend.forget_icons();
            fingerprint = None;
            status_only(view, wake, notify, status);
        } else {
            match backend.list(wake) {
                Ok(mut items) => {
                    items.sort_unstable_by_key(|(key, _)| std::cmp::Reverse(*key));
                    let mut ids = std::collections::HashSet::new();
                    items.retain(|(key, _)| ids.insert(key.id));
                    let keys: Vec<_> = items.iter().map(|(key, _)| *key).collect();
                    // A permission change can race a successful, empty WinRT snapshot.
                    let current = backend.access().map(permission_status).unwrap_or(Status::Unavailable);
                    if current != Status::Ready {
                        backend.forget_icons();
                        fingerprint = None;
                        status_only(view, wake, notify, current);
                    } else if fingerprint.as_ref() != Some(&keys) {
                        let mut blocked_arrivals = 0;
                        let entries: Vec<_> = items.into_iter().filter_map(|(key, item)| {
                            let entry = backend.entry(key, item, &options, wake);
                            if entry.is_none() && fingerprint.as_ref().is_some_and(|previous| !previous.contains(&key)) {
                                blocked_arrivals += 1;
                            }
                            entry
                        }).take(options.limit()).collect();
                        match backend.access().map(permission_status) {
                            Ok(Status::Ready) => {
                                let mut icons: HashMap<_, _> = entries.iter().filter_map(|entry| {
                                    backend.icon(&entry.app_id).map(|icon| (entry.app_id.clone(), icon))
                                }).collect();
                                change(view, wake, notify, |view| {
                                    let arrival = view.feed.replace(entries, &view.options);
                                    icons.retain(|app_id, _| view.options.allows(app_id));
                                    view.icons = icons;
                                    view.status = Status::Ready;
                                    view.blocked_arrivals = view.blocked_arrivals.saturating_add(blocked_arrivals);
                                    view.arrival = fingerprint.as_ref().and_then(|previous| {
                                        let key = view.feed.entries().iter().find(|entry| Some(entry.id) == arrival)?.key();
                                        (!previous.contains(&key)).then_some(key)
                                    });
                                });
                                fingerprint = Some(keys);
                            }
                            status => {
                                backend.forget_icons();
                                fingerprint = None;
                                status_only(view, wake, notify, status.unwrap_or(Status::Unavailable));
                            }
                        }
                    }
                }
                Err(error) => {
                    backend.forget_icons();
                    fingerprint = None;
                    let status = match backend.access().map(permission_status) {
                        Ok(status) if status != Status::Ready => status,
                        _ => error_status(&error),
                    };
                    status_only(view, wake, notify, status);
                }
            }
        }
        let done = Instant::now();
        due = if done < now + POLL { now + POLL } else { done + POLL };
    }
}

struct Apartment;

impl Apartment {
    fn new() -> Result<Self> {
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

struct WindowsBackend {
    listener: UserNotificationListener,
    toast_binding: windows::core::HSTRING,
    icons: HashMap<String, Option<Arc<ImageData>>>,
    icon_deadline: Instant,
    _sta: Apartment,
}

impl WindowsBackend {
    fn new() -> Result<Self> {
        if crate::ui::comp_window::os_build_number().is_none_or(|build| build < 17763) {
            return Err(Error::from_hresult(NOT_IMPLEMENTED));
        }
        let sta = Apartment::new()?;
        Ok(Self {
            listener: UserNotificationListener::Current()?,
            toast_binding: KnownNotificationBindings::ToastGeneric()?,
            icons: HashMap::new(),
            icon_deadline: Instant::now(),
            _sta: sta,
        })
    }

    fn cache_icon(&mut self, app_id: &str, display: &AppDisplayInfo, wake: &Wake) {
        if app_id.is_empty() || self.icons.contains_key(app_id) || Instant::now() >= self.icon_deadline {
            return;
        }
        let image = self.read_icon(display, wake).map(Arc::new);
        if self.icons.len() == notification_feed::MAX_ENTRIES {
            self.icons.clear();
        }
        self.icons.insert(app_id.to_owned(), image);
    }

    fn read_icon(&self, display: &AppDisplayInfo, wake: &Wake) -> Option<ImageData> {
        let reference = display.GetLogo(Size { Width: 48.0, Height: 48.0 }).ok()?;
        let remaining = || self.icon_deadline.saturating_duration_since(Instant::now());
        let stream = complete(reference.OpenReadAsync().ok()?, wake, remaining()).ok()?;
        let bytes = u32::try_from(stream.Size().ok()?).ok()?;
        if !(1..=65_536).contains(&bytes) { return None; }
        let buffer = Buffer::Create(bytes).ok()?;
        let read = stream.ReadAsync(&buffer, bytes, InputStreamOptions::None).ok()?;
        wait_operation(&read.cast().ok()?, wake, remaining()).ok()?;
        let buffer = read.GetResults().ok()?;
        let mut bytes = vec![0; buffer.Length().ok()? as usize];
        DataReader::FromBuffer(&buffer).ok()?.ReadBytes(&mut bytes).ok()?;
        let factory: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()? };
        crate::media::decode_cover_art_bounded(&bytes, &factory)
            .filter(|image| image.width <= 64 && image.height <= 64)
    }
}

fn complete<T: RuntimeType>(op: IAsyncOperation<T>, wake: &Wake, timeout: Duration) -> Result<T> {
    wait_operation(&op.cast()?, wake, timeout)?;
    op.GetResults()
}

fn wait_operation(op: &IAsyncInfo, wake: &Wake, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if wake.stopped() || Instant::now() >= deadline {
            let _ = op.Cancel();
            return Err(Error::from_hresult(if wake.stopped() { CANCELLED } else { TIMED_OUT }));
        }
        if op.Status()? != AsyncStatus::Started {
            return Ok(());
        }
        // Active WinRT operations need the STA's message pump. Idle scheduling uses
        // a separate, interruptible event wait at the 1.5-second deadline.
        wake.wait(Duration::from_millis(20));
    }
}

fn notification_key(item: &UserNotification) -> Result<Key> {
    Ok(Key {
        id: item.Id()?,
        created: item.CreationTime()?.UniversalTime.saturating_sub(FILETIME_UNIX_EPOCH),
    })
}

impl Backend for WindowsBackend {
    type Item = UserNotification;

    fn access(&mut self) -> Result<Access> {
        self.listener.GetAccessStatus()
    }

    fn request(&mut self, wake: &Wake) -> Result<Access> {
        complete(self.listener.RequestAccessAsync()?, wake, Duration::from_secs(120))
    }

    fn list(&mut self, wake: &Wake) -> Result<Vec<(Key, Self::Item)>> {
        let list = complete(
            self.listener.GetNotificationsAsync(NotificationKinds::Toast)?, wake, Duration::from_secs(5)
        )?;
        self.icon_deadline = Instant::now() + Duration::from_millis(320);
        let mut items = Vec::new();
        for index in 0..list.Size()? {
            if wake.stopped() {
                return Err(Error::from_hresult(CANCELLED));
            }
            // An individual notification can disappear while the WinRT view is read.
            if let Ok(item) = list.GetAt(index) {
                if let Ok(key) = notification_key(&item) {
                    items.push((key, item));
                }
            }
        }
        Ok(items)
    }

    fn entry(&mut self, key: Key, item: Self::Item, options: &Options, wake: &Wake) -> Option<Entry> {
        if wake.stopped() {
            return None;
        }
        let info = item.AppInfo().ok();
        let app_id = info.as_ref().and_then(|info| info.AppUserModelId().ok())
            .map(|id| id.to_string_lossy()).unwrap_or_default();
        if !options.allows(&app_id) {
            return None;
        }
        let display = info.and_then(|info| info.DisplayInfo().ok());
        if let Some(display) = &display { self.cache_icon(&app_id, display, wake); }
        let name = display.and_then(|info| info.DisplayName().ok()).map(|name| name.to_string_lossy());
        let mut title = String::new();
        let mut body = String::new();
        if let Ok(visual) = item.Notification().and_then(|notification| notification.Visual()) {
            let binding = visual.GetBinding(&self.toast_binding).or_else(|_| visual.Bindings()?.GetAt(0));
            if let Ok(text) = binding.and_then(|binding| binding.GetTextElements()) {
                for index in 0..text.Size().unwrap_or(0).min(24) {
                    let Ok(part) = text.GetAt(index).and_then(|part| part.Text()) else { continue };
                    if index == 0 {
                        title = notification_feed::clean_text(&part.to_string_lossy(), 256, false);
                    } else if body.len() < 16_384 {
                        if !body.is_empty() { body.push('\n'); }
                        body.push_str(&notification_feed::clean_text(&part.to_string_lossy(), 4096, true));
                    }
                }
            }
        }
        Some(Entry::new(key.id, app_id, name.as_deref().unwrap_or("Windows"), &title, &body, key.created))
    }

    fn dismiss(&mut self, key: Key) -> Result<()> {
        if notification_key(&self.listener.GetNotification(key.id)?)? == key {
            self.listener.RemoveNotification(key.id)?;
        }
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        self.listener.ClearNotifications()
    }

    fn icon(&self, app_id: &str) -> Option<Arc<ImageData>> {
        self.icons.get(app_id).and_then(Clone::clone)
    }

    fn forget_icons(&mut self) {
        self.icons.clear();
    }
}

pub fn now_seconds() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

pub fn relative_time(entry: &Entry, now: i64) -> String {
    notification_feed::relative_time(entry.created / TICKS_PER_SECOND, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI32;

    type Trace = Arc<Mutex<Vec<(&'static str, thread::ThreadId)>>>;

    struct Fake {
        trace: Trace,
        access: Arc<AtomicI32>,
    }

    impl Fake {
        fn trace(&self, operation: &'static str) {
            self.trace.lock().unwrap().push((operation, thread::current().id()));
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) { self.trace("drop"); }
    }

    impl Backend for Fake {
        type Item = ();
        fn access(&mut self) -> Result<Access> {
            self.trace("access");
            Ok(Access(self.access.load(Ordering::Acquire)))
        }
        fn request(&mut self, _: &Wake) -> Result<Access> {
            self.trace("request");
            self.access.store(Access::Allowed.0, Ordering::Release);
            Ok(Access::Allowed)
        }
        fn list(&mut self, _: &Wake) -> Result<Vec<(Key, Self::Item)>> {
            self.trace("list");
            Ok(vec![(Key { id: 1, created: 2 }, ())])
        }
        fn entry(&mut self, key: Key, _: (), _: &Options, _: &Wake) -> Option<Entry> {
            self.trace("entry");
            Some(Entry::new(key.id, "App".into(), "Example", "Title", "Body", key.created))
        }
        fn dismiss(&mut self, _: Key) -> Result<()> { self.trace("dismiss"); Ok(()) }
        fn clear(&mut self) -> Result<()> { self.trace("clear"); Ok(()) }
    }

    fn wait_for(test: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !test() {
            assert!(Instant::now() < deadline, "worker never reached the expected state");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn maps_platform_access_and_unavailable() {
        assert_eq!(permission_status(Access::Unspecified), Status::PermissionNeeded { denied: false });
        assert_eq!(permission_status(Access::Denied), Status::PermissionNeeded { denied: true });
        assert_eq!(permission_status(Access::Allowed), Status::Ready);
        assert_eq!(permission_status(Access(99)), Status::Unavailable);
        assert_eq!(error_status(&Error::from_hresult(HRESULT(0x80070005_u32 as i32))), Status::Unavailable);
        assert_eq!(error_status(&Error::from_hresult(TIMED_OUT)), Status::Error);
    }

    #[test]
    fn worker_owns_all_commands_reuses_fingerprint_and_clears_on_revocation() {
        let trace = Arc::new(Mutex::new(Vec::new()));
        let access = Arc::new(AtomicI32::new(Access::Unspecified.0));
        let worker_trace = Arc::clone(&trace);
        let worker_access = Arc::clone(&access);
        let worker = Worker::spawn(Options::default(), || {}, move || {
            let fake = Fake { trace: worker_trace, access: worker_access };
            fake.trace("create");
            Ok(fake)
        }).unwrap();
        wait_for(|| worker.inspect(|view| view.status == Status::PermissionNeeded { denied: false }));
        worker.command(Command::RequestAccess);
        wait_for(|| worker.inspect(|view| view.status == Status::Ready && view.feed.entries().len() == 1));
        assert_eq!(worker.take_toast_events(), (None, 0));
        worker.command(Command::Dismiss(Key { id: 1, created: 2 }));
        worker.command(Command::Clear);
        wait_for(|| trace.lock().unwrap().iter().filter(|(op, _)| *op == "list").count() >= 3);
        assert_eq!(trace.lock().unwrap().iter().filter(|(op, _)| *op == "entry").count(), 1);
        access.store(Access::Denied.0, Ordering::Release);
        worker.command(Command::Refresh);
        wait_for(|| worker.inspect(|view| view.status == Status::PermissionNeeded { denied: true }
            && view.feed.entries().is_empty()));
        drop(worker);
        let operations = trace.lock().unwrap();
        let owner = operations.first().unwrap().1;
        assert_ne!(owner, thread::current().id());
        assert!(operations.iter().all(|(_, thread)| *thread == owner));
        for op in ["create", "request", "dismiss", "clear", "drop"] {
            assert!(operations.iter().any(|(actual, _)| *actual == op));
        }
        assert_eq!(operations.last().unwrap().0, "drop");
    }
}
