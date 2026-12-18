use super::*;

impl<G: GdbTransport> Bridge<G> {
    pub(super) fn hello(&mut self) -> BridgeResult<Value> {
        let media = self.media_status()?;
        let methods = self.advertised_methods();
        let mut active_exceptions = vec![
            "pc98.call-stack.best-effort",
            "pc98.input-hold.port-zero-only",
            "pc98.input-pulse.constraints",
        ];
        if methods.contains(&"move_pointer") {
            active_exceptions.push("pc98.pointer-relative.constraints");
        }
        let mut result = json!({
            "protocol_version": PROTOCOL_VERSION,
            "system": "pc98",
            "adapter": "mame-pc98-rust-gdb",
            "backend": "lua-gdbstub",
            "debugger": true,
            "methods": methods,
            "memory_types": memory_type_names(),
            "state_groups": ["cpu"],
            "cpu_targets": [{
                "id":"main", "aliases":["i386", "x86"], "default":true,
                "disassembly_modes":["auto", "x86"]
            }],
            "media_devices": media.devices,
            "breakpoint_kinds": [
                {"kind":"exec", "range_unit":"address", "range_mode":"inclusive", "memory_type_used":true, "snapshot":true},
                {"kind":"read", "range_unit":"address", "range_mode":"inclusive", "memory_type_used":true, "snapshot":true},
                {"kind":"write", "range_unit":"address", "range_mode":"inclusive", "memory_type_used":true, "snapshot":true},
                {"kind":"access", "range_unit":"address", "range_mode":"inclusive", "memory_type_used":true, "snapshot":true},
            ],
            "contracts": crate::contracts::advertisement_value(&active_exceptions),
            "region_sizes": region_sizes_json(),
            "capability_notes": {
                "backend": "lua-gdbstub",
                "rust_bridge": true,
                "implemented_methods": methods,
                "screenshot": true,
                "input": true,
                "relative_pointer": methods.contains(&"move_pointer"),
                "frame_step": true,
                "step_units": ["frames", "instructions"],
                "breakpoints": true,
                "watch_register": true,
                "trace": true,
                "state_restore": state_restore_info(),
            },
            "input_buttons": input_buttons_json(),
            "execution_limits": {
                "max_sync_advance_count": crate::live::temporal::MAX_SYNC_ADVANCE_COUNT,
                "max_sync_operation_ms": crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64,
            },
        });
        let obj = result.as_object_mut().expect("hello is an object");
        if methods.contains(&"read_memory_batch") {
            obj.insert(
                "memory_batch_capability".into(),
                json!(Self::memory_batch_capability()),
            );
        }
        if methods.contains(&"execution_speed") {
            obj.insert(
                "execution_speed_capability".into(),
                json!(Self::execution_speed_capability()),
            );
        }
        if let Some(name) = &self.env.name {
            obj.insert("name".into(), json!(name));
        }
        if let Some(launch_id) = &self.env.launch_id {
            obj.insert("launch_id".into(), json!(launch_id));
        }
        if let Some(content) = &self.env.content {
            obj.insert("content".into(), json!(content.display().to_string()));
        }
        obj.insert(
            "build".into(),
            json!(self.env.build.as_deref().unwrap_or("unknown")),
        );
        if self.mame_features().contains("cpu_hook_clock_v1") {
            result["processor_clock_capability"] = crate::mame_observation::clock_capability();
        }
        if let Some(r) = &self.recording {
            result["host_build"] = r.host.clone();
            result["recording"] = json!(r.capability);
        }
        Ok(result)
    }

    pub(super) fn status(&mut self) -> BridgeResult<Value> {
        self.drain_stop()?;
        let media = self.media_status()?;
        let mut input_buttons = input_buttons_json();
        let available = self.refresh_input_fields();
        if let Some(obj) = input_buttons.as_object_mut() {
            obj.insert("available".into(), json!(available));
        }
        let input_override = self.input_override_info();
        let methods = self.advertised_methods();
        let mut active_exceptions = vec![
            "pc98.call-stack.best-effort",
            "pc98.input-hold.port-zero-only",
            "pc98.input-pulse.constraints",
        ];
        if methods.contains(&"move_pointer") {
            active_exceptions.push("pc98.pointer-relative.constraints");
        }
        let execution_speed = if methods.contains(&"execution_speed") {
            Some(self.execution_speed_value()?)
        } else {
            None
        };
        let mut status = json!({
            "connected": true,
            "execution_speed": execution_speed,
            "system": "pc98",
            "adapter": "mame-pc98-rust-gdb",
            "backend": "lua-gdbstub",
            "debugger": true,
            "frame": self.current_frame(),
            "state": if self.frozen { "frozen" } else { "running" },
            "memory_types": memory_type_names(),
            "media_devices": media.devices,
            "mounted_media": media.mounted,
            "methods": methods,
            "contracts": crate::contracts::advertisement_value(&active_exceptions),
            "capability_notes": {
                "backend": "lua-gdbstub",
                "rust_bridge": true,
                "implemented_methods": methods,
                "screenshot": true,
                "input": true,
                "relative_pointer": methods.contains(&"move_pointer"),
                "frame_step": true,
                "step_units": ["frames", "instructions"],
                "breakpoints": true,
                "watch_register": true,
                "trace": true,
                "state_restore": state_restore_info(),
            },
            "input_buttons": input_buttons,
            "input_override": input_override,
            "execution_limits": {
                "max_sync_advance_count": crate::live::temporal::MAX_SYNC_ADVANCE_COUNT,
                "max_sync_operation_ms": crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64,
                "frame": {
                    "max_count": self.max_sync_frame_count(),
                    "estimated_ms_per_frame": self.frame_operation_budget_ms(),
                    "trace_enabled": self.tracing,
                },
            },
        });
        if self.mame_features().contains("cpu_hook_clock_v1") {
            status["processor_clock_capability"] = crate::mame_observation::clock_capability();
        }
        if let Some(r) = &self.recording {
            status["recording"] = json!({"active":false,"capture_id":null,"frame":status["frame"],"frame_domain":"mame.screen_frame_number","capability_revision":r.capability.revision,"last":self.last_recording});
        }
        Ok(status)
    }

    pub(super) fn read_memory(&mut self, params: &Value) -> BridgeResult<Value> {
        let length = required_num(params, "length")?;
        let address = region_address(params, length)?;
        let length = length as usize;
        let hex = self.read_abs_hex(address, length)?;
        Ok(json!({ "hex": hex }))
    }

    pub(super) fn write_memory(&mut self, params: &Value) -> BridgeResult<Value> {
        let hexstr = required_str(params, "hex")?;
        if hexstr.len() % 2 != 0 {
            return Err(BridgeError::BadParams("hex must have even length".into()));
        }
        let data =
            hex::decode(hexstr).map_err(|_| BridgeError::BadParams("hex decode failed".into()))?;
        let size = data.len();
        if size == 0 {
            return Err(BridgeError::BadParams(
                "hex must contain at least one byte".into(),
            ));
        }
        let address = region_address(params, size as u64)?;
        self.write_abs_bytes(address, &data)?;
        Ok(json!({ "written": size }))
    }

    pub(super) fn find_pattern(&mut self, params: &Value) -> BridgeResult<Value> {
        let memory_type = params
            .get("memory_type")
            .and_then(Value::as_str)
            .unwrap_or("physical");
        let region = memory_region(memory_type).ok_or_else(|| {
            BridgeError::BadParams(format!("unsupported memory_type: {memory_type}"))
        })?;
        let pattern = hex::decode(required_str(params, "hex")?)
            .map_err(|_| BridgeError::BadParams("hex decode failed".into()))?;
        if pattern.is_empty() {
            return Err(BridgeError::BadParams(
                "hex must contain at least one byte".into(),
            ));
        }

        let start = optional_num(params, "start")?.unwrap_or(0) as usize;
        let mut length = optional_num(params, "length")?
            .map(|v| v as usize)
            .unwrap_or_else(|| region.size.saturating_sub(start as u32) as usize);
        if start >= region.size as usize {
            length = 0;
        } else {
            length = length.min(region.size as usize - start);
        }
        let truncated_scan = length > MAX_FIND_LEN;
        let scan_len = length.min(MAX_FIND_LEN);
        let max_matches = optional_num(params, "max_matches")?
            .unwrap_or(256)
            .clamp(1, 4096) as usize;
        let align = optional_num(params, "align")?.unwrap_or(1).max(1) as usize;

        let buf = self.read_region_bytes(memory_type, start, scan_len)?;
        let mut matches = Vec::new();
        let mut truncated_matches = false;
        let mut pos = 0usize;
        while pos <= buf.len().saturating_sub(pattern.len()) {
            let Some(idx) = find_subslice(&buf[pos..], &pattern) else {
                break;
            };
            let off = start + pos + idx;
            if (off - start).is_multiple_of(align) {
                if matches.len() >= max_matches {
                    truncated_matches = true;
                    break;
                }
                matches.push(off);
            }
            pos += idx + 1;
        }

        Ok(json!({
            "matches": matches,
            "count": matches.len(),
            "truncated": truncated_scan || truncated_matches,
            "truncated_scan": truncated_scan,
            "truncated_matches": truncated_matches,
            "scanned": scan_len,
            "start": start,
        }))
    }

    pub(super) fn dump_memory(&mut self, params: &Value) -> BridgeResult<Value> {
        let path = PathBuf::from(required_str(params, "path")?);
        fs::create_dir_all(&path)?;
        let mut metas = Vec::new();
        for name in DUMP_REGION_NAMES {
            let region = memory_region(name).expect("dump region is declared");
            let out_path = path.join(format!("{name}.bin"));
            let mut file = File::create(out_path)?;
            let mut offset = 0usize;
            while offset < region.size as usize {
                let chunk = MAX_READ_CHUNK.min(region.size as usize - offset);
                file.write_all(&self.read_region_bytes(name, offset, chunk)?)?;
                offset += chunk;
            }
            metas.push(json!({
                "name": name,
                "memory_type": name,
                "base_address": region.base,
                "size": region.size,
            }));
        }
        let regions_path = path.join("regions.json");
        fs::write(&regions_path, serde_json::to_vec(&metas)?)?;
        Ok(json!({ "path": path.display().to_string(), "regions": metas.len() }))
    }

    pub(super) fn get_state(&mut self) -> BridgeResult<Value> {
        if self.mame_features().contains("cpu_hook_clock_v1") {
            let packet = self.send_cmd_data("qEmucap,clockregs")?;
            let (regs, sample) = crate::mame_observation::parse_clock_registers(
                &packet,
                self.env.launch_id.as_deref(),
            )
            .map_err(BridgeError::Emulator)?;
            return Ok(json!({"state":state_from_regs_hex(regs),"last_cpu_hook":sample}));
        }
        let regs = self.read_regs_hex()?;
        Ok(json!({ "state": state_from_regs_hex(&regs) }))
    }

    pub(super) fn save_state(&mut self, params: &Value) -> BridgeResult<Value> {
        let path = PathBuf::from(required_str(params, "path")?);
        let out_path = absolute_path(&path);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.stop_for_state_restore()?;
        let regs_hex = self.read_regs_hex()?;
        let save_items_dir = unique_temp_dir("emucap_pc98_saveitems_")?;
        // Keep the complete archive inside the private staging root. Publication copies it
        // into an exclusively created sibling and atomically replaces the destination.
        let partial_path = save_items_dir.join("state.partial.zip");
        let result = (|| {
            let packed = self.packed_state_items();
            let mut save_items = self.state_items_command("saveitems", &save_items_dir, packed)?;
            save_items.insert("dir".into(), json!(SAVE_ITEMS_DIR));
            let save_items_members = save_item_members(&save_items_dir)?;
            let framebuffer_path = save_items_dir.join("framebuffer.rgb32");
            let mut framebuffer = self.save_presented_framebuffer(&framebuffer_path)?;
            crate::private_fs::privatize_file(&framebuffer_path)?;
            framebuffer.insert("file".into(), json!(FRAMEBUFFER_MEMBER));
            framebuffer.insert("encoding".into(), json!("mame_rgb32_native"));
            let file = crate::private_fs::create_private_file(&partial_path)?;
            let mut zip = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            let mut regions = Vec::new();
            for name in DUMP_REGION_NAMES {
                let region = memory_region(name).expect("dump region is declared");
                let member = format!("{name}.bin");
                zip.start_file(&member, options)?;
                let mut offset = 0usize;
                while offset < region.size as usize {
                    let chunk = MAX_READ_CHUNK.min(region.size as usize - offset);
                    zip.write_all(&self.read_region_bytes(name, offset, chunk)?)?;
                    offset += chunk;
                }
                regions.push(json!({
                    "name": name,
                    "memory_type": name,
                    "base_address": region.base,
                    "size": region.size,
                    "file": member,
                }));
            }
            if packed {
                write_packed_save_items(
                    &mut zip,
                    options,
                    &save_items_members,
                    save_items["items"].as_u64(),
                )?;
            } else {
                for (src_path, member) in save_items_members {
                    zip.start_file(member, options)?;
                    let mut file = File::open(src_path)?;
                    std::io::copy(&mut file, &mut zip)?;
                }
            }
            zip.start_file(FRAMEBUFFER_MEMBER, options)?;
            let mut framebuffer_file = File::open(&framebuffer_path)?;
            std::io::copy(&mut framebuffer_file, &mut zip)?;
            zip.start_file("state.json", options)?;
            let manifest = json!({
                "format": STATE_FORMAT,
                "system": "pc98",
                "adapter": "mame-pc98-rust-gdb",
                "registers_hex": regs_hex,
                "regions": regions,
                "save_items": save_items,
                "framebuffer": framebuffer,
                "state_restore": state_restore_info(),
            });
            zip.write_all(&serde_json::to_vec(&manifest)?)?;
            zip.finish()?;
            crate::path_safety::atomic_copy_file(&partial_path, &out_path)?;
            fs::remove_file(&partial_path)?;
            let bytes = out_path.metadata()?.len();
            Ok(json!({
                "path": path.display().to_string(),
                "format": STATE_FORMAT,
                "regions": regions.len(),
                "save_items": save_items,
                "framebuffer": framebuffer,
                "bytes": bytes,
                "state_restore": state_restore_info(),
            }))
        })();
        let _ = fs::remove_dir_all(&save_items_dir);
        if result.is_err() {
            // The rename never ran, so out_path (any prior save) is untouched; drop the partial zip.
            let _ = fs::remove_file(&partial_path);
        }
        result
    }

    pub(super) fn load_state(&mut self, params: &Value) -> BridgeResult<Value> {
        let path = PathBuf::from(required_str(params, "path")?);
        let load_items_dir = unique_temp_dir("emucap_pc98_loaditems_")?;
        let result = (|| {
            let mut archive = open_pc98_state_archive(&path)?;
            let manifest = read_state_manifest(&mut archive)?;
            let state_format = state_format(&manifest)?;
            let regs_hex = state_registers(&manifest, false)?.map(str::to_owned);
            let packed = self.packed_state_items();
            let save_items_dir =
                extract_save_items(&mut archive, &manifest, &load_items_dir, packed)?;
            let framebuffer_path =
                extract_presented_framebuffer(&mut archive, &manifest, &load_items_dir)?;
            let regions = read_state_regions(&mut archive, &manifest)?;
            drop(archive);
            self.stop_for_state_restore()?;
            let media_before = self.media_status()?.mounted;
            let save_items_result =
                self.restore_state_data(save_items_dir.as_deref(), packed, &regions)?;
            let visual_refresh = match framebuffer_path {
                Some(path) => self.restore_presented_framebuffer(&path)?,
                None => json!({
                    "status": "unavailable",
                    "strategy": "not_captured",
                    "reason": "the state predates presented-framebuffer capture",
                    "frames_advanced": 0,
                }),
            };
            let mut restore_result = serde_json::Map::new();
            restore_result.insert("restore_strategy".into(), json!("memory_only"));
            restore_result.insert("post_restore_instruction_exact".into(), json!(false));
            if let Some(ref regs) = regs_hex {
                restore_result = self.restore_regs_after_state_load(regs)?;
            }
            let control_health = self.post_load_control_health()?;
            let media_after = self.media_status()?.mounted;
            if media_after != media_before {
                return Err(BridgeError::Emulator(format!(
                    "MAME state load changed mounted media outside the state bundle: before={media_before}, after={media_after}"
                )));
            }
            self.frozen = true;
            let mut out = serde_json::Map::new();
            out.insert("path".into(), json!(path.display().to_string()));
            out.insert("format".into(), json!(state_format));
            out.insert("regions".into(), json!(regions.len()));
            let mut restore_info = state_restore_info();
            restore_info["post_restore_instruction_exact"] =
                restore_result["post_restore_instruction_exact"].clone();
            out.insert("state_restore".into(), restore_info);
            out.insert("control_health".into(), control_health);
            out.insert(
                "media_boundary".into(),
                json!({
                    "snapshot_binds_media": false,
                    "current_mounts_preserved": true,
                    "mounted_media": media_after,
                    "deterministic_replay_precondition": "mounted media topology and bytes must match the state-producing run",
                }),
            );
            out.insert("visual_refresh".into(), visual_refresh);
            out.extend(save_items_result);
            out.extend(restore_result);
            Ok(Value::Object(out))
        })();
        let _ = fs::remove_dir_all(&load_items_dir);
        result
    }

    pub(super) fn probe(&mut self, params: &Value) -> BridgeResult<Value> {
        let path = PathBuf::from(required_str(params, "state")?);
        let frame = match optional_num(params, "frame")? {
            Some(frame) => frame,
            None => optional_num(params, "frames")?.unwrap_or(0),
        };
        let max_frames = self.max_sync_frame_count();
        if frame > max_frames {
            return Err(BridgeError::BadParams(format!(
                "probe frame count {frame} exceeds the current synchronous limit {max_frames}"
            )));
        }
        let length = required_num(params, "length")?;
        if length == 0 || length > MAX_READ_CHUNK as u64 {
            return Err(BridgeError::BadParams(format!(
                "probe length must be between 1 and {MAX_READ_CHUNK} bytes"
            )));
        }
        let address = region_address(params, length)?;
        let length = usize::try_from(length)
            .map_err(|_| BridgeError::BadParams("probe length does not fit this host".into()))?;
        let load_items_dir = unique_temp_dir("emucap_pc98_probeitems_")?;
        let result = (|| {
            let mut archive = open_pc98_state_archive(&path)?;
            let manifest = read_state_manifest(&mut archive)?;
            let _ = state_format(&manifest)?;
            let regs_hex = state_registers(&manifest, true)?
                .expect("required registers admitted")
                .to_owned();
            let packed = self.packed_state_items();
            let save_items_dir =
                extract_save_items(&mut archive, &manifest, &load_items_dir, packed)?;
            let regions = read_state_regions(&mut archive, &manifest)?;
            drop(archive);
            self.stop_for_state_restore()?;
            let save_items_result =
                self.restore_state_data(save_items_dir.as_deref(), packed, &regions)?;
            let mut result = self.register_probe(&regs_hex, frame, address, length)?;
            if let Some(obj) = result.as_object_mut() {
                obj.insert("status".into(), json!("completed"));
                obj.insert("requested_frames".into(), json!(frame));
                obj.insert("completed_frames".into(), json!(frame));
                obj.insert("state".into(), json!("frozen"));
                obj.extend(save_items_result);
            }
            self.frozen = true;
            Ok(result)
        })();
        let _ = fs::remove_dir_all(&load_items_dir);
        result
    }
}
