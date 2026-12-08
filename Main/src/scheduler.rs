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
}

impl<T: Send + 'static> Lane<T> {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            capacity,
            active: BTreeMap::new(),
            disconnected: Vec::new(),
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
        if std::thread::Builder::new()
            .name("oracle-collection".into())
            .spawn(move || {
                let _ = sender.send(work());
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
}

/// The caller revisits rejected candidates with its Indexer keyset cursor.
pub struct Registry {
    capacity: usize,
    entries: BTreeMap<String, Entry>,
    queues: [VecDeque<String>; 2],
    turn: usize,
}

impl Registry {
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0);
        Self {
            capacity,
            entries: BTreeMap::new(),
            queues: [VecDeque::new(), VecDeque::new()],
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
    pub fn offer(&mut self, key: JobKey, phase: u8, now: Instant) -> bool {
        if phase > 1 {
            return false;
        }
        if self.is_current(&key)
            || self
                .entries
                .get(&key.id)
                .is_some_and(|entry| entry.key.generation > key.generation)
        {
            return false;
        }
        if self.entries.contains_key(&key.id) {
            self.remove_id(&key.id);
        }
        if !self.has_capacity() {
            return false;
        }
        self.queues[phase as usize].push_back(key.id.clone());
        self.entries.insert(
            key.id.clone(),
            Entry {
                key,
                active: false,
                queued_at: now,
            },
        );
        true
    }

    pub fn dispatch(&mut self, now: Instant) -> Option<JobKey> {
        let preferred = if self.turn < 2 { 1 } else { 0 };
        let other = 1 - preferred;
        let aged = |phase: usize| {
            self.queues[phase]
                .front()
                .and_then(|id| self.entries.get(id))
                .is_some_and(|entry| {
                    now.saturating_duration_since(entry.queued_at) >= Duration::from_secs(30)
                })
        };
        let phase = if aged(other) && !aged(preferred) {
            other
        } else if !self.queues[preferred].is_empty() {
            preferred
        } else {
            other
        };
        let id = self.queues[phase].pop_front()?;
        self.turn = (self.turn + 1) % 3;
        let entry = self.entries.get_mut(&id)?;
        entry.active = true;
        Some(entry.key.clone())
    }

    pub fn finish(&mut self, key: &JobKey) {
        if self.is_current(key) {
            self.remove_id(&key.id);
        }
    }

    pub fn invalidate(&mut self, id: &str) {
        self.remove_id(id);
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
                if !registry.offer(key, (next % 2) as u8, Instant::now()) {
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
                Instant::now()
            ));
            assert!(registry.offer(
                JobKey {
                    id: format!("p0-{id}"),
                    head: "h".into(),
                    generation: 1
                },
                0,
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
        assert!(registry.offer(old.clone(), 0, Instant::now()));
        assert!(registry.offer(new.clone(), 1, Instant::now()));
        assert_eq!(registry.dispatch(Instant::now()), Some(new.clone()));
        assert!(!registry.offer(new.clone(), 1, Instant::now()));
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
        assert!(registry.offer(old_phase.clone(), 0, now));
        assert!(registry.offer(fresh_phase.clone(), 1, now + Duration::from_secs(31)));
        assert!(!registry.offer(
            JobKey {
                generation: 2,
                ..fresh_phase.clone()
            },
            1,
            now
        ));
        assert_eq!(
            registry.dispatch(now + Duration::from_secs(31)),
            Some(old_phase)
        );
        assert!(registry.is_current(&fresh_phase));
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
