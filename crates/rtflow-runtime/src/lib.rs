//! Shared async runtime primitives.
//!
//! The [`Clock`] abstraction (system and manual clocks for tests), IO
//! helpers, and the task supervisor used across servers.

#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
#![warn(missing_docs)]
pub mod clock;
pub mod io;
pub mod supervisor;

pub use clock::{Clock, ManualClock, SystemClock};

pub use supervisor::{ShutdownReport, TaskHandle, TaskSpec, TaskSupervisor};

pub mod udp_batch;
