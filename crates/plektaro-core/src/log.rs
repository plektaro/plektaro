// SPDX-License-Identifier: MIT
//! The log of a work (RFC 0001, 4–6): a set of signed records – kernoid's signed events (KPR 0013) – merged by
//! union, and the device that writes them.

use std::{
    collections::{BTreeMap, HashSet},
    sync::OnceLock,
};

use kernoid_core::log::{Clock, EventError, EventHash, Hlc, Log};
use kernoid_core::{Sha256Hash, base64url, from_base64url};
use kernoid_crypt::{
    Domain,
    pq::{HybridKeys, HybridVerifyingKey, VERIFYING_KEY_LEN},
    signed::{Signed, SignedError, device_of},
};

use crate::events::Payload;

/// plektaro's domain: its signatures are never another program's (RFC 0001, 5.1).
pub const PLEKTARO: Domain = Domain { label: "plektaro/crypt", scheme: "plektaro" };

/// How far ahead of the clock of whoever looks at it an event may be dated, in milliseconds: five minutes. A server takes
/// nothing beyond, and where the age of an approval matters it does not count.
pub const AHEAD_MS: u64 = 5 * 60 * 1000;

/// How far ahead of its own clock a device goes along with what the log has: twice as far, as the clock of who wrote it may be
/// ahead of the server's and its own behind.
pub const FOLLOW_MS: u64 = 2 * AHEAD_MS;

/// Why a record could not be written or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LogError {
    /// Not a signed record.
    #[error(transparent)]
    Signed(#[from] SignedError),
    /// Its event is not one.
    #[error(transparent)]
    Event(#[from] EventError),
    /// Another record with the same id but other bytes – a different signature of the same event.
    #[error("another record of event {0}")]
    Conflict(EventHash),
}

/// A device of a person or of the work: its key and its clock. One key per device (RFC 0001, 5.2).
#[derive(Debug)]
pub struct Device {
    keys: HybridKeys,
    clock: Clock,
}

impl Device {
    /// The device whose key comes from `seed` – 32 bytes, kept secret, given back by a recovery code.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let keys = HybridKeys::from_seed(PLEKTARO, seed);
        let clock = Clock::new(device_of(keys.verifying()));
        Device { keys, clock }
    }

    /// A device with a new random key.
    pub fn generate() -> Self {
        let keys = HybridKeys::generate(PLEKTARO);
        let clock = Clock::new(device_of(keys.verifying()));
        Device { keys, clock }
    }

    /// The seed, to keep.
    pub fn seed(&self) -> [u8; 32] {
        self.keys.seed()
    }

    /// The key's id, `sha256:…`.
    pub fn key_id(&self) -> Sha256Hash {
        self.keys.verifying().id()
    }

    /// The verifying key as `key_added` and `founders` write it: base64url without padding.
    pub fn public(&self) -> String {
        base64url(&self.keys.verifying().0)
    }

    /// Writes an event into the log: next in this device's chain, signed. `now_ms` is the device's clock, milliseconds
    /// since 1970-01-01 UTC. The record's id.
    ///
    /// The event comes after every other one, except those dated more than [`FOLLOW_MS`] ahead of `now_ms`: after them,
    /// it would have their false time. Where this device wrote such an event itself, its chain steps back in time.
    pub fn write(&mut self, log: &mut WorkLog, now_ms: u64, payload: &Payload) -> Result<EventHash, LogError> {
        let until = now_ms.saturating_add(FOLLOW_MS);
        if let Some(latest) = log.latest_until(until) {
            self.clock.observe(&latest, now_ms);
        }
        let id = log.events.append(&mut self.clock, now_ms, payload)?;
        let event = log.events.get(&id).expect("just appended").clone();
        let signed = Signed::sign(event, &self.keys)?;
        log.records.insert(id, Kept::from(signed));
        Ok(id)
    }
}

#[cfg(test)]
impl Device {
    /// As a program of one's own could write: at `at`, whatever the log says.
    pub(crate) fn write_at(&mut self, log: &mut WorkLog, at: u64, payload: &Payload) -> Result<EventHash, LogError> {
        let mut clock = Clock::new(self.clock.device().clone());
        let id = log.events.append(&mut clock, at, payload)?;
        let signed = Signed::sign(log.events.get(&id).expect("just appended").clone(), &self.keys)?;
        log.records.insert(id, Kept::from(signed));
        Ok(id)
    }
}

/// A verifying key from the base64url of `key_added` or `founders`.
pub fn verifying_key(public: &str) -> Option<HybridVerifyingKey> {
    from_base64url(public).filter(|bytes| bytes.len() == VERIFYING_KEY_LEN).map(HybridVerifyingKey)
}

/// The records of a work as one copy knows them – a set, merged by union. Nothing here is verified but the form of
/// each record; [`crate::verify`] checks the rest.
#[derive(Debug, Clone, Default)]
pub struct WorkLog {
    events: Log,
    records: BTreeMap<EventHash, Kept>,
}

/// A record, and whether its signature was checked and holds.
#[derive(Debug, Clone)]
struct Kept {
    signed: Signed,
    holds: OnceLock<()>,
}

impl From<Signed> for Kept {
    fn from(signed: Signed) -> Self {
        Kept { signed, holds: OnceLock::new() }
    }
}

impl Kept {
    fn hash(&self) -> Sha256Hash {
        Sha256Hash::of(&self.signed.to_canonical())
    }
}

impl WorkLog {
    /// An empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a record in any formatting – from a file of `refs/plektaro/log`, a space, another device. Whether it was
    /// new, and its id.
    pub fn insert(&mut self, json: &[u8]) -> Result<(EventHash, bool), LogError> {
        let signed = Signed::read(json)?;
        let id = signed.id();
        if let Some(known) = self.records.get(&id) {
            return match known.signed.to_canonical() == signed.to_canonical() {
                true => Ok((id, false)),
                false => Err(LogError::Conflict(id)),
            };
        }
        self.events.receive(signed.event_canonical())?;
        self.records.insert(id, Kept::from(signed));
        Ok((id, true))
    }

    /// Adds every record of another copy; how many were new.
    pub fn merge(&mut self, other: &WorkLog) -> Result<usize, LogError> {
        let mut new = 0;
        for record in other.records.values() {
            new += usize::from(self.insert(&record.signed.to_canonical())?.1);
        }
        Ok(new)
    }

    /// A record.
    pub fn get(&self, id: &EventHash) -> Option<&Signed> {
        self.records.get(id).map(|kept| &kept.signed)
    }

    /// Whether the signature of record `id` is that of `key`. A signature that holds is checked once: the log and its
    /// copies remember it, so replaying a log with one more event costs one check and not all of them again.
    pub(crate) fn signed_by(&self, id: &EventHash, key: &HybridVerifyingKey) -> bool {
        let Some(kept) = self.records.get(id) else { return false };
        // The record names its key by the hash of it, so what held once holds for no other key.
        if *kept.signed.key() != key.id() {
            return false;
        }
        if kept.holds.get().is_some() {
            return true;
        }
        let holds = kept.signed.verify(PLEKTARO, key).is_ok();
        if holds {
            let _ = kept.holds.set(());
        }
        holds
    }

    /// The records whose signatures were checked and hold, each as the hash of all of it, with its signature: what a
    /// server keeps to give to [`Self::trust`] the next time it reads the log.
    pub fn checked(&self) -> impl Iterator<Item = Sha256Hash> {
        self.records.values().filter(|kept| kept.holds.get().is_some()).map(Kept::hash)
    }

    /// Takes the signatures of these records as checked, by what [`Self::checked`] said of the same bytes before. Only for
    /// what this device checked itself and kept where nobody else writes; whoever verifies a log for themselves
    /// does without.
    pub fn trust(&self, checked: &HashSet<Sha256Hash>) {
        if checked.is_empty() {
            return;
        }
        for kept in self.records.values().filter(|kept| checked.contains(&kept.hash())) {
            let _ = kept.holds.set(());
        }
    }

    /// Every record, by id.
    pub fn records(&self) -> impl Iterator<Item = (&EventHash, &Signed)> {
        self.records.iter().map(|(id, kept)| (id, &kept.signed))
    }

    /// How many records.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The latest time in the log that is not after `until`.
    fn latest_until(&self, until: u64) -> Option<Hlc> {
        let latest = self.events.latest()?;
        if latest.wall_ms <= until {
            return Some(latest.clone());
        }
        let times = self.records.values().map(|kept| &kept.signed.event().time);
        times.filter(|time| time.wall_ms <= until).max().cloned()
    }

    /// The events dated more than [`AHEAD_MS`] ahead of `now_ms`, with their times.
    pub fn ahead(&self, now_ms: u64) -> Vec<(EventHash, u64)> {
        let until = now_ms.saturating_add(AHEAD_MS);
        if self.events.latest().is_none_or(|latest| latest.wall_ms <= until) {
            return Vec::new();
        }
        let times = self.records.iter().map(|(id, kept)| (*id, kept.signed.event().time.wall_ms));
        times.filter(|(_, wall_ms)| *wall_ms > until).collect()
    }

    /// The events as kernoid's log holds them – for the order and the chains.
    pub fn events(&self) -> &Log {
        &self.events
    }

    /// The files of `refs/plektaro/log` (RFC 0001, 6.1): path and content of each record.
    pub fn files(&self) -> impl Iterator<Item = (String, Vec<u8>)> + '_ {
        self.records.iter().map(|(id, record)| (path_of(id), record.signed.to_canonical()))
    }
}

/// Where a record lies in `refs/plektaro/log`: `events/<first two hex digits>/<64 hex digits>.json`.
pub fn path_of(id: &EventHash) -> String {
    let hex = id.hex();
    format!("events/{}/{hex}.json", &hex[..2])
}

/// Whether a path of `refs/plektaro/log` is a record's, and which id it must have.
pub fn id_of_path(path: &str) -> Option<EventHash> {
    let rest = path.strip_prefix("events/")?;
    let (dir, file) = rest.split_once('/')?;
    let hex = file.strip_suffix(".json")?;
    let id: EventHash = format!("sha256:{hex}").parse().ok()?;
    (dir.len() == 2 && hex.starts_with(dir) && path_of(&id) == path).then_some(id)
}
