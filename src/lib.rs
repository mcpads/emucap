pub mod analysis;
pub mod build_identity;
pub mod bundle;
pub mod ccd;
pub mod content_identity;
pub mod contracts;
pub mod cue;
pub mod debug_selection;
pub mod event_contracts;
pub mod gdb_rsp;
pub mod gdi;
pub mod input_movie;
pub mod launch;
pub mod live;
pub mod m3u;
pub(crate) mod mame_observation;
pub(crate) mod mame_owned_frames;
pub(crate) mod mame_rom_identity;
pub mod mcp_files;
pub mod mcp_result;
pub mod mcp_stdio;
pub mod media_graph;
#[cfg(any(unix, windows))]
pub mod n64_adapter;
mod n64_cartridge;
pub mod nds_bridge;
pub mod neogeo_bridge;
#[cfg(any(unix, windows))]
pub mod np2kai_adapter;
pub mod numparse;
pub mod offload;
pub mod openmsx_bridge;
pub mod path_safety;
pub mod pc98_bridge;
pub mod pcsx2_bridge;
pub mod ppsspp_bridge;
pub(crate) mod private_fs;
pub mod qmp;
pub mod rom;
pub(crate) mod rooted_fs;
pub mod toc;
pub mod track;
#[cfg(any(windows, test))]
mod windows_package;
#[cfg(windows)]
pub(crate) mod windows_socket;
pub mod xemu_bridge;
pub mod xemu_native_auth;

#[cfg(test)]
pub(crate) mod test_env;

#[cfg(test)]
mod event_contracts_tests;

#[cfg(test)]
mod input_movie_tests;

#[cfg(test)]
mod mcp_files_tests;

#[cfg(test)]
mod path_safety_tests;

#[cfg(test)]
mod rooted_fs_tests;

#[cfg(test)]
#[path = "mcp_stdio_tests.rs"]
mod mcp_stdio_tests;
