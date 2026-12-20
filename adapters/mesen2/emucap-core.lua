-- 이 파일은 제네릭 코어다. 시스템별 엔트리 스크립트(emucap-snes.lua/emucap-sms.lua)가 전역 SYS를
-- 설정한 뒤 dofile(이 파일)한다. SYS는 buttons/aliases/system/system_label/cpu_type/default_memtype/
-- reset_vector/bank_mirror/dump_regions/region_sizes를 담는다.
assert(SYS and SYS.buttons and SYS.cpu_type and SYS.default_memtype and SYS.address_space_size,
  "emucap-core: global SYS config is missing; set SYS in the entry script before loading the core")
assert(SYS.snapshot_regs,
  "emucap-core: SYS.snapshot_regs is missing; the entry script must provide it")
-- disassemble/op_is_call/op_is_return are optional.  An ISA whose calls do not fit the generic SP
-- shadow model can instead provide a bounded SYS.call_stack(state) implementation.
local HAS_DISASM = SYS.disassemble ~= nil
local HAS_SHADOW_CALLSTACK = (SYS.op_is_call ~= nil) and (SYS.op_is_return ~= nil)
local HAS_HOST_NATIVE_CALLSTACK = type(emu.getCallstack) == "function"
local HAS_NATIVE_CALLSTACK = SYS.native_call_stack and HAS_HOST_NATIVE_CALLSTACK
local HAS_CALLSTACK = HAS_SHADOW_CALLSTACK or HAS_NATIVE_CALLSTACK
local HAS_POWER_CYCLE = type(emu.powerCycle) == "function"
local HAS_AGENT_PACING = type(emu.getPacing) == "function" and type(emu.setPacing) == "function"
  and type(emu.endPacingWait) == "function" and emu.eventType.pacingIdle ~= nil
local HAS_SNES_PPU_OBJ_EVENTS = SYS.system == "snes"
  and emu.eventType.snesPpuObjEvaluationStart ~= nil
  and emu.eventType.snesPpuObjScanlineHandoff ~= nil
SYS.wram_transfer_supported = SYS.system == "snes"
  and emu.eventType.snesWramTransferWrite ~= nil
  and type(emu.getSnesObservationEvent) == "function"
local HAS_SNES_DEEP_EVENTS = SYS.system == "snes"
  and type(emu.getSnesObservationEvent) == "function"
  and emu.eventType.snesInstructionExecution ~= nil
  and emu.eventType.snesContentRead ~= nil
  and emu.eventType.snesTransferEnable ~= nil
  and emu.eventType.snesTransferAccess ~= nil
  and emu.eventType.snesDevicePortWrite ~= nil
  and emu.eventType.snesInterruptDelivery ~= nil
  and emu.eventType.snesPpuObjConsumptionRead ~= nil
  and emu.eventType.snesPpuCgramLookup ~= nil
  and emu.eventType.snesPpuBgChrFetch ~= nil

-- emucap Mesen2 라이브 클라이언트 (능동 제어)
-- 필요 옵션: "Allow network access" + "Allow access to I/O and OS functions".
-- 먼저 emucap-mcp 서버가 떠 있어야 한다(기본 포트 47800).
--
-- freeze는 breakExecution + compatible Mesen host의 native debugger halt로 건다. codeBreak/codeBreakIdle
-- callback은 매번 bounded service 한 번만 수행해 Lua watchdog을 유지하면서 guest는 전진시키지 않는다.
-- 이 파일은 상태기계·freeze-step·읽기·쓰기·입력을 다룬다. 지연명령·세이브스테이트·
-- 브레이크포인트는 별도로 얹는다.

local socket = require("socket.core")
local Auth = require("emucap_auth")
local FrontAuth = require("emucap_front_auth")
local Tx = require("emucap_tx")
local Rx = require("emucap_rx")
local Json = require("emucap_json")
local Input = require("emucap_input")
local StateIo = require("emucap_state_io")
local Snapshot = require("emucap_snapshot")
local Dump = require("emucap_dump")
local Deferred = require("emucap_deferred")
local Step = require("emucap_step")
local FreezeState = require("emucap_freeze_state")
local Memory = require("emucap_memory")
local Recording = require("emucap_recording")
local NativeCallstack = require("emucap_native_callstack")
local Pacing = require("emucap_pacing")
local Control = require("emucap_control")
local control = nil

assert(emu.eventType and emu.eventType.codeBreakIdle ~= nil
    and emu.eventType.codeBreakIdleSavestate ~= nil,
  "emucap-core: this Mesen host lacks safe native-halt events; build the compatible host with adapters/mesen2/build.sh")

local HOST = "127.0.0.1"
-- 포트: 교차-ROM 2-인스턴스를 위해 EMUCAP_PORT로 덮어쓸 수 있다(없으면 47800).
local PORT = tonumber(os.getenv("EMUCAP_PORT") or "") or 47800
local PROTOCOL_VERSION = 1
-- Older scripts remain usable with API 2/3 hosts.  The pinned launcher requires API 4, whose added
-- native call-stack hook is advertised only by entries that use it.
local MESEN_HOST_API = HAS_AGENT_PACING and 5
  or (HAS_HOST_NATIVE_CALLSTACK and 4 or (HAS_POWER_CYCLE and 3 or 2))
local MESEN_UPSTREAM_COMMIT = os.getenv("EMUCAP_MESEN_UPSTREAM_COMMIT")
local MESEN_PATCHSET_SHA256 = os.getenv("EMUCAP_MESEN_PATCHSET_SHA256")
local MESEN_BINARY_SHA256 = os.getenv("EMUCAP_MESEN_BINARY_SHA256")
local function verified_components()
  local check = os.getenv("EMUCAP_MESEN_EXTRACTION_CHECK")
  if not check or check == "" then return nil end
  local signal = assert(io.open(check .. "/extracted", "wb"))
  assert(signal:close())
  local deadline = socket.gettime() + 10
  repeat
    local approved = io.open(check .. "/approved", "rb")
    if approved then
      local digest = approved:read(65)
      approved:close()
      assert(digest and #digest == 64 and not digest:find("[^0-9a-f]"), "invalid runtime component approval")
      return digest
    end
    socket.select(nil, nil, 0.01)
  until socket.gettime() >= deadline
  error("Mesen runtime component approval timed out")
end
local MESEN_COMPONENTS_SHA256 = verified_components()
local function exact_hex(value, length)
  return type(value) == "string" and #value == length and not value:find("[^0-9a-fA-F]")
end
local START_FROZEN = os.getenv("EMUCAP_START_FROZEN") == "1"
local REPEATABLE_CONDITIONS_SHA256 = os.getenv("EMUCAP_REPEATABLE_CONDITIONS_SHA256")
local KNOWN_REPEATABLE_CONDITIONS_SHA256 =
  "b9f4760915a13576fe4fa5c55a75dffd0e79987ac6259cea1bff5a1701826d6b"
local SNES_REPEATABLE = SYS.system == "snes"
  and START_FROZEN
  and os.getenv("EMUCAP_EXECUTION_PROFILE") == "repeatable"
  and os.getenv("EMUCAP_REPEATABLE_SEED") == "1162696003"
  and os.getenv("EMUCAP_FIXED_UNIX_TIME") == "788918400"
  and REPEATABLE_CONDITIONS_SHA256 == KNOWN_REPEATABLE_CONDITIONS_SHA256
function SYS.repeatable_profile()
  if SNES_REPEATABLE then return true end
  if SYS.system == "gb" and START_FROZEN and MESEN_COMPONENTS_SHA256
      and os.getenv("EMUCAP_EXECUTION_PROFILE") == "mesen_gb_repeatable"
      and REPEATABLE_CONDITIONS_SHA256 == "3d53035563013949e349bf94ba0895afaa155130aa9c163aa1b111995bf37d1a"
      and type(emu.getControlState) == "function" then
    local ok, state = pcall(emu.getControlState, emu.cpuType.gameboy)
    return ok and state.gbRepeatableStart == true
  end
  if SYS.system=="nes" and START_FROZEN and MESEN_COMPONENTS_SHA256
      and os.getenv("EMUCAP_EXECUTION_PROFILE")=="mesen_nes_repeatable"
      and REPEATABLE_CONDITIONS_SHA256=="afbba019f35ae4fc17ffd97a9bd38aa84880ce4f405583b4a08dfa6f8ed29e6d" then
    return emu.getControlState(emu.cpuType.nes).nesRepeatableStart==true
  end
  if SYS.system ~= "gamegear" or not START_FROZEN or not MESEN_COMPONENTS_SHA256
    or os.getenv("EMUCAP_EXECUTION_PROFILE") ~= "mesen_sms_repeatable"
    or REPEATABLE_CONDITIONS_SHA256 ~= "90e49cad69125fbf997f6e85fd1ae66c07a29bf1b1d4a3eda97a64b33fd137a1"
    or type(emu.getControlState) ~= "function" then return false end
  local ok, state = pcall(emu.getControlState, emu.cpuType.sms)
  return ok and state.smsRepeatableStart == true
end
-- Recording evidence names the exact host revision, patch stack, and produced binary. Legacy or
-- manually launched hosts retain every pre-existing method but do not advertise this capability.
local RECORDING_SUPPORTED = (SYS.system == "snes" or
    (type(emu.getProcessorClockEpoch) == "function" and type(emu.getControlState) == "function"))
  and exact_hex(MESEN_UPSTREAM_COMMIT, 40)
  and exact_hex(MESEN_PATCHSET_SHA256, 64)
  and exact_hex(MESEN_BINARY_SHA256, 64)
-- 데드맨은 operator opt-in이다. pause/BP 성공 뒤 agent 왕복 지연만으로 실행을 재개하면 frozen
-- persistence 계약을 깨므로 기본은 0(비활성). 양수를 명시한 launch만 그 비활동 시간 뒤 자동 resume한다.
-- hotkey freeze는 값과 무관하게 항상 데드맨 면제.
local MAX_FREEZE_MS = tonumber(os.getenv("EMUCAP_DEADMAN_MS") or "") or 0
local HALT_SERVICE_INTERVAL_MS = 10  -- native SleepUntilResume의 idle callback 최소 대기 간격
local function wall_ms()
  if type(emu.getControlState) == "function" then
    return emu.getControlState().monotonicMs
  end
  return socket.gettime() * 1000
end
-- freeze 중 연결끊김(서버 재시작//mcp 재연결) 시 freeze를 유지한 채 재접속을 시도해 장면을 보존한다.
-- transport loss만으로 guest 실행을 바꾸지 않는 것이 기본이다. 양수를 명시한 launch만 그 시간 뒤
-- auto-resume하고, 0은 재접속까지 무기한 freeze 유지다.
local RECONNECT_GIVEUP_MS = tonumber(os.getenv("EMUCAP_RECONNECT_GIVEUP_MS") or "") or 0
local freeze_disc_ms = nil    -- freeze 중 연결끊김 시작 시각(재접속 giveup 타이머)
local last_reconnect_ms = 0   -- 마지막 재접속 시도 시각(throttle — 매 명령 connect 폭주 방지)
-- The local freeze hotkey enters the same native debugger halt used by MCP pause. Mesen already
-- transfers a regular pause into its debugger when the command-line script attaches; the compatible
-- host's recurring idle events let this adapter adopt and service that halt without further guest
-- time. EMUCAP_FREEZE_KEY changes the key (default Home); "off", "none", or "" disables it.
local FREEZE_KEY = os.getenv("EMUCAP_FREEZE_KEY")
if FREEZE_KEY == nil then FREEZE_KEY = "Home" end
do local lk = FREEZE_KEY:lower(); if lk == "" or lk == "off" or lk == "none" then FREEZE_KEY = nil end end
local freeze_key_ok = true     -- isKeyPressed가 무효 키에 에러 → 1회 보고 후 비활성
local prev_freeze_key = false  -- 라이징 에지 검출(running→freeze, frozen→resume 토글)

local STATE = START_FROZEN and "frozen" or "running"
local freeze_start_ms = nil   -- 마지막 명령 이후 경과 측정(데드맨). frozen 진입/명령 수신 시 갱신.
-- The current halt cause and its temporal eligibility are independent. A later step must replace
-- a recording halt's reason, while a completed frame step remains a proven recording boundary.
local freeze_state = FreezeState.halt(START_FROZEN and "launch" or "paused", false)
-- true only while the patched host services a main-CPU instruction-boundary halt. Frame/PPU steps,
-- read/write breakpoints, and other mid-instruction halts use the ordinary idle event and keep this
-- false, so savestate calls fail loudly instead of serializing an unsafe core state.
local halt_savestate_safe = false
-- frozen 중 get_state를 서빙하는 freeze 시점 스냅샷. freeze 진입 첫 codeBreak에서 한 번 캡처해
-- 정지 진입의 linearization point를 고정하고, 비싼 emu.getState() 직렬화를 요청마다 반복하지 않는다.
-- native halt 중 guest time은 불변이므로 명시적 step/resume에서만 이 스냅샷을 무효화한다.
local freeze_snapshot = nil
local step_operation = nil    -- exact step transaction; owns chunking and terminal result
local STEP_CHUNK = 30          -- 프레임 step 청크(≤1s, keepalive 보장)
local INSTR_CHUNK = 20000      -- 명령 step 청크(≤1s 안에서 keepalive)
local TX_CAP = tonumber(os.getenv("EMUCAP_TX_CAP") or "") or (8 * 1024 * 1024)
if TX_CAP < 1024 then TX_CAP = 1024 end
local conn = nil
local auth_pending = nil
local session_epoch = 0       -- response IDs are scoped to one accepted frontend connection
local rx = Rx.new(8 * 1024 * 1024)
local tx = Tx.new(TX_CAP)
local frame = 0

-- 브레이크포인트/이벤트 상태
local KEEPALIVE_FRAMES = 30
local deferred = nil           -- run_frames/press_buttons 진행 상태 { id, kind, remaining, age }
-- Host budget for one synchronous advance (step or deferred frame operation). At slow pacing an
-- advance stops at the reached boundary with reason host_deadline instead of outliving transport.
local ADVANCE_BUDGET_MS = 245000
local advance_deadline_ms = nil
local pending_line = nil       -- request read during a pacing wait, handled at the next frame
local boundary_seq = 0         -- bumped by every request that can change memory or the stop
local pacing_state = Pacing.new_state()
local pacing_control_unverified = false
StateIo.restore_guard = { unverified = false }
local HOST_AUDIO = os.getenv("EMUCAP_MESEN_AUDIO") ~= "0"

local function start_deferred(...)
  advance_deadline_ms = wall_ms() + ADVANCE_BUDGET_MS
  boundary_seq = boundary_seq + 1
  return Deferred.start(...)
end

local function start_step(...)
  advance_deadline_ms = wall_ms() + ADVANCE_BUDGET_MS
  boundary_seq = boundary_seq + 1
  return Step.start(...)
end

local function advance_expired()
  return advance_deadline_ms ~= nil and wall_ms() >= advance_deadline_ms
end

-- One-frame step chunks below normal speed keep each chunk, and so the deadline check, short.
local function frame_chunk_limit()
  if not HAS_AGENT_PACING then return STEP_CHUNK end
  local speed = emu.getPacing().effectiveSpeed
  if speed > 0 and speed < 100 then return 1 end
  return STEP_CHUNK
end
local pending_io = nil         -- save_state/load_state 진행 상태 { id, kind, path, ref }
local recording = nil          -- bounded, generation-bound host-sink recording transaction
local recording_reset = nil    -- validated/sink-bound request waiting for the native reset callback
local recording_last = nil     -- bounded terminal status only; event bytes stay in the Core bundle
local recording_hook_refs = {} -- request-owned semantic callbacks; empty on the ordinary path
local abort_inflight = nil     -- disconnect 시 새 세션에 옛 response id를 흘리지 않도록 지연 작업 폐기
local resume_from_freeze = nil -- reset reply flush에서도 frozen ownership을 반환할 수 있게 forward declaration
local restart_after_reply = nil -- terminal response 뒤 실행할 "reset" 또는 "power_cycle"
local next_bp_id = 1
local breakpoints = {}         -- id -> { ref, kind, start, end, pause_on_hit }
local reset_bp = nil           -- break_on_reset: 리셋 핸들러 exec BP { ref, handler }
local EVENT_CAP = 256
local READ_CAP = 0x20000       -- read_memory 상한(워치독 안전: 대량 읽기가 emu 스레드를 초단위 블록하지 않게 — find_pattern SCAN_CAP과 동형)
local MAX_SYNC_ADVANCE = 5000  -- Keep one request within the transport deadline.
local WATCH_REG_BUDGET = 1000000  -- watch_register 자동해제 기본 예산(명령 수): full-range exec+매명령 getState라 무기한이면 emu 스레드를 굶긴다. p.max_instructions로 조정.
-- VRAM 재구성 BP 자동해제 예산: watch_register(매 명령 getState라 1M 필수)보다 크다. 매 명령 비용은 opcode
-- 비교뿐이고 getState는 VRAM 쓰기마다만(빈도는 게임이 정함, ~수천/초 — 매 명령 flood 아님)이라 예산은 peak를
-- 안 바꾸고 never-hit BP의 무장 지속시간만 정한다. 1M(≈1초)은 쓰기를 유발하기 전에 만료돼 무용하고, 과하게
-- 크면 잊힌 never-hit BP가 오래 emu를 느리게 둔다. 100M ≈ ~2분 게임시간이 헌팅엔 넉넉하고 backstop도 적당하다.
-- pause_on_hit면 첫 히트에서 freeze라 예산은 "대상이 영영 안 쓰이는" 경우에만 물린다. p.max_instructions로 조정.
local VRAM_RECON_BUDGET = 100000000
local events = {}              -- poll_events로 드레인
local dropped = 0              -- 큐 상한 초과로 버린 이벤트 수
local CPU = nil                -- emu.cpuType.snes (로드 시 설정)

local function queue_event(event, preserve_latest)
  if #events >= EVENT_CAP then
    dropped = dropped + 1
    if not preserve_latest then return false end
    table.remove(events, 1)
  end
  events[#events + 1] = event
  return true
end

-- 실행추적(콜스택 + 트레이스): set_trace로 켜면 매 명령 exec 콜백이 (a) 콜스택을 shadow-track
-- (call push, pop은 SP 되돌아옴으로 감지 — 스택 손상에도 robust), (b) 최근 명령 링버퍼를 채운다. 매 명령이라
-- 느리니 크래시 추적 hunting 전용. Mesen Lua엔 네이티브 콜스택 API가 없어 직접 추적한다.
-- pop을 opcode(op_is_return)로 하지 않고 SP로 한다: 조건부 RET 미성립은 opcode가 맞아도 실제 리턴 안 하고,
-- 하드웨어 인터럽트는 CALL opcode 없이 push한 걸 핸들러 RET가 pop해 진짜 프레임을 지운다. 둘 다 opcode-pop이면
-- over-pop이라 depth가 0으로 고착된다(exec 콜백은 pre-execution이라 frame.sp가 push 전 SP임을 실측 확인).
local trace_on = false
local trace_ref = nil
local TRACE_CAP = 256
local trace_ring = {}          -- 링버퍼 슬롯 -> { pc, op }
local trace_idx = 0            -- 누적 명령 수(슬롯 = (trace_idx-1)%CAP +1)
local callstack = {}           -- shadow 콜스택: 호출지(call의 pc) 리스트(바깥→안), 각 { pc, sp=호출 직전 SP }
local pending_ret_check = false -- 직전 명령이 return류(op_is_return/ED prefix)면 true — 다음 명령에서 SP로 실제 리턴 여부 확인
-- get_trace 뱅크 섀도: trace_ring 엔트리에 pc의 ROM 뱅크를 붙인다. 매 명령 getState는 비싸므로(리컨사일
-- 거부 사유) SYS.bank_write_ranges write 콜백이 banks_dirty를 세우고, trace_cb가 dirty일 때만 refresh(매퍼
-- write당 ~1회, 다음 명령에서 = write 반영 후). SYS.bank_of 없는 시스템은 cur_banks가 nil로 남아 무동작.
local cur_banks = nil          -- 현재 매핑된 뱅크 테이블(SYS.read_banks 형식), set_trace on에서 init
local banks_dirty = false      -- 매퍼 write 발생 → 다음 trace_cb에서 cur_banks refresh
local bank_cb_refs = {}         -- 등록한 write 콜백들 { ref, lo, hi }(제거 시 range 필요)

-- ── base64 (순수 Lua) ────────────────────────────────────────
local B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
local function base64(data)
  return ((data:gsub(".", function(x)
    local r, b = "", x:byte()
    for i = 8, 1, -1 do r = r .. (b % 2 ^ i - b % 2 ^ (i - 1) > 0 and "1" or "0") end
    return r
  end) .. "0000"):gsub("%d%d%d?%d?%d?%d?", function(x)
    if #x < 6 then return "" end
    local c = 0
    for i = 1, 6 do c = c + (x:sub(i, i) == "1" and 2 ^ (6 - i) or 0) end
    return B64:sub(c + 1, c + 1)
  end) .. ({ "", "==", "=" })[#data % 3 + 1])
end

-- ── JSON ─────────────────────────────────────────────────────
local ESC_MAP = {
  ['"'] = '\\"', ['\\'] = '\\\\',
  ['\b'] = '\\b', ['\f'] = '\\f', ['\n'] = '\\n', ['\r'] = '\\r', ['\t'] = '\\t',
}
-- JSON 문자열 이스케이프: 따옴표·역슬래시와 모든 제어문자(0x00-0x1F)를 처리한다.
-- 제어문자(\r·\t 등)를 빠뜨리면 invalid JSON이 된다.
local function esc(s)
  return (s:gsub('[%c"\\]', function(c)
    return ESC_MAP[c] or string.format('\\u%04x', string.byte(c))
  end))
end

-- 빈 배열도 []로 직렬화하려면 마커가 필요하다(빈 Lua 테이블은 배열/객체 구분 불가).
-- 항상 배열인 필드(events·breakpoints 등)는 as_array로 감싼다.
local ARRAY_MT = {}
local function as_array(t) return setmetatable(t or {}, ARRAY_MT) end

local JSON_NULL = Json.null

local function jvalue(v)
  if v == JSON_NULL then return "null" end
  local unsigned = Json.raw_unsigned(v)
  if unsigned then return unsigned end
  local t = type(v)
  if t == "number" then
    return (v == math.floor(v)) and string.format("%d", v) or tostring(v)
  elseif t == "boolean" then
    return tostring(v)
  elseif t == "table" then
    -- dense 정수키(1..n) 또는 as_array 마커 → JSON 배열. 그 외는 객체.
    local n = #v
    local is_arr
    if getmetatable(v) == ARRAY_MT or Json.is_array(v) then
      is_arr = true
    else
      is_arr = n > 0
      if is_arr then
        local count = 0
        for _ in pairs(v) do count = count + 1 end
        is_arr = (count == n)
      end
    end
    if is_arr then
      local parts = {}
      for i = 1, n do parts[i] = jvalue(v[i]) end
      return "[" .. table.concat(parts, ",") .. "]"
    end
    local parts = {}
    for k, val in pairs(v) do
      parts[#parts + 1] = '"' .. esc(tostring(k)) .. '":' .. jvalue(val)
    end
    return "{" .. table.concat(parts, ",") .. "}"
  else
    return '"' .. esc(tostring(v)) .. '"'
  end
end

local json_decode = Json.decode

-- 요청 파싱: 봉투를 통째로 디코드해 params를 일반 테이블로 돌려준다. 중첩 덕에 envelope id와
-- params.id가 자연히 구분된다.
local function parse_request(line)
  local ok, env = pcall(json_decode, line)
  if not ok or type(env) ~= "table" then return nil, nil, {} end
  if math.type(env.id) ~= "integer" or env.id < 0 or type(env.method) ~= "string" then
    return nil, nil, {}
  end
  local p = type(env.params) == "table" and env.params or {}
  return env.id, env.method, p
end

-- ── 소켓 ─────────────────────────────────────────────────────
local function disconnect()
  local old = conn
  local pending = auth_pending
  conn = nil
  auth_pending = nil
  pending_line = nil
  Rx.reset(rx)
  Tx.reset(tx)
  if control then control:disconnected() end
  if abort_inflight then abort_inflight() end
  if old then pcall(function() old:close() end) end
  if pending then pcall(function() pending.socket:close() end) end
end

local function connect()
  if control and (control:busy() or control:retired()) then return end
  if auth_pending then
    local status, err = FrontAuth.poll(auth_pending.state, auth_pending.socket, socket.gettime())
    if status == "authenticated" then
      local established = auth_pending.socket
      auth_pending = nil
      established:settimeout(0)
      session_epoch = session_epoch + 1
      if control then control:connected(session_epoch) end
      conn = established
      Rx.reset(rx)
      Tx.reset(tx)
    elseif status == "failed" then
      local failed = auth_pending.socket
      auth_pending = nil
      pcall(function() failed:close() end)
      emu.log("[emucap] producer authentication failed: " .. tostring(err))
    end
    return
  end
  local front_key = Auth.front_key()
  local launch_id = os.getenv("EMUCAP_LAUNCH_ID")
  if not front_key or front_key == "" or not launch_id or launch_id == "" then return end
  local c = socket.tcp()
  c:settimeout(0.05)
  local connected = c:connect(HOST, PORT)
  if not connected then
    pcall(function() c:close() end)
    return
  end
  c:settimeout(0)
  local state = FrontAuth.new(front_key, launch_id, PORT, socket.gettime())
  if not state then
    pcall(function() c:close() end)
    return
  end
  auth_pending = { socket = c, state = state }
  connect()
end

local function send_line(s)
  if not conn then return end
  local ok, err = Tx.enqueue(tx, s)
  if ok then return end
  emu.log("[emucap] TX " .. tostring(err) .. "; dropping the connection")
  disconnect()
end

local function flush_tx()
  if not conn or not Tx.pending(tx) then return "idle" end
  local status, err = Tx.flush(tx, conn)
  if status == "error" then
    emu.log("[emucap] TX error (" .. tostring(err) .. "); reconnecting")
    disconnect()
  elseif status == "complete" and restart_after_reply then
    -- Reset and power cycle may recreate the debugger and Lua context. Send the terminal response
    -- first; the host then waits for the replacement script session before closing the operation.
    local operation = restart_after_reply
    restart_after_reply = nil
    if operation == "power_cycle" then
      if emu.powerCycle() == false then
        emu.log("[emucap] native power cycle was not queued; waiting host request will time out")
      end
    else
      emu.reset()
    end
    if STATE == "frozen" then resume_from_freeze() end
    return "restarting"
  end
  return status
end

local function poll_line(allow_pending_tx)
  if not conn or (Tx.pending(tx) and not allow_pending_tx) then return nil end
  -- Owned control envelopes fit 4 KiB, including maximal identities and broker
  -- stamps. Reject oversized traffic promptly instead of buffering a legacy
  -- 8-MiB frame ahead of cancellation or owner-loss cleanup.
  local owned = control and (control:busy() or control:owns_parent())
  local line, err = Rx.poll(rx, conn, owned and 4096 or nil)
  if err then disconnect(); return nil end
  return line
end

-- 호스트 freeze 핫키 상태. 무효 키 이름은 isKeyPressed가 에러를 던지므로 pcall로 감싸고,
-- 한 번 실패하면 기능을 끈다(emucap.lua와 동일 패턴). 키 미설정이면 항상 false.
local function freeze_key_down()
  if not (FREEZE_KEY and freeze_key_ok) then return false end
  local ok, pressed = pcall(emu.isKeyPressed, FREEZE_KEY)
  if not ok then
    freeze_key_ok = false
    emu.log("[emucap] invalid freeze key '" .. tostring(FREEZE_KEY) .. "'; disabled (set EMUCAP_FREEZE_KEY to change it)")
    return false
  end
  return pressed and true or false
end

local function reply_ok(id, result)
  send_line(string.format('{"id":%d,"ok":true,"result":%s}', id, jvalue(result)))
end

local function reply_err(id, kind, msg)
  send_line(string.format(
    '{"id":%d,"ok":false,"error":{"kind":"%s","message":"%s"}}',
    id, kind, esc(tostring(msg))))
end

-- ── 입력 ─────────────────────────────────────────────────────
local input_hold = nil   -- { port=, tbl={a=true,...} }

-- Mesen emu.setInput은 소문자 키만 인식한다(대문자/오타는 에러 없이 무시됨).
local VALID_BUTTONS = SYS.buttons
local BUTTON_ALIASES = SYS.aliases
local function buttons_to_table(buttons)
  local t = {}
  local unknown = {}
  local duplicate = {}
  for _, b in ipairs(buttons or {}) do
    local raw = tostring(b)
    local lb = raw:lower()              -- "A" → "a" 정규화
    lb = BUTTON_ALIASES[lb] or lb
    if VALID_BUTTONS[lb] then
      if t[lb] then duplicate[#duplicate + 1] = raw else t[lb] = true end
    else
      unknown[#unknown + 1] = raw
    end
  end
  if #unknown > 0 then
    return nil, "unknown " .. SYS.system_label .. " button(s): " .. table.concat(unknown, ", ")
  end
  if #duplicate > 0 then
    return nil, "duplicate " .. SYS.system_label .. " button(s): " .. table.concat(duplicate, ", ")
  end
  return t
end

-- emu.setInput(input, port, subPort) — 입력 테이블이 첫 인자. inputPolled 콜백에서
-- 적용해야 ROM이 읽기 전에 반영된다(문서 명시). startFrame 적용은 물리 폴링에 덮인다.
local function apply_input()
  if not input_hold then return true end
  local ok, err = Input.apply(emu, VALID_BUTTONS, input_hold.tbl, input_hold.port)
  if not ok then
    pcall(emu.log, "emucap: setInput failed: " .. tostring(err))
    return false, tostring(err)
  end
  return true
end

-- ── 핸들러: (ok=true, result) 또는 (false, kind, msg) ─────────
local handlers = {}

local function bounded_sync_count(value, default_value, allow_zero)
  local n = tonumber(value)
  if n == nil then n = default_value end
  if n ~= math.floor(n) then
    return nil, "frame/instruction count must be an integer"
  end
  local minimum = allow_zero and 0 or 1
  if n < minimum then n = minimum end
  if n > MAX_SYNC_ADVANCE then
    return nil, string.format(
      "frame/instruction count %s exceeds synchronous limit %d; split the request and verify each terminal response",
      tostring(n), MAX_SYNC_ADVANCE
    )
  end
  return n
end

local function state_group_names(st)
  local seen, names = {}, {}
  for key, _ in pairs(st or {}) do
    local group = tostring(key):match("^([^.%[]+)")
    if group and not seen[group] then
      seen[group] = true
      names[#names + 1] = group
    end
  end
  table.sort(names)
  return names
end

local function current_state_group_names()
  if not (emu and emu.getState) then return {} end
  local ok, state = pcall(emu.getState)
  if not ok or type(state) ~= "table" then return {} end
  return state_group_names(state)
end

local DEBUG_CPU_METHODS = {
  get_state = true, pause = true, resume = true, step = true, step_instructions = true,
  disassemble = true, call_stack = true,
}

local CpuTargets = require("emucap_cpu_targets").new(SYS, emu)
SYS.execution_mapping = require("emucap_execution_mapping").new(emu)
SYS.processor_clock = require("emucap_processor_clock").new(emu, SYS, os.getenv("EMUCAP_LAUNCH_ID"), EVENT_CAP, JSON_NULL)
SYS.controller_polls = require("emucap_controller_polls").new(emu, SYS.system, os.getenv("EMUCAP_LAUNCH_ID"), as_array)
require("emucap_gba_irq").interval = SYS.system == "gba" and emu.gbaIrqInterval or nil
require("emucap_nes_irq").interval = SYS.system == "nes" and emu.nesIrqInterval or nil
require("emucap_nes_irq").apu.interval = SYS.system == "nes" and emu.nesApuIrqInterval or nil
require("emucap_nes_irq").dmc.interval = SYS.system == "nes" and emu.nesDmcIrqInterval or nil
require("emucap_gb_irq").interval = SYS.system == "gb" and emu.gbIrqInterval or nil
require("emucap_gb_irq").source.interval = SYS.system == "gb" and emu.gbIrqSourceInterval or nil
if SYS.system == "gamegear" and MESEN_COMPONENTS_SHA256 and type(emu.smsCartridgeInterval) == "function" and emu.smsCartridgeInterval(3) then
  require("emucap_sms_cartridge").interval = emu.smsCartridgeInterval
  require("emucap_sms_cartridge").program.interval = emu.smsProgramReadInterval
end
if SYS.system == "nes" and MESEN_COMPONENTS_SHA256 and type(emu.nesCartridgeInterval) == "function" and emu.nesCartridgeInterval(3) then
  require("emucap_nes_cartridge").interval = emu.nesCartridgeInterval
  require("emucap_nes_cartridge").program.interval = emu.nesProgramReadInterval
end
if MESEN_COMPONENTS_SHA256 and (SYS.system == "nes" or SYS.system == "gba")
    and type(emu.ramWriterInterval) == "function" then
  require("emucap_ram_writer")[SYS.system].native = emu.ramWriterInterval
end
if SYS.system == "snes" and type(emu.snesWramInterval) == "function" and emu.snesWramInterval(3) then
  require("emucap_snes_wram").interval = emu.snesWramInterval
end
if SYS.system == "snes" and type(emu.snesPpuLineageInterval) == "function" then
  require("emucap_snes_wram").lineage.bind(emu.snesPpuLineageInterval)
end
require("emucap_snes_joint").interval = SYS.system == "snes" and emu.snesJointInterval or nil
Recording.gb_fetch_interval = SYS.system == "gb" and emu.gbCartridgeFetchInterval or nil
if SYS.system == "gba" and MESEN_COMPONENTS_SHA256 and type(emu.gbaIrqInterval) == "function"
    and type(emu.getGbaRegisters) == "function" then
  local ok, digest = pcall(require("emucap_gba_save").bios, emu)
  if ok then Recording.gba_save = digest end
end
if SYS.system == "nes" and MESEN_COMPONENTS_SHA256 and SYS.execution_mapping and emu.callbackType.opcodeFetch
    and emu.nesIrqInterval and emu.getControllerPolls and emu.read32 then
  local ok, supported = pcall(require("emucap_nes_save").supported, emu)
  Recording.nes_save = ok and supported
end
Recording.gb_fetch_supported = SYS.system == "gb" and SYS.execution_mapping and emu.callbackType.opcodeFetch and emu.callbackType.operandFetch and type(emu.read32) == "function"
if Recording.gb_fetch_supported and MESEN_COMPONENTS_SHA256 and type(emu.gbIrqSourceInterval)=="function" then
  local ok,digest=pcall(require("emucap_gb_save").bios,emu)
  if ok then Recording.gb_save=digest end
end
Recording.poll = require("emucap_snes_poll_recording").new(emu, SYS.controller_polls, SYS.system)
if SYS.controller_polls then
  if SYS.processor_clock then
    SYS.controller_polls.capability.cursor_observation = "safe_main_cpu_halt"
  end
  handlers.queue_input_poll_replay = function(p)
    if STATE ~= "frozen" or recording or recording_reset or deferred or input_hold then
      return false, "bad_state", "replay requires a frozen machine and unclaimed input"
    end
    return SYS.controller_polls.queue(p)
  end
end
local function normalize_debug_selection(method, p)
  if SYS.controller_polls and SYS.controller_polls.conflicts(method)
      and not (method == "record_window" and Recording.poll and Recording.poll.selected(p)) then
    return "cancel or finish the queued controller replay before changing input or timeline"
  end
  if DEBUG_CPU_METHODS[method] then return CpuTargets:validate(method, p) end
end

-- Mesen's debug memory-type variant (0x100) reads without I/O side effects.
local DEBUG_READ = 0x100

local BATCH_MAX_RANGES = 64
local BATCH_MAX_BYTES = 65536

-- Every advertised region is readable through the debug (side-effect-free) view while the native
-- debugger holds the machine.
local function memory_batch_capability(regions)
  local windows = {}
  for _, region in ipairs(regions) do
    windows[#windows + 1] = { memory_type = region.memory_type, address = 0, length = region.size }
  end
  return {
    max_ranges = BATCH_MAX_RANGES,
    max_range_bytes = BATCH_MAX_BYTES,
    max_total_bytes = BATCH_MAX_BYTES,
    consistency = "frozen_boundary",
    halt_kinds = as_array({ "native_debugger_halt" }),
    windows = as_array(windows),
  }
end

local function observed_pacing()
  local native = emu.getPacing()
  pacing_state = Pacing.observe(pacing_state, native)
  return native, Pacing.public(pacing_state, native, JSON_NULL, as_array, HOST_AUDIO)
end

function handlers.execution_speed(p)
  if not HAS_AGENT_PACING then
    return false, "unsupported", "the active Mesen host does not expose agent pacing"
  end
  local request, err = Pacing.parse_request(p)
  if not request then return false, "bad_params", err end
  local before, previous = observed_pacing()
  if request == "query" then return true, previous end
  if before.rewind then
    return false, "bad_state", "rewind is active; release it before changing pacing"
  end
  -- One emulation-thread call applies and reads back; nothing else runs in between.
  -- Stay unusable if a setter or its readback throws after changing native policy.
  pacing_control_unverified = true
  local applied = emu.setPacing(request.speed)
  pacing_state = Pacing.observe(pacing_state, applied)
  if not Pacing.confirms(request, applied) then
    local restored = emu.setPacing(before.emulationSpeed, before.maximumSpeed)
    pacing_state = Pacing.observe(pacing_state, restored)
    if restored.emulationSpeed == before.emulationSpeed
        and restored.maximumSpeed == before.maximumSpeed then
      pacing_control_unverified = false
      return false, "emulator_error",
        "execution_speed failed_restored: a held turbo or rewind override replaced the target"
    end
    return false, "emulator_error", "execution_speed unverified: previous policy was not restored"
  end
  pacing_control_unverified = false
  return true, {
    status = "completed",
    state = STATE == "frozen" and "frozen" or "running",
    previous = previous,
    execution_speed = Pacing.public(pacing_state, applied, JSON_NULL, as_array, HOST_AUDIO),
    frame = frame,
  }
end

function handlers.read_memory_batch(p)
  if STATE ~= "frozen" or Step.active(step_operation) or deferred then
    return false, "bad_state", "read_memory_batch requires a frozen machine; call pause first"
  end
  local ranges = p.ranges
  if type(ranges) ~= "table" or #ranges < 1 or #ranges > BATCH_MAX_RANGES then
    return false, "bad_params", "ranges must contain 1..64 entries"
  end
  local resolved, total = {}, 0
  for i, range in ipairs(ranges) do
    local length = range.length
    if type(length) ~= "number" or length < 1 or length ~= math.floor(length) then
      return false, "bad_params", string.format("range %d length must be a positive integer", i - 1)
    end
    local region, kind, message = Memory.range(emu, SYS, range.memory_type, range.address, length)
    if not region then return false, kind, string.format("range %d: %s", i - 1, message) end
    total = total + length
    if total > BATCH_MAX_BYTES then return false, "bad_params", "ranges exceed 65536 bytes" end
    resolved[i] = { region = region, range = range }
  end
  local reads = {}
  for i, item in ipairs(resolved) do
    local out, view = {}, item.region.memory_type | DEBUG_READ
    for k = 0, item.range.length - 1 do
      out[#out + 1] = string.format("%02x", emu.read(item.range.address + k, view, false))
    end
    reads[i] = { index = i - 1, memory_type = item.range.memory_type, address = item.range.address,
      length = item.range.length, hex = table.concat(out) }
  end
  local epoch = string.format("f%d#s%d", frame, boundary_seq)
  return true, {
    state = "frozen",
    consistency = "frozen_boundary",
    boundary = {
      runtime_generation = os.getenv("EMUCAP_LAUNCH_ID") or ("unmanaged-port:" .. tostring(PORT)),
      stop_epoch = epoch,
      memory_mapping_epoch = epoch,
      clocks = as_array({ { domain = "mesen.start_frame", value = frame } }),
    },
    total_bytes = total,
    reads = as_array(reads),
  }
end

function handlers.hello()
  local memory_regions = nil
  if emu and emu.memType then
    memory_regions = Memory.regions(emu, SYS)
  end
  -- Advertise only the ISA operations implemented by the selected entry.
  local method_list = { "read_memory", "screenshot", "get_state", "get_rom_info", "status",
                "write_memory", "set_input", "pause", "step", "resume",
                "step_instructions",
                "run_frames", "press_buttons", "save_state", "load_state",
                "set_breakpoint", "watch_register", "clear_breakpoint", "list_breakpoints",
                "clear_all_breakpoints", "poll_events", "set_trace", "get_trace",
                "break_on_reset", "dump_memory", "find_pattern", "probe", "reset" }
  if SYS.system == "snes" then
    method_list[#method_list + 1] = "capture_snapshot"
    method_list[#method_list + 1] = "observe_snapshot_halt"
  end
  if handlers.nes_wram_writer then method_list[#method_list+1]="nes_wram_writer" end
  if handlers.gba_ewram_writer then method_list[#method_list+1]="gba_ewram_writer" end
  if handlers.gb_wram_writer then method_list[#method_list + 1] = "gb_wram_writer" end
  if handlers.read_irq_transitions then method_list[#method_list + 1] = "read_irq_transitions" end
  if SYS.controller_polls and SYS.controller_polls.supported() then
    method_list[#method_list + 1] = "read_input_polls"
    method_list[#method_list + 1] = "queue_input_poll_replay"
  end
  if HAS_POWER_CYCLE then method_list[#method_list + 1] = "power_cycle" end
  if handlers.save_battery then method_list[#method_list + 1] = "save_battery" end
  local batch_regions = memory_regions ~= nil and #memory_regions > 0
  if batch_regions then method_list[#method_list + 1] = "read_memory_batch" end
  if HAS_AGENT_PACING then method_list[#method_list + 1] = "execution_speed" end
  if HAS_DISASM then method_list[#method_list + 1] = "disassemble" end
  if HAS_CALLSTACK then method_list[#method_list + 1] = "call_stack" end
  if RECORDING_SUPPORTED then
    method_list[#method_list + 1] = "record_window"
  end
  local host_features = {
    "code_break_idle",
    "native_halt_service",
    "native_halt_savestate",
    "paused_start_service",
    "controlled_start",
    "native_instruction_step",
  }
  if SYS.system == "snes" then host_features[#host_features + 1] = "instruction_snapshot_capture" end
  if HAS_POWER_CYCLE then host_features[#host_features + 1] = "native_power_cycle" end
  if HAS_HOST_NATIVE_CALLSTACK then host_features[#host_features + 1] = "native_call_stack" end
  local repeatable_recording = SYS.repeatable_profile() and RECORDING_SUPPORTED
    and (((SYS.system == "gamegear" or SYS.system == "nes" or SYS.system == "gb")
        and Recording.poll and Recording.poll.profile and Recording.poll.supported())
      or (SYS.system == "snes" and HAS_SNES_DEEP_EVENTS and memory_regions ~= nil and #memory_regions > 0))
  if repeatable_recording then host_features[#host_features + 1] = "repeatable_recording" end
  if HAS_SNES_PPU_OBJ_EVENTS then host_features[#host_features + 1] = "snes_ppu_obj_events" end
  if HAS_SNES_DEEP_EVENTS then host_features[#host_features + 1] = "snes_deep_observation_events" end
  local breakpoint_kinds = {
    { kind = "exec", range_unit = "address", range_mode = "inclusive", memory_type_used = true, snapshot = true },
    { kind = "read", range_unit = "address", range_mode = "inclusive", memory_type_used = true, snapshot = true },
    { kind = "write", range_unit = "address", range_mode = "inclusive", memory_type_used = true, snapshot = true },
    { kind = "nmi", range_unit = "none", range_mode = "none", memory_type_used = false, snapshot = false },
    { kind = "irq", range_unit = "none", range_mode = "none", memory_type_used = false, snapshot = false },
  }
  if SYS.processor_clock and SYS.execution_mapping and emu.callbackType.opcodeFetch then
    for _, kind in ipairs(SYS.cpu_type == "gba" and {"opcode_fetch"} or {"opcode_fetch", "operand_fetch"}) do
      breakpoint_kinds[#breakpoint_kinds + 1] = {
        kind = kind, range_unit = "address", range_mode = "inclusive", memory_type_used = true,
        snapshot = true, value = "native_bus_read", description = "Fetch start address on the selected CPU bus.",
      }
    end
  end
  if SYS.dma_supported then
    breakpoint_kinds[#breakpoint_kinds + 1] =
      { kind = "dma", range_unit = "register_address", range_mode = "exact", memory_type_used = false, snapshot = false }
  end
  if HAS_SNES_PPU_OBJ_EVENTS then
    breakpoint_kinds[#breakpoint_kinds + 1] =
      { kind = "snes_obj_eval_start", range_unit = "ppu_scanline", range_mode = "inclusive", memory_type_used = false, snapshot = true }
    breakpoint_kinds[#breakpoint_kinds + 1] =
      { kind = "snes_obj_handoff", range_unit = "ppu_scanline", range_mode = "inclusive", memory_type_used = false, snapshot = true }
  end
  if SYS.wram_transfer_supported then
    breakpoint_kinds[#breakpoint_kinds + 1] = {
      kind = "snes_wram_transfer_write", range_unit = "address", range_mode = "inclusive",
      memory_type_used = true, snapshot = true, value = "authoritative", value_filter = true,
      description = "Committed DMA/HDMA WRAM bytes; start/end are snesWorkRam offsets.",
    }
  end
  local result = {
    protocol_version = PROTOCOL_VERSION,
    system = SYS.system,
    adapter = "mesen2-live",
    build = os.getenv("EMUCAP_BUILD_HASH") or "unknown",  -- launch가 넘긴 emucap git hash(status.emulator_build)
    mesen_host_api = MESEN_HOST_API,
    host_features = host_features,
    methods = method_list,
    state_groups = as_array(current_state_group_names()),
    cpu_targets = CpuTargets:catalog(as_array),
    breakpoint_kinds = breakpoint_kinds,
    execution_limits = { max_sync_advance_count = MAX_SYNC_ADVANCE },
  }
  if SYS.execution_mapping then result.execution_mapping_capability = SYS.execution_mapping.capability end
  if SYS.controller_polls and SYS.controller_polls.supported() then result.input_poll_capability = SYS.controller_polls.capability end
  if SYS.processor_clock then result.processor_clock_capability = SYS.processor_clock.capability end
  if RECORDING_SUPPORTED then
    -- Native frame halts can suspend unfinished CPU instructions. Keep frame-state restoration
    -- unadvertised until the host can serialize those continuations; PPU readout is independent.
    if SYS.system=="gamegear" then
      local ok,control=pcall(emu.getControlState,emu.cpuType.sms)
      Recording.sms_save=repeatable_recording and ok and math.type(control.smsPrimaryOpcodeReads)=="integer"
        and Recording.poll and Recording.poll.context
    end
    result.recording = Recording.capability(
      as_array, HAS_SNES_PPU_OBJ_EVENTS, SYS.system == "snes" and memory_regions ~= nil and #memory_regions > 0,
      HAS_SNES_DEEP_EVENTS, SYS.system == "snes",
      repeatable_recording and REPEATABLE_CONDITIONS_SHA256 or nil, false,
      type(emu.getProcessorClockEpoch) == "function" and type(emu.getControlState) == "function", SYS.system,
      type(emu.breakAtFrameBoundary) == "function", type(emu.getSpcRegisters) == "function" and type(emu.getSpcResetCount) == "function" and type(emu.breakAtSpcFrameBoundary) == "function",
      (SYS.system == "gba" and type(emu.getGbaRegisters) == "function") or
        (SYS.system ~= "gba" and type(emu.getCpuState) == "function"))
  end
  local active_exceptions = {}
  if SYS.system ~= "snes" or type(emu.disassembleSpc) ~= "function" then
    active_exceptions[#active_exceptions + 1] = "mesen.execution.instruction-step-main-cpu"
  end
  if HAS_CALLSTACK then
    active_exceptions[#active_exceptions + 1] = "mesen.call-stack.best-effort"
  end
  result.contracts = {
    catalog = "emucap-feature-contracts/v3",
    active_exceptions = active_exceptions,
  }
  if MESEN_UPSTREAM_COMMIT and MESEN_BINARY_SHA256 then
    result.host_build = {
      upstream = "https://github.com/nesdev-org/MesenCE.git",
      commit = MESEN_UPSTREAM_COMMIT,
      upstream_commit = MESEN_UPSTREAM_COMMIT,
      patchset_sha256 = MESEN_PATCHSET_SHA256 or "unknown",
      binary_sha256 = MESEN_BINARY_SHA256,
      runtime_components_sha256 = MESEN_COMPONENTS_SHA256,
      firmware_manifest_sha256 = Recording.gba_save or Recording.gb_save,
      host_api = MESEN_HOST_API,
    }
  end
  -- Advertise only memory types that belong to the active system and have a known finite range.
  -- Mesen's global enum also contains names for inactive cores, so enumerating it directly would
  -- make status.memory_types claim regions that this game cannot use.
  if memory_regions then
    result.memory_regions = memory_regions
    result.memory_types = as_array({})
    for _, region in ipairs(memory_regions) do
      result.memory_types[#result.memory_types + 1] = region.memory_type
    end
  end
  if batch_regions then result.memory_batch_capability = memory_batch_capability(memory_regions) end
  if HAS_AGENT_PACING then result.execution_speed_capability = Pacing.capability(as_array, HOST_AUDIO) end
  local name = os.getenv("EMUCAP_NAME")
  if name then result.name = name end
  local content = os.getenv("EMUCAP_CONTENT")
  if content then result.content = content end
  local launch_id = os.getenv("EMUCAP_LAUNCH_ID")
  if launch_id then result.launch_id = launch_id end
  if control then control:decorate(result) end
  return true, result
end

function handlers.read_memory(p)
  local length = p.length or 0
  -- 워치독 안전 상한: 멀티MB 읽기는 emu 스레드를 초단위 블록해 소켓을 굶긴다(find_pattern SCAN_CAP과 동형).
  -- 넘치면 조용히 자르지 않고 에러로 거부한다 — truncated+ok로 부분 데이터를 성공처럼 돌려주면 검증
  -- consumer(observe/regression)가 hex만 읽어 prefix만 해시/비교해 거짓 pass/fail을 낼 수 있다.
  -- 큰 영역은 dump_memory를 쓰거나 READ_CAP 이하로 나눠 읽는다.
  if length > READ_CAP then
    return false, "bad_params",
      string.format("read_memory length %d exceeds limit %d; use dump_memory or split the read", length, READ_CAP)
  end
  local region, kind, message = Memory.range(emu, SYS, p.memory_type, p.address, length)
  if not region then return false, kind, message end
  local out = {}
  for i = 0, length - 1 do
    out[#out + 1] = string.format("%02x", emu.read(p.address + i, region.memory_type | DEBUG_READ, false))
  end
  return true, { hex = table.concat(out) }
end

function handlers.write_memory(p)
  local hex = p.hex
  -- 홀수 길이 hex는 마지막 single nibble을 한 바이트로 써넣는 조용한 오류를 낸다 — 거부한다.
  if type(hex) ~= "string" or #hex < 2 or #hex % 2 ~= 0 then
    return false, "bad_params", "hex must be an even-length hexadecimal string"
  end
  local n = 0
  local region, kind, message = Memory.range(emu, SYS, p.memory_type, p.address, #hex / 2)
  if not region then return false, kind, message end
  if SYS.invalidate_wram_writer then SYS.invalidate_wram_writer() end
  if SYS.system == "snes" then require("emucap_snes_wram").before_host_write() end
  for i = 1, #hex, 2 do
    local byte = tonumber(hex:sub(i, i + 1), 16)
    if not byte then return false, "bad_params", "hex decode failed" end
    emu.write(p.address + n, byte, region.memory_type)
    n = n + 1
  end
  boundary_seq = boundary_seq + 1
  return true, { written = n }
end

function handlers.set_input(p)
  local tbl, err = buttons_to_table(p.buttons)
  if not tbl then return false, "bad_params", err end
  local previous_hold = input_hold
  input_hold = { port = p.port or 0, tbl = tbl }
  local ok, apply_err = apply_input()
  if not ok then
    input_hold = previous_hold
    return false, "emulator_error", "emu.setInput failed: " .. tostring(apply_err)
  end
  -- An empty list applies one neutral state, then returns input ownership to the
  -- emulator. Keeping the empty table would suppress native input on every poll.
  if next(tbl) == nil then input_hold = nil end
  return true, { applied = true }
end

function handlers.screenshot()
  return true, { png_base64 = base64(emu.takeScreenshot()) }
end

-- frozen이면 freeze 시점 스냅샷에서, running이면 live로 상태를 준다. 스냅샷은 freeze 진입 첫 codeBreak에서
-- 잡히므로(위 freeze_snapshot 주석) 정지 진입 지점 상태다. 아래 `if not freeze_snapshot`은 방어적
-- fallback(어떤 이유로 codeBreak 전에 get_state가 오면) — 정상 경로에선 이미 채워져 있다.
local function frozen_state()
  if STATE == "frozen" then
    if not freeze_snapshot then freeze_snapshot = emu.getState() end
    return freeze_snapshot
  end
  return emu.getState()
end

if SYS.system == "gb" and MESEN_COMPONENTS_SHA256 and emu.gbWramInterval and emu.gbWramInterval(3) then
  local ledger = require("emucap_gb_wram")
  local opening
  local host_writes=0
  local probe_ok,sealed=pcall(emu.gbWramInterval,4)
  if probe_ok and sealed then
    function ledger.interval(action,limit)
      if opening then error("a live GB WRAM interval is already armed") end
      local pos=emu.gbWramInterval(action,limit)
      if pos then
        assert(type(pos.native_sha256)=="string","missing native GB WRAM digest")
        pos.host_write_generation=host_writes
      end
      return pos
    end
  end
  local function clear_writer()
    if opening then emu.gbWramInterval(2); opening=nil end
  end
  function SYS.invalidate_wram_writer()
    host_writes=host_writes+1
    clear_writer()
  end
  function handlers.gb_wram_writer(p)
    if STATE ~= "frozen" then return false,"bad_state","GB WRAM writer lookup requires a frozen CPU" end
    if p.action=="cancel" then clear_writer(); return true,{cancelled=true} end
    if p.action=="start" then
      if opening then return false,"bad_state","GB WRAM interval already active" end
      if math.type(p.capacity)~="integer" or p.capacity<1 or p.capacity>16000 then
        return false,"bad_params","GB WRAM interval capacity must be 1..16000"
      end
      opening=ledger.open(emu.gbWramInterval,p.capacity)
      return true,{epoch=opening.epoch,master=opening.master,cpu=opening.cpu,writes=opening.writes}
    end
    if p.action~="lookup" or math.type(p.address)~="integer" or p.address<0xc000 or p.address>=0xfe00 then
      return false,"bad_params","lookup requires a WRAM execution address"
    end
    if not opening then return false,"bad_state","no active GB WRAM interval" end
    local start=opening
    opening=nil
    local close=emu.gbWramInterval(1)
    local ok,result=pcall(ledger.lookup,start,close,p.address)
    if not ok then return false,"bad_state",tostring(result) end
    result.matches=as_array(result.matches)
    result.launch_id=os.getenv("EMUCAP_LAUNCH_ID")
    return true,result
  end
end

if SYS.system=="nes" and MESEN_COMPONENTS_SHA256 and emu.nesWramInterval and emu.nesWramInterval(3) then
  local opening
  local ledger=require("emucap_nes_wram")
  function SYS.invalidate_wram_writer()
    if opening then emu.nesWramInterval(2); opening=nil end
  end
  function handlers.nes_wram_writer(p)
    if STATE~="frozen" then return false,"bad_state","frozen NES CPU required" end
    if p.action=="cancel" then SYS.invalidate_wram_writer(); return true,{cancelled=true} end
    if p.action=="start" then
      if opening then return false,"bad_state","active NES WRAM interval" end
      if math.type(p.address)~="integer" or p.address<0 or p.address>=0x2000
          or math.type(p.capacity)~="integer" or p.capacity<1 or p.capacity>4096 then
        return false,"bad_params","internal RAM bus address and capacity 1..4096 required"
      end
      opening=emu.nesWramInterval(0,p.address,p.capacity)
      return true,opening
    end
    if p.action~="finish" then return false,"bad_params","unknown WRAM action" end
    if not opening then return false,"bad_state","no active NES WRAM interval" end
    local start=opening
    opening=nil
    local ok,result=pcall(function() return ledger.resolve(start,emu.nesWramInterval(1),as_array) end)
    if not ok then return false,"bad_state",tostring(result) end
    return true,result
  end
end

if SYS.system=="gba" and MESEN_COMPONENTS_SHA256 and emu.gbaEwramInterval then
  local opening
  local ledger=require("emucap_gba_ewram")
  function SYS.invalidate_wram_writer()
    if opening then emu.gbaEwramInterval(2); opening=nil end
  end
  function handlers.gba_ewram_writer(p)
    if STATE~="frozen" then return false,"bad_state","frozen GBA CPU required" end
    if p.action=="cancel" then SYS.invalidate_wram_writer(); return true,{cancelled=true} end
    if p.action=="start" then
      if opening then return false,"bad_state","active GBA EWRAM interval" end
      if math.type(p.address)~="integer" or p.address>>24~=2 or (p.address&3)~=0
          or math.type(p.capacity)~="integer" or p.capacity<1 or p.capacity>4096 then
        return false,"bad_params","aligned EWRAM word and capacity 1..4096 required"
      end
      opening=emu.gbaEwramInterval(0,p.address,p.capacity)
      return true,opening
    end
    if p.action~="finish" then return false,"bad_params","unknown EWRAM action" end
    if not opening then return false,"bad_state","no active GBA EWRAM interval" end
    local start=opening
    opening=nil
    local ok,result=pcall(function() return ledger.resolve(start,emu.gbaEwramInterval(1),as_array) end)
    if not ok then return false,"bad_state",tostring(result) end
    return true,result
  end
end

if SYS.system == "gba" and emu.getGbaIrqTransitions and os.getenv("EMUCAP_LAUNCH_ID") then
  function handlers.read_irq_transitions(p)
    if STATE ~= "frozen" then return false, "bad_state", "IRQ history requires a frozen CPU" end
    local launch = os.getenv("EMUCAP_LAUNCH_ID")
    local limit = p.limit
    if limit == nil or limit == JSON_NULL then limit = 32 end
    if math.type(limit) ~= "integer" or limit < 1 or limit > 32 then
      return false, "bad_params", "IRQ page limit must be 1..32"
    end
    local start, cursor = -1, p.cursor
    if cursor ~= nil and cursor ~= JSON_NULL then
      if type(cursor) ~= "table" or math.type(cursor.next_sequence) ~= "integer" or cursor.next_sequence < 0 then
        return false, "bad_params", "invalid IRQ cursor"
      end
      if cursor.generation ~= launch or cursor.clock_epoch ~= emu.getProcessorClockEpoch() then
        return false, "bad_state", "IRQ cursor expired after launch or clock epoch change"
      end
      start = cursor.next_sequence
    end
    local ok, page = pcall(emu.getGbaIrqTransitions, start, limit)
    if not ok then return false, "bad_state", tostring(page) end
    page.entries = as_array(page.entries)
    for _, row in ipairs(page.entries) do
      local accepted = row.kind == "irq_accepted"
      row.cpu, row.exception = "arm7tdmi", "hardware_irq"
      row.clock = {domain="mesen_master_clock", tick=row.tick,
        boundary=accepted and "irq_service_start" or "return_instruction_dispatch_start"}
      row.tick = nil
    end
    page.generation = launch
    page.next_cursor = {generation=launch, clock_epoch=page.clock_epoch,
      next_sequence=(start < 0 and page.first_retained or start) + #page.entries}
    return true, page
  end
end

if SYS.controller_polls then
  function handlers.read_input_polls(p)
    local ok, history, detail = SYS.controller_polls.read(p)
    if not ok then return false, history, detail end
    if SYS.processor_clock and halt_savestate_safe and STATE == "frozen" then
      -- This observation bounds the native head even when a page ends earlier.
      history.cursor_observation = SYS.processor_clock.at_safe_halt(frozen_state())
    end
    return true, history
  end
end

-- get_state는 전 상태(레지스터·DMA·PPU·SPC 등 수백 필드)를 돌려준다. groups를 주면 키의
-- 그룹 prefix(첫 "." 앞)로 걸러 토큰 비용을 줄인다. 예: groups=["cpu","ppu"]. frozen이면 freeze 시점
-- 스냅샷을 서빙한다. native halt 중에는 요청 사이 instruction/frame drift가 없다.
function handlers.get_state(p)
  local st = frozen_state()
  local observation = SYS.processor_clock and halt_savestate_safe and STATE == "frozen"
    and SYS.processor_clock.at_safe_halt(st) or nil
  if not (p.groups and #p.groups > 0) then
    return true, { state = st, processor_observation = observation }
  end
  if type(p.groups) ~= "table" then
    return false, "bad_params", "groups must be a list of non-empty strings"
  end
  local available, by_lower = state_group_names(st), {}
  for _, group in ipairs(available) do by_lower[string.lower(group)] = group end
  local want = {}
  local applied = {}
  for _, group in ipairs(p.groups) do
    if type(group) ~= "string" or group == "" then
      return false, "bad_params", "groups must be a list of non-empty strings"
    end
    local canonical = by_lower[string.lower(group)]
    if not canonical then
      return false, "bad_params", "unknown state group '" .. group ..
        "'; available: " .. table.concat(available, ", ")
    end
    if not want[canonical] then applied[#applied + 1] = canonical end
    want[canonical] = true
  end
  local out = {}
  for k, v in pairs(st) do
    local grp = k:match("^([^.%[]+)")   -- 첫 "." 또는 "[" 앞
    if grp and want[grp] then out[k] = v end
  end
  return true, { state = out, groups_applied = as_array(applied), processor_observation = observation }
end

function handlers.observe_snapshot_halt()
  return Snapshot.observe(emu, halt_savestate_safe, SYS.system)
end

function handlers.capture_snapshot()
  return Snapshot.capture(emu, halt_savestate_safe, SYS.system)
end

function handlers.get_rom_info()
  local info = emu.getRomInfo()
  return true, { name = info.name, path = info.path, sha1 = info.fileSha1Hash }
end

local bank_tag_active = nil    -- status.bank_tagging 캐시(카트 상수 — 필드 존재 여부, 1회 getState로 판정)
function handlers.status()
  local r = {
    connected = true,
    frame = frame,
    state = STATE,
    state_groups = as_array(current_state_group_names()),
    cpu_targets = CpuTargets:catalog(as_array),
    execution_limits = { max_sync_advance_count = MAX_SYNC_ADVANCE },
  }
  if HAS_AGENT_PACING then
    local _, policy = observed_pacing()
    r.execution_speed = policy
  end
  if SYS.controller_polls and SYS.controller_polls.supported() then r.input_poll_capability = SYS.controller_polls.capability end
  if SYS.execution_mapping then r.execution_mapping_capability = SYS.execution_mapping.capability end
  if SYS.processor_clock then
    r.processor_clock_capability = SYS.processor_clock.capability
    if halt_savestate_safe and STATE == "frozen" then r.processor_observation = SYS.processor_clock.at_safe_halt(frozen_state()) end
  end
  if STATE == "frozen" then r.reason = freeze_state.reason end
  -- Dynamic: true only while serving a savestate-safe halt. Kept out of the static freeze_policy so
  -- it does not change the capability revision between requests.
  r.halt_savestate_safe = halt_savestate_safe
  local held_buttons = {}
  if input_hold then
    for name, pressed in pairs(input_hold.tbl) do
      if pressed then held_buttons[#held_buttons + 1] = name end
    end
    table.sort(held_buttons)
  end
  local timed_input = input_hold and deferred and deferred.kind == "press"
  r.input_override = {
    observable = true,
    engaged = input_hold ~= nil,
    mode = timed_input and "timed" or (input_hold and "persistent" or "native"),
    port = input_hold and input_hold.port or nil,
    buttons = held_buttons,
    remaining_frames = timed_input and deferred.remaining or nil,
  }
  r.freeze_policy = {
    mode = "native_halt_service",
    service_event = "codeBreakIdle",
    savestate_event = "codeBreakIdleSavestate",
    service_interval_ms = HALT_SERVICE_INTERVAL_MS,
    instruction_drift = 0,
    host_pause_adoption = true,
    idle_auto_resume_ms = MAX_FREEZE_MS,
    disconnect_auto_resume_ms = RECONNECT_GIVEUP_MS,
  }
  r.launch_start = {
    requested_frozen = START_FROZEN,
    controlled = START_FROZEN,
    boundary = START_FROZEN and "pre_first_instruction" or nil,
    execution_profile = SYS.repeatable_profile() and "repeatable" or nil,
    conditions_sha256 = SYS.repeatable_profile() and REPEATABLE_CONDITIONS_SHA256 or nil,
  }
  if type(emu.getControlState) == "function" then
    r.launch_start.headless = emu.getControlState().headless
  end
  if MESEN_UPSTREAM_COMMIT and MESEN_BINARY_SHA256 then
    r.host_build = {
      upstream = "https://github.com/nesdev-org/MesenCE.git",
      commit = MESEN_UPSTREAM_COMMIT,
      upstream_commit = MESEN_UPSTREAM_COMMIT,
      patchset_sha256 = MESEN_PATCHSET_SHA256 or "unknown",
      binary_sha256 = MESEN_BINARY_SHA256,
      runtime_components_sha256 = MESEN_COMPONENTS_SHA256,
      firmware_manifest_sha256 = Recording.gba_save or Recording.gb_save,
      host_api = MESEN_HOST_API,
    }
  end
  if RECORDING_SUPPORTED then
    r.recording = {
      capability_revision = Recording.revision(),
      active = recording ~= nil or recording_reset ~= nil,
      phase = recording_reset and "arming_reset"
        or (recording and (recording.advanced_frames < recording.warmup_frames and "warming"
          or (recording.start_on and not recording.observation_started and "aligning"
            or "recording")) or nil),
      capture_id = recording and recording.capture_id
        or (recording_reset and recording_reset.params.capture_id or nil),
      frame = recording and recording.last_frame or nil,
      frames = recording and recording.advanced_frames or nil,
      events = recording and recording.events or nil,
      bytes = recording and recording.complete_bytes or nil,
      last = recording_last,
    }
  end
  -- 핫키 진단(Home "가끔 안 됨" 분간): freeze_key=키명, armed=무장여부, down=지금 눌림 감지중.
  -- Home을 눌렀는데 down=false면 창 포커스/키명 문제(로직 아님), down=true인데 freeze 안 되면 로직 버그.
  r.freeze_key = FREEZE_KEY or "off"
  r.freeze_key_armed = (FREEZE_KEY ~= nil) and freeze_key_ok
  r.freeze_key_down = freeze_key_down()
  -- 능력 광고: 이 카트가 call_stack/get_trace/BP 이벤트 pc에 ROM 뱅크(`bank`)를 붙이는가. status로 발견
  -- (hello 아님 — Rust Capabilities는 hello에서 methods/memory_types/identity만 추출해 여분 키를 버림).
  -- SYS.bank_of 존재만으론 불충분: 매퍼가 뱅크 필드를 실제로 노출할 때만 true(비표준 매퍼는 안 낼 수 있어
  -- 그땐 뱅크가 nil로 나오므로 false로 광고한다). 값이 null인 항목은 "해당 주소 뱅크 미확정"을 뜻한다.
  if bank_tag_active == nil then
    bank_tag_active = (SYS.bank_tagging_active and SYS.bank_tagging_active(emu.getState())) or false
  end
  r.bank_tagging = bank_tag_active
  if control then control:decorate(r) end
  return true, r
end

-- 게임을 리셋한다(리셋 버튼 없으면 전원 재투입과 동일). 로드된 ROM 바이트는 그대로이므로
-- "처음부터 다시"엔 쓰되, 리빌드한 ROM 검증은 Mesen의 "Reload ROM" 단축키를 쓴다(Lua 미노출).
function handlers.reset()
  boundary_seq = boundary_seq + 1
  restart_after_reply = "reset"
  return true, { reset = true, reconnect = true }
end

-- Mesen의 native power-cycle 경로로 ROM을 다시 로드한다. 이 경로는 battery save를
-- 시도하지만, 이 핸들러는 실제 파일 저장 성공을 증명하지 않는다.
function handlers.power_cycle()
  if not HAS_POWER_CYCLE then
    return false, "unsupported", "the active Mesen host does not expose native power cycle"
  end
  boundary_seq = boundary_seq + 1
  restart_after_reply = "power_cycle"
  return true, { power_cycle = true, reconnect = true }
end

-- Has the host write the cartridge battery file as a power-off does, and names that file.
if type(emu.saveBattery) == "function" and SYS.system == "snes" then
  function handlers.save_battery()
    if STATE ~= "frozen" or recording or deferred then
      return false, "bad_state", "save_battery requires a frozen guest with no operation in progress"
    end
    local path = emu.saveBattery() .. ".srm"
    local file = io.open(path, "rb")
    if not file then
      return false, "unsupported", "the loaded cartridge wrote no battery file"
    end
    file:close()
    return true, { path = path }
  end
end

function handlers.abort_recording(p)
  if not RECORDING_SUPPORTED then
    return false, "unsupported", "record_window is not supported for " .. SYS.system
  end
  if recording and p.capture_id ~= recording.capture_id then
    return false, "bad_state", "capture_id does not match the active recording"
  end
  return true, {
    status = "completed",
    capture_id = p.capture_id,
    aborted = false,
    terminal = recording == nil,
  }
end

-- 타깃 메모리를 hex로 읽는다(probe 완료 시 사용).
local function read_target(pr)
  local out = {}
  for i = 0, (pr.len - 1) do
    out[#out + 1] = string.format("%02x", emu.read(pr.addr + i, pr.mt, false))
  end
  return table.concat(out)
end

-- A probe owns the guest until its terminal memory sample and always hands control back frozen.
-- Completing the response without breaking execution lets host scheduling advance an arbitrary
-- number of frames before the caller can inspect the result, defeating the atomic probe contract.
local function complete_probe(id, pr)
  STATE = "frozen"
  freeze_state = FreezeState.halt("probe", pr.frame > 0)
  freeze_start_ms = wall_ms()
  freeze_disc_ms = nil
  freeze_snapshot = emu.getState()
  reply_ok(id, {
    status = "completed",
    requested_frames = pr.frame,
    completed_frames = pr.frame,
    state = "frozen",
    hex = read_target(pr),
    frame = frame,
  })
end

-- ── 지연 명령 (run_frames / press_buttons / probe): 프레임마다 진행, 끝나면 응답 ──
local function apply_deferred_effect(effect)
  Deferred.apply(effect, {
    release_input = function() input_hold = nil end,
    working = function(value)
      send_line(string.format(
        '{"id":%d,"ok":true,"result":{"status":"working"}}',
        value.id))
    end,
    terminal = function(value)
      if value.operation_kind == "probe" and value.status == "completed" then
        complete_probe(value.id, value.probe)
        emu.breakExecution()
        return
      end
      local result = { status = value.status, frame = value.frame }
      if value.reason then result.reason = value.reason end
      if value.breakpoint_id then result.breakpoint_id = value.breakpoint_id end
      reply_ok(value.id, result)
    end,
  })
end

local function tick_deferred()
  local effect
  deferred, effect = Deferred.tick(deferred, frame, KEEPALIVE_FRAMES)
  if effect and effect.kind == "working" and Tx.pending(tx) then return end
  apply_deferred_effect(effect)
end

-- 백스톱: freeze(브레이크포인트 등)가 진행 중 지연 명령(press/run_frames/probe)을 가로채면
-- frozen 동안 tick_deferred가 안 돌아 응답이 막힌다. freeze 진입 시 여기서 마무리해 클라이언트
-- 타임아웃을 막는다. press면 버튼을 뗀다.
local function flush_deferred(status, reason, bp_id)
  local effect
  deferred, effect = Deferred.interrupt(deferred, status, reason, bp_id, frame)
  apply_deferred_effect(effect)
end

local function apply_step_terminal(effect)
  if effect then reply_ok(effect.id, effect.result) end
end

-- A configured debugger stop preempts every request-owned guest advance. STATE remains "frozen"
-- while exact step chunks run, so active operation ownership—not the display state—decides whether
-- breakExecution must abort the current chunk.
local function halt_for_debug_stop(reason, bp_id, cpu)
  if control and control:interrupt(reason, bp_id, cpu) then return true end
  local step_active = Step.active(step_operation)
  local deferred_active = deferred ~= nil
  if STATE == "frozen" and not step_active and not deferred_active then return false end

  flush_deferred("interrupted", reason, bp_id)
  local effect
  step_operation, effect = Step.interrupt(step_operation, reason, bp_id, frame)
  apply_step_terminal(effect)
  STATE = "frozen"
  freeze_state = FreezeState.halt(reason, false)
  freeze_snapshot = nil
  if cpu ~= nil then emu.step(1, emu.stepType.step, cpu) else emu.breakExecution() end
  return true
end

-- full-range exec 콜백(save/load/probe·watch_register·set_trace)의 상한. 대부분 24비트(0xFFFFFF)면 CPU 실행
-- 주소를 다 덮지만, GBA(ARM7)는 카트ROM 0x08000000·EWRAM 0x02000000에서 실행하므로 24비트 콜백은 절대
-- 발화하지 않는다(save_state가 영영 안 끝남). SYS.exec_range_max로 32비트 주소공간을 덮게 한다(SNES/GG/GB는
-- 미설정 → 0xFFFFFF 그대로, 무영향).
local EXEC_MAX = SYS.exec_range_max or 0xFFFFFF

-- ── 세이브스테이트 (createSavestate/loadSavestate는 exec 콜백 컨텍스트 필요) ──
local IO_LO, IO_HI = 0, EXEC_MAX

function StateIo.restore_guard.quarantine()
  StateIo.restore_guard.unverified = true
  boundary_seq = boundary_seq + 1
  freeze_snapshot = nil
  STATE = "frozen"
  freeze_state = FreezeState.halt("restore_unverified", false)
  deferred, step_operation, input_hold = nil, nil, nil
  advance_deadline_ms, pending_line, restart_after_reply = nil, nil, nil
  -- The latch survives controller disconnects and requires a new generation.
  pcall(emu.breakExecution)
end

function StateIo.restore_guard.load(path, verify_before_load)
  return StateIo.load(emu, path, StateIo.restore_guard.quarantine, verify_before_load)
end
local function on_io_exec()
  if not pending_io then return end
  local op = pending_io
  pending_io = nil
  emu.removeMemoryCallback(op.ref, emu.callbackType.exec, IO_LO, IO_HI, CPU)
  -- probe: load → (F프레임 지연) → read. 원자적이라 load와 read 사이 외부 개입이 없어
  -- 결정론적이다(loadSavestate가 상태를 정확 복원하므로 주입 시점은 무관).
  if op.kind == "probe" then
    local ok, err = pcall(function()
      StateIo.restore_guard.load(op.path)
    end)
    if not ok then reply_err(op.id, "io_error", err); return end
    if op.probe.frame <= 0 then
      complete_probe(op.id, op.probe)
      emu.breakExecution()
    else
      deferred = start_deferred(
        session_epoch, op.id, "probe", op.probe.frame, op.probe)
    end
    return
  end
  local ok, err = pcall(function()
    if op.kind == "save" then
      StateIo.save(emu, op.path, op.id, op.require_fresh_outputs)
    else
      StateIo.restore_guard.load(op.path)
    end
  end)
  if ok then reply_ok(op.id, { status = "completed", path = op.path })
  else reply_err(op.id, "io_error", err) end
end

local function arm_io(kind, id, path, require_fresh_outputs)
  if not path then reply_err(id, "bad_params", "path is required"); return end
  pending_io = {
    kind = kind, id = id, path = path,
    require_fresh_outputs = require_fresh_outputs == true,
  }
  boundary_seq = boundary_seq + 1
  pending_io.ref = emu.addMemoryCallback(on_io_exec, emu.callbackType.exec, IO_LO, IO_HI, CPU)
end

-- probe: 베이스 복귀 → frame프레임 전진 → 타깃 읽기, 한 명령에서 원자적으로(결정론적).
-- 의미 키: state(베이스 세이브스테이트), frame(프레임), memory_type/address/length(타깃).
local function arm_probe(id, p)
  if not p.state then reply_err(id, "bad_params", "state is required"); return end
  local frames, err = bounded_sync_count(p.frame, 0, true)
  if not frames then reply_err(id, "bad_params", err); return end
  local region, kind, message = Memory.range(
    emu, SYS, p.memory_type, p.address or 0, p.length or 1)
  if not region then reply_err(id, kind, message); return end
  pending_io = {
    kind = "probe", id = id, path = p.state,
    probe = {
      frame = frames, mem = p.memory_type, mt = region.memory_type,
      addr = p.address or 0, len = p.length or 1,
    },
  }
  pending_io.ref = emu.addMemoryCallback(on_io_exec, emu.callbackType.exec, IO_LO, IO_HI, CPU)
end

-- Frozen save/load is legal only in the host's explicit instruction-boundary idle event. The
-- operation runs before this callback returns, so no guest time or host-composition gap appears
-- between the halt point and serialization/restoration.
local function frozen_state_io(method, id, p)
  if not halt_savestate_safe then
    reply_err(id, "unsafe_halt",
      method .. " requires a proven main-CPU instruction-boundary halt. Explicitly call step(count=1, unit='instructions'), verify the new halt, then retry; frame/PPU, cycle, idle, and breakpoint halts are not savestate-safe.")
    return nil
  end

  local path = method == "probe" and p.state or p.path
  if not path then
    reply_err(id, "bad_params", method == "probe" and "state is required" or "path is required")
    return nil
  end

  local probe = nil
  if method == "probe" then
    local frames, err = bounded_sync_count(p.frame, 0, true)
    if not frames then reply_err(id, "bad_params", err); return nil end
    local region, range_kind, range_message = Memory.range(
      emu, SYS, p.memory_type, p.address or 0, p.length or 1)
    if not region then reply_err(id, range_kind, range_message); return nil end
    probe = {
      frame = frames,
      mem = p.memory_type,
      mt = region.memory_type,
      addr = p.address or 0,
      len = p.length or 1,
    }
  end

  -- Restoration can replace RAM/mapping at the same PC and frame, including a
  -- native failure after partial mutation. Retire the old observation first.
  if method ~= "save_state" then
    boundary_seq = boundary_seq + 1
    freeze_snapshot = nil
  end
  local ok, bytes_or_err = pcall(function()
    if method == "save_state" then
      return StateIo.save(emu, path, id, p.require_fresh_outputs == true)
    end
    return StateIo.restore_guard.load(path)
  end)
  if not ok then
    reply_err(id, "io_error", bytes_or_err)
    return nil
  end

  if method == "save_state" then
    reply_ok(id, {
      status = "completed",
      path = path,
      bytes = bytes_or_err,
      state = "frozen",
      frame = frame,
      boundary = freeze_state.frame_boundary_proven and "frame_boundary" or "instruction_boundary",
    })
    return nil
  end

  -- loadSavestate changes the live CPU immediately while the native halt remains owned. Replace
  -- the old freeze projection before replying so every later frozen read observes the restored state.
  freeze_snapshot = emu.getState()
  if method == "load_state" then
    reply_ok(id, { status = "completed", path = path, bytes = bytes_or_err, state = "frozen" })
    return nil
  end

  if probe.frame <= 0 then
    complete_probe(id, probe)
    return nil
  end
  deferred = start_deferred(session_epoch, id, "probe", probe.frame, probe)
  return "resume"
end

-- Recording event bytes use a dedicated authenticated loopback socket, so neither poll_events nor
-- the control response queue becomes archival storage. Core owns the listener, physical byte
-- ceiling, validation, and publication; the adapter never receives an output path.
local function open_recording_sink(p, key, deadline)
  local sink_params = type(p[key]) == "table" and p[key] or {}
  local endpoint = sink_params.endpoint
  local token = sink_params.token
  local port = type(endpoint) == "string" and endpoint:match("^127%.0%.0%.1:(%d+)$") or nil
  port = tonumber(port)
  if not port or port < 1 or port > 65535 then
    return nil, key .. ".endpoint must be an authenticated 127.0.0.1 TCP endpoint"
  end
  if type(token) ~= "string" or #token < 16 or #token > 128 or token:find("[^%w%._~%-]") then
    return nil, key .. ".token must contain 16..128 URL-safe characters"
  end

  local remaining = deadline - wall_ms()
  if remaining <= 0 then return nil, key .. " connect deadline exceeded" end
  local sock = socket.tcp()
  sock:settimeout(math.min(0.1, remaining / 1000))
  local connected, connect_err = sock:connect(HOST, port)
  if not connected then
    pcall(function() sock:close() end)
    return nil, key .. " connect failed: " .. tostring(connect_err)
  end
  -- Keep the per-block wait short; the writer bounds the total time across retries.
  local write = Recording.sink_writer(sock, deadline, wall_ms)
  local auth = jvalue({ token = token, capture_id = p.capture_id }) .. "\n"
  local last, send_err = write(auth)
  if last ~= #auth then
    pcall(function() sock:close() end)
    return nil, key .. " authentication write failed: " .. tostring(send_err)
  end
  local closed = false
  return {
    write = write,
    close = function()
      if closed then return true end
      closed = true
      local ok, err = sock:close()
      if ok == nil or ok == false then return nil, err end
      return true
    end,
  }
end

local function capture_initial_snapshots(state, deadline)
  local sink = state and state.member_sink
  if not sink then return nil, "member sink is unavailable" end
  for _, request in ipairs(state.initial_snapshots or {}) do
    local region, _, range_error = Memory.range(
      emu, SYS, request.memory_type, request.address, request.length)
    if not region then return nil, range_error end
    local header = jvalue({ label = request.label, bytes = request.length }) .. "\n"
    local sent, write_error = sink.write(header, deadline)
    if sent ~= #header then return nil, write_error or "member header write failed" end
    local chunk_size = 4096
    for base = 0, request.length - 1, chunk_size do
      local count = math.min(chunk_size, request.length - base)
      local bytes = {}
      for offset = 0, count - 1 do
        bytes[offset + 1] = string.char(emu.read(
          request.address + base + offset, region.memory_type, false))
      end
      local chunk = table.concat(bytes)
      sent, write_error = sink.write(chunk, deadline)
      if sent ~= #chunk then return nil, write_error or "member body write failed" end
    end
  end
  return true
end

local function remember_recording_terminal(finished, result)
  recording_last = {
    capture_id = finished.capture_id,
    operation_outcome = result.operation_outcome,
    execution_outcome = result.execution_outcome,
    integrity = result.integrity,
    final_execution_state = result.final_execution_state,
    final_frame = result.final_frame,
    counters = {
      frames = result.frames,
      events = result.events,
      bytes = result.bytes,
      dropped = result.dropped,
    },
    cleanup = result.cleanup,
    stop_event = result.stop_event,
    observation_start = result.observation_start,
    event_classes = result.event_classes,
    reason = result.reason,
  }
end

local function install_recording_input(state, port)
  if type(state) ~= "table" or port ~= 0 then return nil, "invalid recording input state" end
  input_hold = { port = port, tbl = state }
  return true
end

local function release_recording_input()
  input_hold = nil
  return true
end

local function apply_recording_effect(effect, frame_boundary_proven)
  if not (recording and effect) then return nil end
  if effect.kind == "working" then
    flush_tx()
    if not Tx.pending(tx) then
      reply_ok(recording.request_id, Recording.progress(recording))
      flush_tx()
    end
    return nil
  end
  if effect.kind ~= "terminal" then return nil end

  local finished = recording
  local result = Recording.result(finished, wall_ms())
  recording = nil
  remember_recording_terminal(finished, result)
  STATE = "frozen"
  freeze_state = FreezeState.halt("record_window", frame_boundary_proven)
  freeze_start_ms = wall_ms()
  freeze_disc_ms = nil
  freeze_snapshot = nil
  -- This only enqueues the terminal line. Every caller invokes breakExecution before the next TX
  -- flush, and the native halt idle callback performs that flush after CodeBreak linearizes frozen.
  reply_ok(finished.request_id, result)
  return "freeze"
end

local function release_recording_hooks()
  local ok, errors, retained = true, {}, {}
  for _, hook in ipairs(recording_hook_refs) do
    local removed, err
    if hook.remove then removed, err = pcall(hook.remove)
    else removed, err = pcall(emu.removeEventCallback, hook.ref, hook.event_type) end
    if not removed then
      ok = false
      errors[#errors + 1] = tostring(err)
      retained[#retained + 1] = hook
    end
  end
  recording_hook_refs = retained
  if not ok then return nil, table.concat(errors, "; ") end
  return true
end

local function semantic_obj_payload()
  local state = emu.getState()
  local regs = SYS.snapshot_regs(state)
  local pc, bank = state["cpu.pc"], state["cpu.k"]
  regs.pc = type(pc) == "number" and type(bank) == "number"
    and pc + bank * 0x10000 or nil
  return {
    cpu = regs,
    ppu = {
      scanline = state["ppu.scanline"],
      dot = state["ppu.cycle"],
      hclock = state["ppu.hClock"],
    },
    forced_blank = state["ppu.forcedBlank"],
  }
end

function Recording.read_dispatch_boundary(dispatch_class, origin, closing)
  if dispatch_class == "snes_spc_dispatch" then
    local cpu = emu.cpuType.spc
    local count, epoch = emu.getControlState(cpu).instructionBoundaries, emu.getProcessorClockEpoch()
    if origin == "reset_release" and not closing then
      local reset_count, reset_epoch = emu.getSpcResetCount()
      assert(count == reset_count and epoch == reset_epoch, "SPC dispatch progressed across reset before the opening fence")
    end
    return count, epoch, emu.getCpuCycleCount(cpu)
  end
  local tick = SYS.system == "snes" and emu.getMasterClock() or emu.getCpuCycleCount(SYS.cpu_target.native)
  return emu.getControlState(SYS.cpu_target.native).instructionBoundaries, emu.getProcessorClockEpoch(), tick
end

local function deep_payload(event_id, event)
  if event_id == "snes_cpu_instruction" or event_id == "snes_cpu_dispatch" then
    return { pc = event.pc, opcode = event.opcode, a = event.a, x = event.x, y = event.y,
      sp = event.sp, d = event.d, dbr = event.dbr, k = event.k, ps = event.ps,
      emulation = event.emulation, cpu_cycle = event.cpuCycle }
  elseif event_id == "snes_content_read" then
    return { bus_address = event.address, content_offset = event.contentOffset,
      value = event.value, operation = event.operation, pc = event.pc, cpu_cycle = event.cpuCycle }
  elseif event_id == "snes_transfer_enable" then
    return { written_mask = event.value, channel = event.channel, hdma = event.hdma,
      direction_to_bus_a = event.directionToBusA, source = event.source,
      destination = event.destination, size = event.transferSize, mode = event.transferMode,
      fixed = event.fixedTransfer, decrement = event.decrement, pc = event.pc,
      table_address = event.tableAddress, hdma_bank = event.hdmaBank,
      hdma_indirect = event.hdmaIndirect, cpu_cycle = event.cpuCycle }
  elseif event_id == "snes_transfer_access" then
    return { bus_address = event.address, value = event.value, operation = event.operation,
      channel = event.channel, hdma = event.hdma }
  elseif event_id == "snes_device_port_write" then
    return { port = event.address, value = event.value, operation = event.operation,
      transfer_active = event.transferActive, channel = event.channel, hdma = event.hdma,
      pc = event.pc, cpu_cycle = event.cpuCycle }
  elseif event_id == "snes_interrupt_delivery" then
    return { nmi = event.nmi, interrupted_pc = event.address, handler_pc = event.destination,
      pc = event.pc, a = event.a, x = event.x, y = event.y, sp = event.sp, d = event.d,
      dbr = event.dbr, k = event.k, ps = event.ps, emulation = event.emulation,
      cpu_cycle = event.cpuCycle }
  elseif event_id == "snes_ppu_obj_consumption_read" then
    return { memory_kind = event.memoryKind, address = event.address, value = event.value,
      scanline = event.scanline, dot = event.dot, hclock = event.hClock }
  elseif event_id == "snes_ppu_cgram_lookup" then
    return { address = event.address, value = event.cgramValue, layer = event.layer,
      target = event.rendererTarget, pixel_x = event.pixelX, scanline = event.scanline,
      dot = event.dot, hclock = event.hClock }
  elseif event_id == "snes_ppu_bg_chr_fetch" then
    return { address = event.address, value = event.vramValue, layer = event.layer,
      scanline = event.scanline, dot = event.dot, hclock = event.hClock }
  end
  return nil
end

local function install_recording_semantic_hooks(state)
  if state.fence_class == "sms_save_instruction_fence" then
    local sms = require("emucap_sms_save")
    local kind,cpu,mem=emu.callbackType.opcodeFetch,emu.cpuType.sms,emu.memType.smsMemory
    local ref
    local function release()
      if ref then emu.removeMemoryCallback(ref,kind,0,0xffff,cpu,mem);ref=nil end
    end
    ref=assert(emu.addMemoryCallback(function(addr,byte,width)
      if recording~=state or not state.active or state.sms_fetch_tick then return end
      local ok,reason=pcall(sms.verify_fetch,emu,state,addr,byte,width)
      if ok then release();return end
      local effect
      recording,effect=Recording.cancel(state,frame,tostring(reason))
      if apply_recording_effect(effect,false)=="freeze" then emu.breakExecution() end
    end,kind,0,0xffff,cpu,mem))
    recording_hook_refs[#recording_hook_refs+1]={remove=release}
  end
  if state.fence_class == "nes_save_instruction_fence" then
    local nes = require("emucap_nes_save")
    local kind, cpu, mem = emu.callbackType.opcodeFetch, emu.cpuType.nes, emu.memType.nesMemory
    local ref
    local function release()
      if ref then emu.removeMemoryCallback(ref,kind,0,0xffff,cpu,mem); ref=nil end
    end
    local function fetch(addr, byte, width)
      if recording ~= state or not state.active then return end
      local ok = state.nes_pending_read and addr == state.nes_last_pc and width == 1
      local reason = "NES opcode bus read differs from the pending dispatch"
      if ok then
        state.nes_observed_bus = (state.nes_observed_bus or 0)+1
        state.nes_pending_read = false
        if not state.nes_first_fetch then ok,reason=pcall(nes.verify_fetch,emu,state,addr,byte,width) end
      end
      if not ok then
        local effect
        recording, effect = Recording.cancel(state, frame, tostring(reason))
        if apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
      end
    end
    ref=assert(emu.addMemoryCallback(fetch,kind,0,0xffff,cpu,mem))
    recording_hook_refs[#recording_hook_refs+1]={remove=release}
  end
  if state.gb_image then
    local gb = require("emucap_gb_fetch")
    local ok, release = pcall(gb.install, emu, SYS.cpu_target, state.gb_image, function(tick, payload)
      if recording ~= state or not state.active then return end
      local effect
      recording, effect = Recording.semantic_event(state, gb.class, frame, tick, payload)
      if effect and apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
    end, function(reason)
      if recording ~= state or not state.active then return end
      local effect
      recording, effect = Recording.cancel(state, frame, reason)
      if effect and apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
    end)
    if not ok then return nil, tostring(release) end
    recording_hook_refs[#recording_hook_refs+1] = {remove=release}
  end
  if SYS.system ~= "snes" and state.dispatch_class and state.selected[state.dispatch_class] then
    local ok, release = pcall(require("emucap_dispatch").install, emu, SYS, state, function(class, tick, payload)
      local effect
      recording, effect = Recording.semantic_event(state, class, frame, tick, payload)
      if effect and apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
    end)
    if not ok then release_recording_hooks(); return nil, tostring(release) end
    recording_hook_refs[#recording_hook_refs + 1] = {remove=release}
    return Recording.attach_hooks(state, true)
  end
  local candidates = {
    { id = "snes_ppu_obj_evaluation_start", event_type = emu.eventType.snesPpuObjEvaluationStart,
      payload = semantic_obj_payload },
    { id = "snes_ppu_obj_handoff", event_type = emu.eventType.snesPpuObjScanlineHandoff,
      payload = semantic_obj_payload },
    { id = "snes_cpu_dispatch", event_type = emu.eventType.snesInstructionExecution, deep = true },
    { id = "snes_cpu_instruction", event_type = emu.eventType.snesInstructionExecution, deep = true },
    { id = "snes_content_read", event_type = emu.eventType.snesContentRead, deep = true },
    { id = "snes_transfer_enable", event_type = emu.eventType.snesTransferEnable, deep = true },
    { id = "snes_transfer_access", event_type = emu.eventType.snesTransferAccess, deep = true },
    { id = "snes_device_port_write", event_type = emu.eventType.snesDevicePortWrite, deep = true },
    { id = "snes_interrupt_delivery", event_type = emu.eventType.snesInterruptDelivery, deep = true },
    { id = "snes_ppu_obj_consumption_read", event_type = emu.eventType.snesPpuObjConsumptionRead,
      deep = true },
    { id = "snes_ppu_cgram_lookup", event_type = emu.eventType.snesPpuCgramLookup, deep = true },
    { id = "snes_ppu_bg_chr_fetch", event_type = emu.eventType.snesPpuBgChrFetch, deep = true },
  }
  local requested = state.selected.snes_spc_dispatch == true
  if requested then
    local kind, cpu, view = emu.callbackType.exec, emu.cpuType.spc, emu.memType.spcMemory
    local ok, ref = pcall(emu.addMemoryCallback, function(pc, opcode)
      if recording ~= state or not state.active then return end
      local registers = emu.getSpcRegisters()
      local tick = registers.cycle
      registers.cycle = nil
      registers.opcode = opcode
      registers.ordinal = emu.getControlState(cpu).instructionBoundaries - state.dispatch_base - 1
      registers.epoch = emu.getProcessorClockEpoch()
      local effect
      -- Mismatched callback and register PCs invalidate this dispatch record.
      recording, effect = Recording.semantic_event(state, "snes_spc_dispatch", frame, tick,
        registers.pc == pc and registers or nil)
      if effect and apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
    end, kind, 0, 65535, cpu, view)
    if not ok or ref == nil then return nil, "SPC dispatch hook installation failed: " .. tostring(ref) end
    recording_hook_refs[#recording_hook_refs + 1] = {remove = function()
      emu.removeMemoryCallback(ref, kind, 0, 65535, cpu, view)
    end}
  end
  for _, candidate in ipairs(candidates) do
    if state.selected[candidate.id] then
      local event_id = candidate.id
      local event_type = candidate.event_type
      local is_deep = candidate.deep == true
      local payload_factory = candidate.payload
      requested = true
      if (is_deep and not HAS_SNES_DEEP_EVENTS)
          or (not is_deep and not HAS_SNES_PPU_OBJ_EVENTS) or event_type == nil then
        release_recording_hooks()
        return nil, "selected semantic event requires the maintained SNES observation callbacks"
      end
      local ok, ref = pcall(emu.addEventCallback, function()
        if recording ~= state or not state.active then return end
        local effect
        local event = is_deep and emu.getSnesObservationEvent() or nil
        -- Event envelopes use the adapter's recording-frame coordinate. Native observation
        -- callbacks also expose Mesen's process-global frame counter, but that counter can start
        -- before this script and therefore cannot be mixed with frame_boundary/f_start. Device
        -- time remains available through the native master clock and phase payload.
        local event_frame = frame
        local tick = event and event.masterClock or emu.getMasterClock()
        local payload = payload_factory and payload_factory() or deep_payload(event_id, event)
        if event_id == "snes_cpu_dispatch" then
          local count = emu.getControlState().instructionBoundaries
          payload.ordinal = count - state.dispatch_base - 1
          payload.epoch = emu.getProcessorClockEpoch()
        end
        state, effect = Recording.semantic_event(state, event_id, event_frame, tick, payload)
        recording = state
        if effect and apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
      end, event_type)
      if not ok or ref == nil then
        release_recording_hooks()
        return nil, "semantic event hook installation failed: " .. tostring(ref)
      end
      recording_hook_refs[#recording_hook_refs + 1] = { ref = ref, event_type = event_type }
    end
  end
  return Recording.attach_hooks(state, requested)
end

local function resolve_recording_effect(effect, frame_boundary_proven)
  if not (recording and effect and effect.kind == "arm_observation") then
    return apply_recording_effect(effect, frame_boundary_proven)
  end
  local hooks_ok, hooks_error = install_recording_semantic_hooks(recording)
  if not hooks_ok then
    recording, effect = Recording.cancel(recording, frame, hooks_error)
  else
    effect = { kind = "working" }
  end
  return apply_recording_effect(effect, frame_boundary_proven)
end

-- The save is hashed in the same buffer passed to the native loader. The single PPU step
-- precedes capture; its first subsequent instruction is the only admissible alignment point.
function Recording.cancel_save_alignment(reason)
  local pending = Recording.save_pending
  if not pending then return end
  Recording.save_pending = nil
  if pending.remove then
    local ok = pcall(pending.remove)
    if not ok then recording_hook_refs[#recording_hook_refs+1]={remove=pending.remove} end
  elseif pending.ref then
    local removed, released = pcall(emu.removeEventCallback, pending.ref, emu.eventType.snesInstructionExecution)
    if not removed or released == false then
      recording_hook_refs[#recording_hook_refs+1] = {ref=pending.ref, event_type=emu.eventType.snesInstructionExecution}
    end
  end
  release_recording_input()
  pcall(pending.sink.close)
  if pending.member_sink then pcall(pending.member_sink.close) end
  freeze_snapshot = nil
  STATE = "frozen"
  freeze_state = FreezeState.halt("save_alignment_failed", false)
  if reason then reply_err(pending.id, "alignment_failed", reason) end
  emu.breakExecution()
end

function Recording.begin_aligned(pending,first,tick,class)
  release_recording_input()
  local state, effect, kind, message = Recording.start(
    pending.params, pending.id, pending.launch, frame, pending.started, pending.sink,
    buttons_to_table, install_recording_input, release_recording_input, pending.prepared,
    release_recording_hooks, pending.member_sink, capture_initial_snapshots, wall_ms,
    Recording.read_dispatch_boundary)
  if not state then Recording.cancel_save_alignment(message or kind); return end
  Recording.save_pending = nil
  recording = state
  if resolve_recording_effect(effect, false) == "freeze" then emu.breakExecution(); return end
  -- A callback added by install_recording_semantic_hooks starts on the next instruction.
  first.ordinal = emu.getControlState(SYS.cpu_target.native).instructionBoundaries - state.dispatch_base - 1
  recording, effect = Recording.semantic_event(state,class,frame,tick,first)
  if apply_recording_effect(effect,false) == "freeze" then emu.breakExecution() end
end

function Recording.arm_gb_save(pending)
  local gb,save=require("emucap_gb_save"),pending.params.save_start
  local a=save.alignment
  local before=gb.position(emu)
  StateIo.restore_guard.load(save.path, function(bytes)
    assert(#bytes==save.bytes and FrontAuth.sha256_hex(bytes)==save.sha256,"external save byte identity differs")
    assert(bytes:sub(1,3)=="MSS" and #bytes>=15 and string.unpack("<I4",bytes,8)==4 and
      string.unpack("<I4",bytes,12)==1,"GB external save requires native Mesen MSS v4")
  end)
  freeze_snapshot=nil
  local restored=gb.position(emu)
  assert(restored.epoch==before.epoch+1 and restored.fetches==before.fetches and restored.frame==a.native_frame
    and restored.tick==a.clock_tick,"SM83 restore did not preserve the declared CPU boundary")
  local kind,cpu,mem=emu.callbackType.opcodeFetch,emu.cpuType.gameboy,emu.memType.gameboyMemory
  pending.phase="first_instruction"
  pending.ref=assert(emu.addMemoryCallback(function(addr,byte,width)
    if Recording.save_pending~=pending then return end
    local ok,first,pos=pcall(gb.first,emu,save,pending.prepared.validated.gb_save_image,restored,addr,byte,width)
    if not ok then Recording.cancel_save_alignment(tostring(first));return end
    pending.remove();pending.remove=nil;pending.ref=nil
    frame=pos.frame
    Recording.begin_aligned(pending,first,pos.tick,"gb_sm83_dispatch")
  end,kind,0,0xffff,cpu,mem))
  pending.remove=function() emu.removeMemoryCallback(pending.ref,kind,0,0xffff,cpu,mem) end
  resume_from_freeze()
end

function Recording.arm_sms_save(pending)
  local sms,save=require("emucap_sms_save"),pending.params.save_start
  local a=save.alignment.saved_z80
  local before=sms.position(emu)
  StateIo.restore_guard.load(save.path, function(bytes)
    assert(#bytes==save.bytes and FrontAuth.sha256_hex(bytes)==save.sha256,"external save bytes differ")
    assert(bytes:sub(1,3)=="MSS" and #bytes>=15 and string.unpack("<I4",bytes,8)==4
      and string.unpack("<I4",bytes,12)==4,"expected Z80 MSS v4")
  end)
  freeze_snapshot=nil
  local restored=sms.position(emu)
  assert(restored.epoch==before.epoch+1 and restored.reads==before.reads and restored.frame==a.native_frame
    and restored.tick==a.clock_tick and restored.pre,"restored Z80 clock or phase differs")
  local kind,cpu,mem=emu.callbackType.exec,emu.cpuType.sms,emu.memType.smsMemory
  pending.phase="first_instruction"
  pending.ref=assert(emu.addMemoryCallback(function()
    if Recording.save_pending~=pending then return end
    local ok,first,n=pcall(sms.first,emu,a,restored)
    if not ok then Recording.cancel_save_alignment(tostring(first));return end
    pending.remove();pending.remove=nil;pending.ref=nil
    frame=n.frame
    Recording.begin_aligned(pending,first,n.tick,"sms_z80_dispatch")
  end,kind,0,0xffff,cpu,mem))
  pending.remove=function() emu.removeMemoryCallback(pending.ref,kind,0,0xffff,cpu,mem) end
  resume_from_freeze()
end

function Recording.arm_nes_save(pending)
  local save, nes = pending.params.save_start, require("emucap_nes_save")
  local cpu, kind, mem = SYS.cpu_target.native, emu.callbackType.exec, emu.memType.nesMemory
  local lo,hi=0,0xffff
  local before=nes.position(emu)
  StateIo.restore_guard.load(save.path, function(bytes)
    assert(#bytes==save.bytes and FrontAuth.sha256_hex(bytes)==save.sha256,"external save byte identity differs")
    assert(bytes:sub(1,3)=="MSS" and #bytes>=15 and string.unpack("<I4",bytes,8)==4 and
      string.unpack("<I4",bytes,12)==2,"NES external save requires native Mesen MSS v4")
  end)
  freeze_snapshot=nil
  local n=nes.position(emu)
  assert(n.epoch==before.epoch+1 and n.fetches==before.fetches and n.tick==save.alignment.clock_tick
    and n.master==save.alignment.master_tick and n.frame==save.alignment.native_frame,"NES restored clock, epoch, frame or dispatch origin differs")
  pending.phase="first_instruction"
  pending.ref=assert(emu.addMemoryCallback(function()
    if Recording.save_pending~=pending then return end
    local ok,first,pos=pcall(nes.first,emu,save.alignment,pending.prepared.validated.nes_image,n)
    if not ok then Recording.cancel_save_alignment(tostring(first));return end
    pending.remove();pending.remove=nil;pending.ref=nil
    frame=pos.frame
    Recording.begin_aligned(pending,first,pos.tick,"nes_rp2a03_dispatch")
  end,kind,lo,hi,cpu,mem))
  pending.remove=function() emu.removeMemoryCallback(pending.ref,kind,lo,hi,cpu,mem) end
  resume_from_freeze()
end

function Recording.arm_gba_save(pending)
  local save, gba = pending.params.save_start, require("emucap_gba_save")
  local cpu, kind, mem = SYS.cpu_target.native, emu.callbackType.exec, emu.memType.gbaMemory
  local lo,hi=0,SYS.exec_range_max
  local old_epoch=emu.getProcessorClockEpoch()
  StateIo.restore_guard.load(save.path, function(bytes)
    assert(#bytes==save.bytes and FrontAuth.sha256_hex(bytes)==save.sha256,"external save byte identity differs")
    assert(bytes:sub(1,3)=="MSS" and #bytes>=15 and string.unpack("<I4",bytes,8)==4 and
      string.unpack("<I4",bytes,12)==5,"GBA external save requires native Mesen MSS v4")
  end)
  freeze_snapshot=nil
  local n=gba.position(emu)
  assert(n.epoch==old_epoch+1 and n.fetches==0 and n.tick==save.alignment.clock_tick
    and n.native_frame==save.alignment.native_frame,"GBA restored clock, epoch, frame or dispatch origin differs")
  pending.phase="first_instruction"
  pending.ref=assert(emu.addMemoryCallback(function(_,prefix)
    if Recording.save_pending~=pending then return end
    local ok,first,pos=pcall(gba.first,emu,save,n.epoch,prefix)
    if not ok then Recording.cancel_save_alignment(tostring(first));return end
    pending.remove();pending.remove=nil;pending.ref=nil
    frame=pos.native_frame
    Recording.begin_aligned(pending,first,pos.tick,"gba_arm7tdmi_dispatch")
  end,kind,lo,hi,cpu,mem))
  pending.remove=function() emu.removeMemoryCallback(pending.ref,kind,lo,hi,cpu,mem) end
  resume_from_freeze()
end

function Recording.arm_save_alignment(pending)
  local save = pending.params.save_start
  Recording.save_pending = pending
  pending.phase = "stepping"
  local ok, err = pcall(function()
    if SYS.system=="gamegear" then Recording.arm_sms_save(pending); return end
    if SYS.system=="nes" then Recording.arm_nes_save(pending); return end
    if SYS.system=="gb" then Recording.arm_gb_save(pending); return end
    if SYS.system=="gba" then Recording.arm_gba_save(pending); return end
    StateIo.restore_guard.load(save.path, function(bytes)
      assert(#bytes == save.bytes and FrontAuth.sha256_hex(bytes) == save.sha256,
        "external save bytes differ from declared digest or length")
    end)
    if pending.params.poll_replay then
      local cursor = emu.getControllerPolls(0, 0)
      assert(cursor.clock_epoch == pending.prepared.prior_poll_epoch + 1 and cursor.replay_remaining == 0,
        "external state load did not establish an unclaimed controller epoch")
    end
    freeze_snapshot = nil
    assert(install_recording_input({}, 0))
    assert(apply_input())
    pending.ref = assert(emu.addEventCallback(function()
      if Recording.save_pending ~= pending or pending.phase ~= "first_instruction" then return end
      if pending.params.poll_replay and emu.getControlState().instructionBoundaries ~= pending.halt_instruction_count + 1 then
        Recording.cancel_save_alignment("CPU progressed beyond the first aligned dispatch")
        return
      end
      local ev = emu.getSnesObservationEvent()
      local b, a = deep_payload("snes_cpu_dispatch", ev), save.alignment
      if ev.masterClock ~= a.master_clock or b.cpu_cycle ~= a.cpu_cycle or b.pc ~= a.pc
          or b.a ~= a.a or b.x ~= a.x or b.y ~= a.y or b.d ~= a.d or b.dbr ~= a.db
          or b.sp ~= a.sp or b.ps ~= a.p or b.emulation ~= a.emulation then
        Recording.cancel_save_alignment("first instruction after neutral PPU step differs from declaration")
        return
      end
      emu.removeEventCallback(pending.ref, emu.eventType.snesInstructionExecution)
      pending.ref = nil
      b.ordinal, b.epoch = 0, emu.getProcessorClockEpoch()
      Recording.begin_aligned(pending,b,ev.masterClock,"snes_cpu_dispatch")
    end, emu.eventType.snesInstructionExecution))
    emu.step(1, emu.stepType.ppuFrame)
    local step = emu.getControlState()
    assert(step.ppuRemaining > 0, "native PPU frame step did not arm")
    pending.end_ppu = step.ppuCycles + step.ppuRemaining
    pending.generation = step.generation
  end)
  if not ok then Recording.cancel_save_alignment(tostring(err)) end
end

function Recording.alignment_halt()
  local p = Recording.save_pending
  if not p or p.phase ~= "stepping" then return false end
  local c = emu.getControlState()
  if c.ppuRemaining ~= 0 or c.ppuCycles ~= p.end_ppu or c.generation ~= p.generation then
    Recording.cancel_save_alignment("native PPU frame step interrupted")
    return true
  end
  p.halt_instruction_count = c.instructionBoundaries
  p.phase = "first_instruction"
  resume_from_freeze()
  return true
end

local function recording_conflict()
  if recording or recording_reset or Recording.save_pending or deferred or Step.active(step_operation) or pending_io or input_hold then
    return "a conflicting temporal operation or input override is active"
  end
  if #recording_hook_refs > 0 then
    return "a prior recording hook could not be verified as removed"
  end
  if next(breakpoints) ~= nil or trace_on or reset_bp then
    return "persistent breakpoints, reset watch, and instruction trace must be cleared before recording"
  end
  return nil
end

local function start_recording(id, p)
  if not RECORDING_SUPPORTED then
    reply_err(id, "unsupported", "record_window is not supported for " .. SYS.system)
    return nil
  end
  if (p.origin == "state_load" or p.origin == "external_save_alignment") and (STATE ~= "frozen" or not halt_savestate_safe) then
    reply_err(id, "unsafe_halt",
      "state_load recording requires a savestate-safe frozen main-CPU instruction boundary")
    return nil
  end
  if p.origin == "launch_first_instruction" and not require("emucap_dispatch").first_launch_halt(
      emu, SYS.cpu_target, START_FROZEN, halt_savestate_safe, freeze_state.reason, boundary_seq) then
    reply_err(id, "unsafe_halt", "launch_first_instruction requires the untouched initial main-CPU halt")
    return nil
  end
  local conflict = recording_conflict()
  if conflict then reply_err(id, "busy", conflict); return nil end

  local callback_start = wall_ms()
  local launch_id = os.getenv("EMUCAP_LAUNCH_ID")
  local validated, kind, message = Recording.validate(p, launch_id, frame, callback_start)
  if not validated then reply_err(id, kind, message); return nil end
  if SYS.system=="gamegear" and p.origin=="external_save_alignment" then
    local ok,reason=pcall(require("emucap_sms_save").bind,emu,p.content_identity,p.save_start)
    if not ok then reply_err(id,"bad_state",tostring(reason));return nil end
  end
  if SYS.system=="nes" and p.origin=="external_save_alignment" then
    local ok,image=pcall(require("emucap_nes_save").bind,emu,p.content_identity,p.save_start,MESEN_COMPONENTS_SHA256)
    if not ok then reply_err(id,"bad_state",tostring(image));return nil end
    validated.nes_image=image
  elseif SYS.system=="gb" and p.origin=="external_save_alignment" then
    local ok,image=pcall(require("emucap_gb_save").bind,emu,p.content_identity,p.save_start,MESEN_COMPONENTS_SHA256,Recording.gb_save)
    if not ok then reply_err(id,"bad_state",tostring(image));return nil end
    validated.gb_save_image=image
  elseif SYS.system=="gba" and p.origin=="external_save_alignment" then
    local ok,reason=pcall(require("emucap_gba_save").bind,emu,p.content_identity,p.save_start,MESEN_COMPONENTS_SHA256)
    if not ok then reply_err(id,"bad_state",tostring(reason));return nil end
  end
  if validated.selected.gb_cartridge_fetch then
    local ok, image = pcall(require("emucap_gb_fetch").bind, emu, p.content_identity, FrontAuth.sha256_hex)
    if not ok then reply_err(id, "bad_state", tostring(image)); return nil end
    validated.gb_image = image
  end
  if (Recording.poll and validated.selected[Recording.poll.fence]) and STATE ~= "frozen" then
    reply_err(id, "unsafe_halt", "controller capture requires a native parked frame boundary")
    return nil
  end
  if p.origin == "next_frame_boundary" and STATE == "frozen" and validated.selected.snes_joint_bus_fence
      and not freeze_state.spc_frame_clock_preserved then
    reply_err(id, "unsafe_halt", "joint recording requires a native frame halt that preserved the SPC clock")
    return nil
  end
  if p.origin == "next_frame_boundary" and STATE == "frozen"
      and (validated.selected.snes_instruction_counter_fence or validated.selected.mesen_instruction_counter_fence
        or validated.selected.nes_dmc_irq_fence or validated.selected.nes_apu_frame_irq_fence or validated.selected.nes_rp2a03_irq_fence or validated.selected.gb_sm83_irq_source_fence or validated.selected.gb_sm83_irq_fence or validated.selected.snes_spc_instruction_counter_fence or validated.selected.sms_program_read_fence or validated.selected.sms_cartridge_fetch_fence or validated.selected.nes_cartridge_fetch_fence or validated.selected.nes_program_read_fence or Recording.ram_writer_profile(validated.selected) or validated.selected.gb_wram_writer_fence or validated.selected.snes_ppu_lineage_fence or validated.selected.snes_ppu_lineage_sram_fence or validated.selected.snes_ppu_lineage_alu_fence or validated.selected.snes_ppu_lineage_power_fence or validated.selected.snes_ppu_lineage_pixel_fence or validated.selected.snes_ppu_lineage_display_fence or validated.selected.snes_ppu_lineage_field_fence or validated.selected.snes_wram_writer_fence or validated.selected.snes_wram_bus_fence or validated.selected.snes_joint_bus_fence or validated.selected.snes_controller_poll_fence)
      and not freeze_state.exact_dispatch_boundary then
    reply_err(id, "unsafe_halt", "fenced continuation requires a halt at the native frame callback")
    return nil
  end
  local prepared
  prepared, kind, message = Recording.prepare(
    p, launch_id, frame, callback_start, buttons_to_table, validated)
  if not prepared then reply_err(id, kind, message); return nil end

  if p.origin == "state_load" then
    local ok, loaded_or_error = pcall(StateIo.restore_guard.load, p.initial_state.path)
    if not ok or loaded_or_error ~= p.initial_state.bytes then
      if ok then StateIo.restore_guard.quarantine() end
      freeze_snapshot = nil
      freeze_state = FreezeState.halt("state_load_failed", false)
      reply_err(id, "io_error", ok and "loaded state byte count mismatch" or loaded_or_error)
      return nil
    end
    -- loadSavestate mutates the live CPU while the native halt remains owned. Core admitted only
    -- its own receipt for a frame-boundary snapshot, so restore the producer frame coordinate.
    -- Sink connection, movie ownership, hooks, and the restored boundary are all completed below
    -- before this handler can return "resume"; every later setup failure remains frozen.
    frame = p.initial_state.frame
    freeze_snapshot = emu.getState()
    freeze_state = FreezeState.halt("state_loaded", true)
  end

  local sink_deadline = callback_start + validated.limits.max_host_ms
  local sink, sink_err = open_recording_sink(p, "sink", sink_deadline)
  if not sink then reply_err(id, "sink_unavailable", sink_err); return nil end
  local member_sink, member_sink_err
  if type(p.initial_snapshots) == "table" and #p.initial_snapshots > 0 then
    member_sink, member_sink_err = open_recording_sink(p, "member_sink", sink_deadline)
    if member_sink_err then
      pcall(sink.close)
      reply_err(id, "sink_unavailable", member_sink_err)
      return nil
    end
  end

  if p.poll_replay then
    local cursor = emu.getControllerPolls(0, 0)
    if cursor.replay_remaining ~= 0 then
      pcall(sink.close)
      if member_sink then pcall(member_sink.close) end
      reply_err(id, "busy", "cancel the pre-existing controller replay before declaring a plan")
      return nil
    end
    prepared.prior_poll_epoch = cursor.clock_epoch
    prepared.prior_poll_sequence = cursor.last_sequence
  end
  if p.origin == "external_save_alignment" then
    Recording.arm_save_alignment({params=p, id=id, launch=launch_id, started=callback_start,
      sink=sink, member_sink=member_sink, prepared=prepared})
    return nil
  end
  if p.origin == "reset_release" then
    recording_reset = {
      params = p,
      request_id = id,
      launch_id = launch_id,
      started_ms = callback_start,
      sink = sink,
      member_sink = member_sink,
      prepared = prepared,
      cancelled = false,
    }
    -- Mesen processes this queued action after the current frame. Its native Reset event runs after
    -- the console reset and before any post-reset guest tick; that callback completes the arm.
    local queued, reset_error = pcall(emu.reset)
    if not queued then
      recording_reset = nil
      pcall(sink.close)
      if member_sink then pcall(member_sink.close) end
      reply_err(id, "emulator_error", "reset queue failed: " .. tostring(reset_error))
      return nil
    end
    return "started"
  end

  local state, effect
  state, effect, kind, message = Recording.start(
    p, id, launch_id, frame, callback_start, sink, buttons_to_table,
    install_recording_input, release_recording_input, prepared, release_recording_hooks,
    member_sink, capture_initial_snapshots, wall_ms, Recording.read_dispatch_boundary)
  if not state then
    pcall(sink.close)
    if member_sink then pcall(member_sink.close) end
    reply_err(id, kind, message)
    return nil
  end
  recording = state
  local action = resolve_recording_effect(effect, true)
  return action or "started"
end

local function handle_recording_control(line)
  local id, method, p = parse_request(line)
  id = id or 0
  if method ~= "abort_recording" then
    reply_err(id, "busy", "record_window owns guest progress until its terminal response")
    return nil
  end
  if p.capture_id ~= recording.capture_id or p.launch_id ~= recording.launch_id then
    reply_err(id, "bad_state", "abort identity does not match the active recording")
    return nil
  end

  local finished_id = recording.request_id
  local effect
  recording, effect = Recording.cancel(recording, frame, "request_cancelled")
  reply_ok(id, { status = "completed", capture_id = p.capture_id, aborted = true })
  -- apply_recording_effect replies to the original request id after the abort acknowledgement.
  if recording then recording.request_id = finished_id end
  return apply_recording_effect(effect, true)
end

-- A TCP session is also the response-id namespace. Once it is gone, an unfinished response cannot
-- be delivered on the next session: doing so puts an old id ahead of the new hello and can keep the
-- replacement MCP from ever completing its handshake. Preserve emulator/freeze state, but cancel
-- only request-scoped work and release a transient press hold.
abort_inflight = function()
  if SYS.controller_polls then SYS.controller_polls.cancel() end
  if Recording.save_pending then Recording.cancel_save_alignment(nil) end
  local cancelled = deferred ~= nil or Step.active(step_operation) or pending_io ~= nil
    or recording ~= nil or recording_reset ~= nil
  local deferred_effect
  deferred, deferred_effect = Deferred.cancel(deferred)
  apply_deferred_effect(deferred_effect)
  step_operation = Step.cancel(step_operation)
  if pending_io and pending_io.ref then
    pcall(emu.removeMemoryCallback, pending_io.ref, emu.callbackType.exec, IO_LO, IO_HI, CPU)
  end
  pending_io = nil
  if recording then
    local finished = recording
    local effect
    finished, effect = Recording.cancel(finished, frame, "connection_closed")
    local result = Recording.result(finished, wall_ms())
    recording = nil
    remember_recording_terminal(finished, result)
    STATE = "frozen"
    freeze_state = FreezeState.halt("record_window", false)
    freeze_start_ms = wall_ms()
    freeze_disc_ms = freeze_start_ms
    freeze_snapshot = nil
    emu.breakExecution()
  end
  if recording_reset then
    -- The system reset is already queued and has no safe public unqueue operation. Preserve the
    -- exact request until the native reset callback, then close it before the first post-reset tick.
    recording_reset.cancelled = true
  end
  restart_after_reply = nil
  if cancelled then pcall(emu.log, "[emucap] connection closed; cancelled unfinished requests and waiting to reconnect") end
end

-- ── 브레이크포인트 ───────────────────────────────────────────
-- 실행 주소. pc 필터·이벤트 기록에 쓴다. SNES=뱅크(k)*0x10000+pc, GG/GB=pc(뱅크 없음).
-- ARM(GBA)은 cpu.pc가 없고 PC가 r15이므로 폴백한다(없으면 이벤트 pc가 0으로 눕는다).
local function full_pc(st)
  local pc = st["cpu.pc"]
  if pc == nil then pc = st["cpu.r15"] end
  return (st["cpu.k"] or 0) * 65536 + (pc or 0)
end

-- hex 허용 숫자 파서(snapshot 스펙 문자열 내 주소용): 0x/$/10진.
local function snum(s)
  s = tostring(s):gsub("^%s*(.-)%s*$", "%1")
  if s:match("^%$") then return tonumber(s:sub(2), 16) end
  if s:match("^0[xX]") then return tonumber(s:sub(3), 16) end
  return tonumber(s)
end

local function parse_snapshot_specs(raw)
  if raw == nil then return nil end
  if type(raw) ~= "table" then return nil, "snapshot must be an array of memory_type:address:length strings" end
  if #raw > 64 then return nil, "snapshot count exceeds limit 64" end
  local specs, total = {}, 0
  for _, raw_spec in ipairs(raw) do
    local mt_name, addr_text, len_text = tostring(raw_spec):match("^%s*([^:]+):([^:]+):([^:]+)%s*$")
    if not mt_name then return nil, "invalid snapshot specification: " .. tostring(raw_spec) end
    local addr, len = snum(addr_text), snum(len_text)
    if addr == nil then return nil, "invalid snapshot address: " .. addr_text end
    if len == nil or len < 1 then return nil, "invalid snapshot length: " .. len_text end
    if len > READ_CAP then
      return nil, string.format("snapshot length %d exceeds limit %d", len, READ_CAP)
    end
    total = total + len
    if total > READ_CAP then return nil, "snapshot aggregate exceeds limit 131072 bytes" end
    local region, _, range_message = Memory.range(emu, SYS, mt_name, addr, len)
    if not region then return nil, range_message end
    specs[#specs + 1] = {
      mt = region.memory_type, mt_name = mt_name, addr = addr, len = len,
    }
  end
  return specs
end

local function capture_snapshot_specs(specs)
  if specs == nil then return nil end
  local snapshots = {}
  for _, spec in ipairs(specs) do
    local bytes = {}
    for offset = 0, spec.len - 1 do
      bytes[#bytes + 1] = string.format("%02x", emu.read(spec.addr + offset, spec.mt, false))
    end
    snapshots[#snapshots + 1] = {
      memory_type = spec.mt_name,
      address = spec.addr,
      hex = table.concat(bytes),
    }
  end
  return as_array(snapshots)
end

-- ROM 뱅크 태깅: pc가 페이징된 ROM 뱅크(GG/GB). SYS.bank_of 있는 시스템만, 없으면 nil(SNES는 뱅크가 pc
-- 안, NES 등 미해당). pc는 16비트 실행주소(full_pc가 GG/GB에선 cpu.pc로 축약이라 st["cpu.pc"] 사용).
-- 모든 breakpoint_hit 생성 사이트(record_hit + 인라인 nmi/irq/dma)가 공유해 동일 이벤트타입 내 균일 보장.
local function bank_for_pc(st, pc)
  pc = pc or st["cpu.pc"]
  if SYS.rom_bank_at then return SYS.rom_bank_at(pc) end
  if not SYS.read_banks then return nil end
  return SYS.bank_of(pc, SYS.read_banks(st))
end

local function record_hit(bp, addr, value, bus_addr, fetch_width)
  local selected = control and control:selects(bp)
  -- 핫 BP 플러드 가드: pause_on_hit=false BP가 이벤트 버퍼(EVENT_CAP)를 채운 뒤엔 매 히트마다 비싼
  -- emu.getState()를 부르지 않고 즉시 드롭한다. 프레임당 수천 번 실행되는 핫 주소에 exec/write BP를
  -- 걸면 getState 플러드가 emu 스레드를 stall시켜 소켓을 굶기고 연결이 끊기던 문제를 막는다. freeze BP는
  -- 첫 히트에서 STATE=frozen이 되어 스스로 멈추므로(더는 실행 안 함) 이 가드에서 제외한다.
  if not selected and #events >= EVENT_CAP and not bp.pause_on_hit then
    dropped = dropped + 1
    return
  end
  local st = emu.getState()
  local prefix = bp.target and bp.target.state_prefix
  local control_state = (prefix or fetch_width) and emu.getControlState(bp.target.native)
  local hit_pc = control_state and control_state.instructionPc or full_pc(st)
  -- ARM r15 leads the executing pipeline stage. The exec callback supplies the instruction address.
  if bp.kind == "exec" and bus_addr ~= nil then hit_pc = bus_addr end
  if bp.pc_min then                       -- pc 조건: 지정 pc 범위에서 일어난 접근만(노이즈 제거)
    local pc = hit_pc
    if pc < bp.pc_min or pc > bp.pc_max then return end
  end
  local ev = {
    type = "breakpoint_hit", breakpoint_id = bp.id, kind = bp.kind,
    address = addr, value = value or 0, pc = hit_pc, frame = frame,
    memory_type = bp.memory_type, cpu = bp.target and bp.target.id or "main",
  }
  -- write BP가 시스템 데이터 포트에 걸렸으면 목적지 주소를 이벤트에 라벨링(런타임 타일맵 추적: CPU의
  -- 소량 직접 포트 쓰기가 "어느 워드주소로 갔나"를 PC·값과 함께 답하게). 포트 의미는 ISA별이라
  -- SYS.port_semantics로 위임 — SNES만 $2118/$2122/$2104를 라벨하고, 없는 시스템(GG 등)은 평범한 메모리
  -- 접근이라 아무 것도 안 붙인다(SNES 하드코딩 누수 제거).
  if bp.kind == "write" and bp.memory_type == SYS.default_memtype and SYS.port_semantics then
    SYS.port_semantics(ev, addr, st)
  end
  -- 히트 순간 atomic 스냅샷: freeze 후 read 사이 워치독-회피 step(1) 드리프트(+데드맨)로 ZP 등
  -- 명령단위 상태가 호출마다 변해 "히트 순간"을 못 잡는다. 그래서 히트 시점에 레지스터(항상)와
  -- set_breakpoint의 snapshot 스펙(mt:addr:len) 메모리를 여기서 잡아 이벤트에 실어 보존 → 이후 드리프트 무관.
  -- 레지스터 세트는 ISA별이라 SYS.snapshot_regs로 위임(SNES=65816, GG=Z80). pc는 두 ISA 공통(full_pc가
  -- 뱅크 없는 Z80에선 cpu.pc로 축약).
  if prefix then
    ev.regs = {}
    for _, name in ipairs({"a", "x", "y", "sp", "ps", "pc", "cycle"}) do
      ev.regs[name] = st[prefix .. name]
    end
  else
    ev.regs = SYS.snapshot_regs(st)
    ev.bank = bank_for_pc(st, hit_pc)
  end
  ev.regs.pc = hit_pc
  if SYS.processor_clock and (bp.kind == "exec" or selected) then
    ev.processor_observation = SYS.processor_clock.observe(hit_pc, "cpu_callback", bp.target, control_state)
  end
  if SYS.execution_mapping and bp.kind == "exec" and bus_addr ~= nil then
    ev.execution_mapping = SYS.execution_mapping.resolve(bp.target, bus_addr)
  end
  if fetch_width then
    ev.fetch = {
      kind = SYS.cpu_type == "gba" and "pipeline_prefetch" or bp.kind,
      width_bytes = fetch_width, value = value, address = bus_addr,
      mapping = SYS.execution_mapping.resolve(bp.target, bus_addr),
      mapping_boundary = "debug_translation_after_read", pc_source = "latest_debugger_instruction",
    }
    ev.processor_observation = SYS.processor_clock.observe(hit_pc, "fetch_read", bp.target, control_state)
  end
  if bp.snapshot_specs then ev.snapshot = capture_snapshot_specs(bp.snapshot_specs) end
  if selected and control:collect(bp, ev) then return end
  queue_event(ev, bp.pause_on_hit)
  if bp.pause_on_hit then halt_for_debug_stop("breakpoint", bp.id, bp.target and bp.target.native) end
end

-- 레지스터 범위 break: 매 명령 exec 콜백에서 호출. 레지스터가 [lo,hi] 벗어나면 그 명령에서 freeze.
local function record_reg_hit(bp, pc, v)
  queue_event({
    type = "register_break", breakpoint_id = bp.id, register = bp.register,
    value = v, min = bp.min, max = bp.max, pc = pc, frame = frame,
  }, bp.pause_on_hit)
  if bp.pause_on_hit then halt_for_debug_stop("register_break", bp.id) end
end

-- Persistent registrations own every native ref, including partial installations.
do
local pending_breakpoint_refs = nil
local function add_breakpoint_memory_callback(callback, kind, lo, hi, cpu, memory_type)
  local ref = emu.addMemoryCallback(callback, kind, lo, hi, cpu, memory_type)
  pending_breakpoint_refs[#pending_breakpoint_refs + 1] = { ref = ref, kind = kind, lo = lo, hi = hi, cpu = cpu, memory_type = memory_type }
  return ref
end
local function add_breakpoint_event_callback(callback, kind)
  local ref = emu.addEventCallback(callback, kind)
  pending_breakpoint_refs[#pending_breakpoint_refs + 1] = { ref = ref, kind = kind, event = true }
  return ref
end
local function release_breakpoint_refs(bp)
  local remaining, first_error = {}, nil
  for _, item in ipairs(bp.owned_refs) do
    local ok, err
    if item.event then ok, err = pcall(emu.removeEventCallback, item.ref, item.kind)
    else ok, err = pcall(emu.removeMemoryCallback, item.ref, item.kind, item.lo, item.hi, item.cpu, item.memory_type) end
    if not ok then
      remaining[#remaining + 1] = item
      first_error = first_error or tostring(err)
    end
  end
  bp.owned_refs = remaining
  return #remaining == 0, first_error
end
local function breakpoint_instruction_budget(value, default, maximum)
  if value == nil then return default end
  if type(value) ~= "number" or value ~= value or value < 0 or value > maximum
      or value ~= math.floor(value) then
    return nil, "max_instructions must be an integer in 0.." .. tostring(maximum)
  end
  return math.max(1, value)
end
local function admit_breakpoint(p, install)
  local count = 0
  for _ in pairs(breakpoints) do count = count + 1 end
  if count >= 128 then return false, "bad_params", "breakpoint limit exceeded (128 retained registrations)" end
  if next_bp_id >= 9007199254740991 then
    return false, "bad_state", "breakpoint id space exhausted"
  end
  local id, refs = next_bp_id, {}
  pending_breakpoint_refs = refs
  local called, ok, result, message = pcall(install, p, id)
  pending_breakpoint_refs = nil
  if called and ok then
    breakpoints[id].owned_refs = refs
    next_bp_id = id + 1
    return true, result
  end
  local failed = { id = id, kind = p.kind or "reg", owned_refs = refs, registration_failed = true }
  local released, release_error = release_breakpoint_refs(failed)
  if not released then
    breakpoints[id] = failed
    next_bp_id = id + 1
    return false, "cleanup_failed", "breakpoint " .. tostring(id) .. " retains native callbacks: " .. release_error
  end
  breakpoints[id] = nil
  if not called then return false, "emulator_error", tostring(ok) end
  return false, result, message
end

-- 레지스터 범위 워치: full-range exec 콜백에서 매 명령 레지스터를 보고 [min,max] 벗어나면 break.
-- SP 폭주 등 레지스터 derail을 그 명령에서 잡는다. 매 명령 getState라 느리니 hunting 전용(끝나면 clear).
local function install_register_watch(p, id)
  local reg = "cpu." .. (p.register or "sp")
  local budget, budget_error = breakpoint_instruction_budget(p.max_instructions, WATCH_REG_BUDGET, 50000000)
  if not budget then return false, "bad_params", budget_error end
  local bp = {
    id = id, kind = "reg", register = p.register or "sp",
    min = p.min or 0, max = p.max or 0xffff, pause_on_hit = p.pause_on_hit,
    cbtype = emu.callbackType.exec, start = 0, end_ = EXEC_MAX,
    seen = 0, budget = budget,
  }
  bp.ref = add_breakpoint_memory_callback(function(addr, value)
    -- 큐가 가득 차도 명령 예산을 소비하고 만료 시 native 콜백과 등록 슬롯을 함께 해제한다.
    bp.seen = bp.seen + 1
    if bp.seen > bp.budget then
      local released = release_breakpoint_refs(bp)
      if not released then return end
      breakpoints[id] = nil
      if #events < EVENT_CAP then
        events[#events + 1] = { type = "watch_disarmed", breakpoint_id = id, register = bp.register,
          reason = "instruction_budget", instructions = bp.budget, frame = frame }
      else dropped = dropped + 1 end
      return
    end
    if #events >= EVENT_CAP and not bp.pause_on_hit then dropped = dropped + 1; return end
    local v = emu.getState()[reg]
    if v and (v < bp.min or v > bp.max) then record_reg_hit(bp, addr, v) end
  end, bp.cbtype, bp.start, bp.end_, CPU)
  breakpoints[id] = bp
  return true, { id = id, max_instructions = budget }
end

-- 비트 AND(순수 산술 — Lua 버전 무관). value_mask는 최대 32비트.
local function band(a, b)
  local r, bit = 0, 1
  while a > 0 and b > 0 do
    if a % 2 == 1 and b % 2 == 1 then r = r + bit end
    a = math.floor(a / 2); b = math.floor(b / 2); bit = bit * 2
  end
  return r
end

-- 값-조건 BP가 비교할 접근 값(little-endian). value_len=1이면 콜백이 준 접근 바이트(read=읽힌 값,
-- write=쓰일 값)를 그대로 쓴다. value_len>1일 때:
--   • write BP: write 콜백은 pre-write·per-byte라 emu.read(addr+i)는 아직 안 쓰인 옛 바이트를 준다 →
--     상위바이트를 메모리에서 읽으면 stale 값으로 재구성돼 미스/오발화한다. 대신 실제로 쓰이는 바이트를
--     각 per-byte write 콜백의 value로 누적해 재구성한다(폭 전체를 콜백에 등록해야 상위 바이트 콜백이
--     닿는다 — set_breakpoint의 mirror 폭 확장 참조). 폭 전체가 관측되기 전엔 nil(미결정)을 돌려 on_access가
--     hit를 미룬다. burst 정체성: 각 write는 진행 중 burst의 기대 다음 오프셋(wnext)이어야 이어 붙고,
--     아니면(비연속·역순·저바이트 재시작) burst를 버린다 — 시간적으로 무관한 산발 write가 슬롯을 채워
--     존재한 적 없는 값을 재구성하는 오발화를 막는다. 그래서 폭 전체가 '한 store로 연속' 쓰였을 때만 매치한다.
--     가정: 타깃 CPU(65816·Z80·ARM)는 워드 store를 저바이트부터(little-endian, low→high) 쓴다. 저바이트를
--     나중에 쓰는 store(예 GB PUSH의 high→low)는 재구성되지 않아 값-BP가 발화하지 않는다(오발화보다 미발화 선택).
--   • read BP: 상위바이트는 이미 메모리에 있으므로(비파괴 read) addr+i를 little-endian으로 읽는다.
local function access_value(bp, addr, value)
  local len = bp.value_len or 1
  if len <= 1 then return value end
  if bp.kind == "write" and not bp.is_vram_recon then
    local off = addr - bp.start
    -- 뱅크 미러($80) 콜백은 절대주소(예 0x802118)로 발화하므로 bp.start 기준 span으로
    -- 되돌린다 — 안 그러면 off가 0x800000+가 되어 폭>1 write 누적이 영영 완결되지 않는다. 미러는 +0x800000.
    if off >= 0x800000 then off = off - 0x800000 end
    if off < 0 or off >= len then return nil end
    local buf = bp.wbytes
    if off == 0 then
      buf = { [0] = value }; bp.wbytes = buf; bp.wnext = 1                -- 저바이트 → 새 burst 시작
    elseif buf ~= nil and off == bp.wnext then
      buf[off] = value; bp.wnext = off + 1                               -- 기대 다음 오프셋 → 이어 붙임
    else
      bp.wbytes = nil; bp.wnext = nil; return nil                        -- 비연속·역순 → burst 폐기, 판정 보류
    end
    if bp.wnext < len then return nil end                                -- 폭 미완결 → 판정 보류
    local v = 0
    for i = 0, len - 1 do v = v + buf[i] * (256 ^ i) end
    bp.wbytes = nil; bp.wnext = nil                                      -- 소비 완료 → 다음 burst용 리셋
    return v
  end
  -- read(및 vram_recon value_len>1 폴백): 상위바이트 읽기용 memory_type. 버스주소로 변환한 BP는 addr이
  -- 버스주소이므로 RAM-상대 memory_type(예 smsWorkRam)으로 addr+i를 읽으면 범위 밖을 읽는다 — 버스 memtype으로.
  local mt = (bp.bus_translated and emu.memType[SYS.default_memtype])
    or emu.memType[bp.memory_type] or emu.memType[SYS.default_memtype]
  local v = value
  for i = 1, len - 1 do
    v = v + emu.read(addr + i, mt, false) * (256 ^ i)
  end
  return v
end

-- DMA 채널 스냅샷: MDMAEN($420B) 비트로 활성 채널의 src/dest/size/mode를 get_state에서 읽는다.
-- DMA/HDMA는 CPU를 우회해 read/write BP가 못 잡으므로(NMI/VBlank 그래픽 전송), 이걸로 "무엇이
-- 어디로 전송됐나"를 포착한다. MDMAEN write는 CPU 명령(STA $420B)이라 write 콜백으로 잡힌다.
local function dma_snapshot(st, mdmaen)
  local chans = {}
  for ch = 0, 7 do
    if band(mdmaen, 2 ^ ch) ~= 0 then
      local pfx = "dmaController.channel[" .. ch .. "]."
      local dest = st[pfx .. "destAddress"]
      local c = {
        channel = ch,
        src = (st[pfx .. "srcBank"] or 0) * 65536 + (st[pfx .. "srcAddress"] or 0),
        dest = dest,     -- B-bus 레지스터 하위($21xx): 0x18/0x19=VRAM, 0x22=CGRAM, 0x04=OAM
        size = st[pfx .. "transferSize"],   -- 바이트(0이면 0x10000)
        mode = st[pfx .. "transferMode"],
      }
      -- write BP는 DMA가 "어디로" 썼는지 못 잡는다. B-bus 목적지별 PPU 목적지 주소를 함께 캡처
      -- (트리거 시점의 주소 = 전송 시작 주소). 이걸로 "CHR이 VRAM $7000에 들어갔나" 같은 질의가 가능.
      if dest == 0x18 or dest == 0x19 then c.vram_addr = st["ppu.vramAddress"]      -- VRAM 워드주소(CHR/타일맵)
      elseif dest == 0x22 then c.cgram_addr = st["ppu.cgramAddress"]                 -- CGRAM(팔레트)
      elseif dest == 0x04 then c.oam_addr = st["ppu.oamRamAddress"] end              -- OAM
      chans[#chans + 1] = c
    end
  end
  return chans
end

-- VRAM write BP 재구성: memtype이 CPU 버스에 없어(SMS/GG VDP는 데이터포트 OUT) Mesen memory 콜백이 못 잡는
-- 시스템에서, full-range exec 콜백으로 데이터포트 write를 감지해 VRAM 주소 BP를 지원한다. 감지·주소는
-- SYS.vram_write_target(pc,opcode)가 준다(ISA별). per-instruction이라 watch_register처럼 budget으로 자동해제한다
-- (hunting 전용 — 끝나면 clear). pause_on_hit면 히트에서 freeze. value 필터(value_len=1)는 데이터바이트에 적용.
local function setup_vram_recon_bp(bp, budget)
  bp.is_vram_recon = true
  bp.cbtype = emu.callbackType.exec
  bp.recon_lo, bp.recon_hi = 0, EXEC_MAX
  bp.seen, bp.budget = 0, budget
  bp.ref = add_breakpoint_memory_callback(function(pc, opcode)
    -- 실제 정지 중에는 per-instruction 콜백을 무시해 예산을 태우지 않는다. Exact step은 STATE를
    -- frozen으로 유지한 채 guest를 진행하므로 예외이며, 그 transaction 안에서도 BP가 발화해야 한다.
    if STATE == "frozen" and not Step.active(step_operation) then return end
    bp.seen = bp.seen + 1
    if bp.seen > bp.budget then            -- 예산 초과: 자동해제(무기한 per-instruction으로 emu 스레드 굶김 방지)
      local released = release_breakpoint_refs(bp)
      if not released then return end
      breakpoints[bp.id] = nil
      if #events < EVENT_CAP then
        events[#events + 1] = { type = "watch_disarmed", breakpoint_id = bp.id, kind = "write",
          reason = "instruction_budget", instructions = bp.budget, frame = frame }
      else dropped = dropped + 1 end
      return
    end
    if #events >= EVENT_CAP and not bp.pause_on_hit then dropped = dropped + 1; return end
    local va, data = SYS.vram_write_target(pc, opcode)
    if va and va >= bp.start and va <= bp.end_ then
      if bp.has_value then
        local v = access_value(bp, va, data)
        if band(v, bp.value_mask) ~= band(bp.value, bp.value_mask) then return end
      end
      record_hit(bp, va, data)
    end
  end, bp.cbtype, bp.recon_lo, bp.recon_hi, CPU)
end

local function install_breakpoint(p, id)
  -- auto_savestate: BP 히트는 read/write/이벤트(nmi·irq·dma) 콜백 안에서
  -- 일어나는데 emu.createSavestate는 exec 콜백 컨텍스트 전용이고 이벤트·codeBreak 컨텍스트에선
  -- 실패하므로 히트 순간 세이브스테이트를 원자적으로 못 뜬다. 조용히 받아 no-op하면
  -- 호출자가 상태가 캡처된 줄 오인하므로 명시적으로 거부한다. 히트 순간 원자 캡처는 `snapshot` 스펙
  -- (record_hit이 read로 이벤트에 담음). 전체 세이브스테이트는 실행 중 `save_state`로 만들 수 있지만
  -- breakpoint 히트 시점과 원자적이지 않다.
  if p.auto_savestate then
    return false, "unsupported",
      "auto_savestate is unavailable on breakpoint hits because createSavestate is valid only in an exec callback. "
      .. "Use snapshot specs for atomic hit-time capture; save_state while running is not atomic with the hit."
  end
  if p.kind == "snes_wram_transfer_write" then
    if not SYS.wram_transfer_supported then return false, "unsupported", "WRAM transfer observation requires the updated native host" end
    if p.memory_type ~= "snesWorkRam" then return false, "bad_params", "WRAM transfer breakpoints use snesWorkRam offsets" end
    local lo, hi = p.start or 0, p["end"] or p.start or 0
    local region, kind, message = Memory.range(emu, SYS, p.memory_type, lo, hi - lo + 1)
    if not region then return false, kind, message end
    if hi < lo then return false, "bad_params", "breakpoint end must be greater than or equal to start" end
    if p.value_len ~= nil and p.value_len ~= 1 then
      return false, "unsupported", "WRAM transfer events observe one committed byte"
    end
    local specs, err = parse_snapshot_specs(p.snapshot)
    if err then return false, "bad_params", err end
    local bp = {id=id, kind=p.kind, memory_type=p.memory_type, start=lo, end_=hi,
      pause_on_hit=p.pause_on_hit, snapshot_specs=specs}
    add_breakpoint_event_callback(function()
      local native = emu.getSnesObservationEvent()
      if native.destination < lo or native.destination > hi then return end
      if p.value ~= nil and band(native.value, p.value_mask or 0xff) ~= band(p.value, p.value_mask or 0xff) then return end
      if p.pc_min and (native.pc < p.pc_min or native.pc > p.pc_max) then return end
      if #events >= EVENT_CAP and not bp.pause_on_hit then dropped=dropped+1; return end
      local event = {type="device_event", kind=bp.kind, breakpoint_id=id,
        memory_type=bp.memory_type, address=native.destination, value=native.value,
        bus_address=native.address, channel=native.channel, hdma=native.hdma,
        direction_to_bus_a=native.address ~= 0x2180,
        phase="after_write", clock={domain="snes_master",value=native.masterClock},
        frame=native.frame, pc=native.pc}
      if specs then event.snapshot=capture_snapshot_specs(specs) end
      queue_event(event, bp.pause_on_hit)
      if bp.pause_on_hit then halt_for_debug_stop(bp.kind,id) end
    end, emu.eventType.snesWramTransferWrite)
    breakpoints[id]=bp
    return true, {id=id}
  end
  if p.kind == "snes_obj_eval_start" or p.kind == "snes_obj_handoff" then
    if not HAS_SNES_PPU_OBJ_EVENTS then
      return false, "unsupported", "SNES OBJ boundary events require host feature snes_ppu_obj_events"
    end
    local start_scanline, end_scanline = snum(p.start), snum(p["end"])
    if start_scanline == nil or end_scanline == nil
        or start_scanline < 0 or end_scanline < start_scanline
        or start_scanline ~= math.floor(start_scanline) or end_scanline ~= math.floor(end_scanline)
        or end_scanline > 0xFFFF then
      return false, "bad_params", "SNES OBJ event start/end must be ascending integer scanlines in 0..65535"
    end
    local snapshot_specs, snapshot_error = parse_snapshot_specs(p.snapshot)
    if snapshot_error then return false, "bad_params", snapshot_error end
    local is_start = p.kind == "snes_obj_eval_start"
    local event_type = is_start and emu.eventType.snesPpuObjEvaluationStart
      or emu.eventType.snesPpuObjScanlineHandoff
    local bp = {
      id = id,
      kind = p.kind,
      is_event = true,
      evtype = event_type,
      start = start_scanline,
      end_ = end_scanline,
      pause_on_hit = p.pause_on_hit,
      snapshot_specs = snapshot_specs,
    }
    bp.ref = add_breakpoint_event_callback(function()
      local state = emu.getState()
      local scanline = state["ppu.scanline"]
      if scanline == nil or scanline < bp.start or scanline > bp.end_ then return end
      if #events >= EVENT_CAP and not bp.pause_on_hit then dropped = dropped + 1; return end
      local event = {
        type = "device_event",
        breakpoint_id = id,
        kind = bp.kind,
        device = "snes_ppu_obj",
        ppu = {
          frame = state["ppu.frameCount"],
          scanline = scanline,
          dot = state["ppu.cycle"],
          hclock = state["ppu.hClock"],
          master_clock = emu.getMasterClock(),
        },
        forced_blank = state["ppu.forcedBlank"] or false,
      }
      if bp.snapshot_specs then event.snapshot = capture_snapshot_specs(bp.snapshot_specs) end
      queue_event(event, bp.pause_on_hit)
      if bp.pause_on_hit then halt_for_debug_stop(bp.kind, id) end
    end, event_type)
    breakpoints[id] = bp
    return true, { id = id, mechanism = "snes_ppu_obj_event" }
  end
  -- NMI/IRQ: 메모리 접근이 아니라 이벤트(인터럽트 진입). exec BP가 못 잡는 NMI/VBlank 컨텍스트를
  -- 그 진입에서 freeze해 핸들러 상태를 검사·step하게 한다.
  if p.kind == "nmi" or p.kind == "irq" then
    local evtype = (p.kind == "nmi") and emu.eventType.nmi or emu.eventType.irq
    local bp = { id = id, kind = p.kind, is_event = true, evtype = evtype, pause_on_hit = p.pause_on_hit }
    bp.ref = add_breakpoint_event_callback(function()
      -- 플러드 가드: 스캔라인 IRQ는 프레임당 ~224회다. 버퍼가 차고 비-pausing이면 비싼 getState
      -- 전에 즉시 드롭. pausing BP는 첫 히트에서 freeze해 스스로 멈추므로 예외.
      if #events >= EVENT_CAP and not bp.pause_on_hit then dropped = dropped + 1; return end
      local st = emu.getState()
      queue_event({ type = "breakpoint_hit", breakpoint_id = id, kind = p.kind,
        address = 0, value = 0, pc = full_pc(st), bank = bank_for_pc(st), frame = frame },
        bp.pause_on_hit)
      if bp.pause_on_hit then halt_for_debug_stop(p.kind, id) end
    end, evtype)
    breakpoints[id] = bp
    return true, { id = id }
  end
  -- DMA: MDMAEN($420B, 또는 start로 지정) write 시 채널 스냅샷을 dma 이벤트로. 매 프레임 발생이라
  -- 기본은 freeze 안 함(pause_on_hit=true면 freeze). poll_events로 "이번 프레임 DMA"를 드레인.
  if p.kind == "dma" then
    -- 사전 조건: dma BP는 SNES MDMAEN($420B) 컨트롤러 전용이다. 그런 DMA가 없는 시스템(GG/Z80 등)은
    -- unsupported를 낸다(break_on_reset의 `if not SYS.reset_vector` 패턴 — garbage 대신 명시적 에러).
    if not SYS.dma_supported then return false, "unsupported", "dma breakpoints not supported for " .. SYS.system end
    -- $420B(MDMAEN)는 banks $00-$3F·$80-$BF에 미러된다. 게임이 어느 뱅크에서 STA $420B 하든 잡으려면
    -- 미러를 등록해야 한다(Mesen 메모리 콜백은 뱅크별 절대주소 — bank $00 등록은 bank $80 접근을 못 잡음).
    -- 기본은 슬로우($00:420B)·패스트($80:420B) 뱅크 둘. p.start로 특정 뱅크 미러만 지정 가능.
    -- start=$420B(기본 주소) 또는 미지정/0이면 슬로우($00)·패스트($80) 뱅크 미러 둘 다 자동 등록.
    -- 특정 뱅크 미러만 원하면 그 절대주소(예 $80:420B=0x80420B)를 start로.
    local regs = (p.start == nil or p.start == 0 or p.start == 0x420B) and { 0x420B, 0x80420B } or { p.start }
    local bp = { id = id, kind = "dma", is_dma = true, cbtype = emu.callbackType.write,
                 dma_refs = {}, pause_on_hit = p.pause_on_hit }
    -- 플러드 필터(선택, dma kind에서 value/pc 필드 재활용): value=dest(B-bus low: 0x18/0x19 VRAM,
    -- 0x04 OAM, 0x22 CGRAM)만, pc_min/pc_max=VRAM vram_addr 범위. 관심 채널 없으면 이벤트 자체를 스킵 →
    -- 매프레임 OAM 같은 잡음에 1회성 폰트 DMA가 묻히지 않게.
    local dest_filter, vmin, vmax = p.value, p.pc_min, p.pc_max
    local has_filter = (dest_filter ~= nil) or (vmin ~= nil) or (vmax ~= nil)
    local function on_dma(addr, value)
      -- 플러드 가드: DMA write는 프레임마다 발생한다. 버퍼가 차고 비-pausing이면 dma_snapshot의
      -- getState 전에 즉시 드롭.
      if #events >= EVENT_CAP and not bp.pause_on_hit then dropped = dropped + 1; return end
      local st = emu.getState()          -- 히트당 1회: dma_snapshot과 pc 라벨이 같은 스냅샷을 공유(중복 getState 제거).
      local chans = dma_snapshot(st, value)
      if has_filter then
        local kept = {}
        for _, c in ipairs(chans) do
          local ok = true
          if dest_filter ~= nil and c.dest ~= dest_filter then ok = false end
          if ok and (vmin ~= nil or vmax ~= nil) then
            local va = c.vram_addr
            if va == nil then ok = false
            elseif vmin ~= nil and va < vmin then ok = false
            elseif vmax ~= nil and va > vmax then ok = false end
          end
          if ok then kept[#kept + 1] = c end
        end
        if #kept == 0 then return end          -- 관심 채널 없음 → 스킵(플러드 제거)
        chans = kept
      end
      queue_event({ type = "dma", breakpoint_id = id, address = addr, mdmaen = value,
        channels = as_array(chans), pc = full_pc(st), bank = bank_for_pc(st), frame = frame },
        bp.pause_on_hit)
      if bp.pause_on_hit then halt_for_debug_stop("dma", id) end
    end
    for _, reg in ipairs(regs) do
      bp.dma_refs[#bp.dma_refs + 1] = { ref = add_breakpoint_memory_callback(on_dma, bp.cbtype, reg, reg, CPU), reg = reg }
    end
    breakpoints[id] = bp
    return true, { id = id }
  end
  if p.kind == "opcodeFetch" or p.kind == "operandFetch" then
    return false, "bad_params", "use an advertised breakpoint kind"
  end
  local fetch_kind = p.kind == "opcode_fetch" or p.kind == "operand_fetch"
  local cbtype = emu.callbackType[p.kind]
  if fetch_kind then
    if not SYS.processor_clock or not SYS.execution_mapping or not emu.callbackType.opcodeFetch then
      return false, "unsupported", "native fetch observation requires the updated Mesen host"
    end
    if p.kind == "operand_fetch" and SYS.cpu_type == "gba" then
      return false, "unsupported", "GBA fetches whole ARM/Thumb pipeline words"
    end
    if p.value ~= nil or p.value_mask ~= nil or p.value_len ~= nil then
      return false, "bad_params", "fetch breakpoints use native transfer widths and address selection"
    end
    cbtype = p.kind == "opcode_fetch" and emu.callbackType.opcodeFetch or emu.callbackType.operandFetch
  end
  if not cbtype then
    return false, "bad_params", "unsupported breakpoint kind: " .. tostring(p.kind)
  end
  local bp_start, bp_end = p.start or 0, p["end"] or p.start or 0
  if bp_end < bp_start then
    return false, "bad_params", "breakpoint end must be greater than or equal to start"
  end
  local has_value = (p.value ~= nil) and (p.kind ~= "exec")
  local value_len = math.max(1, math.min(4, p.value_len or 1))
  local value_tail = has_value and value_len - 1 or 0
  local bp_region, range_kind, range_message = Memory.range(
    emu, SYS, p.memory_type, bp_start, bp_end - bp_start + 1 + value_tail)
  if not bp_region then return false, range_kind, range_message end
  local unavailable = SYS.bp_unavailable_regions and SYS.bp_unavailable_regions[p.memory_type]
  if unavailable then return false, "unsupported", unavailable end
  -- 값-조건: read/write BP에서 접근 값이 (value & value_mask)와 같을 때만 발화.
  -- exec BP엔 접근 값 개념이 없어 무시. value 미지정이면 종전대로 모든 접근에 발화.
  local bp = {
    id = id, kind = p.kind, memory_type = p.memory_type,
    pause_on_hit = p.pause_on_hit,
    start = bp_start, end_ = bp_end,
    cbtype = cbtype, pc_min = p.pc_min, pc_max = p.pc_max,   -- pc 조건(선택)
    has_value = has_value, value = p.value or 0,
    value_mask = p.value_mask or 0xFFFFFFFF, value_len = value_len,
  }
  local target, target_error = CpuTargets:memory(bp.memory_type)
  if not target then return false, "unsupported", target_error end
  bp.target = target
  if fetch_kind and bp.memory_type ~= target.memory_type then
    return false, "bad_params", "fetch observation requires a CPU bus memory view"
  end
  if not target.default then bp.callback_memory_type = bp_region.memory_type end
  -- A region other than the CPU bus view is matched by its own offset at every bus address
  -- that reaches it, unless a bus-window or reconstruction route below owns that region.
  -- Physical callbacks also carry the bus alias used by the CPU.
  local access_kind = p.kind == "read" or p.kind == "write"
  local routed = access_kind and ((SYS.bp_bus_base and SYS.bp_bus_base[bp.memory_type])
    or (SYS.non_bus_write_memtypes and SYS.non_bus_write_memtypes[bp.memory_type]))
  if not routed and bp_region.memory_type ~= emu.memType[target.memory_type] then
    if type(emu.convertAddress) ~= "function" then
      return false, "unsupported", "physical memory breakpoints require native address conversion"
    end
    bp.callback_memory_type = bp_region.memory_type
    bp.physical = true
  end
  -- Legacy bus-window routes remain for systems using reconstructed observations.
  if (p.kind == "read" or p.kind == "write") and SYS.bp_bus_base then
    local base = SYS.bp_bus_base[bp.memory_type]
    -- 변환하면 콜백 addr이 버스주소가 된다. value_len>1의 상위바이트를 읽을 때 RAM-상대 memory_type이
    -- 아니라 버스 memtype으로 읽어야 하므로 표시해 둔다(access_value 참조).
    if base then
      -- 뱅크된 memtype(GB CGB VRAM/WRAM/카트RAM)은 뱅크당 고정 버스 window(예 0x2000)만 CPU 버스에 보인다 —
      -- 그 밖 offset은 안정된 버스주소가 없다(gbVideoRam:0x2000 → base+off=0xA000=카트RAM에 오발화). base+offset을
      -- 조용히 걸면 무관 메모리에 걸리므로, bp_bus_window 지정 시 window 밖 offset은 명확히 거부한다(read_memory는 여전히 offset으로 됨).
      local window = SYS.bp_bus_window and SYS.bp_bus_window[bp.memory_type]
      if window and bp.end_ + value_tail >= window then
        return false, "bad_params", string.format(
          "%s BP offset 0x%X is outside its CPU-bus window (0x%X); banked regions have no stable BP address outside that window. "
            .. "Use an offset within the window or a CPU-bus memory type.",
          bp.memory_type, bp.end_, window)
      end
      bp.start = bp.start + base; bp.end_ = bp.end_ + base; bp.bus_translated = true
    end
  end
  -- snapshot: 히트 순간 atomic 캡처할 메모리 스펙 리스트("mt:addr:len", addr는 0x/$/10진). record_hit이
  -- 레지스터(항상)와 함께 이벤트에 싣는다 → 워치독 드리프트/데드맨 무관하게 히트 순간 보존.
  local snapshot_specs, snapshot_error = parse_snapshot_specs(p.snapshot)
  if snapshot_error then return false, "bad_params", snapshot_error end
  bp.snapshot_specs = snapshot_specs
  -- non-CPU-버스 memtype 라우팅: VDP VRAM/CRAM 등은 CPU 버스에 없어 Mesen memory
  -- 콜백이 절대 안 잡는다(실측). SYS.non_bus_write_memtypes로 (a) 재구성 경로 또는 (b) 에러로 보낸다 —
  -- 조용히 ROM 주소에 걸려 영영 미발동하는 것을 막는다. 선언 안 한 시스템(SNES 등)은 종전 CPU-버스 경로 그대로.
  if (p.kind == "write" or p.kind == "read") and SYS.non_bus_write_memtypes then
    local disp = SYS.non_bus_write_memtypes[bp.memory_type]
    if disp == "vram_recon" then
      if p.kind ~= "write" then
        return false, "unsupported", bp.memory_type .. " read BP reconstruction is unavailable; only write reconstruction is implemented"
      end
      local budget, budget_error = breakpoint_instruction_budget(p.max_instructions, VRAM_RECON_BUDGET, VRAM_RECON_BUDGET)
      if not budget then return false, "bad_params", budget_error end
      setup_vram_recon_bp(bp, budget)
      breakpoints[id] = bp
      return true, { id = id, mechanism = "vdp_write_reconstruction", max_instructions = budget }
    elseif disp then
      return false, "unsupported", bp.memory_type
        .. " is not on the CPU bus and cannot be observed by a memory " .. p.kind .. " breakpoint; reconstruction is unavailable"
    end
  end
  local function on_access(addr, value, detail)
    local bus_addr = addr
    -- Fetch callbacks always use the bus view and carry the fetch width.
    if fetch_kind then record_hit(bp, addr, value, bus_addr, detail); return end
    -- DSP sample/echo traffic shares Mesen's SPC callback dispatcher. A CPU
    -- breakpoint reports CPU accesses; DSP transfer observation is a separate domain.
    if bp.target.state_prefix and emu.getControlState(bp.target.native).dspAccess then return end
    if bp.physical then
      if detail ~= nil then
        -- The native dispatcher already matched addr in the requested region.
        bus_addr = detail
      else
        -- Older two-argument callbacks supplied only the bus address.
        local physical = emu.convertAddress(addr, emu.memType[bp.target.memory_type], bp.target.native)
        if not physical or physical.memType ~= bp.callback_memory_type then return end
        addr = physical.address
      end
    end
    if bp.has_value then
      local v = access_value(bp, addr, value)
      if v == nil then return end                                                -- 폭>1 write burst 미완결 → 판정 보류
      if band(v, bp.value_mask) ~= band(bp.value, bp.value_mask) then return end  -- 값 불일치 → 무시
      if bp.value_len > 1 then
        -- 폭>1: 히트 주소·값을 개별 바이트가 아니라 베이스 주소와 재구성한 전체 값으로 보고한다.
        -- write=완결 콜백은 상위 바이트라 베이스는 등록 저주소(bp.start), read=접근 저바이트 주소(addr).
        record_hit(bp, (bp.kind == "write") and bp.start or addr, v); return
      end
    end
    record_hit(bp, addr, value, bus_addr)
  end
  -- 뱅크 미러 자동등록: snesMemory의 system 레지스터/IO 영역($2000-$7FFF: PPU/CPU 레지스터)을 뱅크 없이
  -- ($2117 등) 준 단일 주소면, 게임이 어느 뱅크($00 슬로우/$80 패스트)에서 접근하든 잡게 $00·$80 미러를
  -- 둘 다 등록한다(Mesen 콜백은 뱅크별 절대주소 — bank $00만 걸면 bank $80 실행 게임의 $2117 등을 놓침
  -- ). 범위 BP·뱅크 명시 주소($XX0000+)·LowRAM($0000-$1FFF, snesWorkRam 권장)은 그대로.
  --
  -- 폭 확장과 뱅크 미러는 직교한다: 폭>1 write 값-BP는 len 연속 바이트가 각각 per-byte write 콜백으로
  -- 오므로 상위 바이트 콜백까지 닿게 폭 전체(span)를 등록해야 한다(안 그러면 저바이트만 트리거돼
  -- access_value 누적이 영영 완결 안 됨 → 값-BP 미발화). $2000-$7FFF의 폭>1 write 값-BP는 상위 바이트
  -- 주소'와' 그 뱅크 미러가 둘 다 필요하므로 두 조건을 함께 적용한다 — span을 먼저 구해 각 미러가 폭 전체를 덮게.
  local span = bp.end_
  if p.kind == "write" and bp.has_value and bp.value_len > 1 and bp.start == bp.end_ then
    span = bp.start + bp.value_len - 1
  end
  local mirrors = { { bp.start, span } }
  if SYS.bank_mirror and (p.kind == "read" or p.kind == "write") and p.memory_type == SYS.default_memtype
     and bp.start == bp.end_ and bp.start >= 0x2000 and bp.start < 0x8000 then
    mirrors = { { bp.start, span }, { bp.start + 0x800000, span + 0x800000 } }
  end
  bp.mirror_refs = {}
  for _, m in ipairs(mirrors) do
    bp.mirror_refs[#bp.mirror_refs + 1] =
      { ref = add_breakpoint_memory_callback(on_access, cbtype, m[1], m[2], bp.target.native, bp.callback_memory_type), lo = m[1], hi = m[2] }
  end
  breakpoints[id] = bp
  return true, { id = id }
end

function handlers.watch_register(p)
  return admit_breakpoint(p, install_register_watch)
end

function handlers.set_breakpoint(p)
  return admit_breakpoint(p, install_breakpoint)
end

function handlers.clear_breakpoint(p)
  local bp = breakpoints[p.id]
  if not bp then return false, "not_found", "breakpoint not found" end
  local released, err = release_breakpoint_refs(bp)
  if not released then return false, "cleanup_failed", tostring(err) end
  breakpoints[p.id] = nil
  return true, { cleared = p.id }
end

function handlers.list_breakpoints()
  local out = {}
  for _, bp in pairs(breakpoints) do
    out[#out + 1] = {
      id = bp.id, kind = bp.kind, memory_type = bp.memory_type,
      registration_failed = bp.registration_failed,
      start = bp.start, ["end"] = bp.end_,
      register = bp.register, min = bp.min, max = bp.max,   -- reg 워치(watch_register)
      pc_min = bp.pc_min, pc_max = bp.pc_max,            -- pc 조건
      pause_on_hit = bp.pause_on_hit,
    }
  end
  return true, { breakpoints = as_array(out) }
end

function handlers.clear_all_breakpoints()
  local n, first_error = 0, nil
  for id in pairs(breakpoints) do
    local ok, kind, message = handlers.clear_breakpoint({ id = id })
    if ok then n = n + 1 else first_error = first_error or message or kind end
  end
  if first_error then return false, "cleanup_failed", first_error end
  return true, { cleared = n }
end

end -- persistent breakpoint registration scope

function handlers.poll_events()
  local out = { events = as_array(events), dropped = dropped }
  events = {}; dropped = 0
  return true, out
end

-- break_on_reset: 게임이 리셋 핸들러를 실행하면(워치독 리셋·하드 크래시→리셋) freeze. 리셋벡터
-- $00:FFFC에서 핸들러 주소를 읽어 그 지점에 exec BP. (SNES엔 invalid opcode가 없고 SP wrap은 watch_register.)
function handlers.break_on_reset(p)
  if not SYS.reset_vector then return false, "unsupported", "break_on_reset not supported for " .. SYS.system end
  local on = p.enabled and true or false
  if on and not reset_bp then
    local handler = emu.read16(SYS.reset_vector, emu.memType[SYS.default_memtype], false)  -- 리셋벡터
    reset_bp = { handler = handler }
    reset_bp.ref = emu.addMemoryCallback(function(addr, value)
      queue_event({ type = "crash", reason = "reset_vector", pc = addr, frame = frame }, true)
      halt_for_debug_stop("crash", 0)
    end, emu.callbackType.exec, handler, handler, CPU)
    return true, { watching = true, handler = handler }
  elseif not on and reset_bp then
    emu.removeMemoryCallback(reset_bp.ref, emu.callbackType.exec, reset_bp.handler, reset_bp.handler, CPU)
    reset_bp = nil
    return true, { watching = false }
  end
  return true, { watching = reset_bp ~= nil, handler = reset_bp and reset_bp.handler }
end

-- ── 실행추적 (콜스택 + 트레이스) ─────────────────────────────
-- 매 명령 exec 콜백. value가 opcode 바이트(exec 콜백). 링버퍼 기록 + JSR/JSL/RTS/RTL/RTI로 콜스택 갱신.
-- 현재 SP보다 위로 올라간(=리턴된) 프레임을 정리. JMP로 리턴하는 코드(RTS 없음)도 잡는다.
-- 프레임.sp는 호출 직전 SP. 리턴하면 SP가 그 값 이상으로 회복되므로, sp >= frame.sp면 pop.
local function reconcile_callstack(sp)
  while #callstack > 0 and sp >= callstack[#callstack].sp do
    table.remove(callstack)
  end
end

local function trace_cb(addr, value)
  local op = value
  if type(op) ~= "number" then op = emu.read(addr, emu.memType[SYS.default_memtype], false) end
  -- 뱅크 섀도 refresh: dirty일 때만(매퍼 write 후 다음 명령 = write 반영 후). 링 엔트리 태그보다 먼저여야
  -- 스위치 직후 첫 명령이 옛 뱅크로 안 틀린다. cur_banks nil(비-뱅크 시스템)이면 bank=nil, getState 없음.
  if banks_dirty then banks_dirty = false; cur_banks = SYS.read_banks(emu.getState()) end
  local bank
  if SYS.rom_bank_at then bank = SYS.rom_bank_at(addr)
  elseif cur_banks then bank = SYS.bank_of(addr, cur_banks) end
  trace_ring[(trace_idx % TRACE_CAP) + 1] = { pc = addr, op = op, bank = bank }
  trace_idx = trace_idx + 1
  -- 콜스택 shadow-track은 op_is_call/op_is_return이 있는 ISA만 갱신한다(GBA엔 없어 트레이스 링만 채운다).
  if not HAS_SHADOW_CALLSTACK then return end
  -- 지연 prompt-pop: 직전 명령이 return류였다 → 이제 그 return이 실행돼 SP가 (taken이면) 올라와 있다.
  -- 복원된 SP로 reconcile: 미성립 조건부 RET는 SP 불변이라 pop 안 되고, taken이면 호출자가 아직 push하기 전
  -- 리턴 지점에서 pop돼 masking을 막고, 인터럽트 리턴은 유저 프레임보다 낮은 SP라 유저 프레임을 안 건드린다.
  if pending_ret_check then
    pending_ret_check = false
    reconcile_callstack(emu.getState()["cpu.sp"])
  end
  if SYS.op_is_call(op) then                            -- 호출 명령: SP로 이전 프레임을 정리한 뒤 호출지 push
    local st = emu.getState()                            -- SP + 뱅크를 한 번에(추가 getState 없음)
    local sp = st["cpu.sp"]
    reconcile_callstack(sp)                             -- 이미 리턴한 프레임(JMP-리턴 포함) 정리
    if not SYS.rom_bank_at then bank = bank_for_pc(st, addr) end
    callstack[#callstack + 1] = { pc = addr, sp = sp, bank = bank }
  elseif SYS.op_is_return(op) or op == 0xED then        -- return류(RET/조건부 RET) 또는 ED 프리픽스(RETI/RETN)
    pending_ret_check = true                             -- opcode로 pop하지 않고 다음 명령에서 SP로 실제 리턴 여부 확인
  end
end

-- 실행추적 on/off. 켜면 매 명령 콜백 등록(느림 — hunting 전용). 켤 때 링·콜스택 초기화.
function handlers.set_trace(p)
  local on = p.enabled and true or false
  if on and not trace_on then
    trace_ring = {}; trace_idx = 0; callstack = {}; pending_ret_check = false
    trace_ref = emu.addMemoryCallback(trace_cb, emu.callbackType.exec, 0, EXEC_MAX, CPU)
    -- 뱅크 섀도(GG/GB): 초기 뱅크를 읽고, 매퍼 write 범위에 write 콜백을 걸어 banks_dirty를 세운다.
    if not SYS.rom_bank_at and SYS.bank_write_ranges and SYS.read_banks then
      cur_banks = SYS.read_banks(emu.getState()); banks_dirty = false
      for _, r in ipairs(SYS.bank_write_ranges) do
        local lo, hi = r[1], r[2]
        bank_cb_refs[#bank_cb_refs + 1] = {
          ref = emu.addMemoryCallback(function() banks_dirty = true end, emu.callbackType.write, lo, hi, CPU),
          lo = lo, hi = hi,
        }
      end
    end
    trace_on = true
  elseif not on and trace_on then
    emu.removeMemoryCallback(trace_ref, emu.callbackType.exec, 0, EXEC_MAX, CPU)
    trace_ref = nil; trace_on = false
    for _, c in ipairs(bank_cb_refs) do
      emu.removeMemoryCallback(c.ref, emu.callbackType.write, c.lo, c.hi, CPU)
    end
    bank_cb_refs = {}; cur_banks = nil; banks_dirty = false
  end
  return true, { tracing = trace_on }
end

-- 최근 count개 명령을 시간순(오래된→최신). 엔트리 { pc, op, bank? }. pc는 실행주소(SNES 24비트, GG/GB 등
-- 16비트), op는 opcode 바이트, bank은 pc가 페이징된 ROM 뱅크(GG/GB만; 없으면 생략).
function handlers.get_trace(p)
  local count = math.min(p.count or TRACE_CAP, TRACE_CAP)
  local total = math.min(trace_idx, TRACE_CAP)
  local n = math.min(count, total)
  local out = {}
  for i = 0, n - 1 do
    out[#out + 1] = trace_ring[((trace_idx - n + i) % TRACE_CAP) + 1]
  end
  return true, { trace = as_array(out), tracing = trace_on, total = trace_idx }
end

-- 콜스택: 호출지 프레임 { pc, bank } 리스트, 바깥→안(안쪽이 마지막). "어떻게 여기 왔나" 즉답. bank은 pc가
-- 페이징된 ROM 뱅크(GG/GB), 아니면 nil(SNES는 뱅크가 pc 안). 모든 Mesen 시스템이 균일하게 { pc, bank } 객체.
-- 조회 시 SP와 한 번 더 맞춘다(마지막 호출 이후 리턴한 프레임 정리). frozen이면 freeze 시점 스냅샷 SP를 쓴다
-- (live getState를 다시 호출하지 않아도 freeze 진입 시점과 같은 SP를 쓰도록 get_state와 frozen_state를 공유).
function handlers.call_stack(p)
  local target = CpuTargets:resolve(p and p.cpu)
  if target and not target.default then
    if STATE ~= "frozen" then return false, "bad_state", "call_stack requires frozen execution" end
    local result = NativeCallstack.capture(frozen_state()[target.state_prefix .. "pc"], false,
      emu.getCallstack(target.native))
    result.cpu = target.id
    return true, result
  end
  if not HAS_CALLSTACK then
    return false, "unsupported", "call_stack not supported for " .. SYS.system
  end
  if HAS_NATIVE_CALLSTACK then
    if STATE ~= "frozen" then
      return false, "bad_state", "call_stack requires frozen execution; call pause first"
    end
    local ok, native_frames = pcall(emu.getCallstack, CPU)
    if not ok then
      return false, "emulator_error", "native call_stack failed: " .. tostring(native_frames)
    end
    local state = frozen_state()
    return true, NativeCallstack.capture(
      full_pc(state), state["cpu.cpsr.thumb"], native_frames)
  end
  reconcile_callstack(frozen_state()["cpu.sp"])
  local out = {}
  for _, f in ipairs(callstack) do out[#out + 1] = { pc = f.pc, bank = f.bank } end
  return true, { call_stack = as_array(out), depth = #callstack, tracing = trace_on }
end

-- ── 메모리 덤프 (emucap diff 입력) ───────────────────────────
-- 표준 리전을 .bin과 regions.json으로 디렉토리에 쓴다. 콘솔 변경 시 목록을 바꾼다.
local DUMP_REGIONS = SYS.dump_regions

function handlers.dump_memory(p)
  return Dump.write(p, DUMP_REGIONS, emu, io.open)
end

-- ── 바이트패턴 검색 (find_pattern) ───────────────────────────
-- 알려진 선형 메모리 타입의 영역 크기(start만 주고 length 생략 시 끝까지 스캔용). 콘솔 추가 시 보강.
local REGION_SIZE = SYS.region_sizes
local SCAN_CAP = 0x20000   -- 1초 워치독 안전: 한 호출 최대 128KB 스캔(emu.read ~2M/s → ≈65ms)

-- 영역을 어댑터 내부에서 한 번 읽어 string.find(plain)로 매칭 오프셋들을 돌려준다 → 128KB를 와이어로
-- 안 보내고 오프셋만 회신(토큰·지연 최소). 런타임 문자열/버퍼/테이블
-- 위치 특정용(예: ROM에 정적으로 없는 런타임-빌드 라벨을 WRAM에서 찾기). 결정론적 결과는 frozen 권장.
-- 의미 키: memory_type, hex(찾을 바이트열, 짝수 길이), start(오프셋, 기본 0), length(검색 길이; 미지정 시
-- 영역 끝까지), max_matches(상한, 기본 256), align(이 배수 오프셋만, 기본 1 — 테이블 엔트리 검색).
function handlers.find_pattern(p)
  local hex = p.hex
  if type(hex) ~= "string" or #hex < 2 or #hex % 2 ~= 0 then
    return false, "bad_params", "hex must contain at least one byte and have even length"
  end
  if #hex > SCAN_CAP * 2 then
    return false, "bad_params", "pattern exceeds the supported scan window"
  end
  local pat = {}
  for i = 1, #hex, 2 do
    local b = tonumber(hex:sub(i, i + 1), 16)
    if not b then return false, "bad_params", "hex decode failed" end
    pat[#pat + 1] = string.char(b)
  end
  pat = table.concat(pat)
  local start = p.start or 0
  local len = p.length
  if not len then
    local rs = REGION_SIZE[p.memory_type]
    if rs then len = rs - start
    else return false, "bad_params", "length is required for an unknown memory_type" end
  end
  local region, kind, message = Memory.range(emu, SYS, p.memory_type, start, len)
  if not region then return false, kind, message end
  local truncated_scan = false
  if len > SCAN_CAP then len = SCAN_CAP; truncated_scan = true end   -- 워치독 안전 상한
  -- 영역을 바이너리 문자열로 1회 적재
  local buf = {}
  for i = 0, len - 1 do
    buf[i + 1] = string.char(emu.read(start + i, region.memory_type, false))
  end
  buf = table.concat(buf)
  local align = (p.align and p.align >= 1) and p.align or 1
  local max_matches = p.max_matches or 256
  local matches, truncated, pos = {}, false, 1
  while true do
    local s = string.find(buf, pat, pos, true)   -- plain=true: 리터럴 바이트열(정규식 아님)
    if not s then break end
    local off = start + (s - 1)
    if (off - start) % align == 0 then
      if #matches >= max_matches then truncated = true; break end
      matches[#matches + 1] = off
    end
    pos = s + 1                                    -- 겹치는 매칭도 찾도록 1바이트씩 전진
  end
  return true, {
    matches = as_array(matches), count = #matches,
    truncated = truncated or truncated_scan, scanned = len, start = start,
  }
end

-- ── 디스어셈블러 (ISA별 — SYS 위임) ─────────────────────────
-- Mesen2 Lua엔 디스어셈블 API가 없어 디코더를 직접 구현한다. ISA 로직은 코어에 두지 않고
-- 엔트리(emucap-snes=65816, emucap-sms=Z80)가 SYS.disassemble로 제공한다. 코어는 memory_type을
-- 해석해 read_byte 클로저를 넘기고, ISA는 명령 경계·니모닉을 결정한다.

-- disassemble(address, count): 실행주소에서 count개 명령. 반환 [{addr,text,bytes}] — Mednafen과 같은 형태.
-- read_byte(addr)=emu.read(addr, mt, false)(mt는 p.memory_type 또는 SYS.default_memtype).
function handlers.disassemble(p)
  local target = CpuTargets:resolve(p.cpu)
  if target and not target.default then
    local view = p.memory_type or target.memory_type
    local rows = emu.disassembleSpc(p.address or 0, p.count or 8, emu.memType[view])
    for _, row in ipairs(rows) do
      local bytes = {}
      for _, value in ipairs(row.bytes) do bytes[#bytes+1] = string.format("%02X", value) end
      row.bytes = table.concat(bytes, " ")
      row.addr = string.format("0x%04X", row.addr)
    end
    return true, as_array(rows)
  end
  if not HAS_DISASM then
    return false, "unsupported", "disassemble not supported for " .. SYS.system .. " (no Lua ISA decoder for this system)"
  end
  local addr = p.address or 0
  local count = math.max(1, math.min(p.count or 8, 256))
  local mt = emu.memType[p.memory_type] or emu.memType[SYS.default_memtype]
  local read_byte = function(x) return emu.read(x, mt, false) end
  return true, as_array(SYS.disassemble(read_byte, addr, count, p.mode))
end

-- Managed native control is additive; older/manual hosts keep legacy dispatch.
do
  local runtime = os.getenv("EMUCAP_LAUNCH_ID")
  if runtime and #runtime > 0 and #runtime <= 256 and HAS_AGENT_PACING
    and type(emu.getControlState) == "function" and emu.eventType.controlIdle ~= nil then
    control = Control.new(runtime, emu, {
      breakpoints = SYS.processor_clock and breakpoints,
      dropped = function() return dropped end,
      audio_supported = SYS.system == "snes",
      array = as_array, reply = reply_ok, error = reply_err, disconnect = disconnect,
      validate = normalize_debug_selection,
      detached = SYS.controller_polls and SYS.controller_polls.cancel,
      healthy = function() return not pacing_control_unverified and not StateIo.restore_guard.unverified end,
      frame = function() return frame end,
      legacy_busy = function()
        return Step.active(step_operation) or deferred ~= nil or recording ~= nil
          or recording_reset ~= nil or pending_io ~= nil
      end,
      validate_input = function(p)
        if p.buttons ~= nil and not Json.is_array(p.buttons) then return false, "buttons must be an array" end
        local port = p.port
        if port == nil then port = 0 end
        if math.type(port) ~= "integer" or port < 0 or port > 255 then return false, "invalid input port" end
        local tbl, err = buttons_to_table(p.buttons)
        return tbl ~= nil, err
      end,
      release = function(port)
        local ok, err = Input.apply(emu, VALID_BUTTONS, {}, port)
        if ok and input_hold and input_hold.port == port then input_hold = nil end
        return ok, err
      end,
      advancing = function()
        boundary_seq = boundary_seq + 1
        freeze_snapshot = nil
        freeze_state = FreezeState.halt("step", false)
        STATE = "frozen"
      end,
      stopped = function(r)
        STATE = "frozen"
        freeze_snapshot = nil
        freeze_start_ms = wall_ms()
        freeze_state = r.status == "completed" and FreezeState.after_step(r.unit)
          or FreezeState.halt(r.reason or "paused", false)
      end,
      retired = function(message)
        pacing_control_unverified = true
        emu.log("[emucap] native control retired: " .. tostring(message))
      end,
    })
  end
end

-- ── 디스패치 ─────────────────────────────────────────────────
-- RUNNING에서 한 줄 처리. pause면 freeze 진입.
local function dispatch(line)
  if control then
    local request = control:dispatch(line)
    if not request then return end
    line = jvalue({v=1, id=request.id, method=request.method,
      params=require("emucap_control_wire").native_params(request)})
  end
  local id, method, p = parse_request(line)
  id = id or 0
  if StateIo.restore_guard.unverified then
    reply_err(id, "restore_unverified", "savestate restoration is unverified: restart the managed session")
    return nil
  end
  if pacing_control_unverified then
    reply_err(id, "emulator_error", "execution_speed unverified: restart the managed session")
    return nil
  end
  local selection_error = normalize_debug_selection(method, p)
  if selection_error then reply_err(id, "bad_params", selection_error); return end
  if method == "record_window" then
    return start_recording(id, p)
  end
  if method == "pause" then
    STATE = "frozen"; freeze_state = FreezeState.halt("paused", false)
    reply_ok(id, { state = "frozen" })
    if p._cpu_type ~= nil then emu.step(1, emu.stepType.step, p._cpu_type)
    else emu.breakExecution() end
    return
  end
  if method == "step" or method == "step_instructions" or method == "resume" then
    reply_err(id, "not_paused", "step and resume require frozen state")
    return
  end
  -- 지연 명령(즉시 응답 안 함; 프레임 경과/exec 후 응답)
  if method == "run_frames" then
    local frames, err = bounded_sync_count(p.n, 1, false)
    if not frames then reply_err(id, "bad_params", err); return end
    deferred = start_deferred(session_epoch, id, "run", frames)
    return
  end
  if method == "press_buttons" then
    local frames, frame_err = bounded_sync_count(p.frames, 1, false)
    if not frames then reply_err(id, "bad_params", frame_err); return end
    local tbl, err = buttons_to_table(p.buttons)
    if not tbl then reply_err(id, "bad_params", err); return end
    input_hold = { port = p.port or 0, tbl = tbl }
    deferred = start_deferred(session_epoch, id, "press", frames)
    return
  end
  if method == "save_state" then
    arm_io("save", id, p.path, p.require_fresh_outputs)
    return
  end
  if method == "load_state" then arm_io("load", id, p.path); return end
  if method == "probe" then arm_probe(id, p); return end
  local h = handlers[method]
  if not h then reply_err(id, "unknown_method", tostring(method)); return end
  -- handler 규약: 성공은 (true, result), 실패는 (false, kind, msg) 3-tuple.
  local ok, a, b, c = pcall(h, p)
  if not ok then
    reply_err(id, "emulator_error", pacing_control_unverified and ("execution_speed unverified: " .. tostring(a)) or a)
    return
  end
  if a == true then reply_ok(id, b) else reply_err(id, b, c) end
end

-- FROZEN에서 한 줄 처리. step/resume면 동작 지시 반환.
local function handle_in_freeze(line)
  if control then
    local request = control:dispatch(line)
    if not request then return end
    line = jvalue({v=1, id=request.id, method=request.method,
      params=require("emucap_control_wire").native_params(request)})
  end
  local id, method, p = parse_request(line)
  id = id or 0
  if StateIo.restore_guard.unverified then
    reply_err(id, "restore_unverified", "savestate restoration is unverified: restart the managed session")
    return nil
  end
  if pacing_control_unverified then
    reply_err(id, "emulator_error", "execution_speed unverified: restart the managed session")
    return nil
  end
  local selection_error = normalize_debug_selection(method, p)
  if selection_error then reply_err(id, "bad_params", selection_error); return nil end
  if method == "record_window" then
    if not FreezeState.can_start_recording(freeze_state, p.origin) then
      reply_err(id, "unsafe_halt",
        "recording origin is not safe at the current frozen boundary")
    else
      local action = start_recording(id, p)
      if action == "started" then return "resume" end
    end
  elseif method == "resume" then
    reply_ok(id, { state = "running" })
    return "resume"
  elseif method == "step" or method == "step_instructions" then
    local unit, count, err = Step.parse_wire_step(method, p, MAX_SYNC_ADVANCE)
    if not unit then reply_err(id, "bad_params", err); return nil end
    step_operation = start_step(session_epoch, id, unit, count)
    step_operation.cpu_type = p._cpu_type
    freeze_state = FreezeState.halt("step", false)
    return "step"
  elseif method == "pause" then
    reply_ok(id, { state = "frozen" })   -- 멱등
  elseif method == "run_frames" then
    -- frozen이면 원자적으로 resume하며 진행한다 — deferred를 세팅하고 "resume"을 반환해 freeze 루프를 빠져나가
    -- 게임을 재개한다. Rust는 이제 별도 ensure_running(resume)을 안 보낸다(별도 resume은 run_frames 도착 전
    -- free-run으로 one-shot watch/BP를 조기 소진시키는 레이스라 제거됨 — Mednafen과 동일 원자 resume 규약).
    local frames, err = bounded_sync_count(p.n, 1, false)
    if not frames then reply_err(id, "bad_params", err); return nil end
    deferred = start_deferred(session_epoch, id, "run", frames)
    return "resume"
  elseif method == "press_buttons" then
    local frames, frame_err = bounded_sync_count(p.frames, 1, false)
    if not frames then reply_err(id, "bad_params", frame_err); return nil end
    local tbl, err = buttons_to_table(p.buttons)
    if not tbl then reply_err(id, "bad_params", err); return nil end
    input_hold = { port = p.port or 0, tbl = tbl }
    deferred = start_deferred(session_epoch, id, "press", frames)
    return "resume"
  elseif method == "save_state" or method == "load_state" or method == "probe" then
    return frozen_state_io(method, id, p)
  else
    local h = handlers[method]
    if not h then reply_err(id, "unknown_method", tostring(method))
    else
      local ok, a, b, c = pcall(h, p)
      if not ok then
        reply_err(id, "emulator_error", pacing_control_unverified and ("execution_speed unverified: " .. tostring(a)) or a)
      elseif a == true then reply_ok(id, b) else reply_err(id, b, c) end
    end
  end
  return nil
end

-- step(n)을 청크(≤STEP_CHUNK)로 진행. codeBreak가 청크마다 재발화하므로
-- startFrame이 step 중 뜨는지에 의존하지 않는다.
local function do_step_chunk()
  -- 명시적 step은 위치를 전진시키므로 freeze 스냅샷을 무효화 → 다음 get_state가 새 위치에서 재캡처.
  freeze_snapshot = nil
  local unit = step_operation.unit
  local chunk
  step_operation, chunk = Step.take_chunk(step_operation, frame_chunk_limit(), INSTR_CHUNK)
  if unit == "instructions" then
    emu.step(chunk, emu.stepType.step, step_operation.cpu_type)
  else
    emu.step(chunk, emu.stepType.ppuFrame)
  end
end

resume_from_freeze = function()
  if StateIo.restore_guard.unverified then return end
  boundary_seq = boundary_seq + 1
  STATE = "running"
  freeze_start_ms = nil
  freeze_disc_ms = nil
  freeze_snapshot = nil
  emu.resume()
end

-- A command-line script can be loaded after Mesen is already paused. In that case the initial
-- CodeBreak callback predates this Lua context, but the patched host keeps emitting CodeBreakIdle.
-- Adopt that observed native halt as the adapter's frozen state instead of waiting for a frame that
-- cannot occur. This is also the reconciliation path for a GUI pause while the adapter is running.
local function adopt_host_halt(reason)
  if STATE == "frozen" then return end
  STATE = "frozen"
  freeze_state = FreezeState.halt(reason, false)
  freeze_start_ms = wall_ms()
  freeze_disc_ms = nil
  freeze_snapshot = nil
  if #events < EVENT_CAP then
    events[#events + 1] = { type = "user_freeze", reason = reason, frame = frame }
  else
    dropped = dropped + 1
  end
end

-- Native halt callback 한 번의 작업량은 항상 bounded다. TX flush, request, reconnect, deadman을
-- 각각 최대 한 번만 처리하고 즉시 반환한다. 다음 기회는 Mesen의 SleepUntilResume가 guest 실행 없이
-- codeBreakIdle을 다시 발생시킨다.
local function service_frozen_once()
  if Recording.alignment_halt() or STATE ~= "frozen" then return end

  local now = wall_ms()
  if not freeze_start_ms then freeze_start_ms = now end
  if not freeze_snapshot then freeze_snapshot = emu.getState() end

  -- 미완성 response cursor를 한 번만 전진시킨다. would-block이면 다음 idle event까지 기다린다.
  if conn and Tx.pending(tx) and flush_tx() == "restarting" then return end

  if control and (control:busy() or control:owns_parent()) then
    local line = poll_line(true)
    if line then handle_in_freeze(line) end
    control:poll()
    return
  end

  -- 직전 explicit step 청크가 다시 halt한 지점. response가 막혀 있으면 guest를 더 진행하지 않는다.
  if Step.active(step_operation) then
    if Tx.pending(tx) then return end
    local effect
    step_operation, effect = Step.complete(step_operation, frame)
    if effect then
      freeze_state = FreezeState.after_step(effect.result.unit)
      apply_step_terminal(effect)
    elseif advance_expired() then
      local unit = step_operation.unit
      local completed = step_operation.requested - step_operation.remaining
      step_operation, effect = Step.interrupt(step_operation, "host_deadline", nil, frame)
      effect.result.completed = completed
      freeze_state = FreezeState.after_step(unit)
      apply_step_terminal(effect)
    else
      send_line(string.format(
        '{"id":%d,"ok":true,"result":{"status":"working"}}',
        step_operation.id))
      do_step_chunk()
    end
    return
  end

  -- 로컬 resume 핫키(frozen→running 토글). native idle 간격이 poll throttle 역할을 한다.
  if FREEZE_KEY and freeze_key_ok then
    local fk = freeze_key_down()
    if fk and not prev_freeze_key then
      prev_freeze_key = fk
      if #events < EVENT_CAP then events[#events + 1] = { type = "user_resume", reason = "hotkey", frame = frame }
      else dropped = dropped + 1 end
      resume_from_freeze()
      return
    end
    prev_freeze_key = fk
  end

  -- 호스트는 request를 직렬화한다. idle callback 하나는 완성된 NDJSON request 한 건만 소비한다.
  local line = pending_line or poll_line()
  pending_line = nil
  if line then
    freeze_start_ms = wall_ms()
    freeze_disc_ms = nil
    local act = handle_in_freeze(line)
    if act == "resume" then resume_from_freeze(); return end
    if act == "step" then do_step_chunk(); return end
  end
  if control then
    control:poll()
    if control:busy() or control:owns_parent() or control:retired() then return end
  end

  now = wall_ms()
  if not conn then
    -- transport loss는 freeze ownership을 해제하지 않는다. operator가 명시한 giveup만 release event다.
    freeze_disc_ms = freeze_disc_ms or now
    if RECONNECT_GIVEUP_MS > 0 and now - freeze_disc_ms >= RECONNECT_GIVEUP_MS then
      resume_from_freeze()
      return
    end
    if auth_pending or now - last_reconnect_ms >= 500 then
      if not auth_pending then last_reconnect_ms = now end
      connect()
    end
  elseif freeze_state.reason ~= "hotkey" and MAX_FREEZE_MS > 0
      and now - freeze_start_ms >= MAX_FREEZE_MS then
    -- operator opt-in deadman. hotkey freeze와 기본값(0)은 명시적 release까지 영속한다.
    resume_from_freeze()
  end
end

-- 최초 codeBreak는 freeze 진입 또는 explicit step 청크 완료의 linearization point다.
emu.addEventCallback(function()
  if STATE ~= "frozen" then return end
  if not freeze_start_ms then freeze_start_ms = wall_ms() end
  if not StateIo.restore_guard.unverified and not freeze_snapshot then freeze_snapshot = emu.getState() end
end, emu.eventType.codeBreak)

-- Unsafe halt kinds are still serviceable, but savestate operations remain disabled.
emu.addEventCallback(function()
  halt_savestate_safe = false
  adopt_host_halt("host_break")
  service_frozen_once()
end, emu.eventType.codeBreakIdle)

-- Main-CPU Pause/CpuStep halts use a distinct host event whose scripting context permits
-- createSavestate/loadSavestate. This is the only frozen callback that enables state I/O.
emu.addEventCallback(function()
  halt_savestate_safe = true
  adopt_host_halt("host_halt")
  service_frozen_once()
  halt_savestate_safe = false
end, emu.eventType.codeBreakIdleSavestate)

-- Emulator::Reset emits this after the console, input devices, and master clock are reset and before
-- returning to the emulation loop. The reset-origin transaction was fully validated, movie-decoded,
-- and sink-bound before emu.reset() was queued, so this callback performs only the boundary arm.
emu.addEventCallback(function()
  if not recording_reset then return end
  local pending = recording_reset
  recording_reset = nil

  -- A reset release is a new adapter frame boundary even though Mesen's regular StartFrame callback
  -- is emitted only when this new frame completes and the PPU wraps back to scanline zero.
  frame = frame + 1
  local state, effect, kind, message = Recording.start(
    pending.params, pending.request_id, pending.launch_id, frame, pending.started_ms,
    pending.sink, buttons_to_table, install_recording_input, release_recording_input,
    pending.prepared, release_recording_hooks, pending.member_sink,
    capture_initial_snapshots, wall_ms, Recording.read_dispatch_boundary)
  if not state then
    pcall(pending.sink.close)
    if pending.member_sink then pcall(pending.member_sink.close) end
    reply_err(pending.request_id, kind or "adapter_error", message or "reset recording arm failed")
    STATE = "frozen"
    freeze_state = FreezeState.halt("record_window", true)
    emu.breakExecution()
    return
  end

  recording = state
  if pending.cancelled then
    recording, effect = Recording.cancel(recording, frame, "connection_closed")
  end
  if resolve_recording_effect(effect, true) == "freeze" then emu.breakExecution() end
end, emu.eventType.reset)

-- 입력 적용: ROM이 읽기 직전인 inputPolled에서 주입한 입력을 덮어쓴다.
emu.addEventCallback(function()
  local ok, err = apply_input()
  if not ok and control and control:owns_parent() then control:input_failure(err) end
  if not ok and recording then
    local effect
    recording, effect = Recording.fail_input(recording, frame, err)
    if apply_recording_effect(effect, false) == "freeze" then emu.breakExecution() end
  end
end, emu.eventType.inputPolled)

-- RUNNING 프레임 루프
emu.addEventCallback(function()
  if StateIo.restore_guard.unverified then
    StateIo.restore_guard.quarantine()
    return
  end
  halt_savestate_safe = false
  frame = frame + 1
  if Recording.save_pending then
    if Recording.save_pending.phase == "first_instruction" then
      Recording.cancel_save_alignment("no instruction in aligned recording frame")
    end
    return
  end
  if control and (control:busy() or control:owns_parent()) then return end
  if not conn then connect(); return end
  if Tx.pending(tx) and flush_tx() == "restarting" then return end
  -- A startFrame while frozen means the host was resumed outside the adapter. Explicit adapter
  -- steps are the exception: they may cross a frame boundary before returning to the native halt.
  if STATE == "frozen" then
    if Step.active(step_operation) then return end
    STATE = "running"
    freeze_start_ms = nil
    freeze_disc_ms = nil
    freeze_snapshot = nil
    freeze_state = FreezeState.halt("paused", false)
    if #events < EVENT_CAP then
      events[#events + 1] = { type = "user_resume", reason = "host", frame = frame }
    else
      dropped = dropped + 1
    end
  end
  -- A recording transaction completes the prior interval before deciding whether to stop, apply
  -- the next full input state, and publish the next frame boundary.
  -- Control traffic is limited to an identity-bound abort until the original request terminates.
  if recording then
    local effect
    local spc_park = recording.selected.snes_spc_instruction_counter_fence or recording.selected.snes_joint_bus_fence
    local exact_park = recording.selected.snes_instruction_counter_fence or recording.selected.mesen_instruction_counter_fence or recording.selected.gba_save_instruction_fence or recording.selected.gb_save_instruction_fence or recording.selected.nes_save_instruction_fence or recording.selected.sms_save_instruction_fence or recording.selected.sms_program_read_fence or recording.selected.sms_cartridge_fetch_fence or recording.selected.nes_cartridge_fetch_fence or recording.selected.nes_program_read_fence or Recording.ram_writer_profile(recording.selected) or recording.selected.gb_wram_writer_fence or recording.selected.snes_ppu_lineage_fence or recording.selected.snes_ppu_lineage_sram_fence or recording.selected.snes_ppu_lineage_alu_fence or recording.selected.snes_ppu_lineage_power_fence or recording.selected.snes_ppu_lineage_pixel_fence or recording.selected.snes_ppu_lineage_display_fence or recording.selected.snes_ppu_lineage_field_fence or recording.selected.snes_wram_writer_fence or recording.selected.snes_wram_bus_fence or spc_park or recording.selected.nes_dmc_irq_fence or recording.selected.nes_apu_frame_irq_fence or recording.selected.nes_rp2a03_irq_fence or recording.selected.gb_sm83_irq_source_fence or recording.selected.gb_sm83_irq_fence or recording.selected.snes_controller_poll_fence
    recording, effect = Recording.tick(recording, frame, wall_ms())
    if resolve_recording_effect(effect, true) == "freeze" then
      if exact_park then
        if spc_park then emu.breakAtSpcFrameBoundary() else emu.breakAtFrameBoundary() end
        freeze_state.exact_dispatch_boundary = true
        freeze_state.spc_frame_clock_preserved = spc_park == true
      else
        emu.breakExecution()
      end
      return
    end
    local control = poll_line()
    if not recording then return end
    if control and handle_recording_control(control) == "freeze" then
      emu.breakExecution()
    end
    return
  end
  -- The local freeze hotkey remains an explicit adapter-owned alternative to Mesen's regular Pause.
  -- Deferred operations already own their execution interval, so do not let a host key interrupt one.
  do
    local fk = freeze_key_down()
    -- 라이징 에지에 freeze. 지연 명령(run_frames/press_buttons) 중에도 막지 않고 그걸 마무리(flush)한 뒤
    -- 얼린다.
    if fk and not prev_freeze_key then
      prev_freeze_key = fk
      if deferred then flush_deferred("interrupted", "hotkey") end
      if #events < EVENT_CAP then
        events[#events + 1] = { type = "user_freeze", reason = "hotkey", frame = frame, pc = full_pc(emu.getState()) }
      else dropped = dropped + 1 end
      STATE = "frozen"; freeze_state = FreezeState.halt("hotkey", false)
      pcall(emu.drawString, 8, 8, "emucap FROZEN (hotkey)", 0xFFFFFF, 0x000000, 0, 180)
      emu.breakExecution()
      return
    end
    prev_freeze_key = fk
  end
  -- 지연 명령(run_frames/press_buttons) 진행 중이면 그것만 진행(에이전트는 대기 중).
  if deferred then
    if advance_expired() then halt_for_debug_stop("host_deadline") else tick_deferred() end
    return
  end
  local line = pending_line or poll_line()
  pending_line = nil
  if line and dispatch(line) == "freeze" then
    emu.breakExecution()
  end
end, emu.eventType.startFrame)

-- Requests answered between frames during a pacing wait. Anything else ends the wait and is
-- handled at the next frame, so a status poll never advances a slow guest early.
local WAIT_SAFE_METHODS = {
  hello = true, status = true, get_rom_info = true, poll_events = true, list_breakpoints = true,
  execution_speed = true, pause = true,
}

if HAS_AGENT_PACING then
  emu.addEventCallback(function()
    if control and (control:busy() or control:owns_parent()) then
      if conn then flush_tx() end
      local line = poll_line(true)
      if line then dispatch(line) end
      control:poll()
      return
    end
    if deferred or Step.active(step_operation) then
      if advance_expired() then emu.endPacingWait() end
      return
    end
    if STATE ~= "running" or recording or recording_reset or not conn or pending_line then return end
    if Tx.pending(tx) and flush_tx() == "restarting" then return end
    local line = poll_line()
    if not line then return end
    local _, method = parse_request(line)
    if not WAIT_SAFE_METHODS[method] then
      pending_line = line
      emu.endPacingWait()
      return
    end
    if dispatch(line) == "freeze" then emu.breakExecution() end
    if STATE ~= "running" then emu.endPacingWait() end
  end, emu.eventType.pacingIdle)
end

if control then
  emu.addEventCallback(function()
    if not control:busy() and not control:owns_parent() then return end
    if conn then flush_tx() end
    local line = poll_line(true)
    if line then dispatch(line) end
    control:poll()
  end, emu.eventType.controlIdle)
end

CPU = emu.cpuType[SYS.cpu_type]   -- 브레이크포인트/세이브스테이트 exec 콜백용

if emu.getScriptDataFolder() == "" then
  emu.displayMessage("emucap", "I/O access is disabled; enable it in Script Settings")
end
emu.log("emucap-core active control loaded: " .. HOST .. ":" .. PORT)

-- 콜드부팅 1회성 DMA 포착(EMUCAP_PREARM): soft reset로는 재현 안 되는 전원ON 1회 DMA(예: OBJ 폰트
-- 로드)는 BP를 부팅 '전'에 무장해야 잡힌다. 이 환경변수가 있으면 스크립트 로드(=ROM 부팅 직전)에 dma
-- 캡처를 사전무장한다. Mesen을 새로 띄우면(=콜드부팅, RAM 클리어 → init 플래그 초기화 → 1회 DMA 재발생)
-- 그 부팅 DMA가 BP 활성 상태로 발화해 events에 버퍼되고, 에이전트가 연결 후 poll_events로 회수한다.
-- 형식: EMUCAP_PREARM="dma" | "dma:<dest>" | "dma:<dest>:<vmin>-<vmax>"  (dest=B-bus low, 24=VRAM)
do
  local prearm = os.getenv("EMUCAP_PREARM")
  if prearm and prearm:match("^dma") then
    local dest = tonumber(prearm:match("^dma:(%d+)"))
    local vmin, vmax = prearm:match(":%d+:(%d+)%-(%d+)")
    local pok, ok, info = pcall(handlers.set_breakpoint, {
      kind = "dma", start = 0x420B, value = dest,
      pc_min = vmin and tonumber(vmin) or nil, pc_max = vmax and tonumber(vmax) or nil,
      pause_on_hit = false,
    })
    if pok and ok == true then
      emu.log("[emucap] pre-armed DMA capture (bp " .. tostring(info.id) .. "): " .. prearm)
    else
      emu.log("[emucap] failed to pre-arm DMA capture: " .. prearm .. " (" .. tostring(info) .. ")")
    end
  end
end
