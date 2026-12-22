//! Profile frozen Solana transactions and compare their compute and account effects.

pub mod archive;
pub mod diff;
pub mod fixture;
pub mod flame;
pub mod flame_svg;
mod functions;
mod hash;
pub mod meter;
pub mod phases;
pub mod profile;
pub mod runner;
pub mod source;
pub mod stack;
pub mod symbols;
pub mod view;
