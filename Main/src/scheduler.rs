//! Bounded collection tasks. Only active collections consume threads.
use std::{
    collections::{BTreeMap, VecDeque},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

pub struct Lane<T> {
    capacity: usize,
    active: BTreeMap<String, Receiver<T>>,
    disconnected: Vec<String>,
    notify_dispatcher: bool,
}

impl<T: Send + 'static> Lane<T> {
    /// Wake the dispatching thread for preparation and submission results.
    pub fn new_notifying(capacity: usize) -> Self {
        Self {
            notify_dispatcher: true,
            ..Self::new(capacity)
        }
    }

    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            capacity,
            active: BTreeMap::new(),
            disconnected: Vec::new(),
            notify_dispatcher: false,
        }
    }

    pub fn has_capacity(&self) -> bool {
        self.active.len() < self.capacity
    }

    pub fn contains(&self, key: &str) -> bool {
        self.active.contains_key(key)
    }

    pub fn take_disconnected(&mut self) -> Vec<String> {
        std::mem::take(&mut self.disconnected)
    }

    pub fn start(&mut self, key: String, work: impl FnOnce() -> T + Send + 'static) -> bool {
        if self.active.len() >= self.capacity || self.active.contains_key(&key) {
            return false;
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let dispatcher = self
            .notify_dispatcher
            .then(crate::runtime::Dispatcher::current);
        if std::thread::Builder::new()
            .name("oracle-collection".into())
            .spawn(move || {
                if sender.send(work()).is_ok()
                    && let Some(dispatcher) = dispatcher
                {
                    dispatcher.notify();
                }
            })
            .is_err()
        {
            return false;
        }
        self.active.insert(key, receiver);
        true
    }

    pub fn poll(&mut self) -> Vec<(String, T)> {
        let mut complete = Vec::new();
        let mut remove = Vec::new();
        for (key, receiver) in &self.active {
            match receiver.try_recv() {
                Ok(value) => {
                    complete.push((key.clone(), value));
                    remove.push(key.clone());
                }
                Err(TryRecvError::Disconnected) => {
                    self.disconnected.push(key.clone());
                    remove.push(key.clone());
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        for key in remove {
            self.active.remove(&key);
        }
        complete
    }
}

/// Identity of one observed job head and selected-chain generation.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct JobKey {
    pub id: String,
    pub head: String,
    pub generation: u64,
}

struct Entry {
    key: JobKey,
    active: bool,
    queued_at: Instant,
    first_seen_ms: u64,
    queue: usize,
    stake_ready: bool,
}

/// The caller revisits rejected candidates with its Indexer keyset cursor.
pub struct Registry {
    capacity: usize,
    entries: BTreeMap<String, Entry>,
    // Phase zero, phase-one receipts, phase-one admissions.
    queues: [VecDeque<String>; 3],
    turn: usize,
}

impl Registry {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            capacity,
            entries: BTreeMap::new(),
            queues: [VecDeque::new(), VecDeque::new(), VecDeque::new()],
            turn: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn has_capacity(&self) -> bool {
        self.len() < self.capacity
    }
    pub fn is_current(&self, key: &JobKey) -> bool {
        self.entries
            .get(&key.id)
            .is_some_and(|entry| entry.key == *key)
    }

    /// False means duplicate, invalid phase, or full; a full caller must revisit the candidate.
    pub fn offer(
        &mut self,
        key: JobKey,
        phase: u8,
        first_seen_ms: u64,
        admission_hint: bool,
        now: Instant,
    ) -> bool {
        self.offer_with_stake_ready(key, phase, first_seen_ms, admission_hint, false, now)
    }

    /// Reserve part of the bounded queue for API and phase-zero work while
    /// frozen phase-one candidates wait for the shared stake.
    pub fn offer_with_stake_ready(
        &mut self,
        key: JobKey,
        phase: u8,
        first_seen_ms: u64,
        admission_hint: bool,
        stake_ready: bool,
        now: Instant,
    ) -> bool {
        if phase > 1 {
            return false;
        }
        let queue = match (phase, admission_hint) {
            (0, _) => 0,
            (1, false) => 1,
            (1, true) => 2,
            _ => unreachable!(),
        };
        let mut duplicate = false;
        let mut queued_at = now;
        if phase == 1 && stake_ready && self.capacity > 1 {
            let reserved = (self.capacity / 4).max(1);
            let stake_quota = self.capacity - reserved;
            let stake_count = self
                .entries
                .iter()
                .filter(|(id, entry)| *id != &key.id && entry.queue != 0 && entry.stake_ready)
                .count();
            if stake_count >= stake_quota {
                return false;
            }
        }
        if let Some(existing) = self.entries.get(&key.id) {
            if existing.key == key {
                if existing.active {
                    return false;
                }
                if existing.queue == queue
                    && existing.first_seen_ms == first_seen_ms
                    && existing.stake_ready == stake_ready
                {
                    return false;
                }
                duplicate = true;
                queued_at = existing.queued_at;
            }
            if existing.key.generation > key.generation {
                return false;
            }
            self.remove_id(&key.id);
        }
        if !self.has_capacity() {
            if stake_ready {
                return false;
            }
            // A full stake backlog must not prevent later API collection or
            // phase-zero work. The due-page cursor will revisit an evicted job.
            // Keep the oldest confirmed Admit when choosing a victim.
            let victim = self
                .entries
                .iter()
                .filter(|(_, entry)| !entry.active && entry.queue != 0 && entry.stake_ready)
                .max_by_key(|(id, entry)| (entry.queue == 1, entry.first_seen_ms, id.as_str()))
                .map(|(id, _)| id.clone());
            let Some(victim) = victim else {
                return false;
            };
            self.remove_id(&victim);
        }
        let position = if phase == 0 {
            self.queues[queue].len()
        } else {
            self.queues[queue]
                .iter()
                .position(|id| {
                    let existing = &self.entries[id];
                    (first_seen_ms, key.id.as_str())
                        < (existing.first_seen_ms, existing.key.id.as_str())
                })
                .unwrap_or(self.queues[queue].len())
        };
        self.queues[queue].insert(position, key.id.clone());
        self.entries.insert(
            key.id.clone(),
            Entry {
                key,
                active: false,
                queued_at,
                first_seen_ms,
                queue,
                stake_ready,
            },
        );
        !duplicate
    }

    /// Marks a queued or active job as having a frozen API observation.
    /// The live chain and journal still decide whether a stake action is valid.
    pub fn set_stake_ready(&mut self, key: &JobKey, ready: bool) -> bool {
        let Some(entry) = self.entries.get_mut(&key.id) else {
            return false;
        };
        if entry.key != *key {
            return false;
        }
        entry.stake_ready = ready;
        true
    }

    pub fn dispatch(&mut self, now: Instant) -> Option<JobKey> {
        self.dispatch_mode(now, false)
    }

    /// Keep frozen phase-one jobs queued while another stake spend is pending.
    /// Unfrozen phase-one jobs can still collect API data, and phase zero runs.
    pub fn dispatch_without_stake(&mut self, now: Instant) -> Option<JobKey> {
        self.dispatch_mode(now, true)
    }

    fn dispatch_mode(&mut self, now: Instant, stake_busy: bool) -> Option<JobKey> {
        let preferred = if self.turn < 2 { 1 } else { 0 };
        let other = 1 - preferred;
        let phase_one = [2, 1].into_iter().find_map(|queue| {
            self.queues[queue]
                .iter()
                .position(|id| !stake_busy || !self.entries[id].stake_ready)
                .map(|position| (queue, position))
        });
        let aged = |phase: usize| {
            (if phase == 0 {
                self.queues[0].front()
            } else {
                phase_one.and_then(|(queue, position)| self.queues[queue].get(position))
            })
            .and_then(|id| self.entries.get(id))
            .is_some_and(|entry| {
                now.saturating_duration_since(entry.queued_at) >= Duration::from_secs(30)
            })
        };
        let phase = if aged(other) && !aged(preferred) {
            other
        } else if (preferred == 0 && !self.queues[0].is_empty())
            || (preferred == 1 && phase_one.is_some())
        {
            preferred
        } else {
            other
        };
        let (queue, position) = if phase == 0 { (0, 0) } else { phase_one? };
        let id = self.queues[queue].remove(position)?;
        self.turn = (self.turn + 1) % 3;
        let entry = self.entries.get_mut(&id)?;
        entry.active = true;
        Some(entry.key.clone())
    }

    /// Return a dispatched job to its original priority after a transient gate.
    pub fn requeue(&mut self, key: &JobKey) -> bool {
        let Some(entry) = self.entries.get(&key.id) else {
            return false;
        };
        if entry.key != *key || !entry.active {
            return false;
        }
        let queue = entry.queue;
        let first_seen_ms = entry.first_seen_ms;
        let position = if queue == 0 {
            0
        } else {
            self.queues[queue]
                .iter()
                .position(|id| {
                    let existing = &self.entries[id];
                    (first_seen_ms, key.id.as_str())
                        < (existing.first_seen_ms, existing.key.id.as_str())
                })
                .unwrap_or(self.queues[queue].len())
        };
        self.queues[queue].insert(position, key.id.clone());
        self.entries.get_mut(&key.id).unwrap().active = false;
        true
    }

    pub fn finish(&mut self, key: &JobKey) {
        if self.is_current(key) {
            self.remove_id(&key.id);
        }
    }

    pub fn invalidate(&mut self, id: &str) {
        self.remove_id(id);
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        for queue in &mut self.queues {
            queue.clear();
        }
        self.turn = 0;
    }
    fn remove_id(&mut self, id: &str) {
        self.entries.remove(id);
        for queue in &mut self.queues {
            queue.retain(|queued| queued != id);
        }
    }
}

/// Rotate the next scan start so repeatedly busy early keys cannot monopolize slots.
pub fn rotate_scan<T>(jobs: &mut [T], next: &mut usize) {
    if !jobs.is_empty() {
        let offset = *next % jobs.len();
        jobs.rotate_left(offset);
        *next = (offset + 1) % jobs.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Barrier},
        time::{Duration, Instant},
    };

    #[test]
    fn idle_wake_publishes_lane_result_to_dispatcher() {
        let mut lane = Lane::new_notifying(1);
        assert!(lane.start("job".into(), || 42));
        let start = Instant::now();
        crate::runtime::wait_or_stop(
            &std::sync::atomic::AtomicBool::new(false),
            Duration::from_millis(250),
        );
        assert!(start.elapsed() < Duration::from_millis(200));
        assert_eq!(lane.poll(), vec![("job".into(), 42)]);
    }

    #[test]
    fn three_hundred_tasks_complete_with_a_fixed_lane_capacity() {
        let mut lane = Lane::new(8);
        let mut next = 0;
        let mut completed = std::collections::BTreeSet::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while completed.len() < 300 {
            while next < 300 && lane.has_capacity() {
                let value = next;
                assert!(lane.start(value.to_string(), move || value));
                next += 1;
            }
            assert!(lane.active.len() <= 8);
            completed.extend(lane.poll().into_iter().map(|(_, value)| value));
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(completed, (0..300).collect());
    }

    #[test]
    fn disconnected_task_releases_its_slot_and_reports_key() {
        let mut lane = Lane::<usize>::new(1);
        assert!(lane.start("failed".into(), || panic!("synthetic failure")));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !lane.has_capacity() && Instant::now() < deadline {
            lane.poll();
            std::thread::yield_now();
        }
        assert!(lane.has_capacity());
        assert_eq!(lane.take_disconnected(), vec!["failed"]);
        assert!(lane.start("next".into(), || 2));
    }

    #[test]
    fn rotating_three_hundred_due_jobs_eventually_offers_every_key() {
        let mut next = 0;
        let mut offered = std::collections::BTreeSet::new();
        for _ in 0..300 {
            let mut due: Vec<_> = (0..300).collect();
            rotate_scan(&mut due, &mut next);
            offered.extend(due.into_iter().take(8));
        }
        assert_eq!(offered, (0..300).collect());
    }

    #[test]
    fn bounded_registry_visits_300_and_weights_phases() {
        let mut registry = Registry::new(16);
        let mut next = 0;
        let mut seen = std::collections::BTreeSet::new();
        while seen.len() < 300 {
            while next < 300 {
                let key = JobKey {
                    id: format!("{next:04}"),
                    head: "head".into(),
                    generation: 1,
                };
                if !registry.offer(key, (next % 2) as u8, next as u64, false, Instant::now()) {
                    break;
                }
                next += 1;
            }
            assert!(registry.len() <= 16);
            let key = registry.dispatch(Instant::now()).unwrap();
            assert!(seen.insert(key.id.clone()));
            registry.finish(&key);
        }
        assert_eq!(seen.len(), 300);
        for id in 0..6 {
            assert!(registry.offer(
                JobKey {
                    id: format!("p1-{id}"),
                    head: "h".into(),
                    generation: 1
                },
                1,
                id,
                false,
                Instant::now()
            ));
            assert!(registry.offer(
                JobKey {
                    id: format!("p0-{id}"),
                    head: "h".into(),
                    generation: 1
                },
                0,
                id,
                false,
                Instant::now()
            ));
        }
        let phases: Vec<_> = (0..6)
            .map(|_| registry.dispatch(Instant::now()).unwrap().id)
            .collect();
        assert_eq!(phases.iter().filter(|v| v.starts_with("p1")).count(), 4);
        assert_eq!(phases.iter().filter(|v| v.starts_with("p0")).count(), 2);
    }

    #[test]
    fn stale_head_is_invalidated_and_duplicate_is_not_dispatched() {
        let mut registry = Registry::new(3);
        let old = JobKey {
            id: "job".into(),
            head: "old".into(),
            generation: 0,
        };
        let new = JobKey {
            id: "job".into(),
            head: "new".into(),
            generation: 1,
        };
        assert!(registry.offer(old.clone(), 0, 0, false, Instant::now()));
        assert!(registry.offer(new.clone(), 1, 0, false, Instant::now()));
        assert_eq!(registry.dispatch(Instant::now()), Some(new.clone()));
        assert!(!registry.offer(new.clone(), 1, 0, false, Instant::now()));
        assert!(!registry.is_current(&old));
        registry.finish(&new);
    }

    #[test]
    fn aged_phase_zero_is_promoted_and_old_generation_cannot_replace_new() {
        let mut registry = Registry::new(4);
        let now = Instant::now();
        let old_phase = JobKey {
            id: "old-phase".into(),
            head: "a".into(),
            generation: 1,
        };
        let fresh_phase = JobKey {
            id: "fresh-phase".into(),
            head: "b".into(),
            generation: 3,
        };
        assert!(registry.offer(old_phase.clone(), 0, 0, false, now));
        assert!(registry.offer(
            fresh_phase.clone(),
            1,
            0,
            false,
            now + Duration::from_secs(31)
        ));
        assert!(!registry.offer(
            JobKey {
                generation: 2,
                ..fresh_phase.clone()
            },
            1,
            0,
            false,
            now
        ));
        assert_eq!(
            registry.dispatch(now + Duration::from_secs(31)),
            Some(old_phase)
        );
        assert!(registry.is_current(&fresh_phase));
    }

    #[test]
    fn admission_hint_precedes_older_receipt_without_starving_phase_zero() {
        let mut registry = Registry::new(8);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        assert!(registry.offer(key("receipt"), 1, 10, false, now));
        assert!(registry.offer(key("admit"), 1, 20, true, now));
        assert!(registry.offer(key("activate"), 0, 0, false, now));
        assert_eq!(registry.dispatch(now).unwrap().id, "admit");
        assert_eq!(registry.dispatch(now).unwrap().id, "receipt");
        assert_eq!(registry.dispatch(now).unwrap().id, "activate");
    }

    #[test]
    fn phase_one_orders_by_first_seen_then_id_not_offer_order() {
        let mut registry = Registry::new(8);
        let now = Instant::now();
        for (id, first_seen_ms) in [("z", 30), ("b", 10), ("a", 10), ("c", 20)] {
            assert!(registry.offer(
                JobKey {
                    id: id.into(),
                    head: "head".into(),
                    generation: 1,
                },
                1,
                first_seen_ms,
                false,
                now
            ));
        }
        let ids: Vec<_> = (0..4).map(|_| registry.dispatch(now).unwrap().id).collect();
        assert_eq!(ids, ["a", "b", "c", "z"]);
    }

    #[test]
    fn admissions_are_oldest_first_even_when_receipts_arrived_earlier() {
        let mut registry = Registry::new(8);
        let now = Instant::now();
        for (id, first_seen_ms, admission_hint) in [
            ("receipt", 1, false),
            ("late-admission", 30, true),
            ("early-admission", 10, true),
        ] {
            assert!(registry.offer(
                JobKey {
                    id: id.into(),
                    head: "head".into(),
                    generation: 1,
                },
                1,
                first_seen_ms,
                admission_hint,
                now
            ));
        }
        let ids: Vec<_> = (0..3).map(|_| registry.dispatch(now).unwrap().id).collect();
        assert_eq!(ids, ["early-admission", "late-admission", "receipt"]);
    }

    #[test]
    fn newer_head_replaces_queued_priority_without_duplicate_dispatch() {
        let mut registry = Registry::new(3);
        let now = Instant::now();
        let old = JobKey {
            id: "job".into(),
            head: "old".into(),
            generation: 1,
        };
        let new = JobKey {
            id: "job".into(),
            head: "new".into(),
            generation: 2,
        };
        assert!(registry.offer(old.clone(), 1, 10, false, now));
        assert!(registry.offer(new.clone(), 1, 20, true, now));
        assert!(!registry.offer(old, 1, 10, false, now));
        assert_eq!(registry.dispatch(now), Some(new.clone()));
        registry.finish(&new);
        assert!(registry.dispatch(now).is_none());
    }

    #[test]
    fn same_head_hint_reversion_reorders_without_second_entry() {
        let mut registry = Registry::new(3);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        assert!(registry.offer(key("former-admit"), 1, 10, true, now));
        assert!(registry.offer(key("still-admit"), 1, 20, true, now));
        assert!(!registry.offer(key("former-admit"), 1, 10, false, now));
        assert_eq!(registry.len(), 2);
        assert_eq!(registry.dispatch(now).unwrap().id, "still-admit");
        assert_eq!(registry.dispatch(now).unwrap().id, "former-admit");
    }

    #[test]
    fn stake_busy_preserves_older_admission_and_dispatches_api_work() {
        let mut registry = Registry::new(4);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        let older_admission = key("older-admission");
        let younger_api = key("younger-api");
        let phase_zero = key("phase-zero");
        assert!(registry.offer(older_admission.clone(), 1, 10, true, now));
        assert!(registry.offer(younger_api.clone(), 1, 20, false, now));
        assert!(registry.offer(phase_zero.clone(), 0, 0, false, now));
        assert!(registry.set_stake_ready(&older_admission, true));
        assert_eq!(
            registry.dispatch_without_stake(now),
            Some(younger_api.clone())
        );
        registry.finish(&younger_api);
        assert_eq!(
            registry.dispatch_without_stake(now),
            Some(phase_zero.clone())
        );
        registry.finish(&phase_zero);
        assert_eq!(registry.dispatch_without_stake(now), None);
        assert!(registry.is_current(&older_admission));
        assert_eq!(registry.dispatch(now), Some(older_admission));
    }

    #[test]
    fn requeue_restores_the_original_priority_after_stake_race() {
        let mut registry = Registry::new(3);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        let older = key("older");
        let younger = key("younger");
        assert!(registry.offer(older.clone(), 1, 10, true, now));
        assert!(registry.offer(younger.clone(), 1, 20, true, now));
        assert_eq!(registry.dispatch(now), Some(older.clone()));
        assert!(registry.requeue(&older));
        assert_eq!(registry.dispatch(now), Some(older));
        assert_eq!(registry.dispatch(now), Some(younger));
    }

    #[test]
    fn full_stake_backlog_reserves_a_slot_for_later_api_work() {
        let mut registry = Registry::new(3);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        let oldest = key("oldest-admission");
        assert!(registry.offer_with_stake_ready(oldest.clone(), 1, 10, true, true, now));
        assert!(registry.offer_with_stake_ready(key("other-frozen"), 1, 20, false, true, now));
        assert!(!registry.offer_with_stake_ready(key("third-frozen"), 1, 30, false, true, now));
        assert!(registry.offer_with_stake_ready(key("api"), 1, 40, false, false, now));
        assert_eq!(registry.len(), 3);
        assert_eq!(registry.dispatch_without_stake(now).unwrap().id, "api");
        assert!(registry.is_current(&oldest));
        assert_eq!(registry.dispatch(now).unwrap().id, "oldest-admission");
    }

    #[test]
    fn rejected_stake_hint_update_keeps_existing_api_candidate() {
        let mut registry = Registry::new(3);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        let api = key("api");
        assert!(registry.offer_with_stake_ready(key("admit"), 1, 10, true, true, now));
        assert!(registry.offer_with_stake_ready(key("receipt"), 1, 20, false, true, now));
        assert!(registry.offer_with_stake_ready(api.clone(), 1, 30, false, false, now));
        assert!(!registry.offer_with_stake_ready(api.clone(), 1, 30, false, true, now));
        assert_eq!(registry.len(), 3);
        assert!(registry.is_current(&api));
        assert_eq!(registry.dispatch_without_stake(now), Some(api));
    }

    #[test]
    fn reorg_clear_releases_all_queued_and_active_slots() {
        let mut registry = Registry::new(2);
        let now = Instant::now();
        let old = JobKey {
            id: "old".into(),
            head: "head".into(),
            generation: 1,
        };
        assert!(registry.offer_with_stake_ready(old.clone(), 1, 10, true, true, now));
        assert_eq!(registry.dispatch(now), Some(old.clone()));
        registry.clear();
        assert!(!registry.is_current(&old));
        assert!(registry.is_empty());
        let replacement = JobKey {
            generation: 2,
            ..old
        };
        assert!(registry.offer_with_stake_ready(replacement.clone(), 1, 10, true, true, now));
        assert_eq!(registry.dispatch(now), Some(replacement));
    }

    #[test]
    fn full_queue_evicts_newest_frozen_candidate_for_later_phase_zero() {
        let mut registry = Registry::new(3);
        let now = Instant::now();
        let key = |id: &str| JobKey {
            id: id.into(),
            head: "head".into(),
            generation: 1,
        };
        let oldest = key("oldest-admission");
        let newer = key("newer-receipt");
        assert!(registry.offer_with_stake_ready(oldest.clone(), 1, 10, true, true, now));
        assert!(registry.offer_with_stake_ready(newer.clone(), 1, 20, false, true, now));
        assert!(registry.offer_with_stake_ready(key("api"), 1, 30, false, false, now));
        assert!(registry.offer_with_stake_ready(key("phase-zero"), 0, 40, false, false, now));
        assert!(registry.is_current(&oldest));
        assert!(!registry.is_current(&newer));
        assert_eq!(registry.len(), 3);
        let dispatched = (0..2)
            .map(|_| registry.dispatch_without_stake(now).unwrap().id)
            .collect::<Vec<_>>();
        assert!(dispatched.contains(&"phase-zero".into()));
    }

    #[test]
    fn blocked_task_does_not_prevent_other_jobs() {
        let mut lane = Lane::new(3);
        let gate = Arc::new(Barrier::new(2));
        let blocked = Arc::clone(&gate);
        assert!(lane.start("a".into(), move || {
            blocked.wait();
            1
        }));
        assert!(lane.start("b".into(), || 2));
        assert!(lane.start("c".into(), || 3));
        assert!(!lane.start("d".into(), || 4));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut finished = Vec::new();
        while finished.len() < 2 {
            finished.extend(lane.poll().into_iter().map(|(_, v)| v));
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        finished.sort();
        assert_eq!(finished, [2, 3]);
        gate.wait();
    }
}
