// SPDX-License-Identifier: MIT
//! plektaro on a device: what other programs and plektaro's apps embed to take part in a work – sign events with the
//! device's key, verify a log against its rules (`plk verify`), synchronise through Git or a kernoid space
//! (`rfcs/0001-events-and-rules.md`). MIT, so that other forges and CI systems can use it.
//!
//! - [`events`] – the kinds of events (RFC 0001, 7), [`rules`] – rule sets (8);
//! - [`log`] – a device's key, signed records (kernoid RFC 0013) and the log as a set of them (4–6);
//! - [`verify`] – the verifier (9–12);
//! - [`brand`] – the design tokens (generated from `brand/tokens.toml`).

pub mod brand;
pub mod events;
pub mod log;
pub mod rules;
pub mod time;
pub mod verify;

#[cfg(test)]
mod tests;

/// The version of the events and rules this SDK reads (RFC 0001).
pub const FORMAT: u32 = 1;
