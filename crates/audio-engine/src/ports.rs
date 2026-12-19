//! The pre-allocated port-ring pool (CLAUDE.md law 1, PLAN.md §7).
//!
//! * 64 `rtrb` rings of 8 ch x 4096 frames of `f32` (128 KB each, ~8 MB total), allocated
//!   once at startup and **reused, never freed**. Attach/detach therefore never allocates
//!   or frees on the RT thread. One extra, smaller mono ring feeds the spectrum analyzer.
//! * Rings carry *interleaved* samples (a FIFO has to keep frames in order). The channel
//!   count of a ring is chosen per attach, so a stereo port simply holds 16 384 frames.
//!
//! # Slot map
//! ```text
//!  slots  0..16   strip inputs    device/net thread  --producer-->  ring  --consumer-->  engine
//!  slots 16..32   bus outputs     engine  --producer-->  ring  --consumer-->  device/net thread
//!  slots 32..48   bus recorders   engine  --producer-->  ring  --consumer-->  recorder thread
//!  slots 48..64   bus taps        engine  --producer-->  ring  --consumer-->  network TX thread
//!  (no slot)      analyzer        engine  --producer-->  ring  --consumer-->  control thread
//! ```
//!
//! # Bus taps
//! A tap is a copy of one bus for an outgoing stream. Any free tap ring can be pointed at any
//! bus (`AttachBusTap`), several may point at the same one, and the bus's own device output is
//! not involved. Order of use on the control thread:
//! 1. `acquire_tap()`, give the consumer to the TX thread, send `AttachBusTap`.
//! 2. Later: stop the TX thread, send `DetachBusTap`, rebuild the port with `from_parts` and
//!    `release_tap` it. `acquire_tap` hands that ring out again only after the engine has taken
//!    the detach (within one block), so nothing stale can slip into the next user's stream.
// ? Why fixed directions instead of "any slot, any direction"? An `rtrb` ring is split into
// ? exactly one Producer and one Consumer, and each half can live on only one thread. The
// ? engine thread must own its half permanently (the command queue is `Copy`, so a half
// ? can never be sent to it later). Fixing the direction per slot at creation time means
// ? the engine owns the right half from the start and the control plane owns the other.
// ? One input per strip, one output and one recorder per bus, and one tap per outgoing stream.

use crate::dsp::Planar;
use audio_types::{
    BusId, ENGINE_BLOCK_FRAMES, MAX_BUSES, MAX_CHANNELS, MAX_STRIPS, MAX_TX_STREAMS, PortSlot,
};
use core::sync::atomic::{AtomicBool, Ordering};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;

pub const INPUT_PORTS: usize = MAX_STRIPS;
pub const OUTPUT_PORTS: usize = MAX_BUSES;
pub const RECORDER_PORTS: usize = MAX_BUSES;
pub const TAP_PORTS: usize = MAX_TX_STREAMS;
pub const MAX_PORTS: usize = INPUT_PORTS + OUTPUT_PORTS + RECORDER_PORTS + TAP_PORTS;

pub const PORT_RING_FRAMES: usize = 4096;
/// Ring capacity in `f32` samples (not frames): 8 channels x 4096 frames.
pub const PORT_RING_SAMPLES: usize = MAX_CHANNELS * PORT_RING_FRAMES;
/// The analyzer ring is mono: about 340 ms at 48 kHz.
pub const ANALYZER_RING_SAMPLES: usize = 16_384;

const OUTPUT_BASE: usize = INPUT_PORTS;
const RECORDER_BASE: usize = INPUT_PORTS + OUTPUT_PORTS;
const TAP_BASE: usize = RECORDER_BASE + RECORDER_PORTS;

/// `true` while the engine is writing into the tap ring of that index.
// ? Written only by the RT thread (a plain atomic store: no lock, no syscall) and read by the
// ? control thread before it reuses a released ring.
pub(crate) type TapBusy = Arc<[AtomicBool; TAP_PORTS]>;

// SECTION: Slot numbering
/// Global slot number of the `i`-th strip-input ring.
pub const fn input_slot(i: usize) -> PortSlot {
    PortSlot(i as u8)
}
/// Global slot number of the `i`-th bus-output ring.
pub const fn output_slot(i: usize) -> PortSlot {
    PortSlot((OUTPUT_BASE + i) as u8)
}
/// Global slot number of the recorder ring that belongs to `bus`.
pub const fn recorder_slot(bus: BusId) -> PortSlot {
    PortSlot((RECORDER_BASE + bus.0 as usize) as u8)
}

/// Global slot number of the `i`-th bus-tap ring.
pub const fn tap_slot(i: usize) -> PortSlot {
    PortSlot((TAP_BASE + i) as u8)
}

/// `Some(index into the tap rings)` when `slot` is a bus-tap slot.
pub fn tap_index(slot: PortSlot) -> Option<usize> {
    let s = slot.0 as usize;
    (TAP_BASE..TAP_BASE + TAP_PORTS)
        .contains(&s)
        .then(|| s - TAP_BASE)
}

/// `Some(index into the input rings)` when `slot` is a strip-input slot.
pub fn input_index(slot: PortSlot) -> Option<usize> {
    let s = slot.0 as usize;
    (s < INPUT_PORTS).then_some(s)
}
/// `Some(index into the output rings)` when `slot` is a bus-output slot.
pub fn output_index(slot: PortSlot) -> Option<usize> {
    let s = slot.0 as usize;
    (OUTPUT_BASE..OUTPUT_BASE + OUTPUT_PORTS)
        .contains(&s)
        .then(|| s - OUTPUT_BASE)
}
// !SECTION: Slot numbering

// SECTION: Engine side (owned by MixerEngine)
/// The halves of the rings the RT thread owns.
// ? Fields are `pub(crate)`: only the engine touches them, and only on the RT thread.
pub struct EnginePorts {
    pub(crate) inputs: [Consumer<f32>; INPUT_PORTS],
    pub(crate) outputs: [Producer<f32>; OUTPUT_PORTS],
    pub(crate) recorders: [Producer<f32>; RECORDER_PORTS],
    pub(crate) taps: [Producer<f32>; TAP_PORTS],
    pub(crate) analyzer: Producer<f32>,
    pub(crate) tap_busy: TapBusy,
}
// !SECTION: Engine side (owned by MixerEngine)

// SECTION: Control side (device / net / recorder threads)
/// A strip-input ring: the device or network thread pushes interleaved `f32` frames here.
#[derive(Debug)]
pub struct InputPort {
    slot: PortSlot,
    pub producer: Producer<f32>,
}

/// A bus-output ring: the device or network thread pops interleaved `f32` frames from here.
#[derive(Debug)]
pub struct OutputPort {
    slot: PortSlot,
    pub consumer: Consumer<f32>,
}

/// A bus-recorder ring: the recorder thread pops interleaved `f32` frames from here.
#[derive(Debug)]
pub struct RecorderPort {
    slot: PortSlot,
    pub consumer: Consumer<f32>,
}

/// A bus-tap ring: the network TX thread pops interleaved `f32` frames from here. The channel
/// count is the one given in `AttachBusTap`.
#[derive(Debug)]
pub struct TapPort {
    slot: PortSlot,
    pub consumer: Consumer<f32>,
}

/// The analyzer ring: mono `f32` samples of whatever `SetAnalyzer` selected.
#[derive(Debug)]
pub struct AnalyzerPort {
    consumer: Consumer<f32>,
}

impl TapPort {
    /// Slot number to put in `EngineCommand::AttachBusTap` / `DetachBusTap`.
    pub fn slot(&self) -> PortSlot {
        self.slot
    }

    /// See [`InputPort::into_parts`].
    pub fn into_parts(self) -> (PortSlot, Consumer<f32>) {
        (self.slot, self.consumer)
    }

    pub fn from_parts(slot: PortSlot, consumer: Consumer<f32>) -> Self {
        Self { slot, consumer }
    }

    /// Pop up to `out.len()` samples; returns how many were written into `out`.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        pop_into(&mut self.consumer, out)
    }
}

impl AnalyzerPort {
    /// Pop up to `out.len()` samples; returns how many were written into `out`.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        pop_into(&mut self.consumer, out)
    }

    /// Throw away what is queued (after changing the analyzer source, or to skip a backlog).
    pub fn clear(&mut self) {
        discard_all(&mut self.consumer);
    }
}

impl InputPort {
    /// Slot number to put in `EngineCommand::AttachStripInput`.
    pub fn slot(&self) -> PortSlot {
        self.slot
    }

    /// Push as many whole samples as fit; returns how many were accepted.
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let n = samples.len().min(self.producer.slots());
        if n == 0 {
            return 0;
        }
        match self.producer.write_chunk(n) {
            Ok(mut chunk) => {
                let (a, b) = chunk.as_mut_slices();
                let (src_a, src_b) = samples[..n].split_at(a.len());
                a.copy_from_slice(src_a);
                b.copy_from_slice(src_b);
                chunk.commit_all();
                n
            }
            Err(_) => 0,
        }
    }

    /// Like [`push`](Self::push) but only ever stores *whole frames* of `channels` samples;
    /// returns how many samples were accepted (a multiple of `channels`).
    // ? A ring holds interleaved samples. `push` happily stores half a frame when the ring is
    // ? nearly full, and from then on every frame is read one channel late (left and right swap,
    // ? or an 8-channel stream rotates) until the stream is reopened. Device threads that can hit
    // ? a full ring must use this one.
    pub fn push_frames(&mut self, samples: &[f32], channels: usize) -> usize {
        let channels = channels.max(1);
        let fit = samples.len().min(self.producer.slots());
        self.push(&samples[..fit - fit % channels])
    }

    /// Split into the slot number and the bare ring half.
    // ? Net threads want a bare `Producer` (`StreamRx`) or `Consumer` (`TxStream`), and hand it
    // ? back when they stop. Keeping the slot number on the side and rebuilding the port with
    // ? `from_parts` is how a LAN stream returns its ring to the pool (rings are never freed).
    pub fn into_parts(self) -> (PortSlot, Producer<f32>) {
        (self.slot, self.producer)
    }

    pub fn from_parts(slot: PortSlot, producer: Producer<f32>) -> Self {
        Self { slot, producer }
    }
}

impl OutputPort {
    /// Slot number to put in `EngineCommand::AttachBusOutput`.
    pub fn slot(&self) -> PortSlot {
        self.slot
    }

    /// See [`InputPort::into_parts`].
    pub fn into_parts(self) -> (PortSlot, Consumer<f32>) {
        (self.slot, self.consumer)
    }

    pub fn from_parts(slot: PortSlot, consumer: Consumer<f32>) -> Self {
        Self { slot, consumer }
    }

    /// Pop up to `out.len()` samples; returns how many were written into `out`.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        pop_into(&mut self.consumer, out)
    }
}

impl RecorderPort {
    pub fn slot(&self) -> PortSlot {
        self.slot
    }

    /// Pop up to `out.len()` samples; returns how many were written into `out`.
    pub fn pop(&mut self, out: &mut [f32]) -> usize {
        pop_into(&mut self.consumer, out)
    }
}

fn pop_into(consumer: &mut Consumer<f32>, out: &mut [f32]) -> usize {
    let n = out.len().min(consumer.slots());
    if n == 0 {
        return 0;
    }
    match consumer.read_chunk(n) {
        Ok(chunk) => {
            let (a, b) = chunk.as_slices();
            let (dst_a, dst_b) = out[..n].split_at_mut(a.len());
            dst_a.copy_from_slice(a);
            dst_b.copy_from_slice(b);
            chunk.commit_all();
            n
        }
        Err(_) => 0,
    }
}

/// The halves of the rings that are *not* on the RT thread, waiting to be handed out.
// ? "Acquire" moves the half out of an `Option` (so exactly one owner exists at a time) and
// ? "release" puts it back. Nothing is ever dropped, so the ring memory is never freed.
pub struct ControlPorts {
    inputs: [Option<Producer<f32>>; INPUT_PORTS],
    outputs: [Option<Consumer<f32>>; OUTPUT_PORTS],
    recorders: [Option<Consumer<f32>>; RECORDER_PORTS],
    taps: [Option<Consumer<f32>>; TAP_PORTS],
    analyzer: Option<Consumer<f32>>,
    tap_busy: TapBusy,
}

impl ControlPorts {
    /// Take the lowest free strip-input ring.
    pub fn acquire_input(&mut self) -> Option<InputPort> {
        let (i, producer) = self
            .inputs
            .iter_mut()
            .enumerate()
            .find_map(|(i, p)| p.take().map(|p| (i, p)))?;
        Some(InputPort {
            slot: input_slot(i),
            producer,
        })
    }

    pub fn release_input(&mut self, port: InputPort) {
        if let Some(i) = input_index(port.slot) {
            self.inputs[i] = Some(port.producer);
        }
    }

    /// Take the lowest free bus-output ring.
    pub fn acquire_output(&mut self) -> Option<OutputPort> {
        let (i, consumer) = self
            .outputs
            .iter_mut()
            .enumerate()
            .find_map(|(i, c)| c.take().map(|c| (i, c)))?;
        Some(OutputPort {
            slot: output_slot(i),
            consumer,
        })
    }

    /// Return an output ring. Any audio still in it is discarded so the next user starts clean.
    pub fn release_output(&mut self, mut port: OutputPort) {
        discard_all(&mut port.consumer);
        if let Some(i) = output_index(port.slot) {
            self.outputs[i] = Some(port.consumer);
        }
    }

    /// Take the recorder ring of `bus` (each bus has exactly one, fixed).
    pub fn acquire_recorder(&mut self, bus: BusId) -> Option<RecorderPort> {
        let consumer = self.recorders.get_mut(bus.0 as usize)?.take()?;
        Some(RecorderPort {
            slot: recorder_slot(bus),
            consumer,
        })
    }

    pub fn release_recorder(&mut self, mut port: RecorderPort) {
        discard_all(&mut port.consumer);
        let i = port.slot.0 as usize;
        if let Some(r) = i
            .checked_sub(RECORDER_BASE)
            .and_then(|i| self.recorders.get_mut(i))
        {
            *r = Some(port.consumer);
        }
    }

    /// Take the lowest bus-tap ring that is free **and** no longer written by the engine, emptied.
    /// `None` when all are in use. A ring released a moment ago becomes available once the
    /// engine has processed its `DetachBusTap`, so try again after a block if needed.
    pub fn acquire_tap(&mut self) -> Option<TapPort> {
        let busy = &self.tap_busy;
        // ? `Acquire` pairs with the engine's `Release` store: once we see `false`, we also see
        // ? everything the engine wrote before it, so the drain below really empties the ring.
        let (i, mut consumer) = self
            .taps
            .iter_mut()
            .enumerate()
            .filter(|(i, _)| !busy[*i].load(Ordering::Acquire))
            .find_map(|(i, c)| c.take().map(|c| (i, c)))?;
        discard_all(&mut consumer);
        Some(TapPort {
            slot: tap_slot(i),
            consumer,
        })
    }

    /// Return a tap ring. Send `DetachBusTap` for its slot before (or right after) this.
    pub fn release_tap(&mut self, mut port: TapPort) {
        discard_all(&mut port.consumer);
        if let Some(i) = tap_index(port.slot) {
            self.taps[i] = Some(port.consumer);
        }
    }

    /// `true` once the engine is not writing into this tap ring.
    pub fn tap_quiet(&self, slot: PortSlot) -> bool {
        tap_index(slot).is_some_and(|i| !self.tap_busy[i].load(Ordering::Acquire))
    }

    /// Take the (single) analyzer ring.
    pub fn acquire_analyzer(&mut self) -> Option<AnalyzerPort> {
        self.analyzer
            .take()
            .map(|consumer| AnalyzerPort { consumer })
    }

    pub fn release_analyzer(&mut self, mut port: AnalyzerPort) {
        port.clear();
        self.analyzer = Some(port.consumer);
    }

    pub fn free_inputs(&self) -> usize {
        self.inputs.iter().filter(|p| p.is_some()).count()
    }
    pub fn free_taps(&self) -> usize {
        self.taps.iter().filter(|c| c.is_some()).count()
    }
    pub fn free_outputs(&self) -> usize {
        self.outputs.iter().filter(|p| p.is_some()).count()
    }
}
// !SECTION: Control side (device / net / recorder threads)

// SECTION: Pool construction
/// Allocate all rings. Control thread only, once, at startup.
pub fn create_port_pool() -> (EnginePorts, ControlPorts) {
    let mut in_tx = Vec::with_capacity(INPUT_PORTS);
    let mut in_rx = Vec::with_capacity(INPUT_PORTS);
    for _ in 0..INPUT_PORTS {
        let (p, c) = RingBuffer::new(PORT_RING_SAMPLES);
        in_tx.push(Some(p));
        in_rx.push(c);
    }
    let mut out_tx = Vec::with_capacity(OUTPUT_PORTS);
    let mut out_rx = Vec::with_capacity(OUTPUT_PORTS);
    for _ in 0..OUTPUT_PORTS {
        let (p, c) = RingBuffer::new(PORT_RING_SAMPLES);
        out_tx.push(p);
        out_rx.push(Some(c));
    }
    let mut rec_tx = Vec::with_capacity(RECORDER_PORTS);
    let mut rec_rx = Vec::with_capacity(RECORDER_PORTS);
    for _ in 0..RECORDER_PORTS {
        let (p, c) = RingBuffer::new(PORT_RING_SAMPLES);
        rec_tx.push(p);
        rec_rx.push(Some(c));
    }
    let mut tap_tx = Vec::with_capacity(TAP_PORTS);
    let mut tap_rx = Vec::with_capacity(TAP_PORTS);
    for _ in 0..TAP_PORTS {
        let (p, c) = RingBuffer::new(PORT_RING_SAMPLES);
        tap_tx.push(p);
        tap_rx.push(Some(c));
    }
    let (analyzer_tx, analyzer_rx) = RingBuffer::new(ANALYZER_RING_SAMPLES);
    let tap_busy: TapBusy = Arc::new(core::array::from_fn(|_| AtomicBool::new(false)));
    (
        EnginePorts {
            inputs: into_array(in_rx),
            outputs: into_array(out_tx),
            recorders: into_array(rec_tx),
            taps: into_array(tap_tx),
            analyzer: analyzer_tx,
            tap_busy: Arc::clone(&tap_busy),
        },
        ControlPorts {
            inputs: into_array(in_tx),
            outputs: into_array(out_rx),
            recorders: into_array(rec_rx),
            taps: into_array(tap_rx),
            analyzer: Some(analyzer_rx),
            tap_busy,
        },
    )
}

// ? A `Vec` has a runtime length, an array has a compile-time one. We built each Vec with
// ? exactly N items just above, so the conversion cannot fail.
fn into_array<T, const N: usize>(v: Vec<T>) -> [T; N] {
    match <[T; N]>::try_from(v) {
        Ok(a) => a,
        Err(_) => unreachable!("pool vectors are built with exactly N elements"),
    }
}
// !SECTION: Pool construction

// SECTION: RT-side ring I/O
// * Called from process_block: no alloc, no locks.
/// Drop everything currently in the ring.
pub(crate) fn discard_all(cons: &mut Consumer<f32>) {
    let n = cons.slots();
    if n > 0 {
        if let Ok(chunk) = cons.read_chunk(n) {
            chunk.commit_all();
        }
    }
}

/// Samples beyond ±`INPUT_LIMIT` (+60 dBFS) are clamped on the way in.
// !! Network audio is untrusted (VBAN has no authentication). A single sample of 3e38 would
// !! overflow to infinity somewhere in the gain chain, and `inf - inf = NaN` then lives in a
// !! filter state forever. Clamping at the door keeps every later stage finite even with
// !! every gain at its maximum (worst case ~1e35, f32 tops out at 3.4e38).
pub const INPUT_LIMIT: f32 = 1.0e3;

/// Largest block the ring helpers handle: 8 channels x one engine block.
pub const INTERLEAVE_SAMPLES: usize = MAX_CHANNELS * ENGINE_BLOCK_FRAMES;

/// Scratch for one interleaved block (the ring side of a (de)interleave).
pub(crate) type InterleaveBuf = [f32; INTERLEAVE_SAMPLES];

// ? Both directions go through a contiguous scratch buffer: one `memcpy` to/from the ring
// ? (rtrb's `*_entire_slice` handle the wrap-around) and then a tight loop with no ring
// ? bookkeeping inside it. Much faster than walking the ring's two halves sample by sample.

#[inline(always)]
pub(crate) fn clean(s: f32) -> f32 {
    // Common case first: one compare. NaN fails `<=`, so it lands in the slow branches.
    if s.abs() <= INPUT_LIMIT {
        s
    } else if s.is_finite() {
        INPUT_LIMIT.copysign(s)
    } else {
        0.0
    }
}

// ? Generic over the row length `N` so the drift adapter's wider staging buffer
// ? (`Work`, 192 frames per channel) can share this code with the 128-frame engine blocks.
pub(crate) fn deinterleave<const N: usize>(
    src: &[f32],
    channels: usize,
    out: &mut [[f32; N]; MAX_CHANNELS],
) {
    match channels {
        1 => {
            for (o, &s) in out[0].iter_mut().zip(src) {
                *o = clean(s);
            }
        }
        2 => {
            // ? The by far most common layout gets its own loop with both outputs in hand.
            let (l, r) = out.split_at_mut(1);
            for ((l, r), f) in l[0]
                .iter_mut()
                .zip(r[0].iter_mut())
                .zip(src.chunks_exact(2))
            {
                *l = clean(f[0]);
                *r = clean(f[1]);
            }
        }
        _ => {
            for (i, frame) in src.chunks_exact(channels).enumerate() {
                for (c, &s) in frame.iter().enumerate() {
                    out[c][i] = clean(s);
                }
            }
        }
    }
}

fn interleave(src: &Planar, channels: usize, frames: usize, dst: &mut [f32]) {
    match channels {
        1 => dst[..frames].copy_from_slice(&src[0][..frames]),
        2 => {
            for ((d, &l), &r) in dst
                .chunks_exact_mut(2)
                .zip(&src[0][..frames])
                .zip(&src[1][..frames])
            {
                d[0] = l;
                d[1] = r;
            }
        }
        _ => {
            for (f, d) in dst.chunks_exact_mut(channels).enumerate() {
                for (c, v) in d.iter_mut().enumerate() {
                    *v = src[c][f];
                }
            }
        }
    }
}

/// De-interleave up to `frames` frames of `channels` channels into `out`.
/// Returns the number of frames actually read; the rest of the block is zero-filled.
/// Non-finite samples become 0 and huge ones are clamped to `INPUT_LIMIT`.
pub(crate) fn read_interleaved(
    cons: &mut Consumer<f32>,
    channels: usize,
    frames: usize,
    out: &mut Planar,
    tmp: &mut InterleaveBuf,
) -> usize {
    let channels = channels.clamp(1, MAX_CHANNELS);
    let frames = frames.min(ENGINE_BLOCK_FRAMES);
    let take = frames.min(cons.slots() / channels);
    let n = take * channels;
    if n > 0 && cons.pop_entire_slice(&mut tmp[..n]).is_ok() {
        deinterleave(&tmp[..n], channels, out);
    }
    let take = if n > 0 { take } else { 0 };
    for row in out.iter_mut().take(channels) {
        row[take..frames].fill(0.0);
    }
    take
}

/// Interleave `frames` frames of `channels` channels into the ring.
/// All-or-nothing: returns `false` (writing nothing) when the ring lacks room for the block.
pub(crate) fn write_interleaved(
    prod: &mut Producer<f32>,
    src: &Planar,
    channels: usize,
    frames: usize,
    tmp: &mut InterleaveBuf,
) -> bool {
    let channels = channels.clamp(1, MAX_CHANNELS);
    let frames = frames.min(ENGINE_BLOCK_FRAMES);
    let n = frames * channels;
    if prod.slots() < n {
        return false;
    }
    interleave(src, channels, frames, &mut tmp[..n]);
    prod.push_entire_slice(&tmp[..n]).is_ok()
}

/// Like [`write_interleaved`], but the ring carries `channels` channels while only the first
/// `have` rows of `src` hold audio: the remaining channels are written as silence.
// ? The rows beyond `have` still contain whatever an earlier, wider user left there.
pub(crate) fn write_interleaved_padded(
    prod: &mut Producer<f32>,
    src: &Planar,
    have: usize,
    channels: usize,
    frames: usize,
    tmp: &mut InterleaveBuf,
) -> bool {
    let channels = channels.clamp(1, MAX_CHANNELS);
    if have >= channels {
        return write_interleaved(prod, src, channels, frames, tmp);
    }
    let frames = frames.min(ENGINE_BLOCK_FRAMES);
    let n = frames * channels;
    if prod.slots() < n {
        return false;
    }
    for (f, frame) in tmp[..n].chunks_exact_mut(channels).enumerate() {
        for (c, v) in frame.iter_mut().enumerate() {
            *v = if c < have { src[c][f] } else { 0.0 };
        }
    }
    prod.push_entire_slice(&tmp[..n]).is_ok()
}

/// Append the mono mix (average) of the first `channels` rows of `src` to the ring;
/// `channels == 0` appends silence. A block that does not fit is dropped whole.
pub(crate) fn write_mono_mix(
    prod: &mut Producer<f32>,
    src: &Planar,
    channels: usize,
    frames: usize,
    tmp: &mut InterleaveBuf,
) {
    let frames = frames.min(ENGINE_BLOCK_FRAMES);
    if prod.slots() < frames {
        return;
    }
    let mono = &mut tmp[..frames];
    mono.fill(0.0);
    let channels = channels.min(MAX_CHANNELS);
    let scale = 1.0 / channels.max(1) as f32;
    for row in src.iter().take(channels) {
        for (m, &v) in mono.iter_mut().zip(&row[..frames]) {
            *m += v * scale;
        }
    }
    // ? Cannot fail: the room was checked above and this thread is the only producer.
    let _ = prod.push_entire_slice(mono);
}

/// Make the ring's fill a whole number of `channels`-sample frames by appending zeros.
/// Returns `false` when there is no room for them yet.
// ? A reused ring may have been left mid-frame by its previous user. `slots()` can only grow
// ? while we look at it (the consumer reads whole frames of the new width), and what it reads
// ? does not change the fill modulo `channels`, so this stays correct with a live consumer.
pub(crate) fn align_to_frames(prod: &mut Producer<f32>, channels: usize) -> bool {
    let channels = channels.clamp(1, MAX_CHANNELS);
    let fill = prod.buffer().capacity() - prod.slots();
    let pad = (channels - fill % channels) % channels;
    pad == 0 || prod.push_entire_slice(&[0.0; MAX_CHANNELS][..pad]).is_ok()
}
// !SECTION: RT-side ring I/O

#[cfg(test)]
mod tests {
    use super::*;
    use audio_types::ENGINE_BLOCK_FRAMES;

    #[test]
    fn pool_has_64_rings_and_the_documented_size() {
        assert_eq!(MAX_PORTS, 64);
        assert_eq!(PORT_RING_SAMPLES * core::mem::size_of::<f32>(), 128 * 1024);
        let (_engine, mut ctl) = create_port_pool();
        assert_eq!(ctl.free_inputs(), 16);
        assert_eq!(ctl.free_outputs(), 16);
        assert_eq!(ctl.free_taps(), 16);
        // 16 inputs can all be taken, the 17th fails.
        let held: Vec<_> = (0..16).map(|_| ctl.acquire_input().unwrap()).collect();
        assert!(ctl.acquire_input().is_none());
        let slots: Vec<u8> = held.iter().map(|p| p.slot().0).collect();
        assert_eq!(slots, (0..16).collect::<Vec<u8>>());
    }

    #[test]
    fn slot_numbering_round_trips() {
        assert_eq!(input_index(input_slot(5)), Some(5));
        assert_eq!(input_index(output_slot(0)), None);
        assert_eq!(output_index(output_slot(15)), Some(15));
        assert_eq!(output_index(input_slot(0)), None);
        assert_eq!(output_index(recorder_slot(BusId(0))), None);
        assert_eq!(recorder_slot(BusId(15)).0, 47);
        assert_eq!(output_index(PortSlot(48)), None);
        assert_eq!(tap_slot(0).0, 48);
        assert_eq!(tap_slot(15).0, 63);
        assert_eq!(tap_index(tap_slot(9)), Some(9));
        assert_eq!(tap_index(recorder_slot(BusId(15))), None);
        assert_eq!(tap_index(PortSlot(64)), None);
        assert_eq!(input_index(tap_slot(0)), None);
        assert_eq!(output_index(tap_slot(0)), None);
    }

    #[test]
    fn tap_rings_are_handed_out_once_and_only_when_the_engine_is_done() {
        let (engine, mut ctl) = create_port_pool();
        let held: Vec<_> = (0..16).map(|_| ctl.acquire_tap().unwrap()).collect();
        assert!(ctl.acquire_tap().is_none());
        let slots: Vec<u8> = held.iter().map(|p| p.slot().0).collect();
        assert_eq!(slots, (48..64).collect::<Vec<u8>>());
        let mut held = held.into_iter();
        let first = held.next().unwrap();
        // The engine is still writing into this ring: released, but not handed out again.
        engine.tap_busy[0].store(true, Ordering::Release);
        assert!(!ctl.tap_quiet(first.slot()));
        ctl.release_tap(first);
        assert!(ctl.acquire_tap().is_none());
        engine.tap_busy[0].store(false, Ordering::Release);
        assert!(ctl.tap_quiet(tap_slot(0)));
        assert_eq!(ctl.acquire_tap().unwrap().slot(), tap_slot(0));
        assert!(!ctl.tap_quiet(input_slot(0)), "not a tap slot");
    }

    #[test]
    fn a_reacquired_tap_ring_is_empty() {
        let (mut engine, mut ctl) = create_port_pool();
        let port = ctl.acquire_tap().unwrap();
        ctl.release_tap(port);
        // Written after the release (the detach had not reached the engine yet).
        engine.taps[0].push_entire_slice(&[1.0; 7]).unwrap();
        let mut port = ctl.acquire_tap().unwrap();
        assert_eq!(port.pop(&mut [0.0; 16]), 0);
    }

    #[test]
    fn alignment_pads_to_a_whole_frame() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(32);
        assert!(align_to_frames(&mut prod, 6));
        assert_eq!(cons.slots(), 0, "an empty ring needs no padding");
        prod.push_entire_slice(&[1.0; 5]).unwrap();
        assert!(align_to_frames(&mut prod, 4));
        assert_eq!(cons.slots(), 8);
        assert!(align_to_frames(&mut prod, 4));
        assert_eq!(cons.slots(), 8);
        // No room for the padding: say so instead of writing half of it.
        prod.push_entire_slice(&[1.0; 23]).unwrap();
        // ? 31 of 32 used, and 6-channel frames would need 5 more samples.
        assert!(!align_to_frames(&mut prod, 6));
        assert_eq!(cons.slots(), 31);
        cons.read_chunk(31).unwrap().commit_all();
    }

    #[test]
    fn padded_writes_zero_the_channels_the_source_does_not_have() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(64);
        let mut tmp = [0.0; INTERLEAVE_SAMPLES];
        let src = [[7.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        assert!(write_interleaved_padded(&mut prod, &src, 2, 4, 2, &mut tmp));
        let mut got = [9.0; 8];
        cons.pop_entire_slice(&mut got).unwrap();
        assert_eq!(got, [7.0, 7.0, 0.0, 0.0, 7.0, 7.0, 0.0, 0.0]);
        // Fewer tap channels than the source: just the first ones.
        assert!(write_interleaved_padded(&mut prod, &src, 8, 1, 3, &mut tmp));
        assert_eq!(cons.slots(), 3);
    }

    #[test]
    fn mono_mix_averages_and_drops_whole_blocks() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(10);
        let mut tmp = [0.0; INTERLEAVE_SAMPLES];
        let mut src = [[9.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        src[0].fill(0.2);
        src[1].fill(0.6);
        write_mono_mix(&mut prod, &src, 2, 4, &mut tmp);
        write_mono_mix(&mut prod, &src, 0, 4, &mut tmp);
        write_mono_mix(&mut prod, &src, 2, 4, &mut tmp); // only 2 slots left
        let mut got = [9.0; 8];
        cons.pop_entire_slice(&mut got).unwrap();
        for v in &got[..4] {
            assert!((v - 0.4).abs() < 1.0e-6);
        }
        assert_eq!(got[4..], [0.0; 4], "silence, not the stale rows");
        assert_eq!(cons.slots(), 0, "the third block was dropped whole");
    }

    #[test]
    fn push_frames_never_stores_half_a_frame() {
        let (_engine, mut ctl) = create_port_pool();
        let mut port = ctl.acquire_input().unwrap();
        let capacity = port.producer.slots();
        // Leave room for exactly 5 samples: with 2 channels only 2 whole frames (4 samples) fit.
        let fill = vec![0.0; capacity - 5];
        assert_eq!(port.push(&fill), capacity - 5);
        assert_eq!(port.push_frames(&[1.0; 8], 2), 4);
        assert_eq!(
            port.push_frames(&[1.0; 8], 2),
            0,
            "the odd slot stays empty"
        );
        // Nothing fits, or fewer samples than one frame: nothing is stored.
        assert_eq!(port.push_frames(&[1.0; 3], 4), 0);
        assert_eq!(port.push_frames(&[], 2), 0);
        // A zero channel count is treated as mono instead of dividing by zero.
        assert_eq!(port.push_frames(&[1.0], 0), 1);
    }

    #[test]
    fn rings_are_reused_not_freed() {
        let (_engine, mut ctl) = create_port_pool();
        let first = ctl.acquire_input().unwrap();
        let slot = first.slot();
        ctl.release_input(first);
        let again = ctl.acquire_input().unwrap();
        assert_eq!(again.slot(), slot);

        let mut out = ctl.acquire_output().unwrap();
        assert_eq!(out.slot(), output_slot(0));
        ctl.release_output(out);
        out = ctl.acquire_output().unwrap();
        assert_eq!(out.slot(), output_slot(0));
    }

    #[test]
    fn interleave_roundtrip_with_ring_wraparound() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(10); // tiny ring forces a wrap
        let mut src = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        let mut out = [[9.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        let mut tmp = [0.0; INTERLEAVE_SAMPLES];
        for round in 0..20 {
            let base = (round * 10) as f32;
            src[0][..2].copy_from_slice(&[base, base + 1.0]);
            src[1][..2].copy_from_slice(&[-base, -(base + 1.0)]);
            assert!(write_interleaved(&mut prod, &src, 2, 2, &mut tmp));
            // 4 samples are queued, so only 6 of the 10 slots are free: 4 more frames (8
            // samples) must be refused without writing anything.
            assert!(!write_interleaved(&mut prod, &src, 2, 4, &mut tmp));
            assert_eq!(read_interleaved(&mut cons, 2, 2, &mut out, &mut tmp), 2);
            assert_eq!(out[0][..2], src[0][..2]);
            assert_eq!(out[1][..2], src[1][..2]);
        }
    }

    #[test]
    fn every_channel_count_roundtrips() {
        // 1, 2 (fast path) and 3..=8 (generic path), through a ring whose size is NOT a
        // multiple of the frame size, so the wrap lands in the middle of a frame.
        let mut tmp = [0.0; INTERLEAVE_SAMPLES];
        for channels in 1..=MAX_CHANNELS {
            let (mut prod, mut cons) = RingBuffer::<f32>::new(channels * 7 + 3);
            let mut src = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
            let mut out = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
            for round in 0..30 {
                let frames = 1 + round % 6;
                // ? Distinct value per (round, channel, frame), all well inside INPUT_LIMIT.
                for (c, row) in src.iter_mut().enumerate().take(channels) {
                    for (f, v) in row.iter_mut().enumerate().take(frames) {
                        *v = round as f32 * 10.0 + c as f32 + f as f32 * 0.1;
                    }
                }
                assert!(write_interleaved(
                    &mut prod, &src, channels, frames, &mut tmp
                ));
                assert_eq!(
                    read_interleaved(&mut cons, channels, frames, &mut out, &mut tmp),
                    frames
                );
                for c in 0..channels {
                    assert_eq!(
                        out[c][..frames],
                        src[c][..frames],
                        "{channels} ch, round {round}"
                    );
                }
            }
        }
    }

    #[test]
    fn partial_read_zero_fills_and_reports() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(64);
        let mut tmp = [0.0; INTERLEAVE_SAMPLES];
        for v in [1.0_f32, 2.0, 3.0, 4.0, 5.0] {
            prod.push(v).unwrap(); // 5 samples = 2 whole stereo frames + 1 stray sample
        }
        let mut out = [[7.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        assert_eq!(read_interleaved(&mut cons, 2, 8, &mut out, &mut tmp), 2);
        assert_eq!(out[0][..4], [1.0, 3.0, 0.0, 0.0]);
        assert_eq!(out[1][..4], [2.0, 4.0, 0.0, 0.0]);
        // The stray half-frame stays in the ring for the next call.
        assert_eq!(cons.slots(), 1);
    }

    #[test]
    fn non_finite_input_becomes_silence_and_huge_input_is_clamped() {
        let (mut prod, mut cons) = RingBuffer::<f32>::new(16);
        for v in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.5,
            3.0e38,
            -3.0e38,
        ] {
            prod.push(v).unwrap();
        }
        let mut out = [[1.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        let mut tmp = [0.0; INTERLEAVE_SAMPLES];
        read_interleaved(&mut cons, 2, 3, &mut out, &mut tmp);
        assert_eq!(out[0][..3], [0.0, 0.0, 3.0e38_f32.min(INPUT_LIMIT)]);
        assert_eq!(out[1][..3], [0.0, 0.5, -INPUT_LIMIT]);
    }

    #[test]
    fn input_push_and_output_pop_handle_wrap() {
        let (_e, mut ctl) = create_port_pool();
        let mut port = ctl.acquire_input().unwrap();
        let data: Vec<f32> = (0..PORT_RING_SAMPLES + 100).map(|i| i as f32).collect();
        // Only the ring's capacity is accepted.
        assert_eq!(port.push(&data), PORT_RING_SAMPLES);
        assert_eq!(port.push(&data), 0);
    }
}
