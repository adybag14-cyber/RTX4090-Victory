//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use std::sync::atomic::AtomicU64;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

// The same 256 MiB formerly used for idle BAR blocks also bounds live ones.
const BAR_LIMIT: u64 = 256 << 20;
static BAR_BYTES: AtomicU64 = AtomicU64::new(0);
static BAR_PAYLOAD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

struct BarLease<'a> {
    live: &'a AtomicU64,
    size: u64,
}

impl<'a> BarLease<'a> {
    fn reserve(live: &'a AtomicU64, size: u64, memory: Option<[u64; 4]>) -> Option<Self> {
        let [budget, used, ..] = memory?;
        // Keep a fifth of the current DXGI local budget available. Count all
        // of our reservations against the slack, even if DXGI already sees
        // some of them, so concurrent allocations cannot spend it twice.
        let allowance = (budget - budget / 5).saturating_sub(used).min(BAR_LIMIT);
        live.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |held| {
            held.checked_add(size).filter(|&total| total <= allowance)
        }).ok()?;
        Some(Self { live, size })
    }
}

impl Drop for BarLease<'_> {
    fn drop(&mut self) {
        self.live.fetch_sub(self.size, Ordering::Relaxed);
    }
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    // Declared after the resource: held until it is dropped, including while
    // pooled and while a submission is still in flight.
    bar: Option<BarLease<'static>>,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { BAR_LIMIT } else { 768 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    let size = size.max(8 << 20).next_power_of_two();
    let mapped = if on_card() && host.mapped_card_memory() {
        BarLease::reserve(&BAR_BYTES, size, host.video_memory()).and_then(|lease| {
            host.mapped_card_buffer(size, false).map(|buffer| (buffer, lease))
        })
    } else {
        None
    };
    let ((buffer, data), bar) = match mapped {
        Some((buffer, lease)) => (buffer, Some(lease)),
        None => (host.upload_buffer(size)?, None),
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
        bar,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Actual staging payload by backing, including eight bytes per scatter pair.
pub(super) fn report_bar(frames: f64) {
    if on_card() {
        let [ordinary, bar] = BAR_PAYLOAD.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames / (1 << 20) as f64);
        tracing::info!(ordinary_mib = ordinary, gpu_upload_mib = bar, reserved_mib = BAR_BYTES.load(Ordering::Relaxed) >> 20,
            "submission staging payload per frame");
    }
}

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Place a copy's long runs first, then all its scatter pairs. Count the
/// pairs of each work chunk while classifying the runs. The callback gets
/// the number of offset/value pairs preceding its chunk.
fn layout<'a>(ranges: &'a [(usize, usize)], at: &mut u64, mut scatter: impl FnMut(&'a [(usize, usize)], usize)) -> Copy {
    let mut runs = Vec::new();
    let mut words = 0;
    for chunk in ranges.chunks(RUNS_AT_A_TIME) {
        let first = words;
        for &(a, b) in chunk {
            let n = b - a;
            if short(a, n) {
                words += n / 4;
            } else {
                runs.push((a, *at, n));
                *at += (n as u64).next_multiple_of(16);
            }
        }
        if words > first {
            scatter(chunk, first);
        }
    }
    let pairs = (*at, words as u32);
    *at += (words as u64 * 8).next_multiple_of(16);
    Copy { runs, pairs }
}

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[crate::shadow::DirtyCard]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    let mut at = 0;
    let mut copies = Vec::with_capacity(dirty.len());
    let mut work = Vec::new();
    for (i, (shadow, ranges)) in dirty.iter().enumerate() {
        let from = shadow.card_data() as usize;
        copies.push(layout(ranges, &mut at, |chunk, first| work.push((i, from, chunk, first))));
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    let mut moves = Vec::new();
    for ((shadow, _), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
    }
    let one = |i: usize| {
        let (copy, from, ranges, first) = work[i];
        let mut to = (memory.data + copies[copy].pairs.0 as usize + first * 8) as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|&&(a, b)| short(a, b - a)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    crate::land::each_under(work.len(), &one);
    let bytes: u64 = moves.iter().map(|m| m.2 as u64).sum();
    let words: u64 = copies.iter().map(|c| u64::from(c.pairs.1)).sum();
    STATS[0].fetch_add(bytes, Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(words, Ordering::Relaxed);
    if on_card() {
        BAR_PAYLOAD[usize::from(memory.bar.is_some())].fetch_add(bytes + words * 8, Ordering::Relaxed);
    }
    crate::shadow::copy_all(moves);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[crate::shadow::DirtyCard],
        looked: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(test)]
mod tests {
    use super::{AtomicU64, BAR_LIMIT, BarLease, Ordering, RUNS_AT_A_TIME, layout};

    #[test]
    fn bar_staging_requires_room_and_holds_it_until_release() {
        let live = AtomicU64::new(0);
        let size = 8 << 20;
        assert!(BarLease::reserve(&live, size, None).is_none());
        assert!(BarLease::reserve(&live, size, Some([0, 0, 0, 0])).is_none());
        let room = Some([100 << 20, 72 << 20, 0, 0]);
        let lease = BarLease::reserve(&live, size, room).unwrap();
        assert!(BarLease::reserve(&live, size, room).is_none());
        let ample = Some([u64::MAX, 0, 0, 0]);
        assert!(BarLease::reserve(&live, u64::MAX, ample).is_none());
        let rest = BarLease::reserve(&live, BAR_LIMIT - size, ample).unwrap();
        assert!(BarLease::reserve(&live, 1, ample).is_none());
        drop((rest, lease));
        assert_eq!(live.load(Ordering::Relaxed), 0);
        assert!(BarLease::reserve(&live, size, room).is_some());
    }

    #[test]
    fn mixed_chunks_keep_each_owned_byte_at_its_recorded_offset() {
        let mut ranges: Vec<_> = (0..RUNS_AT_A_TIME - 1).map(|i| (i * 16, i * 16 + 8)).collect();
        let end = RUNS_AT_A_TIME * 16;
        ranges.extend([(end, end + 260), (end + 261, end + 265), (end + 268, end + 272)]);
        let mut chunks = Vec::new();
        let mut at = 32;
        let copy = layout(&ranges, &mut at, |chunk, first| chunks.push((chunk.len(), first)));
        let first_words = 2 * (RUNS_AT_A_TIME - 1);
        assert_eq!(chunks, [(RUNS_AT_A_TIME, 0), (2, first_words)]);
        assert_eq!(copy.runs, [(end, 32, 260), (end + 261, 304, 4)]);
        assert_eq!(copy.pairs, (320, first_words as u32 + 1));
        assert_eq!(at, (320 + 8 * (first_words as u64 + 1)).next_multiple_of(16));
        let next = layout(&[(3, 7)], &mut at, |_, _| panic!("an unaligned send has no scatter"));
        assert_eq!(next.runs[0].1, next.pairs.0 - 16);
        assert_eq!(next.pairs, (at, 0));
    }
}
