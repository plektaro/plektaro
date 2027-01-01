// SPDX-License-Identifier: MIT
//! The domain of plektaro: its types and rules, without I/O. Other programs and plektaro's apps embed it to take part
//! in a work – sign events with the device's key, verify a log against its rules (`plk verify`)
//! (`rfcs/0001-events-and-rules.md`); synchronising is OPEN. MIT, so that other forges and CI systems can use it.
//!
//! - [`events`] – the kinds of events (RFC 0001, 7), [`rules`] – rule sets (8);
//! - [`log`] – a device's key, signed records (KPR 0013) and the log as a set of them (4–6);
//! - [`verify`] – the verifier (9–12);
//! - [`Repo`] – a repository, and [`name`], the rule for its name and its owner's.

pub mod events;
pub mod log;
mod repo;
pub mod rules;
pub mod time;
pub mod verify;

pub use repo::{NAME_MAX, NameError, Repo, name};

#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod tests;

/// The version of the events and rules this crate reads (RFC 0001).
pub const FORMAT: u32 = 1;
