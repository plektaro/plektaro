// SPDX-License-Identifier: MIT
//! The log of a work (RFC 0001, 4–6): a set of signed records – kernoid's signed events (kernoid RFC 0013) – merged by
//! union, and the device that writes them.

use std::collections::BTreeMap;

use kernoid_base::{Sha256Hash, base64url, from_base64url};
use kernoid_crypt::{
    Domain,
    pq::{HybridKeys, HybridVerifyingKey, VERIFYING_KEY_LEN},
    signed::{Signed, SignedError, device_of},
};
use kernoid_log::{Clock, EventError, EventHash, Log};

use crate::events::Payload;

/// plektaro's domain: its signatures are never another program's (RFC 0001, 5.1).
pub const PLEKTARO: Domain = Domain { label: "plektaro/crypt", scheme: "plektaro" };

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
    pub fn write(&mut self, log: &mut WorkLog, now_ms: u64, payload: &Payload) -> Result<EventHash, LogError> {
        if let Some(latest) = log.events.latest() {
            self.clock.observe(&latest.clone(), now_ms);
        }
        let id = log.events.append(&mut self.clock, now_ms, payload)?;
        let event = log.events.get(&id).expect("just appended").clone();
        let signed = Signed::sign(event, &self.keys)?;
        log.records.insert(id, signed);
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
    records: BTreeMap<EventHash, Signed>,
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
            return match known.to_canonical() == signed.to_canonical() {
                true => Ok((id, false)),
                false => Err(LogError::Conflict(id)),
            };
        }
        self.events.receive(signed.event_canonical())?;
        self.records.insert(id, signed);
        Ok((id, true))
    }

    /// Adds every record of another copy; how many were new.
    pub fn merge(&mut self, other: &WorkLog) -> Result<usize, LogError> {
        let mut new = 0;
        for record in other.records.values() {
            new += usize::from(self.insert(&record.to_canonical())?.1);
        }
        Ok(new)
    }

    /// A record.
    pub fn get(&self, id: &EventHash) -> Option<&Signed> {
        self.records.get(id)
    }

    /// Every record, by id.
    pub fn records(&self) -> impl Iterator<Item = (&EventHash, &Signed)> {
        self.records.iter()
    }

    /// How many records.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The events as kernoid's log holds them – for the order and the chains.
    pub fn events(&self) -> &Log {
        &self.events
    }

    /// The files of `refs/plektaro/log` (RFC 0001, 6.1): path and content of each record.
    pub fn files(&self) -> impl Iterator<Item = (String, Vec<u8>)> + '_ {
        self.records.iter().map(|(id, record)| (path_of(id), record.to_canonical()))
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
