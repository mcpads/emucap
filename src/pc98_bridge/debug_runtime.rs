use super::*;

impl<G: GdbTransport> Bridge<G> {
    pub(super) fn set_trace(&mut self, params: &Value) -> BridgeResult<Value> {
        let enabled = params
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if enabled {
            let path = match &self.trace_path {
                Some(path) => {
                    let _ = fs::remove_file(path);
                    path.clone()
                }
                None => {
                    let path = std::env::temp_dir().join(format!(
                        "emucap_pc98_trace_{}_{}.log",
                        std::process::id(),
                        ulid::Ulid::generate().to_string().to_ascii_lowercase()
                    ));
                    self.trace_path = Some(path.clone());
                    path
                }
            };
            self.lua_cmd("tracestart", Some(path.to_string_lossy().as_ref()))?;
            self.tracing = true;
            return Ok(json!({ "tracing": true, "path": path.display().to_string() }));
        }
        if self.tracing {
            self.lua_cmd("traceflush", None)?;
            self.lua_cmd("tracestop", None)?;
        }
        self.tracing = false;
        Ok(json!({
            "tracing": false,
            "path": self.trace_path.as_ref().map(|p| p.display().to_string()),
        }))
    }

    pub(super) fn get_trace(&mut self, params: &Value) -> BridgeResult<Value> {
        let count = optional_num(params, "count")?
            .unwrap_or(64)
            .clamp(1, TRACE_CAP as u64) as usize;
        let rows = self.read_trace_rows()?;
        let start = rows.len().saturating_sub(count);
        Ok(json!({
            "trace": rows[start..].to_vec(),
            "tracing": self.tracing,
            "total": rows.len(),
            "path": self.trace_path.as_ref().map(|p| p.display().to_string()),
        }))
    }

    pub(super) fn call_stack(&mut self) -> BridgeResult<Value> {
        // 트레이싱 중이면 call/ret 트레이스 스캔이 정확하니 그대로 쓴다. 아니면 정지 상태의
        // BP(EBP) 체인을 걸어 트레이스 없이 복원한다 — method 필드로 호출자가 신뢰도를 판단한다.
        if self.tracing {
            self.call_stack_from_trace()
        } else {
            self.call_stack_from_frame_pointer()
        }
    }

    pub(super) fn call_stack_from_trace(&mut self) -> BridgeResult<Value> {
        let rows = self.read_trace_rows()?;
        let mut stack = Vec::new();
        let mut frames = Vec::new();
        for row in &rows {
            let text = row
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let pc = row.get("pc").and_then(Value::as_u64);
            if text.starts_with("call") {
                if let Some(pc) = pc {
                    stack.push(pc);
                    frames.push(json!({ "pc": pc, "text": row.get("text").cloned().unwrap_or(Value::String(String::new())) }));
                }
            } else if text.starts_with("ret") && !stack.is_empty() {
                stack.pop();
                frames.pop();
            }
        }
        Ok(json!({
            "call_stack": stack,
            "frames": frames,
            "depth": stack.len(),
            "method": "trace",
            "tracing": self.tracing,
            "total": rows.len(),
        }))
    }

    pub(super) fn call_stack_from_frame_pointer(&mut self) -> BridgeResult<Value> {
        // 표준 BP 프롤로그(push bp; mov bp,sp)를 가정한다 — 모든 루틴이 이를 지키진 않으므로
        // method="frame_pointer"로 알려 호출자가 신뢰도를 판단하게 한다.
        let state = state_from_regs_hex(&self.read_regs_hex()?);
        let get = |name: &str| state.get(name).and_then(Value::as_u64).unwrap_or(0);
        let (ebp, esp, eip, ss) = (
            get("cpu.ebp"),
            get("cpu.esp"),
            get("cpu.eip"),
            get("cpu.ss"),
        );
        // CR0.PE는 RSP 레지스터 셋에 없다. 값 크기로 real16 vs protected32를 추정한다(caveat:
        // 라이브 검증 필요). 모두 16비트 안이면 real16, 아니면 32비트 평면으로 본다.
        let real_mode = ebp <= 0xFFFF && esp <= 0xFFFF && eip <= 0xFFFF;
        let (ptr_size, seg_base, bp_mask) = if real_mode {
            (2usize, ss << 4, 0xFFFFu64)
        } else {
            (4usize, 0u64, 0xFFFF_FFFFu64)
        };
        let mut bp = ebp & bp_mask;
        let mut stack = Vec::new();
        let mut frames = Vec::new();
        for _ in 0..64 {
            if bp == 0 {
                break;
            }
            let base = seg_base.wrapping_add(bp);
            // 1MB+A20 상한을 넘는 주소는 무효로 보고 멈춘다.
            if base.saturating_add(2 * ptr_size as u64) > 0x0011_0000 {
                break;
            }
            let Some(saved_bp) = self.read_ptr_le(base, ptr_size) else {
                break;
            };
            let Some(ret_addr) = self.read_ptr_le(base + ptr_size as u64, ptr_size) else {
                break;
            };
            stack.push(ret_addr);
            frames.push(json!({ "pc": ret_addr, "frame_pointer": bp }));
            if saved_bp <= bp {
                // 비-증가/무효 bp → 프레임 체인 종료.
                break;
            }
            bp = saved_bp & bp_mask;
        }
        Ok(json!({
            "call_stack": stack,
            "frames": frames,
            "depth": stack.len(),
            "method": "frame_pointer",
            "mode": if real_mode { "real16" } else { "protected32" },
            "pointer_size": ptr_size,
            "frame_pointer": ebp & bp_mask,
            "tracing": self.tracing,
        }))
    }

    pub(super) fn read_ptr_le(&mut self, address: u64, size: usize) -> Option<u64> {
        let hex = self.read_abs_hex(address, size).ok()?;
        little_hex_to_u64(&hex)
    }

    pub(super) fn step_instruction_count(&mut self, count: u64) -> BridgeResult<Value> {
        self.step_instruction_count_with_budget(
            count,
            crate::live::temporal::MAX_SYNC_OPERATION_TIME,
        )
    }

    pub(super) fn step_instruction_count_with_budget(
        &mut self,
        count: u64,
        budget: Duration,
    ) -> BridgeResult<Value> {
        if count > crate::live::temporal::MAX_SYNC_ADVANCE_COUNT {
            return Err(BridgeError::BadParams(format!(
                "instruction count {count} exceeds the synchronous cap {}; split the advance and verify each terminal response",
                crate::live::temporal::MAX_SYNC_ADVANCE_COUNT
            )));
        }
        let previous_timeout = self.gdb.get_timeout()?;
        let deadline = crate::live::temporal::OperationDeadline::after(budget);
        let outcome = self.step_instruction_count_before(count, deadline, previous_timeout);
        let restore = self.gdb.set_timeout(previous_timeout);
        match (outcome, restore) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(primary), Ok(())) => Err(primary),
            (Ok(_), Err(cleanup)) => Err(BridgeError::Emulator(format!(
                "instruction step completed but failed to restore the GDB timeout: {cleanup}"
            ))),
            (Err(primary), Err(cleanup)) => Err(BridgeError::Emulator(format!(
                "{primary}; additionally failed to restore the GDB timeout: {cleanup}"
            ))),
        }
    }

    fn step_instruction_count_before(
        &mut self,
        count: u64,
        deadline: crate::live::temporal::OperationDeadline,
        default_timeout: Duration,
    ) -> BridgeResult<Value> {
        for completed in 0..count {
            self.set_instruction_step_timeout(deadline, default_timeout, completed, count)?;
            // s는 정상 응답 자체가 stop이라 send_cmd의 demux(command_expects_stop 아닌 명령만)가
            // 스킵된다. 그래서 s 앞에 낀 stale async stop(직전 framestep/BP 히트)은 send_cmd로도
            // 안 걷혀 s의 응답 자리에 오배달되고, 스텝이 실제로 안 돌고도 완료로 오인돼 off-by-one
            // 디싱크가 남는다. 스텝 전에 버퍼의 stale stop을 이벤트 큐로 걷어낸 뒤(=note_stop) s를
            // send_cmd로 보내 진짜 스텝 완료 stop을 응답으로 받는다(=re-read).
            self.drain_buffered_stops()?;
            if deadline.expired() {
                self.frozen = true;
                return Err(self.instruction_step_deadline_error(
                    completed,
                    count,
                    "while draining earlier stop packets",
                ));
            }
            self.set_instruction_step_timeout(deadline, default_timeout, completed, count)?;
            let response = self.send_cmd("s");
            if deadline.expired() {
                self.frozen = true;
                return Err(self.instruction_step_deadline_error(
                    completed,
                    count,
                    "while awaiting the next step acknowledgement",
                ));
            }
            let resp = response?;
            if resp.starts_with('E') {
                return Err(BridgeError::Emulator(format!(
                    "GDB instruction step failed: {resp}"
                )));
            }
            if !is_stop_packet(&resp) {
                return Err(BridgeError::Emulator(format!(
                    "GDB instruction step returned unexpected response: {resp}"
                )));
            }
            self.frozen = true;
        }
        Ok(json!({
            "status": "completed",
            "unit": "instructions",
            "count": count,
        }))
    }

    fn set_instruction_step_timeout(
        &mut self,
        deadline: crate::live::temporal::OperationDeadline,
        default_timeout: Duration,
        completed: u64,
        count: u64,
    ) -> BridgeResult<()> {
        let Some(remaining) = deadline.remaining_timeout() else {
            self.frozen = true;
            return Err(self.instruction_step_deadline_error(
                completed,
                count,
                "before the next backend call",
            ));
        };
        Ok(self.gdb.set_timeout(default_timeout.min(remaining))?)
    }

    fn instruction_step_deadline_error(
        &self,
        acknowledged: u64,
        count: u64,
        phase: &str,
    ) -> BridgeError {
        BridgeError::Emulator(format!(
            "instruction step deadline exceeded {phase} after {acknowledged} acknowledged of {count}; the CPU remains frozen"
        ))
    }

    pub(super) fn stop_for_state_restore(&mut self) -> BridgeResult<()> {
        self.lua_cmd("stop", None)?;
        self.frozen = true;
        Ok(())
    }

    /// Consult the feature set negotiated during hello. Loading an invalid
    /// archive must not send any request to the emulator, including a probe.
    pub(super) fn packed_state_items(&self) -> bool {
        self.mame_features
            .as_ref()
            .is_some_and(|f| f.contains("packed_state_items_v1"))
    }

    pub(super) fn state_items_command(
        &mut self,
        command: &str,
        path: &Path,
        packed: bool,
    ) -> BridgeResult<serde_json::Map<String, Value>> {
        let encoded = hex::encode(path.to_string_lossy().as_bytes());
        let suffix = if packed { ",packed_v1" } else { "" };
        let reply = self.send_cmd_data(&format!("qEmucap,{command},{encoded}{suffix}"))?;
        parse_save_items_response(&reply, command)
    }

    fn load_lua_save_items(
        &mut self,
        path: &Path,
        packed: bool,
    ) -> BridgeResult<serde_json::Map<String, Value>> {
        let parsed = self.state_items_command("loaditems", path, packed)?;
        let mut out = serde_json::Map::new();
        out.insert(
            "save_items_restored".into(),
            parsed
                .get("items")
                .cloned()
                .unwrap_or_else(|| Value::Number(0.into())),
        );
        out.insert(
            "save_items_skipped".into(),
            parsed
                .get("skipped")
                .cloned()
                .unwrap_or_else(|| Value::Number(0.into())),
        );
        Ok(out)
    }

    pub(super) fn save_presented_framebuffer(
        &mut self,
        path: &Path,
    ) -> BridgeResult<serde_json::Map<String, Value>> {
        parse_framebuffer_response(
            &self.lua_cmd_reply("savepixels", Some(path.to_string_lossy().as_ref()))?,
            "savepixels",
        )
    }

    pub(super) fn restore_presented_framebuffer(&mut self, path: &Path) -> BridgeResult<Value> {
        let frame_before = self.current_frame();
        let parsed = parse_framebuffer_response(
            &self.lua_cmd_reply("loadpixels", Some(path.to_string_lossy().as_ref()))?,
            "loadpixels",
        )?;
        let frame_after = self.current_frame();
        if let (Some(before), Some(after)) = (frame_before, frame_after) {
            if before != after {
                return Err(BridgeError::Emulator(format!(
                    "MAME framebuffer restore advanced from frame {before} to {after}"
                )));
            }
        }
        let mut out = parsed;
        out.insert("status".into(), json!("completed"));
        out.insert("strategy".into(), json!("saved_presented_framebuffer"));
        out.insert("frames_advanced".into(), json!(0));
        out.insert("frame_before".into(), json!(frame_before));
        out.insert("frame_after".into(), json!(frame_after));
        Ok(Value::Object(out))
    }

    pub(super) fn write_state_regions(
        &mut self,
        regions: &[(String, Vec<u8>)],
    ) -> BridgeResult<()> {
        for (memory_type, data) in regions {
            self.write_region_bytes(memory_type, 0, data)?;
        }
        Ok(())
    }

    // Both load_state and probe own the same device/memory restoration lifecycle.
    pub(super) fn restore_state_data(
        &mut self,
        items: Option<&Path>,
        packed: bool,
        regions: &[(String, Vec<u8>)],
    ) -> BridgeResult<serde_json::Map<String, Value>> {
        // Memory-only legacy archives do not invoke the machine post-load notifier.
        // Invalidate before the first mutation, including a partially failed restore.
        if self.mame_features().contains("cpu_hook_clock_v1") {
            let reply = self.send_cmd_data("qEmucap,clocknewtimeline")?;
            if reply != "CLOCK:invalidated" {
                return Err(BridgeError::Emulator(format!(
                    "clock invalidation failed: {reply}"
                )));
            }
        }
        let mut result = match items {
            Some(dir) => self.load_lua_save_items(dir, packed)?,
            None => serde_json::Map::new(),
        };
        self.write_state_regions(regions)?;
        let restored_devices = result
            .get("save_items_restored")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let postload = if restored_devices > 0 {
            self.finish_state_load()?
        } else {
            json!({
                "status": "skipped",
                "reason": "no device save items were restored",
                "frames_advanced": 0,
            })
        };
        result.insert("postload".into(), postload);
        Ok(result)
    }

    pub(super) fn finish_state_load(&mut self) -> BridgeResult<Value> {
        let frame_before = self.current_frame();
        let response = self.lua_cmd_reply("finishload", None)?;
        if response != "OK" {
            return Err(BridgeError::Emulator(format!(
                "MAME state-load postload callbacks failed: {response}"
            )));
        }
        let frame_after = self.current_frame();
        if let (Some(before), Some(after)) = (frame_before, frame_after) {
            if before != after {
                return Err(BridgeError::Emulator(format!(
                    "MAME state-load visual refresh advanced from frame {before} to {after}"
                )));
            }
        }
        Ok(json!({
            "status": "completed",
            "strategy": "postload_callbacks",
            "frames_advanced": 0,
            "frame_before": frame_before,
            "frame_after": frame_after,
        }))
    }

    pub(super) fn post_load_control_health(&mut self) -> BridgeResult<Value> {
        let frame_before = self.current_frame();
        let response = self.lua_data_cmd_reply("postloadhealth", None)?;
        let fields = response.split('|').collect::<Vec<_>>();
        if fields.len() != 3 || fields[0] != "READY" {
            return Err(BridgeError::Emulator(format!(
                "invalid MAME post-load control health response: {response}"
            )));
        }
        let input_fields_rebound = fields[1].parse::<u64>().map_err(|_| {
            BridgeError::Emulator(format!(
                "invalid input field count in MAME post-load control health response: {response}"
            ))
        })?;
        let input_holds_reapplied = fields[2].parse::<u64>().map_err(|_| {
            BridgeError::Emulator(format!(
                "invalid input hold count in MAME post-load control health response: {response}"
            ))
        })?;
        let frame_after = self.current_frame();
        if let (Some(before), Some(after)) = (frame_before, frame_after) {
            if before != after {
                return Err(BridgeError::Emulator(format!(
                    "MAME post-load control health check advanced from frame {before} to {after}"
                )));
            }
        }
        Ok(json!({
            "status": "ready",
            "state": "frozen",
            "backend_round_trip_verified": true,
            "input_fields_rebound": input_fields_rebound,
            "input_holds_reapplied": input_holds_reapplied,
            "frames_advanced": 0,
            "frame_before": frame_before,
            "frame_after": frame_after,
        }))
    }

    pub(super) fn write_region_bytes(
        &mut self,
        memory_type: &str,
        start: usize,
        data: &[u8],
    ) -> BridgeResult<()> {
        let region = memory_region(memory_type).ok_or_else(|| {
            BridgeError::BadParams(format!("unsupported memory_type: {memory_type}"))
        })?;
        self.write_abs_bytes(region.base as u64 + start as u64, data)
    }

    pub(super) fn write_abs_bytes(&mut self, address: u64, data: &[u8]) -> BridgeResult<()> {
        let mut offset = 0usize;
        while offset < data.len() {
            let chunk = MAX_READ_CHUNK.min(data.len() - offset);
            let hex = hex::encode(&data[offset..offset + chunk]);
            let target = address + offset as u64;
            let resp = self.send_cmd(&format!("M{target:x},{chunk:x}:{hex}"))?;
            if resp != "OK" {
                return Err(BridgeError::Emulator(format!(
                    "GDB memory write failed: {resp}"
                )));
            }
            offset += chunk;
        }
        Ok(())
    }

    pub(super) fn restore_regs_after_state_load(
        &mut self,
        regs_hex: &str,
    ) -> BridgeResult<serde_json::Map<String, Value>> {
        let current = self.load_regs_via_lua(regs_hex)?;
        self.frozen = true;
        // load_regs_via_lua verifies the complete packet before returning.
        let exact = true;
        let mut out = serde_json::Map::new();
        out.insert("restore_strategy".into(), json!("lua_register_load_hold"));
        out.insert("post_restore_instruction_exact".into(), json!(exact));
        out.insert(
            "observed_register_packet_matches_target".into(),
            json!(exact),
        );
        for key in ["cpu.pc", "cpu.eip", "cpu.cs"] {
            if let Some(value) = current.get(key).cloned() {
                let out_key = match key {
                    "cpu.pc" => "observed_pc",
                    "cpu.eip" => "observed_eip",
                    "cpu.cs" => "observed_cs",
                    _ => key,
                };
                out.insert(out_key.into(), value);
            }
        }
        Ok(out)
    }

    pub(super) fn load_regs_via_lua(&mut self, regs_hex: &str) -> BridgeResult<Value> {
        validate_register_packet(regs_hex)?;
        let result = (|| {
            let resp = self.lua_cmd_reply("regload", Some(regs_hex))?;
            let Some(regs) = resp.strip_prefix("OK|") else {
                return Err(BridgeError::Emulator(format!(
                    "MAME register load failed: {resp}"
                )));
            };
            validate_register_packet(regs).map_err(|error| {
                BridgeError::Emulator(format!("invalid restored register packet: {error}"))
            })?;
            if !regs.eq_ignore_ascii_case(regs_hex) {
                return Err(BridgeError::Emulator(
                    "restored register packet differs from saved state".into(),
                ));
            }
            Ok(state_from_regs_hex(regs))
        })();
        if let Err(error) = &result {
            self.control_fatal = Some(format!("register restoration is unverified: {error}"));
        }
        result
    }

    pub(super) fn register_probe(
        &mut self,
        regs_hex: &str,
        frames: u64,
        address: u64,
        length: usize,
    ) -> BridgeResult<Value> {
        let max_frames = self.max_sync_frame_count();
        if frames > max_frames || length == 0 || length > MAX_READ_CHUNK {
            return Err(BridgeError::BadParams(format!(
                "register probe exceeds the synchronous frame or memory limit: frames={frames}/{max_frames}, bytes={length}/{MAX_READ_CHUNK}"
            )));
        }
        address
            .checked_add(length as u64)
            .ok_or_else(|| BridgeError::BadParams("register probe address overflows".into()))?;
        validate_register_packet(regs_hex)?;
        let spec = format!("{regs_hex}|{frames}|{address:x}|{length:x}");
        let response = if frames == 0 {
            self.lua_data_cmd_reply("regprobe", Some(&spec))
        } else {
            self.drain_buffered_stops()?;
            let per_frame_ms = self.frame_operation_budget_ms();
            let estimated_ms = 5_000u64.saturating_add(frames.saturating_mul(per_frame_ms));
            let plugin_deadline_ms = self.arm_frame_deadline(frames)?;
            let previous = self.gdb.get_timeout()?;
            let timeout = Duration::from_millis(
                plugin_deadline_ms.map_or(estimated_ms, |deadline| deadline + 5_000),
            );
            self.gdb.set_timeout(timeout)?;
            let result = self.lua_data_cmd_reply("regprobe", Some(&spec));
            let restore = self.gdb.set_timeout(previous);
            match (result, restore) {
                (Ok(value), Ok(())) => Ok(value),
                (Err(error), Ok(())) => Err(error),
                (Ok(_), Err(error)) => Err(error.into()),
                (Err(error), Err(_)) => Err(error),
            }
        };
        let resp = response?;
        let result = parse_register_probe_response(&resp).map_err(|error| {
            self.control_fatal = Some(format!("probe restoration is unverified: {error}"));
            error
        })?;
        if frames == 0 && result["regs"] != state_from_regs_hex(regs_hex) {
            self.control_fatal = Some("zero-frame probe registers differ from saved state".into());
            return Err(BridgeError::Emulator(self.control_fatal.clone().unwrap()));
        }
        let actual = result
            .get("hex")
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        if actual != length.saturating_mul(2) {
            return Err(BridgeError::Emulator(format!(
                "MAME register probe returned {} bytes, expected {length}",
                actual / 2
            )));
        }
        Ok(result)
    }

    pub(super) fn read_abs_hex(&mut self, address: u64, length: usize) -> BridgeResult<String> {
        let mut out = String::with_capacity(length.saturating_mul(2));
        let mut offset = 0usize;
        while offset < length {
            let chunk = std::cmp::min(MAX_READ_CHUNK, length - offset);
            // send_cmd 경유로 demux한다(raw send 금지). m 응답 앞에 낀 stale async stop이 이
            // 읽기의 응답 자리에 오배달되면 stop 문자열이 hex로 디코드돼 실패하고 이후 요청이
            // 통째로 off-by-one 디싱크된다. m은 command_expects_stop이 아니라 send_cmd가 앞선
            // stop을 이벤트 큐로 걷어내고 진짜 hex 응답을 이어 읽는다.
            let resp =
                self.send_cmd_data(&format!("m{:x},{:x}", address + offset as u64, chunk))?;
            if resp.starts_with('E') {
                return Err(BridgeError::Emulator(format!(
                    "GDB memory read failed: {resp}"
                )));
            }
            out.push_str(&resp);
            offset += chunk;
        }
        Ok(out)
    }

    pub(super) fn read_regs_hex(&mut self) -> BridgeResult<String> {
        let resp = self.send_cmd_data("g")?;
        if resp.starts_with('E') {
            return Err(BridgeError::Emulator(format!(
                "GDB register read failed: {resp}"
            )));
        }
        Ok(resp)
    }

    pub(super) fn read_region_bytes(
        &mut self,
        memory_type: &str,
        start: usize,
        length: usize,
    ) -> BridgeResult<Vec<u8>> {
        let region = memory_region(memory_type).ok_or_else(|| {
            BridgeError::BadParams(format!("unsupported memory_type: {memory_type}"))
        })?;
        let hex = self.read_abs_hex(region.base as u64 + start as u64, length)?;
        hex::decode(hex).map_err(|_| BridgeError::Emulator("GDB returned invalid hex".into()))
    }

    pub(super) fn send_cmd(&mut self, payload: &str) -> BridgeResult<String> {
        self.exchange_command(payload, false)
    }

    /// Only data commands may discard stale bare OK replies.
    pub(super) fn send_cmd_data(&mut self, payload: &str) -> BridgeResult<String> {
        debug_assert!(!command_expects_stop(payload));
        self.exchange_command(payload, true)
    }

    fn exchange_command(&mut self, payload: &str, data: bool) -> BridgeResult<String> {
        if let Some(error) = &self.control_fatal {
            return Err(BridgeError::Emulator(error.clone()));
        }
        let mut timeout = self.gdb.get_timeout()?;
        // MAME opens and serializes every save-manager item before replying. Give only
        // these two file operations extra time, shared with all intervening stop packets.
        if payload.starts_with("qEmucap,saveitems,") || payload.starts_with("qEmucap,loaditems,") {
            timeout = Duration::from_secs(30);
            if let Some(deadline) = self.recording_deadline {
                timeout =
                    timeout.min(deadline.saturating_duration_since(std::time::Instant::now()));
            }
        }
        let mut budget = crate::gdb_rsp::ExchangeBudget::new(timeout)?;
        let result = (|| {
            let mut resp = self.gdb.send_with_timeout(payload, budget.remaining()?)?;
            loop {
                if !command_expects_stop(payload) && is_stop_packet(&resp) {
                    budget.skipped(&resp)?;
                    self.note_stop(resp, false);
                } else if data && resp == "OK" {
                    budget.skipped(&resp)?;
                } else {
                    return Ok(resp);
                }
                resp = self.gdb.recv_reply_with_timeout(budget.remaining()?)?;
            }
        })();
        if budget.exhausted() || self.gdb.is_terminal() {
            self.control_fatal = Some("GDB exchange is unverified".into());
        }
        result
    }

    pub(super) fn lua_cmd(&mut self, name: &str, arg: Option<&str>) -> BridgeResult<String> {
        let mut payload = format!("qEmucap,{name}");
        if let Some(arg) = arg {
            payload.push(',');
            payload.push_str(&hex::encode(arg.as_bytes()));
        }
        let resp = self.send_cmd(&payload)?;
        if resp.is_empty() || resp.starts_with('E') {
            return Err(BridgeError::Emulator(format!(
                "MAME Lua command {name} failed: {resp}"
            )));
        }
        if resp != "OK" {
            return Err(BridgeError::Emulator(format!(
                "MAME Lua command {name} failed: {resp}"
            )));
        }
        Ok(resp)
    }

    pub(super) fn lua_cmd_reply(&mut self, name: &str, arg: Option<&str>) -> BridgeResult<String> {
        let resp = self.lua_cmd_raw(name, arg)?;
        if resp.is_empty() || resp.starts_with('E') {
            Err(BridgeError::Emulator(format!(
                "MAME Lua command {name} failed: {resp}"
            )))
        } else {
            Ok(resp)
        }
    }

    pub(super) fn lua_cmd_raw(&mut self, name: &str, arg: Option<&str>) -> BridgeResult<String> {
        let mut payload = format!("qEmucap,{name}");
        if let Some(arg) = arg {
            payload.push(',');
            payload.push_str(&hex::encode(arg.as_bytes()));
        }
        // 주의: lua_cmd_reply 명령 중 clearpoint 등은 bare "OK"를 정상 반환하므로 여기서 send_cmd_data로
        // 드레인하면 안 된다(진짜 OK를 stale로 오인해 hang). stale-OK 드레인은 응답이 절대 bare "OK"가 아닌
        // 데이터 명령(g/m/qEmucap,frame)에서만 명시적으로 send_cmd_data로 한다.
        self.send_cmd(&payload)
    }

    pub(super) fn lua_data_cmd_reply(
        &mut self,
        name: &str,
        arg: Option<&str>,
    ) -> BridgeResult<String> {
        let mut payload = format!("qEmucap,{name}");
        if let Some(arg) = arg {
            payload.push(',');
            payload.push_str(&hex::encode(arg.as_bytes()));
        }
        let resp = self.send_cmd_data(&payload)?;
        if resp.is_empty() || resp.starts_with('E') {
            Err(BridgeError::Emulator(format!(
                "MAME Lua command {name} failed: {resp}"
            )))
        } else {
            Ok(resp)
        }
    }

    pub(super) fn current_frame(&mut self) -> Option<u64> {
        // frames_op(runframes/framestep) 직후 run_frames/step 핸들러가 필수로 호출한다 — 그 직전 이벤트
        // (BP 히트가 frame-target과 겹침)의 spurious bare "OK"가 이 frame 응답 자리에 오배달되면, 이후 g가
        // 프레임 10진수를 레지스터 hex로 오소비해 desync된다. frame 응답은 10진수(bare OK가 아님)라
        // send_cmd_data로 앞에 낀 stale bare "OK"를 걷어낸다.
        self.send_cmd_data("qEmucap,frame")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
    }

    pub(super) fn frames_op(&mut self, name: &str, frames: u64) -> BridgeResult<Option<String>> {
        self.deferred_lua_op(name, &frames.to_string(), frames)
    }

    pub(super) fn deferred_lua_op(
        &mut self,
        name: &str,
        arg: &str,
        budget_frames: u64,
    ) -> BridgeResult<Option<String>> {
        let per_frame_ms = self.frame_operation_budget_ms();
        let estimated_ms = 5_000u64.saturating_add(budget_frames.saturating_mul(per_frame_ms));
        let deadline_ms = crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64;
        if budget_frames > crate::live::temporal::MAX_SYNC_ADVANCE_COUNT
            || estimated_ms > deadline_ms
        {
            return Err(BridgeError::BadParams(format!(
                "{name} frame count {budget_frames} exceeds the current synchronous limit {} ({} ms/frame estimate, {deadline_ms} ms deadline); split the advance and verify each terminal response",
                self.max_sync_frame_count(),
                per_frame_ms
            )));
        }
        // s(step)와 마찬가지로 framestep/runframes도 응답 자체가 stop이라 send_cmd의 stale-stop demux가
        // command_expects_stop로 스킵된다. 직전 resume()가 pause_on_hit BP를 물어 남긴 버퍼된 stop이
        // 앞에 끼면 이 프레임 명령의 응답 자리에 오배달돼(drain_immediate_stops가 프레임 결과로 오소비)
        // 프레임을 안 돌리고도 interrupted+frozen로 오인되고 응답 스트림이 desync된다. step_instruction_count
        // 처럼 명령 전에 버퍼의 stale stop을 이벤트 큐로 걷어낸다.
        self.drain_buffered_stops()?;
        let plugin_deadline_ms = self.arm_frame_deadline(budget_frames)?;
        let previous = self.gdb.get_timeout()?;
        // 트레이싱 중이면 프레임마다 수십만 명령을 디스어셈+기록하므로 무트레이스 50ms/frame
        // 예산으론 타임아웃→지연 stop이 늦게 도착한다. 트레이스일 때 프레임당 예산을 크게 잡아
        // 지연 응답이 이 recv 창 안에서 매칭되게 한다.
        // A plugin deadline answers at the reached frame; the socket waits for that answer.
        let timeout =
            Duration::from_millis(plugin_deadline_ms.map_or(estimated_ms, |ms| ms + 5_000));
        self.gdb.set_timeout(timeout)?;
        let result = self.lua_cmd_allow_stop(name, Some(arg));
        let restore = self.gdb.set_timeout(previous);
        match (result, restore) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(err), Ok(())) => Err(err),
            (Ok(_), Err(err)) => Err(err.into()),
            (Err(err), Err(_)) => Err(err),
        }
    }

    pub(super) fn frame_operation_budget_ms(&self) -> u64 {
        if self.tracing {
            5_000
        } else {
            50
        }
    }

    pub(super) fn max_sync_frame_count(&self) -> u64 {
        let deadline_ms = crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64;
        deadline_ms
            .saturating_sub(5_000)
            .checked_div(self.frame_operation_budget_ms())
            .unwrap_or(0)
            .min(crate::live::temporal::MAX_SYNC_ADVANCE_COUNT)
    }

    pub(super) fn lua_cmd_allow_stop(
        &mut self,
        name: &str,
        arg: Option<&str>,
    ) -> BridgeResult<Option<String>> {
        let mut payload = format!("qEmucap,{name}");
        if let Some(arg) = arg {
            payload.push(',');
            payload.push_str(&hex::encode(arg.as_bytes()));
        }
        let resp = self.send_cmd(&payload)?;
        if resp == "OK" {
            return self.drain_immediate_stops();
        }
        if crate::mame_observation::deadline_frames(&resp).is_some() {
            let _ = self.drain_immediate_stops()?;
            return Ok(Some(resp));
        }
        if is_stop_packet(&resp) {
            self.note_stop(resp.clone(), false);
            let _ = self.drain_immediate_stops()?;
            return Ok(Some(resp));
        }
        Err(BridgeError::Emulator(format!(
            "MAME Lua command {name} failed: {resp}"
        )))
    }

    pub(super) fn drain_stop(&mut self) -> BridgeResult<()> {
        if self.frozen {
            return Ok(());
        }
        if let Some(stop) = self.gdb.recv_nonblocking()? {
            if is_stop_packet(&stop) {
                self.note_stop(stop, false);
            }
        }
        Ok(())
    }

    /// 버퍼에 남은 stale async stop을 블로킹 없이 이벤트 큐로 걷어낸다. s처럼 응답 자체가
    /// stop인 명령(command_expects_stop)을 보내기 전에, 앞선 미소비 stop이 그 명령의 응답
    /// 자리에 오배달되는 걸 막는다. drain_stop은 frozen이면 조기 반환하지만 스텝 직전엔 frozen
    /// 중에도 직전 프레임 진행의 지연 stop이 남을 수 있어 별도로 항상 버퍼를 비운다.
    pub(super) fn drain_buffered_stops(&mut self) -> BridgeResult<()> {
        if let Some(error) = &self.control_fatal {
            return Err(BridgeError::Emulator(error.clone()));
        }
        let mut budget = crate::gdb_rsp::ExchangeBudget::new(self.gdb.get_timeout()?)?;
        let result = (|| {
            while let Some(pkt) = self
                .gdb
                .recv_nonblocking_with_timeout(budget.remaining()?)?
            {
                budget.skipped(&pkt)?;
                if is_stop_packet(&pkt) {
                    self.note_stop(pkt, false);
                } else {
                    break;
                }
            }
            Ok(())
        })();
        if budget.exhausted() || self.gdb.is_terminal() {
            self.control_fatal = Some("GDB drain is unverified".into());
        }
        result
    }

    pub(super) fn drain_immediate_stops(&mut self) -> BridgeResult<Option<String>> {
        let mut first = None;
        for _ in 0..12 {
            match self.gdb.recv_nonblocking()? {
                Some(stop) if is_stop_packet(&stop) => {
                    let suppressed = self.note_stop(stop.clone(), false);
                    if !suppressed && first.is_none() {
                        first = Some(stop);
                    }
                }
                Some(_) => return Ok(first),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        Ok(first)
    }

    /// Record an asynchronous stop. Returns whether the packet was suppressed; the current
    /// transport consumes and acknowledges the explicit interrupt stop itself, so ordinary
    /// buffered stops are always reportable.
    pub(super) fn note_stop(&mut self, stop: String, enrich: bool) -> bool {
        self.frozen = true;
        let mut event = stop_event(&stop);
        if enrich {
            self.enrich_event(&mut event);
        }
        self.events.push(event);
        false
    }

    pub(super) fn drain_reset_event(&mut self) -> BridgeResult<bool> {
        let resp = self.lua_cmd_reply("pollreset", None)?;
        if resp == "NONE" {
            return Ok(false);
        }
        let Some(rest) = resp.strip_prefix("RESET:") else {
            return Err(BridgeError::Emulator(format!(
                "MAME reset poll failed: {resp}"
            )));
        };
        let (pc_hex, regs_hex) = rest.split_once('|').unwrap_or((rest, ""));
        let mut event = json!({ "type": "reset", "raw": resp });
        if let Some(pc) = little_hex_to_u64(pc_hex) {
            if let Some(obj) = event.as_object_mut() {
                obj.insert("pc".into(), json!(pc));
                obj.insert("address".into(), json!(pc));
            }
        } else if let Some(obj) = event.as_object_mut() {
            obj.insert("pc_error".into(), json!(pc_hex));
        }
        if !regs_hex.is_empty() {
            if let Some(obj) = event.as_object_mut() {
                obj.insert("regs".into(), state_from_regs_hex(regs_hex));
            }
        }
        self.events.push(event);
        Ok(true)
    }

    pub(super) fn enrich_event(&mut self, event: &mut Value) {
        if event.get("_pc98_enriched").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match event_type.as_str() {
            "stop" => self.enrich_stop_event(event),
            "register_break" => self.enrich_register_event(event),
            "breakpoint_hit" => self.enrich_breakpoint_event(event),
            _ => mark_event_enriched(event),
        }
    }

    pub(super) fn enrich_stop_event(&mut self, event: &mut Value) {
        self.ensure_event_regs(event);
        let mut pc_values = Vec::new();
        if let Some(regs) = event.get("regs") {
            for key in ["cpu.offset_pc", "cpu.pc"] {
                if let Some(value) = regs.get(key).and_then(Value::as_u64) {
                    pc_values.push(value);
                }
            }
            if event.get("pc").is_none() {
                if let Some(pc) = regs.get("cpu.pc").and_then(Value::as_u64) {
                    set_event_field(event, "pc", json!(pc));
                }
            }
        }
        for (id, bp) in &self.bps {
            if bp.kind == "exec" && bp.addr.is_some_and(|addr| pc_values.contains(&addr)) {
                set_event_field(event, "type", json!("breakpoint_hit"));
                set_event_field(event, "kind", json!("exec"));
                set_event_field(event, "address", json!(bp.addr.unwrap_or(0)));
                set_event_field(event, "id", json!(*id));
                set_event_field(event, "breakpoint_id", json!(*id));
                if bp.pause_on_hit {
                    self.frozen = true;
                }
                if !bp.snapshots.is_empty() && event.get("snapshot").is_none() {
                    let snapshots = bp.snapshots.clone();
                    match self.capture_snapshots(&snapshots) {
                        Ok(snapshot) => set_event_field(event, "snapshot", Value::Array(snapshot)),
                        Err(err) => {
                            set_event_field(event, "snapshot_error", json!(err.to_string()))
                        }
                    }
                }
                break;
            }
        }
        mark_event_enriched(event);
    }

    pub(super) fn enrich_register_event(&mut self, event: &mut Value) {
        let matched = self.find_regwatch_for_event(event);
        if let Some((id, bp)) = &matched {
            set_event_field(event, "id", json!(*id));
            set_event_field(event, "breakpoint_id", json!(*id));
            set_event_field(event, "register", json!(bp.register.clone()));
            set_event_field(event, "min", json!(bp.min));
            set_event_field(event, "max", json!(bp.max));
            if bp.pause_on_hit {
                self.frozen = true;
            }
        }
        self.ensure_event_regs(event);
        let pc = event
            .get("regs")
            .and_then(|regs| regs.get("cpu.pc"))
            .and_then(Value::as_u64);
        let value = matched.as_ref().and_then(|(_, bp)| {
            bp.state_key.as_ref().and_then(|state_key| {
                event
                    .get("regs")
                    .and_then(|regs| regs.get(state_key))
                    .and_then(Value::as_u64)
            })
        });
        if event.get("pc").is_none() {
            if let Some(pc) = pc {
                set_event_field(event, "pc", json!(pc));
            }
        }
        if let Some(value) = value {
            set_event_field(event, "value", json!(value));
        }
        mark_event_enriched(event);
    }

    pub(super) fn enrich_breakpoint_event(&mut self, event: &mut Value) {
        let matched = self.find_bp_for_event(event);
        if let Some((id, bp)) = &matched {
            set_event_field(event, "id", json!(*id));
            set_event_field(event, "breakpoint_id", json!(*id));
            if bp.pause_on_hit {
                self.frozen = true;
            }
        }
        self.ensure_event_regs(event);
        if let Some((_, bp)) = &matched {
            if !bp.snapshots.is_empty() && event.get("snapshot").is_none() {
                match self.capture_snapshots(&bp.snapshots) {
                    Ok(snapshot) => set_event_field(event, "snapshot", Value::Array(snapshot)),
                    Err(err) => set_event_field(event, "snapshot_error", json!(err.to_string())),
                }
            }
        }
        mark_event_enriched(event);
    }

    pub(super) fn ensure_event_regs(&mut self, event: &mut Value) {
        if event.get("regs").is_some() {
            return;
        }
        match self.read_regs_hex() {
            Ok(regs) => set_event_field(event, "regs", state_from_regs_hex(&regs)),
            Err(err) => set_event_field(event, "regs_error", json!(err.to_string())),
        }
    }

    pub(super) fn capture_snapshots(&mut self, specs: &[SnapshotSpec]) -> BridgeResult<Vec<Value>> {
        let mut out = Vec::new();
        for spec in specs {
            let bytes = self.read_region_bytes(&spec.memory_type, spec.address, spec.length)?;
            out.push(json!({
                "memory_type": spec.memory_type.clone(),
                "address": spec.address,
                "hex": hex::encode(bytes),
            }));
        }
        Ok(out)
    }

    pub(super) fn find_bp_for_event(&self, event: &Value) -> Option<(u64, Breakpoint)> {
        if event.get("type").and_then(Value::as_str) != Some("breakpoint_hit") {
            return None;
        }
        let event_kind = event.get("kind").and_then(Value::as_str)?;
        let backend_id = event.get("backend_id").and_then(Value::as_u64);
        if let Some(backend_id) = backend_id {
            for (id, bp) in &self.bps {
                if bp.backend_id == backend_id && bp.kind == event_kind {
                    return Some((*id, bp.clone()));
                }
            }
        }
        let event_addr = event.get("address").and_then(Value::as_u64)?;
        for (id, bp) in &self.bps {
            let Some(start) = bp.addr else {
                continue;
            };
            let end = start + bp.size.unwrap_or(1).saturating_sub(1);
            if bp.kind == event_kind && start <= event_addr && event_addr <= end {
                return Some((*id, bp.clone()));
            }
        }
        None
    }

    pub(super) fn find_regwatch_for_event(&self, event: &Value) -> Option<(u64, Breakpoint)> {
        if event.get("type").and_then(Value::as_str) != Some("register_break") {
            return None;
        }
        let backend_id = event.get("backend_id").and_then(Value::as_u64)?;
        for (id, bp) in &self.bps {
            if bp.kind == "reg" && bp.backend_id == backend_id {
                return Some((*id, bp.clone()));
            }
        }
        None
    }

    pub(super) fn read_trace_rows(&mut self) -> BridgeResult<Vec<Value>> {
        if self.tracing {
            let _ = self.lua_cmd("traceflush", None);
        }
        let Some(path) = &self.trace_path else {
            return Ok(Vec::new());
        };
        let mut file = match crate::path_safety::open_regular_file_no_follow(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let file_len = file.metadata()?.len();
        let start_offset = file_len.saturating_sub(MAX_TRACE_READ_BYTES);
        file.seek(std::io::SeekFrom::Start(start_offset))?;
        let mut bytes = Vec::with_capacity(
            usize::try_from(file_len.saturating_sub(start_offset)).unwrap_or_default(),
        );
        file.take(MAX_TRACE_READ_BYTES).read_to_end(&mut bytes)?;
        if start_offset > 0 {
            if let Some(first_line_end) = bytes.iter().position(|byte| *byte == b'\n') {
                bytes.drain(..=first_line_end);
            } else {
                bytes.clear();
            }
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(TRACE_CAP * 4);
        let mut rows = Vec::new();
        for line in &lines[start..] {
            if let Some(row) = parse_trace_line(line) {
                rows.push(row);
            }
        }
        let start = rows.len().saturating_sub(TRACE_CAP);
        Ok(rows[start..].to_vec())
    }
}
