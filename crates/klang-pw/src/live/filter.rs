//! Real-time `pw_filter` DSP inserts for Klang-managed virtual sinks and sources.
//!
//! `pipewire-rs` 0.10 has no safe `pw_filter` wrapper, so this module is `klang-pw`'s single
//! narrow FFI surface (see `.agents/rust-conventions.md`).
//!
//! WirePlumber only routes to adapter nodes with a negotiable format, so each virtual node stays
//! a null-audio-sink adapter and gets one hidden insert: a `pw_filter` with no `media.class`
//! (WirePlumber ignores it), one input and one output DSP port per channel, and a `process`
//! callback on PipeWire's real-time data thread (`PW_FILTER_FLAG_RT_PROCESS`) that
//!
//! 1. copies each input port's samples to the matching output port, then
//! 2. runs the attached [`AudioProcessor`] in place on the output buffers.
//!
//! With no processor attached the insert is a plain pass-through. `view` folds it into its
//! virtual node for callers.
//!
//! # Threads and ownership
//!
//! [`LiveFilter`] lives on the PipeWire main-loop thread and owns the filter. State touched by
//! the callbacks is split into two cells so the threads never alias: [`RtState`] is used only by
//! `process` on the data thread, [`CtlState`] only by `state_changed` on the main loop. New
//! processors reach the data thread through a lock-free `rtrb` ring; the processor they replace
//! is sent back through a second ring and dropped on the main loop, so the real-time thread
//! never allocates or frees.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use pipewire as pw;
use pw::core::CoreRc;
use pw::properties::properties;
use pw::spa::sys as spa_sys;
use pw::sys as pw_sys;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::AudioProcessor;
use crate::MANAGED_PROPERTY;
use crate::model::{NodeId, VirtualNodeSpec, channel_labels};

/// A processor handed to (or returned from) the real-time thread; `None` detaches.
type Slot = Option<Box<dyn AudioProcessor>>;

/// Maximum number of planar channels handled on the stack in `on_process`.
const MAX_FILTER_CHANNELS: usize = 8;
/// Scratch length for the right channel of mono nodes; also the largest chunk handed to a
/// processor in one call.
const SCRATCH_FRAMES: usize = 8_192;
/// Pending processor swaps (main loop to data thread).
const TO_RT_CAPACITY: usize = 4;
/// Replaced processors awaiting drop (data thread to main loop).
const FROM_RT_CAPACITY: usize = 8;

/// Shared wait-free xrun counter deduplicating `spa_io_clock.xrun` across all filters on the
/// same PipeWire graph clock.
#[derive(Debug)]
pub(super) struct XrunTracker {
    total: AtomicU64,
    high_water: AtomicU64,
}

impl XrunTracker {
    const UNINITIALIZED: u64 = u64::MAX;

    pub(super) const fn new() -> Self {
        Self {
            total: AtomicU64::new(0),
            high_water: AtomicU64::new(Self::UNINITIALIZED),
        }
    }

    /// Records the latest observed `spa_io_clock.xrun` value on the RT thread (wait-free CAS).
    #[inline]
    pub(super) fn record(&self, clock_xrun: u64) {
        let mut prev = self.high_water.load(Ordering::Relaxed);
        loop {
            if prev == Self::UNINITIALIZED {
                match self.high_water.compare_exchange_weak(
                    prev,
                    clock_xrun,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => prev = actual,
                }
            } else if clock_xrun <= prev {
                return;
            } else {
                match self.high_water.compare_exchange_weak(
                    prev,
                    clock_xrun,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        self.total.fetch_add(clock_xrun - prev, Ordering::Relaxed);
                        return;
                    }
                    Err(actual) => prev = actual,
                }
            }
        }
    }

    pub(super) fn count(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }
}

/// State used only by the `process` callback on PipeWire's data thread.
struct RtState {
    channels: usize,
    passive_tap: bool,
    inputs: [*mut c_void; MAX_FILTER_CHANNELS],
    outputs: [*mut c_void; MAX_FILTER_CHANNELS],
    incoming: Consumer<Slot>,
    retired: Producer<Slot>,
    current: Slot,
    scratch: Box<[f32]>,
    xruns: Arc<XrunTracker>,
    observed_rate: Arc<AtomicU32>,
}

/// One-shot notifications fired by `state_changed` on the main-loop thread.
struct CtlState {
    filter: *mut pw_sys::pw_filter,
    on_ready: Option<Box<dyn FnOnce(NodeId)>>,
    on_error: Option<Box<dyn FnOnce(String)>>,
}

/// Callback user data: disjoint per-thread cells (see the module docs).
struct Shared {
    rt: UnsafeCell<RtState>,
    ctl: UnsafeCell<CtlState>,
}

/// An owned, connected `pw_filter` node. Dropping it destroys the filter.
pub(super) struct LiveFilter {
    raw: NonNull<pw_sys::pw_filter>,
    to_rt: Producer<Slot>,
    from_rt: Consumer<Slot>,
    // Raw heap allocations owned by `LiveFilter` and reclaimed via `Box::from_raw` in `Drop`
    // after `pw_filter_destroy`, so moving `LiveFilter` or taking `&mut self` never invalidates
    // the pointers held by PipeWire.
    hook: NonNull<spa_sys::spa_hook>,
    shared: NonNull<Shared>,
}

impl fmt::Debug for LiveFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveFilter")
            .field("raw", &self.raw)
            .finish_non_exhaustive()
    }
}

static FILTER_EVENTS: pw_sys::pw_filter_events = pw_sys::pw_filter_events {
    version: pw_sys::PW_VERSION_FILTER_EVENTS,
    destroy: None,
    state_changed: Some(on_state_changed),
    io_changed: None,
    param_changed: None,
    add_buffer: None,
    remove_buffer: None,
    process: Some(on_process),
    drained: None,
    command: None,
};

#[expect(
    unsafe_code,
    reason = "pipewire-rs has no safe pw_filter wrapper; create, ports, listener, connect are FFI"
)]
impl LiveFilter {
    /// Creates and connects the insert filter for the virtual node described by `spec`.
    ///
    /// `on_ready` fires once on the main loop with the filter's global node ID when PipeWire has
    /// registered it; `on_error` fires instead if the filter fails first.
    pub(super) fn create(
        core: &CoreRc,
        spec: &VirtualNodeSpec,
        xruns: Arc<XrunTracker>,
        observed_rate: Arc<AtomicU32>,
        on_ready: Box<dyn FnOnce(NodeId)>,
        on_error: Box<dyn FnOnce(String)>,
    ) -> Result<Self, String> {
        let node_name = insert_node_name(spec);
        let description = format!("{} (DSP)", spec.description);
        Self::create_with_name(
            core,
            &node_name,
            &description,
            spec.channels,
            xruns,
            observed_rate,
            on_ready,
            on_error,
        )
    }

    /// Creates a standalone `pw_filter` using `spec.node_name` directly (no `.dsp` suffix, no
    /// `media.class`, invisible to desktop output device pickers).
    pub(super) fn create_standalone(
        core: &CoreRc,
        spec: &VirtualNodeSpec,
        xruns: Arc<XrunTracker>,
        observed_rate: Arc<AtomicU32>,
        on_ready: Box<dyn FnOnce(NodeId)>,
        on_error: Box<dyn FnOnce(String)>,
    ) -> Result<Self, String> {
        Self::create_with_name(
            core,
            &spec.node_name,
            &spec.description,
            spec.channels,
            xruns,
            observed_rate,
            on_ready,
            on_error,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "internal pw_filter constructor")]
    fn create_with_name(
        core: &CoreRc,
        node_name: &str,
        description: &str,
        channels: u16,
        xruns: Arc<XrunTracker>,
        observed_rate: Arc<AtomicU32>,
        on_ready: Box<dyn FnOnce(NodeId)>,
        on_error: Box<dyn FnOnce(String)>,
    ) -> Result<Self, String> {
        let labels = channel_labels(channels);
        let name =
            CString::new(node_name).map_err(|_err| "node name contains a NUL byte".to_owned())?;
        // No `media.class`: WirePlumber leaves the filter alone and only Klang links it.
        let props = properties! {
            "media.type" => "Audio",
            "node.name" => node_name,
            "node.description" => description,
            "node.passive" => "true",
            "object.linger" => "false",
            MANAGED_PROPERTY => "true",
        };

        let (to_rt, incoming) = RingBuffer::<Slot>::new(TO_RT_CAPACITY);
        let (retired, from_rt) = RingBuffer::<Slot>::new(FROM_RT_CAPACITY);
        let shared = Box::new(Shared {
            rt: UnsafeCell::new(RtState {
                channels: labels.len(),
                passive_tap: false,
                inputs: [ptr::null_mut(); MAX_FILTER_CHANNELS],
                outputs: [ptr::null_mut(); MAX_FILTER_CHANNELS],
                incoming,
                retired,
                current: None,
                scratch: vec![0.0; SCRATCH_FRAMES * MAX_FILTER_CHANNELS].into_boxed_slice(),
                xruns,
                observed_rate,
            }),
            ctl: UnsafeCell::new(CtlState {
                filter: ptr::null_mut(),
                on_ready: Some(on_ready),
                on_error: Some(on_error),
            }),
        });

        // SAFETY: `core` is a live, connected core owned by this (main-loop) thread; `name` is
        // a valid NUL-terminated string for the duration of the call; `pw_filter_new` takes
        // ownership of the properties allocation released by `into_raw`.
        let raw =
            unsafe { pw_sys::pw_filter_new(core.as_raw_ptr(), name.as_ptr(), props.into_raw()) };
        let raw = NonNull::new(raw).ok_or_else(|| "pw_filter_new failed".to_owned())?;

        // Build the owner now so any early return below destroys the filter and frees both
        // heap allocations.
        // SAFETY: an all-zero `spa_hook` is its documented initial state (`spa_zero`).
        let hook = NonNull::from(Box::leak(Box::new(unsafe {
            std::mem::zeroed::<spa_sys::spa_hook>()
        })));
        let shared = NonNull::from(Box::leak(shared));
        let mut filter = Self {
            raw,
            to_rt,
            from_rt,
            hook,
            shared,
        };

        // SAFETY: the filter was just created and nothing runs concurrently with this setup
        // (it is not connected yet), so writing the control cell cannot race.
        unsafe { (*(*filter.shared.as_ptr()).ctl.get()).filter = raw.as_ptr() };

        // SAFETY: `raw` is a valid filter; `hook` and `shared` are heap allocations owned by
        // `filter` via raw pointers whose addresses never change and which outlive the filter
        // (destroyed first in `Drop`); `FILTER_EVENTS` is a `'static` table with the version
        // PipeWire expects.
        unsafe {
            pw_sys::pw_filter_add_listener(
                raw.as_ptr(),
                filter.hook.as_ptr(),
                &raw const FILTER_EVENTS,
                filter.shared.as_ptr().cast::<c_void>(),
            );
        }

        for (idx, label) in labels.iter().enumerate() {
            let input = filter.add_dsp_port(spa_sys::SPA_DIRECTION_INPUT, "input", label)?;
            let output = filter.add_dsp_port(spa_sys::SPA_DIRECTION_OUTPUT, "output", label)?;
            // SAFETY: still unconnected, so the data thread cannot be reading `RtState`.
            let rt = unsafe { &mut *(*filter.shared.as_ptr()).rt.get() };
            if let (Some(i), Some(o)) = (rt.inputs.get_mut(idx), rt.outputs.get_mut(idx)) {
                *i = input;
                *o = output;
            }
        }

        // SAFETY: `raw` is valid and fully configured; no format params are needed for DSP
        // ports (PipeWire negotiates 32-bit float mono per port).
        let res = unsafe {
            pw_sys::pw_filter_connect(
                raw.as_ptr(),
                pw_sys::pw_filter_flags_PW_FILTER_FLAG_RT_PROCESS,
                ptr::null_mut(),
                0,
            )
        };
        if res < 0 {
            return Err(format!("pw_filter_connect failed ({res})"));
        }
        Ok(filter)
    }

    /// Creates a passive input-only `pw_filter` telemetry tap for a hardware sink or source.
    pub(super) fn create_passive_tap(
        core: &CoreRc,
        tap_name: &str,
        channels: u16,
        xruns: Arc<XrunTracker>,
        observed_rate: Arc<AtomicU32>,
        on_ready: Box<dyn FnOnce(NodeId)>,
        on_error: Box<dyn FnOnce(String)>,
    ) -> Result<Self, String> {
        let clamped_ch = channels.clamp(1, 2);
        let labels = channel_labels(clamped_ch);
        let name = CString::new(tap_name)
            .map_err(|_err| "tap node name contains a NUL byte".to_owned())?;
        let props = properties! {
            "media.type" => "Audio",
            "node.name" => tap_name,
            "node.description" => "Klang Telemetry Tap",
            "node.passive" => "true",
            "object.linger" => "false",
            MANAGED_PROPERTY => "true",
        };

        let (to_rt, incoming) = RingBuffer::<Slot>::new(TO_RT_CAPACITY);
        let (retired, from_rt) = RingBuffer::<Slot>::new(FROM_RT_CAPACITY);
        let shared = Box::new(Shared {
            rt: UnsafeCell::new(RtState {
                channels: labels.len(),
                passive_tap: true,
                inputs: [ptr::null_mut(); MAX_FILTER_CHANNELS],
                outputs: [ptr::null_mut(); MAX_FILTER_CHANNELS],
                incoming,
                retired,
                current: None,
                scratch: vec![0.0; SCRATCH_FRAMES].into_boxed_slice(),
                xruns,
                observed_rate,
            }),
            ctl: UnsafeCell::new(CtlState {
                filter: ptr::null_mut(),
                on_ready: Some(on_ready),
                on_error: Some(on_error),
            }),
        });

        // SAFETY: `core` is a live, connected core owned by this (main-loop) thread; `name` is
        // a valid NUL-terminated string; `pw_filter_new` takes ownership of `props.into_raw()`.
        let raw =
            unsafe { pw_sys::pw_filter_new(core.as_raw_ptr(), name.as_ptr(), props.into_raw()) };
        let raw = NonNull::new(raw).ok_or_else(|| "pw_filter_new failed".to_owned())?;

        // SAFETY: an all-zero `spa_hook` is its documented initial state (`spa_zero`).
        let hook = NonNull::from(Box::leak(Box::new(unsafe {
            std::mem::zeroed::<spa_sys::spa_hook>()
        })));
        let shared = NonNull::from(Box::leak(shared));
        let mut filter = Self {
            raw,
            to_rt,
            from_rt,
            hook,
            shared,
        };

        // SAFETY: filter is unconnected, so writing the control cell cannot race.
        unsafe { (*(*filter.shared.as_ptr()).ctl.get()).filter = raw.as_ptr() };

        // SAFETY: `raw` is valid; `hook` and `shared` outlive the filter (freed after destroy).
        unsafe {
            pw_sys::pw_filter_add_listener(
                raw.as_ptr(),
                filter.hook.as_ptr(),
                &raw const FILTER_EVENTS,
                filter.shared.as_ptr().cast::<c_void>(),
            );
        }

        for (idx, label) in labels.iter().enumerate() {
            let input = filter.add_dsp_port(spa_sys::SPA_DIRECTION_INPUT, "input", label)?;
            // SAFETY: still unconnected, so the data thread cannot be reading `RtState`.
            let rt = unsafe { &mut *(*filter.shared.as_ptr()).rt.get() };
            if let Some(i) = rt.inputs.get_mut(idx) {
                *i = input;
            }
        }

        // SAFETY: `raw` is valid and configured with input-only DSP ports.
        let res = unsafe {
            pw_sys::pw_filter_connect(
                raw.as_ptr(),
                pw_sys::pw_filter_flags_PW_FILTER_FLAG_RT_PROCESS,
                ptr::null_mut(),
                0,
            )
        };
        if res < 0 {
            return Err(format!("pw_filter_connect failed ({res})"));
        }
        Ok(filter)
    }

    fn add_dsp_port(
        &mut self,
        direction: spa_sys::spa_direction,
        prefix: &str,
        channel: &str,
    ) -> Result<*mut c_void, String> {
        let port_name = format!("{prefix}_{channel}");
        let props = properties! {
            "format.dsp" => "32 bit float mono audio",
            "port.name" => port_name.as_str(),
            "audio.channel" => channel,
        };
        // SAFETY: `self.raw` is a valid, unconnected filter; ownership of the properties
        // passes to PipeWire; no extra params are passed (`params` null, `n_params` 0).
        let port = unsafe {
            pw_sys::pw_filter_add_port(
                self.raw.as_ptr(),
                direction,
                pw_sys::pw_filter_port_flags_PW_FILTER_PORT_FLAG_MAP_BUFFERS,
                0,
                props.into_raw(),
                ptr::null_mut(),
                0,
            )
        };
        if port.is_null() {
            Err(format!("pw_filter_add_port {port_name} failed"))
        } else {
            Ok(port)
        }
    }

    /// Hands `processor` to the real-time thread (replacing any current one) after dropping
    /// processors it has retired.
    pub(super) fn attach(&mut self, processor: Slot) -> Result<(), String> {
        self.collect_retired();
        self.to_rt
            .push(processor)
            .map_err(|_full| "processor handoff queue is full".to_owned())
    }

    /// Drops processors the real-time thread has swapped out.
    pub(super) fn collect_retired(&mut self) {
        while let Ok(old) = self.from_rt.pop() {
            drop(old);
        }
    }
}

#[expect(
    unsafe_code,
    reason = "pw_filter_destroy and Box::from_raw are FFI/raw-pointer cleanup"
)]
impl Drop for LiveFilter {
    fn drop(&mut self) {
        // SAFETY: `raw` is the filter created in `create` and is destroyed exactly once here.
        // Destruction disconnects the node and removes it from the data loop synchronously,
        // so no callback runs after this returns.
        unsafe { pw_sys::pw_filter_destroy(self.raw.as_ptr()) };
        // SAFETY: `hook` and `shared` were leaked from `Box` in `create`, are owned exclusively
        // by `self`, and PipeWire no longer references them after `pw_filter_destroy`.
        unsafe {
            drop(Box::from_raw(self.hook.as_ptr()));
            drop(Box::from_raw(self.shared.as_ptr()));
        }
    }
}

/// `node.name` of the insert filter for a virtual node.
pub(super) fn insert_node_name(spec: &VirtualNodeSpec) -> String {
    format!("{}.dsp", spec.node_name)
}

/// `state_changed` callback (main-loop thread).
#[expect(
    unsafe_code,
    reason = "C callback registered with pw_filter_add_listener"
)]
unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: pw_sys::pw_filter_state,
    state: pw_sys::pw_filter_state,
    error: *const c_char,
) {
    match state {
        pw_sys::pw_filter_state_PW_FILTER_STATE_PAUSED
        | pw_sys::pw_filter_state_PW_FILTER_STATE_STREAMING => {
            let ready = {
                // SAFETY: `data` is the `Shared` pointer registered in `LiveFilter::create`,
                // alive until the filter is destroyed; this callback runs only on the main loop,
                // the sole user of the control cell, and the borrow ends before `ready` runs.
                let ctl = unsafe { &mut *(*data.cast::<Shared>()).ctl.get() };
                // SAFETY: `ctl.filter` was set to the live filter before it was connected.
                let id = unsafe { pw_sys::pw_filter_get_node_id(ctl.filter) };
                if id == spa_sys::SPA_ID_INVALID {
                    None
                } else {
                    let cb = ctl.on_ready.take();
                    if cb.is_some() {
                        ctl.on_error = None;
                    }
                    cb.map(|ready| (ready, NodeId(id)))
                }
            };
            if let Some((ready, id)) = ready {
                ready(id);
            }
        }
        pw_sys::pw_filter_state_PW_FILTER_STATE_ERROR => {
            let message = if error.is_null() {
                "filter error".to_owned()
            } else {
                // SAFETY: PipeWire passes a NUL-terminated message valid for this call.
                unsafe { CStr::from_ptr(error) }
                    .to_string_lossy()
                    .into_owned()
            };
            let fail = {
                // SAFETY: see above; borrow ends before `fail` runs.
                let ctl = unsafe { &mut *(*data.cast::<Shared>()).ctl.get() };
                let cb = ctl.on_error.take();
                if cb.is_some() {
                    ctl.on_ready = None;
                }
                cb
            };
            if let Some(fail) = fail {
                fail(message);
            }
        }
        _ => {}
    }
}

/// `process` callback (real-time data thread): no allocation, locking, I/O, or panics.
#[expect(
    unsafe_code,
    clippy::too_many_lines,
    reason = "C callback reading PipeWire-owned DSP buffers via pw_filter_get_dsp_buffer"
)]
unsafe extern "C" fn on_process(data: *mut c_void, position: *mut spa_sys::spa_io_position) {
    if position.is_null() {
        return;
    }
    // SAFETY: `data` is the registered `Shared` pointer (see `on_state_changed`); `process`
    // runs only on the data thread, the sole user of the real-time cell.
    let rt = unsafe { &mut *(*data.cast::<Shared>()).rt.get() };
    // SAFETY: PipeWire passes a valid position for the current cycle.
    let duration = unsafe { (*position).clock.duration };
    // SAFETY: `position` was checked non-null above; `clock.xrun` and `clock.rate` are plain fields.
    let clock_xrun = unsafe { (*position).clock.xrun };
    rt.xruns.record(clock_xrun);
    let clock_rate = unsafe { (*position).clock.rate };
    if clock_rate.num > 0 && clock_rate.denom > 0 {
        let hz = clock_rate.denom / clock_rate.num;
        if hz > 0 {
            rt.observed_rate.store(hz, Ordering::Relaxed);
        }
    }
    let Ok(frames) = u32::try_from(duration) else {
        return;
    };
    let Ok(len) = usize::try_from(frames) else {
        return;
    };

    rt.swap_in();
    if len == 0 {
        return;
    }

    if rt.passive_tap {
        let Some(processor) = rt.current.as_deref_mut() else {
            return;
        };
        let in0 = rt.inputs[0];
        let in1 = if rt.channels >= 2 { rt.inputs[1] } else { in0 };
        // SAFETY: port pointers came from `pw_filter_add_port`; `pw_filter_get_dsp_buffer`
        // is RT-safe and returns null or a readable buffer of at least `frames` f32 samples.
        let src0 = unsafe { pw_sys::pw_filter_get_dsp_buffer(in0, frames) }.cast::<f32>();
        let src1 = if in1 == in0 {
            src0
        } else {
            // SAFETY: same as above.
            unsafe { pw_sys::pw_filter_get_dsp_buffer(in1, frames) }.cast::<f32>()
        };
        if src0.is_null() && src1.is_null() {
            return;
        }
        let half = SCRATCH_FRAMES / 2;
        let chunk = processor.max_block_frames().clamp(1, half);
        let (scratch_l, scratch_r) = rt.scratch.split_at_mut(half);
        let mut offset = 0_usize;
        while offset < len {
            let n = (len - offset).min(chunk);
            if let (Some(dst_l), Some(dst_r)) = (scratch_l.get_mut(..n), scratch_r.get_mut(..n)) {
                if src0.is_null() {
                    dst_l.fill(0.0);
                } else {
                    // SAFETY: `src0.add(offset)` has `n` readable f32 samples within `len`.
                    let s0 = unsafe { std::slice::from_raw_parts(src0.add(offset), n) };
                    dst_l.copy_from_slice(s0);
                }
                if src1.is_null() {
                    dst_r.copy_from_slice(dst_l);
                } else {
                    // SAFETY: `src1.add(offset)` has `n` readable f32 samples within `len`.
                    let s1 = unsafe { std::slice::from_raw_parts(src1.add(offset), n) };
                    dst_r.copy_from_slice(s1);
                }
                let mut pair = [dst_l, dst_r];
                processor.process_planar(&mut pair);
            }
            offset += n;
        }
        return;
    }

    let num_channels = rt.channels.min(MAX_FILTER_CHANNELS);
    let mut dst_ptrs: [*mut f32; MAX_FILTER_CHANNELS] = [ptr::null_mut(); MAX_FILTER_CHANNELS];
    let mut any_dst = false;
    for (ch_idx, (input, output)) in rt
        .inputs
        .iter()
        .zip(rt.outputs.iter())
        .take(num_channels)
        .enumerate()
    {
        // SAFETY: the port pointers came from `pw_filter_add_port`; `pw_filter_get_dsp_buffer`
        // is RT-safe and returns null or a buffer of at least `frames` f32 samples.
        let src = unsafe { pw_sys::pw_filter_get_dsp_buffer(*input, frames) }.cast::<f32>();
        let dst = unsafe { pw_sys::pw_filter_get_dsp_buffer(*output, frames) }.cast::<f32>();
        if dst.is_null() {
            continue;
        }
        any_dst = true;
        if src.is_null() {
            // SAFETY: `dst` points to `len` writable `f32` samples owned by PipeWire for this
            // cycle; zeroing before creating `&mut [f32]` keeps pointer provenance clean.
            unsafe { ptr::write_bytes(dst, 0, len) };
        } else {
            // SAFETY: `src` points to `len` readable samples and `dst` to `len` writable samples;
            // `ptr::copy` tolerates overlap if PipeWire hands the same buffer to both ports, and
            // runs before creating `&mut [f32]` so `src` never aliases a live `&mut`.
            unsafe { ptr::copy(src, dst, len) };
        }
        if let Some(slot) = dst_ptrs.get_mut(ch_idx) {
            *slot = dst;
        }
    }

    let Some(processor) = rt.current.as_deref_mut() else {
        return;
    };
    if !any_dst || num_channels == 0 {
        return;
    }
    let chunk = processor.max_block_frames().clamp(1, SCRATCH_FRAMES);
    let mut offset = 0_usize;
    while offset < len {
        let end = (offset + chunk).min(len);
        let n = end - offset;
        let mut chunk_slices: [&mut [f32]; MAX_FILTER_CHANNELS] = Default::default();
        for ((dst_slot, &raw_dst), scratch_ch) in chunk_slices
            .iter_mut()
            .zip(dst_ptrs.iter())
            .zip(rt.scratch.as_chunks_mut::<SCRATCH_FRAMES>().0.iter_mut())
            .take(num_channels)
        {
            if raw_dst.is_null() {
                if let Some(buf) = scratch_ch.get_mut(..n) {
                    buf.fill(0.0);
                    *dst_slot = buf;
                }
            } else {
                // SAFETY: `raw_dst` is non-null, owns `len` initialized writable `f32` samples
                // for this cycle, and each channel has a distinct PipeWire output buffer.
                *dst_slot = unsafe { std::slice::from_raw_parts_mut(raw_dst.add(offset), n) };
            }
        }
        if let Some(active) = chunk_slices.get_mut(..num_channels) {
            processor.process_planar(active);
        }
        offset = end;
    }
}

impl RtState {
    /// Installs the newest pending processor, retiring the previous ones off-thread. Only pops
    /// while the retirement ring has room, so nothing is ever dropped on this thread.
    fn swap_in(&mut self) {
        while self.retired.slots() > 0 {
            let Ok(next) = self.incoming.pop() else {
                break;
            };
            let old = std::mem::replace(&mut self.current, next);
            if let Err(rtrb::PushError::Full(back)) = self.retired.push(old) {
                // Unreachable: a free slot was checked above and this thread is the only
                // producer. Leak rather than free on the real-time thread.
                #[expect(clippy::mem_forget, reason = "never free on the real-time thread")]
                std::mem::forget(back);
                break;
            }
        }
    }
}
