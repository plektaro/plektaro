// SPDX-License-Identifier: MIT
//! `plektaro-core` for the web, as WebAssembly: what the web app uses to sign a work's events with a key that stays in
//! the browser – and later the TypeScript package (`packages/ts`) and demo pages.
//!
//! Its interface is JSON in, JSON out, through the module's memory, without wasm-bindgen: the page writes a request
//! into memory from [`abi`]'s `plk_alloc`, calls a function and reads its answer – four bytes of length
//! (little-endian), one byte `1` for success or `0` for an error, then the JSON or the error's text – and gives it
//! back with `plk_free`. Randomness comes from the page: the module imports `env.random_fill(ptr, len)`, which fills
//! memory from `crypto.getRandomValues` (getrandom's custom backend). `web/src/lib/sdk.ts` is that page side.

use plektaro_core::events::{Built, Payload};
use plektaro_core::log::{Device, WorkLog};
use plektaro_core::verify::Verifier;
use serde::{Deserialize, Serialize};

/// A device's key, as `device` answers it.
#[derive(Debug, Serialize)]
pub struct DeviceView {
    /// The hybrid verifying key, base64url without padding – what `key_added` carries.
    pub public: String,
    /// Its id, `sha256:…`.
    pub key: String,
}

/// A signed record, as `sign` answers it.
#[derive(Debug, Serialize)]
pub struct SignedView {
    /// The event's id, `sha256:…`.
    pub id: String,
    /// The record in canonical JSON, as `refs/plektaro/log` keeps it.
    pub record: String,
}

/// A deployment someone asked for, as `deployment` answers it: what its signed record says.
#[derive(Debug, Serialize)]
pub struct DeploymentView {
    /// The environment's name.
    pub environment: String,
    /// The commit, `git:…`.
    pub commit: String,
    /// Who asked.
    pub requester: String,
    /// The files it is handed: `job`, `name`, `sha256`.
    pub results: Vec<Built>,
}

#[derive(Deserialize)]
struct DeploymentRequest {
    /// The records of the log as the server gives them.
    records: Vec<String>,
    /// The `deployment_request` event's id.
    request: String,
}

#[derive(Deserialize)]
struct DeviceRequest {
    /// The device's seed: 32 bytes as 64 hexadecimal digits.
    seed: String,
}

#[derive(Deserialize)]
struct SignRequest {
    seed: String,
    /// The records of the log as the server gives them: the device continues its chain in it.
    records: Vec<String>,
    /// The device's clock: milliseconds since 1970-01-01 UTC.
    now: u64,
    /// What to sign: one of RFC 0001's kinds, with `kind`.
    payload: serde_json::Value,
}

fn seed(hex: &str) -> Result<[u8; 32], String> {
    let bad = || "the seed is not 64 hexadecimal digits".to_owned();
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(bad());
    }
    let mut seed = [0u8; 32];
    for (i, byte) in seed.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
    }
    Ok(seed)
}

fn log_of(records: &[String]) -> Result<WorkLog, String> {
    let mut log = WorkLog::new();
    for record in records {
        log.insert(record.as_bytes()).map_err(|e| format!("a record of the log: {e}"))?;
    }
    Ok(log)
}

/// What the deployment `{"request"}` in the log of `{"records"}` is for, by its signed record – so that a page approves
/// what it shows, whatever the server says.
pub fn deployment(request: &[u8]) -> Result<String, String> {
    let request: DeploymentRequest = serde_json::from_slice(request).map_err(|e| e.to_string())?;
    let id = request.request.parse().map_err(|_| "not an event's id".to_owned())?;
    let found = Verifier::new(&log_of(&request.records)?).deployment(&id).ok_or("the log has no such deployment")?;
    let view = DeploymentView {
        environment: found.environment,
        commit: found.commit,
        requester: found.requester,
        results: found.results,
    };
    serde_json::to_string(&view).map_err(|e| e.to_string())
}

/// The key of the device with `{"seed"}`.
pub fn device(request: &[u8]) -> Result<String, String> {
    let request: DeviceRequest = serde_json::from_slice(request).map_err(|e| e.to_string())?;
    let device = Device::from_seed(seed(&request.seed)?);
    let view = DeviceView { public: device.public(), key: device.key_id().to_string() };
    serde_json::to_string(&view).map_err(|e| e.to_string())
}

/// Signs `{"payload"}` with the device of `{"seed"}`, next in its chain in the log of `{"records"}`, at `{"now"}`.
pub fn sign(request: &[u8]) -> Result<String, String> {
    let request: SignRequest = serde_json::from_slice(request).map_err(|e| e.to_string())?;
    let payload: Payload = serde_json::from_value(request.payload).map_err(|e| format!("payload: {e}"))?;
    let mut log = log_of(&request.records)?;
    let mut device = Device::from_seed(seed(&request.seed)?);
    let id = device.write(&mut log, request.now, &payload).map_err(|e| e.to_string())?;
    let record = log.get(&id).expect("just written").to_canonical();
    let view = SignedView { id: id.to_string(), record: String::from_utf8(record).expect("canonical JSON is UTF-8") };
    serde_json::to_string(&view).map_err(|e| e.to_string())
}

/// The WebAssembly interface: memory in and out, and the calls.
#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
pub mod abi {
    /// Memory of `len` bytes for a request; the call that takes it frees it.
    #[unsafe(no_mangle)]
    pub extern "C" fn plk_alloc(len: usize) -> *mut u8 {
        Box::into_raw(vec![0u8; len].into_boxed_slice()).cast()
    }

    /// Frees an answer: `len` is its whole length, the four bytes of length and the flag included.
    ///
    /// # Safety
    /// `ptr` and `len` are an answer of this module, freed once.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn plk_free(ptr: *mut u8, len: usize) {
        // SAFETY: the caller gives back a boxed slice of exactly this length that this module made.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
    }

    fn call(ptr: *mut u8, len: usize, f: fn(&[u8]) -> Result<String, String>) -> *mut u8 {
        // SAFETY: `ptr`/`len` come from `plk_alloc`, which the page filled; taken back here once.
        let request = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) };
        let (ok, text) = match f(&request) {
            Ok(json) => (1, json),
            Err(error) => (0, error),
        };
        let mut answer = Vec::with_capacity(5 + text.len());
        answer.extend_from_slice(&(text.len() as u32).to_le_bytes());
        answer.push(ok);
        answer.extend_from_slice(text.as_bytes());
        Box::into_raw(answer.into_boxed_slice()).cast()
    }

    /// [`super::device`].
    #[unsafe(no_mangle)]
    pub extern "C" fn plk_device(ptr: *mut u8, len: usize) -> *mut u8 {
        call(ptr, len, super::device)
    }

    /// [`super::sign`].
    #[unsafe(no_mangle)]
    pub extern "C" fn plk_sign(ptr: *mut u8, len: usize) -> *mut u8 {
        call(ptr, len, super::sign)
    }

    /// [`super::deployment`].
    #[unsafe(no_mangle)]
    pub extern "C" fn plk_deployment(ptr: *mut u8, len: usize) -> *mut u8 {
        call(ptr, len, super::deployment)
    }

    #[link(wasm_import_module = "env")]
    unsafe extern "C" {
        /// Fills `len` bytes at `ptr` from the page's `crypto.getRandomValues`.
        fn random_fill(ptr: *mut u8, len: usize);
    }

    /// getrandom's custom backend.
    ///
    /// # Safety
    /// As getrandom calls it: `dest` is valid for `len` bytes.
    #[unsafe(no_mangle)]
    unsafe extern "Rust" fn __getrandom_v03_custom(dest: *mut u8, len: usize) -> Result<(), getrandom::Error> {
        // SAFETY: getrandom passes memory valid for `len` bytes; the page writes only there.
        unsafe { random_fill(dest, len) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_signs_into_its_chain() {
        let seed = "07".repeat(32);
        let key: serde_json::Value =
            serde_json::from_str(&device(format!(r#"{{"seed":"{seed}"}}"#).as_bytes()).unwrap()).unwrap();
        let payload = serde_json::json!({"kind": "person", "handle": "ada"});
        let request = serde_json::json!({"seed": seed, "records": [], "now": 1_797_000_000_000u64, "payload": payload});
        let first: serde_json::Value = serde_json::from_str(&sign(request.to_string().as_bytes()).unwrap()).unwrap();
        let record = first["record"].as_str().unwrap().to_owned();
        assert!(record.contains(r#""kind":"person""#));
        assert!(record.contains(key["key"].as_str().unwrap()));
        let request =
            serde_json::json!({"seed": seed, "records": [record], "now": 1_797_000_000_001u64, "payload": payload});
        let second: serde_json::Value = serde_json::from_str(&sign(request.to_string().as_bytes()).unwrap()).unwrap();
        assert!(second["record"].as_str().unwrap().contains(first["id"].as_str().unwrap()), "continues its chain");
        assert!(sign(br#"{"seed":"zz","records":[],"now":0,"payload":{}}"#).is_err());
    }
}
