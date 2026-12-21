//! Transactional Mupen64Plus core, ROM, plugin, and callback preparation.

use super::*;

struct PreparationGuard {
    api: Api,
    core_handle: *mut c_void,
    core_started: bool,
    rom_open: bool,
    plugins: Vec<Plugin>,
}

impl PreparationGuard {
    fn new(api: Api, core_handle: *mut c_void) -> Self {
        Self {
            api,
            core_handle,
            core_started: false,
            rom_open: false,
            plugins: Vec::new(),
        }
    }

    fn finish(mut self) -> (Api, *mut c_void, Vec<Plugin>) {
        let api = self.api;
        let core_handle = self.core_handle;
        let plugins = std::mem::take(&mut self.plugins);
        self.core_started = false;
        self.rom_open = false;
        self.core_handle = ptr::null_mut();
        (api, core_handle, plugins)
    }
}

impl Drop for PreparationGuard {
    fn drop(&mut self) {
        for plugin in self.plugins.drain(..).rev() {
            unsafe {
                let _ = (self.api.core_detach_plugin)(plugin.kind);
                let _ = (plugin.shutdown)();
                close_library(plugin.handle);
            }
        }
        if self.rom_open {
            unsafe {
                let _ = (self.api.core_do_command)(M64CMD_ROM_CLOSE, 0, ptr::null_mut());
            }
        }
        if self.core_started {
            unsafe {
                let _ = (self.api.core_shutdown)();
            }
        }
        if !self.core_handle.is_null() {
            unsafe {
                close_library(self.core_handle);
            }
        }
    }
}

// Passing ConfigDir and DataPath to CoreStartup does not change the native
// save directory. Bind both settings before opening the cartridge. A managed
// generation must start empty, even if an earlier launch used the same port.
fn save_directory(home: &Path, managed: bool) -> N64Result<PathBuf> {
    let saves = std::path::absolute(home.join("saves"))?;
    // get_savepathdefault appends a separator and a NUL in a 1024-byte buffer.
    if saves.to_str().is_none_or(|text| text.len() > 1022) {
        return Err(N64Error::BadParams(
            "N64 save path cannot be represented by the native core".into(),
        ));
    }
    if managed {
        std::fs::create_dir(&saves)?;
    } else {
        std::fs::create_dir_all(&saves)?;
    }
    Ok(saves)
}

impl Mupen64PlusHost {
    pub fn prepare(root: &Path, runtime_home: &Path, rom_path: &Path) -> N64Result<Self> {
        reset_observation_state();
        std::fs::create_dir_all(runtime_home.join("config"))?;
        std::fs::create_dir_all(runtime_home.join("data"))?;
        std::fs::create_dir_all(runtime_home.join("screens"))?;

        let launch_id = std::env::var("EMUCAP_LAUNCH_ID").ok();
        let shared_data = runtime_home.join("shared-data");
        let mut host_build = if launch_id.is_some() {
            provenance::verified_host(root, &shared_data)?
        } else {
            None
        };
        let rsp_mode = std::env::var("EMUCAP_N64_RSP_LLE").unwrap_or_default();
        let entry_requested = std::env::var("EMUCAP_N64_CONTROLLED_ENTRY").as_deref() == Ok("1");
        let display = display_requested();
        let hle_recording = rsp_mode == "fixed-hle";
        if hle_recording && (!entry_requested || display) {
            return Err(N64Error::BadState(
                "fixed HLE timing requires a pinned managed N64 launch at hidden entry".into(),
            ));
        }
        let vi_mode = std::env::var("EMUCAP_N64_TRACE_VI");
        let vi_joint = vi_mode.as_deref() == Ok("joint");
        let trace_on_vi = vi_joint || vi_mode.as_deref() == Ok("1");
        if trace_on_vi && rsp_mode != "repeatable" {
            return Err(N64Error::BadState(
                "VI recording requires repeatable cxd4".into(),
            ));
        }
        let lle = matches!(rsp_mode.as_str(), "1" | "repeatable");
        let rsp_path = if lle {
            let build = host_build
                .as_mut()
                .ok_or_else(|| N64Error::BadState("rsp_lle needs pinned managed core".into()))?;
            Some(rsp::plugin(
                root,
                runtime_home,
                build,
                rsp_mode == "repeatable",
                trace_on_vi,
            )?)
        } else {
            None
        };
        let core_path = platform_library(root, "libmupen64plus")?;
        // SDL2-compat opens SDL3 by basename after static import resolution.
        // Keep the verified library loaded until all plugins have shut down.
        #[cfg(windows)]
        let sdl = crate::windows_package::mupen_sdl3(root, &core_path)?
            .map(|path| library::load_library(&path))
            .transpose()?;
        let core_handle = open_library(&core_path)?;
        let api = match unsafe { load_api(core_handle) } {
            Ok(api) => api,
            Err(error) => {
                unsafe { close_library(core_handle) };
                return Err(error);
            }
        };
        control::configure_state_pause(api.debug_set_run_state);
        let mut preparation = PreparationGuard::new(api, core_handle);

        if trace_on_vi
            && api
                .trace
                .is_none_or(|t| t.boundary_domain.is_none() || t.blocks.is_none())
        {
            return Err(N64Error::BadState(
                "VI recording requires the 0024 native dispatch fence".into(),
            ));
        }
        let config = path_cstring(&runtime_home.join("config"))?;
        let data = path_cstring(if host_build.is_some() {
            &shared_data
        } else {
            root
        })?;
        check_core("CoreStartup", unsafe {
            symbol::<CoreStartup>(core_handle, b"CoreStartup\0")?(
                CORE_API_VERSION,
                config.as_ptr(),
                data.as_ptr(),
                ptr::null_mut(),
                debug_log_callback,
                ptr::null_mut(),
                state_callback,
            )
        })?;
        preparation.core_started = true;
        eprintln!("[mupen64plus-native] core started");

        let mut core_section = ptr::null_mut();
        check_core("ConfigOpenSection(Core)", unsafe {
            (api.config_open_section)(cstr(b"Core\0").as_ptr(), &mut core_section)
        })?;
        set_config_int(&api, core_section, b"R4300Emulator\0", M64TYPE_INT, 0)?;
        set_config_int(
            &api,
            core_section,
            b"EmucapTraceOnVI\0",
            M64TYPE_BOOL,
            i32::from(trace_on_vi),
        )?;
        let saves = save_directory(runtime_home, launch_id.is_some())?;
        set_config_string(&api, core_section, b"SaveSRAMPath\0", &saves)?;
        set_config_string(&api, core_section, b"SaveStatePath\0", &saves)?;
        let repeatable = hle_recording || rsp_mode == "repeatable";
        if repeatable {
            set_config_int(&api, core_section, b"RandomizeInterrupt\0", M64TYPE_BOOL, 0)?;
        }
        let fixed_pak = repeatable
            && host_build.as_ref().is_some_and(|host| {
                host["patchset_sha256"] == crate::launch::mupen64plus::MEMPAK_PATCHSET
            });
        if hle_recording && !fixed_pak {
            return Err(N64Error::BadState(
                "instruction recording needs a pinned core with fixed Controller Pak initialization".into()
            ));
        }
        if fixed_pak {
            set_config_int(&api, core_section, b"EmucapFixedMempak\0", M64TYPE_BOOL, 1)?;
        }
        if let Some(host) = host_build.as_mut() {
            host["runtime_components"]["save_storage"] = json!("empty_generation");
            if repeatable {
                host["runtime_components"]["randomize_pi_si_interrupt"] = json!(false);
            }
            if fixed_pak {
                host["runtime_components"]["mempak_seed"] = json!(0);
            }
            provenance::seal_components(host)?;
        }
        set_config_int(&api, core_section, b"EnableDebugger\0", M64TYPE_BOOL, 1)?;
        set_config_int(&api, core_section, b"OnScreenDisplay\0", M64TYPE_BOOL, 0)?;
        set_config_string(
            &api,
            core_section,
            b"ScreenshotPath\0",
            &runtime_home.join("screens"),
        )?;

        let rom = read_rom(rom_path)?;
        let rom_len = c_int::try_from(rom.len())
            .map_err(|_| N64Error::BadParams("N64 ROM is too large".into()))?;
        check_core("ROM_OPEN", unsafe {
            (api.core_do_command)(M64CMD_ROM_OPEN, rom_len, rom.as_ptr() as *mut c_void)
        })?;
        preparation.rom_open = true;
        let pinned_tasks = host_build.as_ref().is_some_and(|build| {
            let hash = build["runtime_components"]["rsp_lle"]["task_patch_sha256"].as_str();
            hash.is_some_and(|hash| {
                include_str!("../adapters/mupen64plus/rsp-cxd4/upstream.lock")
                    .lines()
                    .any(|line| line.strip_prefix("RSP_TASK_PATCH_SHA256=") == Some(hash))
            })
        });
        let pinned_blocks = host_build.as_ref().is_some_and(|build| {
            let rsp = &build["runtime_components"]["rsp_lle"];
            let pin = include_str!("../adapters/mupen64plus/rsp-cxd4/upstream.lock");
            [
                ("block_patch_sha256", "RSP_BLOCK_PATCH_SHA256"),
                ("block_header_sha256", "RSP_EIB_HEADER_SHA256"),
            ]
            .iter()
            .all(|(key, name)| {
                rsp[*key].as_str().is_some_and(|hash| {
                    pin.lines()
                        .any(|l| l.split_once('=') == Some((*name, hash)))
                })
            })
        });
        let recording_identity = host_build
            .map(|host| provenance::RecordingIdentity::from_cartridge(host, rom))
            .transpose()?;
        eprintln!("[mupen64plus-native] ROM opened");

        let mut rsp_profile = None;
        for (kind, default_stem) in provenance::PLUGINS {
            let selected = rsp_path.as_ref().filter(|_| kind == M64PLUGIN_RSP);
            let (stem, path) = match selected {
                Some(path) => (rsp::STEM, path.clone()),
                None => (default_stem, platform_library(root, default_stem)?),
            };
            eprintln!("[mupen64plus-native] loading plugin {}", path.display());
            let handle = open_library(&path)?;
            eprintln!("[mupen64plus-native] loaded plugin {stem}");
            let startup = match unsafe { symbol::<PluginStartup>(handle, b"PluginStartup\0") } {
                Ok(startup) => startup,
                Err(error) => {
                    unsafe { close_library(handle) };
                    return Err(error);
                }
            };
            let shutdown = match unsafe { symbol::<PluginShutdown>(handle, b"PluginShutdown\0") } {
                Ok(shutdown) => shutdown,
                Err(error) => {
                    unsafe { close_library(handle) };
                    return Err(error);
                }
            };
            if let Err(error) = check_core("PluginStartup", unsafe {
                startup(core_handle, ptr::null_mut(), debug_log_callback)
            }) {
                unsafe { close_library(handle) };
                return Err(error);
            }
            if selected.is_some() {
                let configured = (|| -> N64Result<rsp::Api> {
                    let mut section = ptr::null_mut();
                    check_core("cxd4 configuration", unsafe {
                        (api.config_open_section)(c"rsp-cxd4".as_ptr(), &mut section)
                    })?;
                    for key in [
                        b"DisplayListToGraphicsPlugin\0".as_slice(),
                        b"AudioListToAudioPlugin\0",
                        b"WaitForCPUHost\0",
                        b"SupportCPUSemaphoreLock\0",
                    ] {
                        set_config_int(&api, section, key, M64TYPE_BOOL, 0)?;
                    }
                    unsafe { rsp::Api::load(handle, core_handle, pinned_tasks, pinned_blocks) }
                })();
                match configured {
                    Ok(a) => rsp_profile = Some(a),
                    Err(e) => {
                        unsafe {
                            let _ = shutdown();
                            close_library(handle);
                        }
                        return Err(e);
                    }
                }
            }
            if kind == M64PLUGIN_INPUT {
                if let Err(error) = control::configure_input(&api) {
                    unsafe {
                        let _ = shutdown();
                        close_library(handle);
                    }
                    return Err(error);
                }
            }
            if let Err(error) = check_core("CoreAttachPlugin", unsafe {
                (api.core_attach_plugin)(kind, handle)
            }) {
                unsafe {
                    let _ = shutdown();
                    close_library(handle);
                }
                return Err(error);
            }
            preparation.plugins.push(Plugin {
                kind,
                handle,
                shutdown,
            });
            eprintln!("[mupen64plus-native] attached plugin {stem}");
        }

        check_core("CoreEmucapSetStateBoundaryCallback", unsafe {
            (api.core_set_state_boundary_callback)(1, control::pause_on_state_boundary)
        })?;
        check_core("CoreEmucapSetPollReplayCallback", unsafe {
            (api.core_set_poll_replay_callback)(1, poll::select_word)
        })?;
        check_core("CoreEmucapSetPollCallback", unsafe {
            (api.core_set_poll_callback)(1, poll::completed)
        })?;
        check_core("DebugSetCallbacks", unsafe {
            (api.debug_set_callbacks)(
                debug_init_callback,
                debug_update_callback,
                debug_vi_callback,
            )
        })?;
        check_core("SET_FRAME_CALLBACK", unsafe {
            (api.core_do_command)(
                M64CMD_SET_FRAME_CALLBACK,
                0,
                frame::frame_callback as *const () as *mut c_void,
            )
        })?;
        eprintln!("[mupen64plus-native] debugger callbacks registered");

        if entry_requested
            && (display
                || launch_id.is_none()
                || recording_identity.is_none()
                || api.trace.is_none_or(|api| api.launch.is_none()))
        {
            return Err(N64Error::BadState(
                "controlled entry needs pinned headless 0021 interpreter".into(),
            ));
        }
        let recording = if vi_joint {
            Some(rsp::vi_capability(rsp_profile.ok_or_else(|| {
                N64Error::BadState("VI joint requires cxd4".into())
            })?)?)
        } else if trace_on_vi {
            Some(recording::vi_capability()?)
        } else if let Some(rsp) = rsp_profile {
            Some(rsp::capability(
                entry_requested && rsp_mode == "repeatable",
                rsp,
                api.trace.is_some_and(|t| t.blocks.is_some()),
            )?)
        } else if recording_identity.is_some() && api.trace.is_some() {
            Some(recording::capability(
                api.trace.is_some_and(recording::Exports::supports_restore),
                api.trace.is_some_and(|t| t.pi_dma.is_some()),
                entry_requested,
                api.trace.is_some_and(|t| t.blocks.is_some()),
            )?)
        } else {
            None
        };
        let (api, core_handle, plugins) = preparation.finish();
        frame::set_frame_resume_hook(api.debug_frame_resume);
        Ok(Self {
            recording,
            entry_requested,
            launch_trace: None,
            compact_trace: None,
            rsp_profile,
            trace_on_vi,
            pi_dma_active: false,
            recording_deadline: None,
            recording_progress: Default::default(),
            last_recording: None,
            api,
            core_handle,
            #[cfg(windows)]
            _packaged_sdl: sdl,
            plugins,
            rom_path: rom_path.to_path_buf(),
            recording_identity,
            name: std::env::var("EMUCAP_NAME").ok(),
            launch_id,
            build: crate::build_identity::BUILD_HASH.to_string(),
            runtime_home: runtime_home.to_path_buf(),
            display,
            frozen: false,
            frame_paused: false,
            request_cancellation: Default::default(),
            producer_ownership: None,
            frame_clock_synchronized: false,
            controller: Default::default(),
            input_baseline: None,
            parent_input_baseline: None,
            breakpoints: BTreeMap::new(),
            next_breakpoint_id: 1,
            debug_events: VecDeque::new(),
            last_debug_update_seen: 0,
            next_hit_seq: 1,
            next_reset_seq: 1,
            started: false,
        })
    }
}

pub(super) fn set_config_int(
    api: &Api,
    section: *mut c_void,
    name: &'static [u8],
    kind: c_int,
    value: c_int,
) -> N64Result<()> {
    check_core("ConfigSetParameter", unsafe {
        (api.config_set_parameter)(
            section,
            cstr(name).as_ptr(),
            kind,
            &value as *const c_int as *const c_void,
        )
    })
}

pub(super) fn set_config_string(
    api: &Api,
    section: *mut c_void,
    name: &'static [u8],
    value: &Path,
) -> N64Result<()> {
    let value = path_cstring(value)?;
    check_core("ConfigSetParameter", unsafe {
        (api.config_set_parameter)(
            section,
            cstr(name).as_ptr(),
            M64TYPE_STRING,
            value.as_ptr() as *const c_void,
        )
    })
}

// Mupen64Plus 2.6.0 CART_ROM_MAX_SIZE, enforced by M64CMD_ROM_OPEN.
use crate::n64_cartridge::MAX_CART_BYTES as MAX_ROM_BYTES;

fn read_rom(path: &Path) -> N64Result<Vec<u8>> {
    // Explicit ROM paths may be symlinks. Inspect and read the same opened file.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let length = file.metadata()?.len();
    if length > c_int::MAX as u64 {
        return Err(N64Error::BadParams("N64 ROM is too large".into()));
    }
    crate::path_safety::read_bounded_opened_regular_file(file, MAX_ROM_BYTES).map_err(|error| {
        if error.kind() == std::io::ErrorKind::InvalidData {
            // Preserve the native size-rejection result without allocating its input.
            N64Error::Core {
                operation: "ROM_OPEN",
                code: 4,
            }
        } else {
            error.into()
        }
    })
}

#[cfg(test)]
#[path = "n64_adapter_prepare_tests.rs"]
mod admission_tests;
