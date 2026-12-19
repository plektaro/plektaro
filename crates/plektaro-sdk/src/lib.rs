// SPDX-License-Identifier: MIT
//! plektaro on a device: what other programs and plektaro's apps embed to take part in a work – sign events with the
//! device's key, verify a log against its rules (`plk verify`), synchronise through Git or a kernoid space
//! (`rfcs/0001-events-and-rules.md`). MIT, so that other forges and CI systems can use it.
//!
//! [`brand`] holds the design tokens (generated from `brand/tokens.toml`). Otherwise empty for now: the first piece is the verifier, on kernoid's signed events (kernoid RFC 0013).

pub mod brand;

/// The version of the events and rules this SDK reads (RFC 0001).
pub const FORMAT: u32 = 1;
