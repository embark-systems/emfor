//! emfor daemon library: config, checkers, health state, scheduling, and the
//! LMDB state store. The `emfor` binary is a thin wrapper around [`cli`].

pub mod audit;
pub mod checker;
mod child;
pub mod cli;
pub mod clock_watch;
pub mod config;
pub mod dns;
pub mod live;
pub mod lookup;
pub mod metrics;
pub mod peers;
pub mod plugin;
pub mod quorum;
pub mod schedule;
pub mod select;
pub mod state;
pub mod status;
pub mod store;
pub mod store_check;
pub mod store_pages;
pub mod supervisor;
pub mod writer;
