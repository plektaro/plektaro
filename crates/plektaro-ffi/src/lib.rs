// SPDX-License-Identifier: MIT
//! The C ABI of `plektaro-sdk`, for the Flutter package (`packages/flutter`, later) and any other host. Empty for
//! now: functions come with the SDK's. A C ABI needs `unsafe`; when it does, this crate allows it here, with every use
//! checked and commented – the workspace forbids it everywhere else.

pub use plektaro_sdk::FORMAT;
