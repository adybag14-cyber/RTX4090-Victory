//! Optional observation of the base skin input of the known decoration bakers.

use super::{BAKE_PIXEL_SHADERS, HostPipeline, State};
use crate::descriptor::{Heap, View, host::HostHeap};
use std::sync::{OnceLock, atomic::{AtomicU64, Ordering}};

#[derive(Debug)]
struct Binding {
    record: u64,
    view: View,
    host_matches: bool,
    stable: bool,
}

impl Binding {
    fn read(slot: u32, heap: &Heap, host: &HostHeap) -> Option<Self> {
        let handle = heap.handle(slot)?;
        let (view, record) = host.prepare_bake_slot(slot, handle)?;
        let host_matches = host.texture_slot_made_from(slot, handle);
        let stable = host.slot_still_at(handle, record);
        Some(Self { record, view, host_matches, stable })
    }
}

pub(super) struct Trace {
    serial: u64,
    cbvs: u32,
    cbv_dword: Option<u32>,
    pub(super) slot: Option<u32>,
    before: Option<Binding>,
    pub(super) source: &'static str,
    held: std::sync::Weak<crate::resource::Holds>,
    before_upload: Option<(u32, crate::texture::Digest)>,
    publications: u32,
    accepted: u32,
}

impl Trace {
    pub(super) fn begin(p: &HostPipeline) -> Option<Self> {
        static ON: OnceLock<bool> = OnceLock::new();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_BAKE_BASE_TRACE").is_some_and(|v| v == "1"))
            || !p.stages.last().is_some_and(|s| BAKE_PIXEL_SHADERS.contains(&s.shader.hash.as_str()))
        {
            return None;
        }
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        (serial < 256).then_some(Self {
            serial, cbvs: 0, cbv_dword: None, slot: None, before: None,
            source: "base not inspected", held: Default::default(), before_upload: None,
            publications: 0, accepted: 0,
        })
    }

    /// Reuse the words read by bake_sources. Multiple possible CBVs must
    /// not be reported as a uniquely identified base input.
    pub(super) fn cbv(&mut self, dword: u32, words: &[u32]) {
        self.cbvs += 1;
        self.cbv_dword = (self.cbvs == 1).then_some(dword);
        self.slot = self.cbv_dword.and_then(|_| words.get(0x20 / 4).copied());
    }

    pub(super) fn before_repair(&mut self, heap: &Heap, host: &HostHeap) {
        self.before = self.slot.and_then(|s| Binding::read(s, heap, host));
    }

    /// Observe the existing upload ledger without retaining a GPU resource
    /// or hashing/remapping title memory just for this trace.
    pub(super) fn watch_copy(&mut self, resource: super::This) {
        if let Some(copy) = crate::resource::made_copy(resource) {
            self.before_upload = *copy.holds.lock().unwrap_or_else(|e| e.into_inner());
            self.held = std::sync::Arc::downgrade(&copy.holds);
        }
    }

    pub(super) fn publication(&mut self, slot: u32, accepted: bool) {
        if self.slot == Some(slot) {
            self.publications += 1;
            self.accepted += u32::from(accepted);
        }
    }

    pub(super) fn finish(self, state: &State, p: &HostPipeline, heap: &Heap, host: &HostHeap) {
        let after = self.slot.and_then(|s| Binding::read(s, heap, host));
        let after_upload = self.held.upgrade().and_then(|h| *h.lock().unwrap_or_else(|e| e.into_inner()));
        let fields = |binding: &Binding| (binding.record, binding.host_matches, binding.stable);
        tracing::info!(target: "victory_gpu::pipeline::bake_base",
            serial = self.serial, frame = crate::frame::current(), shader = %p.stages.last().unwrap().shader.hash,
            pixel_table = 1, cbvs = self.cbvs, cbv_dword = ?self.cbv_dword, base_slot = ?self.slot,
            host_slots = host.count(), guest_slot_exists = ?self.slot.map(|i| heap.handle(i).is_some()),
            before_record_match_stable = ?self.before.as_ref().map(fields),
            after_record_match_stable = ?after.as_ref().map(fields),
            before_view = ?self.before.as_ref().map(|v| &v.view), after_view = ?after.as_ref().map(|v| &v.view),
            source = self.source, publications = self.publications, accepted = self.accepted,
            upload_ledger_before = ?self.before_upload, upload_ledger_after = ?after_upload,
            targets = ?state.targets, scissor = ?state.scissors.first(),
            "decoration bake base input after synchronous preparation");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_input_requires_one_readable_cbv_and_counts_only_its_publications() {
        let mut trace = Trace { serial: 0, cbvs: 0, cbv_dword: None, slot: None, before: None,
            source: "base not inspected", held: Default::default(), before_upload: None, publications: 0, accepted: 0 };
        trace.cbv(8, &[100; 9]);
        assert_eq!((trace.cbv_dword, trace.slot), (Some(8), Some(100)));
        trace.publication(90, true);
        trace.publication(100, false);
        trace.publication(100, true);
        assert_eq!((trace.publications, trace.accepted), (2, 1));
        trace.cbv(24, &[10; 8]);
        assert_eq!((trace.cbv_dword, trace.slot), (None, None));
    }
}
