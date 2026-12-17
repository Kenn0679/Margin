//! On-demand snapshots of the wallpaper swap chain, shared with the glass device.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use windows::core::{Interface, Result, HRESULT};
use windows::Win32::Foundation::{E_FAIL, HANDLE, LUID, RECT, S_OK, WAIT_ABANDONED, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIKeyedMutex, IDXGIResource};

type Bounds = [i32; 4];
static FEEDS: Mutex<BTreeMap<Bounds, Weak<Feed>>> = Mutex::new(BTreeMap::new());
static SERIAL: AtomicU64 = AtomicU64::new(0);
const DEMAND_TTL: Duration = Duration::from_secs(1);
const ABANDONED: HRESULT = HRESULT::from_win32(WAIT_ABANDONED.0);

fn bounds_key(rect: RECT) -> Bounds {
    [rect.left, rect.top, rect.right, rect.bottom]
}

pub(crate) fn adapter_luid(device: &ID3D11Device) -> Result<LUID> {
    let dxgi: IDXGIDevice = device.cast()?;
    Ok(unsafe { dxgi.GetAdapter()?.GetDesc()? }.AdapterLuid)
}

pub(crate) struct TextureLock<'a>(&'a IDXGIKeyedMutex);

impl<'a> TextureLock<'a> {
    pub(crate) fn acquire(mutex: &'a IDXGIKeyedMutex) -> Result<Option<Self>> {
        // The projected Result<()> loses WAIT_TIMEOUT and WAIT_ABANDONED, which are nonnegative.
        let status = unsafe { (mutex.vtable().AcquireSync)(mutex.as_raw(), 0, 0) };
        match status {
            S_OK => Ok(Some(Self(mutex))),
            status if status.0 == WAIT_TIMEOUT.0 as i32 => Ok(None),
            status if status.0 == WAIT_ABANDONED.0 as i32 => Err(ABANDONED.into()),
            status => Err(if status.is_err() { status } else { E_FAIL }.into()),
        }
    }
}

impl Drop for TextureLock<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.0.ReleaseSync(0) };
    }
}

pub(crate) struct Frame {
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
    // A legacy DXGI handle belongs to the shared allocation, not to CloseHandle.
    handle: usize,
    serial: AtomicU64,
}

impl Frame {
    fn new(device: &ID3D11Device, source: &ID3D11Texture2D) -> Result<Self> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };
        desc.BindFlags = (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32;
        desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0 as u32;
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.ok_or(E_FAIL)?;
        let resource: IDXGIResource = texture.cast()?;
        let handle = unsafe { resource.GetSharedHandle()? }.0 as usize;
        Ok(Self { mutex: texture.cast()?, texture, handle, serial: AtomicU64::new(0) })
    }

    pub(crate) fn open(&self, device: &ID3D11Device) -> Result<ID3D11Texture2D> {
        let mut texture = None;
        unsafe { device.OpenSharedResource(HANDLE(self.handle as *mut _), &mut texture)? };
        texture.ok_or_else(|| E_FAIL.into())
    }

    pub(crate) fn serial(&self) -> u64 {
        self.serial.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct State {
    consumers: usize,
    deadline: Option<Instant>,
    generation: u64,
    frame: Option<Arc<Frame>>,
}

impl State {
    fn wanted(&self, now: Instant) -> bool {
        self.consumers != 0 && self.deadline.is_some_and(|deadline| now < deadline)
    }

    fn reset(&mut self) {
        self.deadline = None;
        self.frame = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

struct Feed {
    adapter: LUID,
    state: Mutex<State>,
}

impl Feed {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}

pub(crate) fn invalidate() {
    let feeds = FEEDS.lock().unwrap_or_else(|poison| poison.into_inner());
    for feed in feeds.values().filter_map(Weak::upgrade) {
        feed.state().reset();
    }
}

pub(super) struct Publisher {
    bounds: Bounds,
    feed: Arc<Feed>,
}

impl Publisher {
    pub(super) fn new(rect: RECT, adapter: LUID) -> Self {
        let bounds = bounds_key(rect);
        let feed = Arc::new(Feed { adapter, state: Mutex::default() });
        FEEDS.lock().unwrap_or_else(|poison| poison.into_inner())
            .insert(bounds, Arc::downgrade(&feed));
        Self { bounds, feed }
    }

    pub(super) fn clear(&self) {
        self.feed.state().reset();
    }

    pub(super) fn publish(
        &self, device: &ID3D11Device, context: &ID3D11DeviceContext, source: &ID3D11Texture2D,
    ) -> Result<()> {
        let (generation, previous) = {
            let mut state = self.feed.state();
            if !state.wanted(Instant::now()) {
                if state.frame.is_some() {
                    state.reset();
                }
                return Ok(());
            }
            (state.generation, state.frame.clone())
        };
        let frame = match previous {
            Some(frame) => frame,
            None => Arc::new(Frame::new(device, source)?),
        };
        let lock = match TextureLock::acquire(&frame.mutex) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Ok(()),
            Err(error) if error.code() == ABANDONED => {
                self.clear();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        unsafe {
            context.CopyResource(&frame.texture, source);
            context.Flush();
            device.GetDeviceRemovedReason()?;
        }
        frame.serial.store(SERIAL.fetch_add(1, Ordering::Relaxed).wrapping_add(1), Ordering::Release);
        drop(lock);
        let mut state = self.feed.state();
        if state.generation == generation && state.wanted(Instant::now()) {
            state.frame = Some(frame);
        }
        Ok(())
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.clear();
        let mut feeds = FEEDS.lock().unwrap_or_else(|poison| poison.into_inner());
        if feeds.get(&self.bounds).is_some_and(|feed| feed.as_ptr() == Arc::as_ptr(&self.feed)) {
            feeds.remove(&self.bounds);
        }
    }
}

#[derive(Default)]
pub(crate) struct Subscriber(Option<Arc<Feed>>);

impl Subscriber {
    pub(crate) fn sample(&mut self, rect: RECT, adapter: LUID) -> Option<Arc<Frame>> {
        let feed = FEEDS.lock().unwrap_or_else(|poison| poison.into_inner())
            .get(&bounds_key(rect)).and_then(Weak::upgrade)
            .filter(|feed| feed.adapter == adapter);
        let unchanged = match (&self.0, &feed) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            self.detach();
            if let Some(feed) = &feed {
                feed.state().consumers += 1;
            }
            self.0 = feed;
        }
        let mut state = self.0.as_ref()?.state();
        let now = Instant::now();
        if state.frame.is_some() && !state.wanted(now) {
            state.reset();
        }
        state.deadline = Some(now + DEMAND_TTL);
        state.frame.clone()
    }

    pub(crate) fn discard(&self, frame: &Arc<Frame>) {
        if let Some(feed) = &self.0 {
            let mut state = feed.state();
            if state.frame.as_ref().is_some_and(|current| Arc::ptr_eq(current, frame)) {
                state.reset();
            }
        }
    }

    fn detach(&mut self) {
        if let Some(feed) = self.0.take() {
            let mut state = feed.state();
            state.consumers -= 1;
            if state.consumers == 0 {
                state.reset();
            }
        }
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        self.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demand_expires_and_requires_a_consumer() {
        let now = Instant::now();
        let mut state = State { consumers: 1, deadline: Some(now + DEMAND_TTL), ..Default::default() };
        assert!(state.wanted(now));
        assert!(!state.wanted(now + DEMAND_TTL));
        state.reset();
        assert!(!state.wanted(now));
        assert_eq!(state.generation, 1);
        state.deadline = Some(now + DEMAND_TTL);
        state.consumers = 0;
        assert!(!state.wanted(now));
    }
}
