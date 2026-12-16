//! Library target for `bilibilicrawler_desktop`, exposing the native in-process RPC backend
//! for automated integration testing without requiring a live Tauri GUI window.

pub mod backend;
pub mod douyin;
pub mod session_store;
