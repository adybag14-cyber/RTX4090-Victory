//! Look ahead within a vehicle material when a draw first requests it.
//! The two storefront captures registered 36 groups of 1–8 PSOs. Only
//! three groups were used. A sibling of the late livery PSO was requested
//! more than eight minutes before it in both runs.

use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::Shader;
use super::make::Pending;

const MAX_GROUPS: usize = 64;
const MAX_MEMBERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    kind: u8,
    signature: u32,
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIVERY_LOOKAHEAD").is_none_or(|v| v != "0"))
}

pub(super) fn entry(stage: &str, name: &str) -> Option<Entry> {
    let (stem, suffix) = name.strip_suffix("_Wrapped")?.rsplit_once('_')?;
    let kind = match (stage, stem) {
        ("mesh", "MS_VS_TransformSkinD_DetailMapsOff_NoDeform") => 0,
        ("mesh", "MSR_VS_TransformSkinD_DetailMapsOff_NoDeform") => 1,
        ("pixel", "PS_VehicleLiveryOnDetailMapsOffDeferred_NoDeform") => 2,
        _ => return None,
    };
    if suffix.len() != 8 || !suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Entry { kind, signature: u32::from_str_radix(suffix, 16).ok()? })
}

fn signature(mesh: Entry, pixel: Entry, state: &str) -> blake3::Hash {
    let mut hash = blake3::Hasher::new();
    hash.update(&[mesh.kind, pixel.kind]);
    hash.update(&mesh.signature.to_le_bytes());
    hash.update(&pixel.signature.to_le_bytes());
    hash.update(state.as_bytes());
    hash.finalize()
}

// IDs remain valid for the lifetime of this process. The registry holds
// weak references so the title remains free to release unused pipelines.
#[derive(Clone, Copy)]
pub(super) struct GroupId(u8);

struct Group {
    signature: blake3::Hash,
    active: bool,
    members: Vec<(String, Weak<Pending>)>,
}

static GROUPS: Mutex<Vec<Group>> = Mutex::new(Vec::new());

pub(super) fn group(shaders: &[Arc<Shader>], state: &str) -> Option<GroupId> {
    let [mesh, pixel] = shaders else { return None };
    if mesh.stage != "mesh" || pixel.stage != "pixel" {
        return None;
    }
    let key = signature(mesh.livery?, pixel.livery?, state);
    let mut groups = GROUPS.lock().unwrap_or_else(|e| e.into_inner());
    let index = match groups.iter().position(|g| g.signature == key) {
        Some(index) => index,
        None if groups.len() < MAX_GROUPS => {
            groups.push(Group { signature: key, active: false, members: Vec::new() });
            groups.len() - 1
        }
        None => return None,
    };
    Some(GroupId(index as u8))
}

impl Group {
    /// Returns true for a newly discovered state if demand already established
    /// that this material and graphics state are in use.
    fn register(&mut self, p: &Arc<Pending>) -> bool {
        if let Some((_, old)) = self.members.iter_mut().find(|(k, _)| k == p.key()) {
            if !self.active && old.strong_count() == 0 {
                *old = Arc::downgrade(p);
            }
            return false;
        }
        if self.members.len() == MAX_MEMBERS {
            return false;
        }
        self.members.push((p.key().to_owned(), Arc::downgrade(p)));
        self.active
    }

    fn activate(&mut self, requested: &str) -> Option<Vec<Arc<Pending>>> {
        if self.active || !self.members.iter().any(|(key, _)| key == requested) {
            return None;
        }
        self.active = true;
        Some(self.members.iter().filter(|(key, _)| key != requested)
            .filter_map(|(_, member)| member.upgrade()).collect())
    }
}

pub(super) fn register(group: GroupId, p: &Arc<Pending>) -> bool {
    GROUPS.lock().unwrap_or_else(|e| e.into_inner())[usize::from(group.0)].register(p)
}

pub(super) fn activate(group: GroupId, requested: &str) -> Option<Vec<Arc<Pending>>> {
    GROUPS.lock().unwrap_or_else(|e| e.into_inner())[usize::from(group.0)].activate(requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(n: u8) -> Arc<Pending> {
        let stage = super::super::shader("vertex", &[17, 29, 41, n]);
        Arc::new(Pending::new(vec![stage], None))
    }

    fn group() -> Group {
        Group { signature: blake3::hash(b"test"), active: false, members: Vec::new() }
    }

    #[test]
    fn groups_match_stage_entries_and_all_graphics_state() {
        let ms = entry("mesh", "MS_VS_TransformSkinD_DetailMapsOff_NoDeform_34f92402_Wrapped").unwrap();
        let mirrored = entry("mesh", "MSR_VS_TransformSkinD_DetailMapsOff_NoDeform_34f92402_Wrapped").unwrap();
        let ps = entry("pixel", "PS_VehicleLiveryOnDetailMapsOffDeferred_NoDeform_34f92402_Wrapped").unwrap();
        let other = entry("pixel", "PS_VehicleLiveryOnDetailMapsOffDeferred_NoDeform_34f92403_Wrapped").unwrap();
        let state = signature(ms, ps, "back faces, depth write");
        assert_ne!(state, signature(mirrored, ps, "back faces, depth write"));
        assert_ne!(state, signature(ms, other, "back faces, depth write"));
        assert_ne!(state, signature(ms, ps, "front faces, depth write"));
        assert!(entry("pixel", "PS_VehicleLiveryOffDetailMapsOffDeferred_34f92402_Wrapped").is_none());
        assert!(entry("compute", "PS_VehicleLiveryOnDetailMapsOffDeferred_NoDeform_34f92402_Wrapped").is_none());
        assert!(entry("mesh", "MS_VS_TransformSkinD_DetailMapsOff_NoDeform_34f9240Z_Wrapped").is_none());
    }

    #[test]
    fn demand_activates_live_siblings_once_and_admits_late_members() {
        let mut g = group();
        let (asked, sibling, gone, late) = (pending(0), pending(1), pending(2), pending(3));
        for p in [&asked, &sibling, &gone, &sibling] {
            assert!(!g.register(p));
        }
        drop(gone);
        let jobs = g.activate(asked.key()).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(Arc::ptr_eq(&jobs[0], &sibling));
        assert!(g.activate(sibling.key()).is_none());
        assert!(g.register(&late));
        assert!(!g.register(&late));
    }

    #[test]
    fn excess_or_duplicate_states_do_not_expand_a_group() {
        let mut g = group();
        let states: Vec<_> = (0..=MAX_MEMBERS as u8).map(pending).collect();
        for p in &states {
            assert!(!g.register(p));
        }
        assert_eq!(g.members.len(), MAX_MEMBERS);
        assert!(g.activate(states[MAX_MEMBERS].key()).is_none());
        assert_eq!(g.activate(states[0].key()).unwrap().len(), MAX_MEMBERS - 1);
        assert!(!g.register(states.last().unwrap()));
        assert!(!g.register(&pending(1)));
    }
}
