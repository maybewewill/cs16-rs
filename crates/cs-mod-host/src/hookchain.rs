//! Priority-ordered ReAPI-style pre/post hook chains across [`HookId`].

use std::collections::BTreeMap;

use cs_mod_api::{HookId, HookPhase};

#[derive(Debug, Clone)]
pub struct HookSubscriber {
    pub mod_id: String,
    pub priority: i32,
    pub order: usize,
}

#[derive(Debug, Default)]
pub struct HookTable {
    entries: BTreeMap<(HookId, HookPhase), Vec<HookSubscriber>>,
    seq: usize,
}

impl HookTable {
    pub fn register(&mut self, mod_id: &str, hook: HookId, phase: HookPhase, priority: i32) {
        let list = self.entries.entry((hook, phase)).or_default();
        if let Some(existing) = list.iter_mut().find(|s| s.mod_id == mod_id) {
            existing.priority = priority;
        } else {
            self.seq += 1;
            list.push(HookSubscriber {
                mod_id: mod_id.to_string(),
                priority,
                order: self.seq,
            });
        }
        list.sort_by_key(|s| (s.priority, s.order));
    }

    pub fn unregister_mod(&mut self, mod_id: &str) {
        for list in self.entries.values_mut() {
            list.retain(|s| s.mod_id != mod_id);
        }
    }

    pub fn subscribers(&self, hook: HookId, phase: HookPhase) -> Vec<String> {
        self.entries
            .get(&(hook, phase))
            .map(|list| list.iter().map(|s| s.mod_id.clone()).collect())
            .unwrap_or_default()
    }

    pub fn has_any(&self, hook: HookId) -> bool {
        self.has_phase(hook, HookPhase::Pre) || self.has_phase(hook, HookPhase::Post)
    }

    pub fn has_phase(&self, hook: HookId, phase: HookPhase) -> bool {
        self.entries
            .get(&(hook, phase))
            .is_some_and(|list| !list.is_empty())
    }

    /// Bitmask of low `HookId`s (`0..64`) that have at least one Pre or Post subscriber.
    /// Used on hot per-frame engine callbacks (`UpdateClientData`, `GetWeaponData`,
    /// `AddToFullPack`) to skip lock/snapshot/event work in O(1) when unsubscribed.
    pub fn low_hook_mask(&self) -> u64 {
        self.low_hook_mask_where(|_| true)
    }

    /// Bitmask of low `HookId`s (`0..64`) that have at least one Pre or Post subscriber
    /// satisfying `predicate`.
    pub fn low_hook_mask_where(&self, mut predicate: impl FnMut(&str) -> bool) -> u64 {
        let mut mask = 0u64;
        for (&(hook, _), list) in &self.entries {
            let bit = hook as u32;
            if bit < 64 && list.iter().any(|s| predicate(&s.mod_id)) {
                mask |= 1u64 << bit;
            }
        }
        mask
    }
}
