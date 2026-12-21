// emucap — Flycast(Dreamcast/SH-4) 어댑터. emucap-mcp 서버에 NDJSON 클라이언트로 접속하고,
// vblank마다 emucap_service()로 요청을 처리한다(emu 스레드 — 락 불필요). Mednafen emucap 패턴을
// Flycast API로 적응: 메모리=공통 region(ram/vram/aica)→SH-4 addrspace, 레지스터=Sh4cntx, freeze=vblank 뒤
// timeslice 경계 park(emucap_park).
// 빌드/주입은 adapters/flycast/build.sh. 광고 메서드는 런타임에 hello/status.methods로 확인한다.
#include "emulator.h"
#include "emucap_atomic_file.h"
#include "emucap.h"
#include "emucap_sh4_dispatch.h"
#include "emucap_aica_window.h"
#include "emucap_record_window.h"
#include "emucap_recording_identity.h"
#include "hw/flashrom/nvmem.h"
#include "emucap_front_auth.h"
#include "emucap_input.h"
#include "emucap_pattern.h"
#include "emucap_native_failure.h"
#include "emucap_pacing.h"
#include "emucap_state.h"
#include "hw/sh4/sh4_interpreter.h"
#include "cfg/option.h"               // config::AudioVolume (audible host audio)
#include "hw/aica/aica_if.h"          // aica_ram (batch backing view)
#include "hw/pvr/Renderer_if.h"
#include "hw/pvr/pvr_mem.h"           // vram (batch backing view)
#include "hw/pvr/spg.h"               // rescheduleSPG (load_state)
#include "hw/sh4/sh4_sched.h"         // sh4_sched_is_scheduled (load_state)
extern int vblank_schid;              // hw/pvr/spg.cpp scanline scheduler slot
#include "hw/sh4/sh4_mem.h"           // mem_b (batch backing view)
#include "hw/sh4/sh4_if.h"
#include "hw/sh4/sh4_opcode_list.h"  // OpDesc[]·Disassemble (disassemble)
static_assert(MT == 0 && EX == 1 && BR == 2 && LS == 3 && FE == 4 && CO == 5,
              "managed snapshot execution-unit encoding must stay stable");
#include "hw/mem/addrspace.h"
#include "types.h"                    // settings.content (get_rom_info)
#include "input/gamepad.h"          // DreamcastKey: DC_BTN_* / DC_DPAD_* 비트(kcode active-low)
#include "input/gamepad_device.h"    // extern u32 kcode[4] — Flycast 입력의 원천(Lua pressButtons도 여기에 씀)
#include "serialize.h"               // Serializer/Deserializer + dc_serialize (save/load_state)
// 빌드 hash(build.sh가 $SRC/core/emucap_build.h 생성; 없으면 unknown 폴백 — LSP·build.sh 밖 직접 컴파일 대비).
#if defined(__has_include)
#if __has_include("emucap_build.h")
#include "emucap_build.h"
#endif
#endif
#ifndef EMUCAP_BUILD_HASH
#define EMUCAP_BUILD_HASH "unknown"
#endif

#include <string>
#include <filesystem>
#include <vector>
#include <set>
#include <algorithm>
#include <cstdio>
#include <cstring>
#include <cstdlib>
#include <cctype>
#include <atomic>
#include <chrono>
#include <mutex>
#include <stdexcept>
#include <limits>
#ifdef _WIN32
#include <winsock2.h>   // Windows 소켓(MinGW) — POSIX sys/socket.h 대체
#include <ws2tcpip.h>   // inet_pton
#include <windows.h>    // Sleep
#else
#include <sys/socket.h>
#include <sys/time.h>                // struct timeval (SO_RCVTIMEO — 동기 핸드셰이크)
#include <netinet/in.h>
#include <arpa/inet.h>
#endif
#include <unistd.h>
#include <fcntl.h>
#include <cerrno>

// ── 소켓 이식성 shim (POSIX ↔ Windows/MinGW) ───────────────────────────────
// Windows는 소켓이 winsock이라 close→closesocket, fcntl(nonblock)→ioctlsocket, errno→WSAGetLastError,
// SO_RCVTIMEO가 timeval 대신 DWORD(ms)로 다르고 socket 전 WSAStartup이 필요하다. fd는 int로 다뤄도
// MinGW/x64에서 핸들이 작아 유효(INVALID_SOCKET→-1 truncate).
#ifdef _WIN32
static inline void emucap_net_init() { static bool d = false; if (!d) { WSADATA w; WSAStartup(MAKEWORD(2, 2), &w); d = true; } }
static inline int  emucap_closesock(int s) { return ::closesocket((SOCKET)s); }
static inline int  emucap_set_nonblock(int s) { u_long m = 1; return ::ioctlsocket((SOCKET)s, FIONBIO, &m); }
static inline bool emucap_sock_wouldblock() { int e = ::WSAGetLastError(); return e == WSAEWOULDBLOCK || e == WSAEINTR; }
static inline bool emucap_sock_eintr() { return ::WSAGetLastError() == WSAEINTR; }
static inline void emucap_sock_wait_ms(unsigned ms) { ::Sleep(ms); }
static inline void emucap_set_rcvtimeo_ms(int s, int ms) { DWORD t = (DWORD)ms; ::setsockopt((SOCKET)s, SOL_SOCKET, SO_RCVTIMEO, (const char*)&t, sizeof(t)); }
static inline void emucap_set_sndtimeo_ms(int s, int ms) { DWORD t = (DWORD)ms; ::setsockopt((SOCKET)s, SOL_SOCKET, SO_SNDTIMEO, (const char*)&t, sizeof(t)); }
#else
static inline void emucap_net_init() {}
static inline int  emucap_closesock(int s) { return ::close(s); }
static inline int  emucap_set_nonblock(int s) { return ::fcntl(s, F_SETFL, O_NONBLOCK); }
static inline bool emucap_sock_wouldblock() { return errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR; }
static inline bool emucap_sock_eintr() { return errno == EINTR; }
static inline void emucap_sock_wait_ms(unsigned ms) { ::usleep(ms * 1000); }
static inline void emucap_set_rcvtimeo_ms(int s, int ms) { struct timeval tv; tv.tv_sec = ms / 1000; tv.tv_usec = (ms % 1000) * 1000; ::setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv)); }
static inline void emucap_set_sndtimeo_ms(int s, int ms) { struct timeval tv; tv.tv_sec = ms / 1000; tv.tv_usec = (ms % 1000) * 1000; ::setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv)); }
#endif

// gui.cpp에 build.sh가 주입하는 래퍼. capture_raw는 렌더러 컨텍스트 소유 스레드에서만 — renderer->GetLastFrame로
// 최신 프레임 raw RGB를 얻는다. encode_png는 GL 불필요(stbi) — 어느 스레드서나 raw→PNG 인코딩.
void emucap_capture_raw(std::vector<unsigned char>& out, int& w, int& h);
void emucap_encode_png(const unsigned char* raw, int w, int h, std::vector<unsigned char>& png);

// exec breakpoint armed 플래그(전역 — sh4_interpreter.cpp Run() 훅이 extern으로 읽는다). BP가 하나라도
// 있을 때만 true → 없으면 인터프리터 핫루프는 bool 한 번만 본다(조회 비용 0). emucap.cpp가 갱신.
bool g_emucap_bp_armed = false;
bool g_emucap_park_pending = false;
// The outer pre-fetch hook handles register watches. Opcode observation uses ExecuteOpcode.
bool g_emucap_trace_armed = false;
bool g_emucap_dispatch_enabled = false;
uint64_t g_emucap_dispatch_ordinal = 0;
uint32_t g_emucap_crash_pc_ring[EMUCAP_CRASH_PC_CAP]{};
uint64_t g_emucap_crash_pc_sequence = 0;

uint64_t emucap_aica_work_cycles = 0;
static EmucapAicaWindow aica_trace;
bool emucap_aica_interpreter_selected() {
    static const bool selected = [] {
        const char* v = std::getenv("EMUCAP_FLYCAST_AICA_INTERPRETER");
        return v && !std::strcmp(v,"1");
    }();
    return selected;
}
void emucap_aica_reset() { ++aica_trace.resets; }

namespace {
using flycast_recording::Json;
std::unique_ptr<flycast_recording::Window> g_recording;
}
void emucap_aica_dispatch(uint64_t tick, uint32_t pc,uint32_t op,bool condition,uint32_t cpsr,
                          const aica::arm::reg_pair* regs) {
    if (g_recording && g_recording->arm7)
        g_recording->arm_dispatch(aica_trace.ordinal,tick,aica_trace.resets,pc,op,condition,cpsr,regs);
    aica_trace.dispatch(tick,pc,op,condition,cpsr,regs);
}

namespace {
Json g_recording_last = nullptr, g_firmware = nullptr;
unsigned g_record_media_changes = 0;
bool g_elf_entry_park = false;
bool g_recording_at_vblank = false;

// One retained observation for the first field after a digest-verified load.
// The frame coordinate belongs to this receiving generation.
struct VerifiedRestoreField {
	std::string digest;
	size_t bytes = 0;
	uint64_t start_frame = 0, start_tick = 0, epoch = 0;
	EmucapSh4Dispatch first{};
	bool has_first = false, closed = false;
	uint64_t end_tick = 0, end_ordinal = 0;
	bool observing() const { return !digest.empty() && !closed; }
	bool needs_first() const { return observing() && !has_first; }
} g_restored_field;
bool g_restore_field_sample_only = false;
const char* g_park_kind = nullptr;
bool g_issued_save_marker = false;
bool g_save_park_valid = false;
struct Calibration {
	std::string output;
	Json marker;
	std::vector<uint8_t> raw;
};
std::unique_ptr<Calibration> g_calibration;
bool g_record_disc = false;
bool g_fixed_boot_rtc_observed = false;
bool g_aica_fixed_state_replaced = false;
const Json& launch_recording() {
    static const Json launch = []() -> Json {
        const auto* raw = getenv("EMUCAP_FLYCAST_RECORDING");
        return raw && *raw ? Json::parse(raw,nullptr,false) : Json(nullptr);
    }();
    return launch;
}
bool recording_available() {
    const auto& launch=launch_recording();
    return launch.is_object() && launch.value("aica_archive",false) == emucap_aica_interpreter_selected()
        && (!emucap_fixed_aica_profile() || (g_fixed_boot_rtc_observed && !g_aica_fixed_state_replaced && emucap_aica_fixed_topology())) && !g_firmware.is_null() && Sh4Interpreter::Instance &&
        emu.getSh4Executor()==Sh4Interpreter::Instance && launch.at("path")==settings.content.path &&
        (g_record_disc ? g_record_media_changes==1 : g_record_media_changes==0);
}
Json recording_host() {
    Json host=launch_recording().at("host_build");
    auto firmware=g_firmware;
    if (emucap_fixed_aica_profile() && g_fixed_boot_rtc_observed && emucap_aica_fixed_topology())
        firmware["aica_input"]="one-standard-pad-neutral;no-expansion";
    auto bytes=firmware.dump();
    host["firmware_manifest_sha256"]=flycast_recording::sha256(bytes.data(),bytes.size());
    host["firmware_manifest"]=firmware;
    return host;
}


int g_fd = -1;            // emucap-mcp 서버 소켓(클라이언트). <0이면 미연결.
std::string g_rx;         // 수신 라인 버퍼
std::string g_tx;         // 아직 보내지 못한 NDJSON bytes(keepalive + final을 순서대로 보존)
size_t g_tx_pos = 0;      // g_tx의 다음 전송 byte
static const size_t TX_CAP = 8 * 1024 * 1024;
static const long MAX_SYNC_ADVANCE = 5000;
uint64_t g_frame = 0;     // vblank 카운터(우리 기준)
std::atomic<uint64_t> g_observed_frame{0};  // UI-thread diagnostics read this snapshot.
bool g_frozen = false;    // freeze 상태(스핀으로 프레임 진행 차단)
bool g_renderer_unverified = false;
std::atomic<bool> g_renderer_failure_pending{false};
long g_boundary_reply_id = -1;
std::string g_boundary_reply;
long g_step_id = -1;      // step(frames) 완료 응답 대기 id
long g_step_remaining = 0;
long g_step_requested = 0;
uint64_t g_step_progress_ms = 0;
// 입력 홀드: set_input은 emucap_service(emu 스레드)에서 쓰고, Maple GetInput 소비 지점이 읽는다.
// 소유권+pressed mask 단일 atomic snapshot이며 빈 mask는 네이티브 입력권을 반환한다.
EmucapFlycastInputOverride g_input_override;
// The PVR owner publishes RGB after each successful Present, before acknowledging
// the observation fence. Frozen screenshots encode this last presented image;
// a vblank without Present does not create a new image. Load invalidates the cache.
std::mutex g_fb_mtx;
std::vector<u8> g_fb_raw;     // last presented RGB (renderer owner)
int g_fb_w = 0, g_fb_h = 0;
bool g_fb_fresh = false;      // load_state 뒤 새 render capture가 오기 전 stale 성공을 막는다
// exec breakpoint: PC가 BP 주소에 닿으면 인터프리터 Run() 루프(주입 훅)가 그 명령 실행 전에
// emucap_bp_spin으로 정지(명령-정밀)하고 소켓을 서비스한다. g_bp_addrs는 빠른 조회용 집합.
struct EmuBp { long id; uint32_t addr; };
std::vector<EmuBp> g_bps;
std::set<uint32_t> g_bp_addrs;   // 빠른 히트 조회(Run 루프가 매 명령 확인)
struct FlyHit { long breakpoint_id; uint32_t pc; std::string registers; uint64_t clock, epoch, ordinal; };
std::vector<FlyHit> g_bp_hits;   // 히트 누적(poll_events가 드레인)
uint64_t g_bp_hits_dropped = 0;
long g_bp_next_id = 1;

// ── 크래시경로 관측(set_trace/get_trace/watch_register/call_stack) ─────────────
// Opt-in pre-handler samples from the native SH4 decoder, retained across epochs.
bool g_trace_enabled = false;
static const size_t TRACE_CAP = 4096;
std::vector<EmucapSh4Dispatch> g_trace_ring;
size_t g_trace_head = 0;
size_t g_trace_count = 0;
uint64_t g_trace_overwritten = 0;
// 레지스터 워치(watch_register): trace armed면 훅이 매 명령 register 값을 읽어 [min,max]를 벗어나면 그
// 명령에서 freeze한다(SP 폭주 등 derail을 발생 지점에서 포착). 히트 시 1회성 해제(resume 재발화 방지).
bool g_watch_enabled = false;
std::string g_watch_reg;
uint32_t g_watch_min = 0, g_watch_max = 0;
bool g_watch_pause = true;
// 콜스택(call_stack): set_trace가 켜진 동안 훅이 call 명령에서 {call-site PC, 그 시점 SP=R15}를 push하고,
// *매 명령 SP가 어느 프레임의 call 시점 SP 이상으로 올라가면 그 프레임을 pop*한다 — RTS뿐 아니라 JMP-return·
// JSR @Rn 간접·수동 스택조작 등 *모든 반환*을 SP로 감지해 루프 중복누적 폴루션을 없앤다. "어떻게 여기 왔나"를
// 스택 메모리 손상과 독립적으로 답한다. set_trace(true) 선행 필요. ISA 분류는 emucap_classify(SH-4). SH-4는
// SP(R15)가 항상 Sh4cntx에서 읽히므로(디버거 불필요) SP-기반 반환 감지가 언제나 유효(opcode 폴백 불필요).
struct CSFrame { uint32_t pc, sp; uint16_t opcode; bool established = false; };
std::vector<CSFrame> g_callstack;
static const size_t CALLSTACK_CAP = 256;

// Fatal state is captured on the emulation thread before the upstream throw. While active, the
// same thread remains at that exact point and serves only read-only diagnostic methods.
bool g_failure_active = false;
std::atomic<bool> g_failure_captured{false};
bool g_failure_file_written = false;
bool g_failure_dismissed = false;
bool g_failure_synthetic = false;
bool g_synthetic_fatal_pending = false;
long g_test_adapter_exception_id = -1;

// ---- Agent pacing and batched observation ----
// Read by the render thread (emucap_vsync_released) as well as the emulation thread.
std::atomic<std::uint32_t> g_pace_percent{100};
std::atomic<bool> g_pace_unlimited{false};
uint64_t g_policy_revision = 0;
// Process-lifetime control health; reconnect/reset cannot certify a failed pacing mutation.
bool g_pacing_control_unverified = false;
std::string g_policy_key;
EmucapSamplePacer g_pacer;
// Set when a pacing wait must end (a request the wait cannot serve, a policy change, or an expired
// advance); every wait returns at once until the next vblank service clears it.
bool g_pacing_released = false;
bool g_in_pacing_wait = false;
uint64_t g_pacing_reconnect_ms = 0;
// Bumped by every request outside the observation set, since those can change memory or the stop
// without changing the frame count.
uint64_t g_boundary_seq = 0;
uint64_t g_clock_epoch = 0;
bool g_pre_dispatch_park = false;

std::string instruction_clock(uint64_t value, uint64_t epoch) {
	return "{\"domain\":\"flycast.sh4_interpreter\",\"unit\":\"modeled_sh4_cycle\",\"value\":"
		+ std::to_string(value) + ",\"clock_epoch\":" + std::to_string(epoch) + "}";
}

std::string processor_clock_capability_field() {
	if (!Sh4Interpreter::Instance || emu.getSh4Executor() != Sh4Interpreter::Instance)
		return {};
	return R"(,"processor_clock_capability":{"domain":"flycast.sh4_interpreter","unit":"modeled_sh4_cycle","cpu_target":"main","boundary":"pre_outer_dispatch","delay_slot_hook":false,"diagnostic_trace":{"boundary":"post_fetch_pre_handler","ordinary_delay_slot":true,"rte_delay_slot":true,"ring_capacity":4096}})";
}
// Host budget for one synchronous advance; a paced advance stops with host_deadline instead of
// outliving the transport deadline.
const uint64_t ADVANCE_BUDGET_MS = 245000;
const uint64_t PROGRESS_INTERVAL_MS = 1000;
uint64_t g_advance_deadline_ms = 0;
std::atomic<bool> g_failure_shutdown_requested{false};
std::string g_failure_reason;
uint32_t g_failure_epc = 0;
uint32_t g_failure_event = 0;
bool g_internal_failure_active = false;
char g_internal_failure_operation[128]{};
char g_internal_failure_reason[512]{};
std::atomic<bool> g_capture_disabled{false};
std::mutex g_failure_artifact_mtx;

const char* PROTOCOL_NAME = "flycast";

bool env_enabled(const char* name) {
	const char* value = getenv(name);
	return value != nullptr && (strcmp(value, "1") == 0 || strcmp(value, "true") == 0
		|| strcmp(value, "TRUE") == 0);
}

uint64_t failure_hold_ms() {
	const char* value = getenv("EMUCAP_FAILURE_HOLD_MS");
	if (value == nullptr || value[0] == '\0') return 10 * 60 * 1000;
	char* end = nullptr;
	unsigned long long parsed = strtoull(value, &end, 10);
	if (end == value || (end != nullptr && *end != '\0')) return 10 * 60 * 1000;
	return (uint64_t)parsed;  // zero explicitly means no deadline
}

uint64_t unix_time_ms() {
	return (uint64_t)std::chrono::duration_cast<std::chrono::milliseconds>(
		std::chrono::system_clock::now().time_since_epoch()).count();
}

bool failure_method_allowed(const std::string& method) {
	return method == "hello" || method == "status" || method == "get_state"
		|| method == "read_memory" || method == "screenshot" || method == "get_trace"
		|| method == "call_stack" || method == "disassemble" || method == "find_pattern"
		|| method == "get_rom_info" || method == "poll_events" || method == "dismiss_failure";
}

// ── DC 메모리 region(균일 인터페이스) ────────────────────────
// 다른 어댑터(SS/MD가 ram/vram, Mednafen kSSBusRegions)와 동일하게, read/write_memory/find_pattern은
// memory_type을 공통 region 이름으로 받아 SH-4 절대 base로 해소하고 address를 그 region 내 *0-based
// 오프셋*으로 다룬다(SH-4 flat 절대주소를 직접 받던 동작은 폐기 — 균일화). 읽기/쓰기는
// addrspace::read8/write8(base+offset). nommu 전 SH-4 맵.
//   ram  → 메인 RAM 캐시미러 0x8C000000(16MB) · vram → PowerVR 0x04000000(8MB) · aica → 사운드 0x00800000(2MB)
struct DCRegion { const char* mt; uint32_t base; uint32_t size; };
const DCRegion kDCRegions[] = {
	{"ram",  0x8C000000u, 0x1000000u},  // 메인 RAM 캐시미러 16MB
	{"vram", 0x04000000u, 0x800000u},   // PowerVR VRAM 8MB
	{"aica", 0x00800000u, 0x200000u},   // AICA(사운드) RAM 2MB
};
const DCRegion* find_region(const std::string& mt) {
	for (const auto& r : kDCRegions) if (mt == r.mt) return &r;
	return nullptr;
}
// 다른 어댑터·status.memory_types와 일치하는 supported 목록(에러 message에 동반).
const char* kSupportedMemTypes = "[\"ram\",\"vram\",\"aica\"]";

// ── 소켓 ─────────────────────────────────────────────────────
int emucap_port() {
	const char* p = getenv("EMUCAP_PORT");
	int port = p ? atoi(p) : 47800;
	return (port > 0 && port < 65536) ? port : 47800;
}
void emucap_disconnect() {
	g_calibration.reset();
    if (g_recording) {
        g_recording.reset();
        g_emucap_dispatch_enabled = g_trace_enabled;
        g_frozen = true;
    }
	// Request ids are scoped to one TCP session. An unfinished frame command cannot answer on the
	// replacement session before its hello; cancel only request-scoped work and preserve emulator,
	// input-hold, breakpoint, and fatal-quarantine state.
	g_step_id = -1;
	g_step_remaining = 0;
	g_boundary_reply_id = -1;
	g_boundary_reply.clear();
	g_synthetic_fatal_pending = false;
	g_test_adapter_exception_id = -1;
	if (g_fd >= 0) emucap_closesock(g_fd);
	g_fd = -1;
	g_rx.clear();
	g_tx.clear();
	g_tx_pos = 0;
}
enum TxFlush { TX_IDLE, TX_COMPLETE, TX_PENDING, TX_ERROR };
TxFlush flush_tx_once() {
	if (g_fd < 0 || g_tx.empty()) return TX_IDLE;
#ifdef MSG_NOSIGNAL
	const int send_flags = MSG_NOSIGNAL;
#else
	const int send_flags = 0;
#endif
	ssize_t n = ::send(g_fd, g_tx.data() + g_tx_pos, g_tx.size() - g_tx_pos, send_flags);
	if (n > 0) {
		g_tx_pos += (size_t)n;
		if (g_tx_pos >= g_tx.size()) {
			g_tx.clear();
			g_tx_pos = 0;
			return TX_COMPLETE;
		}
		return TX_PENDING;
	}
	if (n < 0 && emucap_sock_wouldblock()) return TX_PENDING;
	emucap_disconnect();
	return TX_ERROR;
}
// handle()은 아래(요청 디스패치)에 정의 — 동기 핸드셰이크가 hello 요청을 처리하려 전방 선언한다.
void handle(const std::string& line);

void emucap_connect() {
	emucap_net_init();
	int fd = socket(AF_INET, SOCK_STREAM, 0);
	if (fd < 0) return;
#ifdef SO_NOSIGPIPE
	{
		int one = 1;
		setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
	}
#endif
	sockaddr_in addr;
	memset(&addr, 0, sizeof(addr));
	addr.sin_family = AF_INET;
	addr.sin_port = htons(emucap_port());
	inet_pton(AF_INET, "127.0.0.1", &addr.sin_addr);
	if (connect(fd, (sockaddr*)&addr, sizeof(addr)) != 0) { emucap_closesock(fd); return; }
	const char* front_key = getenv("EMUCAP_SESSION_TOKEN");
	const char* launch_id = getenv("EMUCAP_LAUNCH_ID");
	if (!front_key || !front_key[0] || !launch_id || !launch_id[0]) {
		emucap_closesock(fd);
		return;
	}
	const auto auth_deadline = std::chrono::steady_clock::now() + std::chrono::seconds(5);
	auto auth_budget = [&]() -> int {
		auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(
			auth_deadline - std::chrono::steady_clock::now()).count();
		return remaining <= 0 ? 0 : (int)std::min<long long>(remaining, 5000);
	};
	auto read_exact = [&](std::uint8_t* bytes, size_t size) {
		size_t offset = 0;
		while (offset < size) {
			int budget = auth_budget();
			if (!budget) return false;
			emucap_set_rcvtimeo_ms(fd, budget);
			ssize_t count = recv(fd, reinterpret_cast<char*>(bytes + offset), size - offset, 0);
			if (count <= 0) {
				if (count < 0 && emucap_sock_eintr()) continue;
				return false;
			}
			offset += (size_t)count;
		}
		return true;
	};
	auto write_all = [&](const std::uint8_t* bytes, size_t size) {
		size_t offset = 0;
	#ifdef MSG_NOSIGNAL
		constexpr int send_flags = MSG_NOSIGNAL;
	#else
		constexpr int send_flags = 0;
	#endif
		while (offset < size) {
			int budget = auth_budget();
			if (!budget) return false;
			emucap_set_sndtimeo_ms(fd, budget);
			ssize_t count = ::send(fd, reinterpret_cast<const char*>(bytes + offset), size - offset,
				send_flags);
			if (count <= 0) {
				if (count < 0 && emucap_sock_eintr()) continue;
				return false;
			}
			offset += (size_t)count;
		}
		return true;
	};
	if (!emucap_front_auth::Authenticate(front_key, launch_id, (std::uint16_t)emucap_port(),
			read_exact, write_all)) {
		emucap_closesock(fd);
		return;
	}

	// ── 동기 핸드셰이크(프레임루프 타이밍과 분리) ─────────────────────────────────
	// 서버는 accept 직후 hello 요청 한 줄을 보내고, 우리 응답을 blocking read_line(5s, src/live/tcp.rs
	// handshake_stream)으로 기다린다. GD-ROM 부팅은 인터프리터에서 ~50s로 느려 그동안 프레임루프
	// (vblank→emucap_service)가 굶는다. 핸드셰이크를 O_NONBLOCK + 프레임루프 service에만 맡기면(기존 경로)
	// 그 5s 안에 완전한 hello를 못 주고받아 서버가 불완전한 identity로 핸드셰이크해
	// 자기 세션을 foreign으로 오판했다. 그래서 O_NONBLOCK *전에*, connect 호출자(emu 스레드)에서 hello를
	// 원자적·동기적으로 완결한다 — 부팅이 아무리 느려도 핸드셰이크가 굶지 않고 완전한 identity가 즉시 간다.
	// (별도 소켓 스레드를 만들지 않는다 — cross-thread 상태접근 금지가 이 service 모델의 이유. 핸드셰이크도
	// emu 스레드에서.) g_fd를 먼저 세팅해야 handle()→reply_ok→send_line이 이 소켓으로 응답을 보낸다.
	g_fd = fd;
	g_rx.clear();
	g_tx.clear();
	g_tx_pos = 0;
	{
		// 블로킹 recv 타임아웃(SO_RCVTIMEO). 서버는 accept 직후 hello를 보내므로 보통 수 ms; 이 타임아웃은
		// 서버가 bind만 하고 accept 대기자가 없는(idle) 좁은 경우의 상한일 뿐이다. 2s로 잡아 idle-재연결 1회
		// 히치를 줄이되, 서버 handshake read_line(5s)보다 충분히 짧아 폴백 시 서버가 먼저 끊지 않는다.
		emucap_set_rcvtimeo_ms(fd, 2000);
		char tmp[8192];
		bool have_line = false;
		// hello 요청 한 줄(\n 종단)을 받을 때까지 blocking recv로 누적한다. 부분 수신이면 더 받는다.
		// guard는 서버가 \n 없이 바이트만 흘리는 병적 경우의 무한루프 방지(정상 경로는 1회 recv).
		for (int guard = 0; guard < 64 && !have_line; guard++) {
			ssize_t n = recv(fd, tmp, sizeof(tmp), 0);
			if (n <= 0) {
				if (n < 0 && emucap_sock_eintr()) continue;
				break;  // 타임아웃(EAGAIN/EWOULDBLOCK)·피어 종료 → 깨끗이 폴백
			}
			g_rx.append(tmp, (size_t)n);
			if (g_rx.find('\n') != std::string::npos) have_line = true;
		}
		// 받은 완성 라인(정상은 hello 1줄)을 처리하기 전에 nonblocking으로 전환한다. hello는 작아서 보통
		// 한 번에 전송되지만, 송신버퍼가 막혀도 아래 고정 횟수 drain 뒤 연결을 버려 부팅 스레드를 무한히
		// 붙잡지 않는다. 타임아웃으로 한 줄도 못 받았으면 g_rx를 프레임루프 service가 이어 처리한다.
		emucap_set_nonblock(fd);
		size_t pos;
		while ((pos = g_rx.find('\n')) != std::string::npos) {
			std::string l = g_rx.substr(0, pos);
			g_rx.erase(0, pos + 1);
			if (!l.empty()) handle(l);
		}
		for (int guard = 0; guard < 16 && g_fd >= 0 && !g_tx.empty(); guard++) {
			TxFlush status = flush_tx_once();
			if (status == TX_COMPLETE || status == TX_IDLE || status == TX_ERROR) break;
			emucap_sock_wait_ms(1);
		}
		if (g_fd >= 0 && !g_tx.empty()) {
			fprintf(stderr, "emucap: hello TX did not drain within bounded handshake budget\n");
			emucap_disconnect();
		}
	}
}
void send_line(const std::string& s) {
	if (g_fd < 0) return;
	const size_t line_size = s.size() + 1;
	const size_t remaining = g_tx.empty() ? 0 : g_tx.size() - g_tx_pos;
	if (s.size() >= TX_CAP || remaining > TX_CAP - line_size) {
		fprintf(stderr, "emucap: TX too large; dropping connection\n");
		emucap_disconnect();
		return;
	}
	if (!g_tx.empty() && g_tx_pos > 0) {
		g_tx.erase(0, g_tx_pos);
		g_tx_pos = 0;
	}
	g_tx.append(s);
	g_tx.push_back('\n');
	flush_tx_once();
}

// ── JSON(최소 추출/생성) ─────────────────────────────────────
std::string json_escape(const std::string& s) {
	std::string o;
	for (char c : s) {
		switch (c) {
		case '"':  o += "\\\""; break;
		case '\\': o += "\\\\"; break;
		case '\n': o += "\\n"; break;
		case '\r': o += "\\r"; break;
		case '\t': o += "\\t"; break;
		default:
			if ((unsigned char)c < 0x20) { char b[8]; snprintf(b, sizeof(b), "\\u%04x", c); o += b; }
			else o += c;
		}
	}
	return o;
}
// "key": "..." 의 문자열 값(최소 이스케이프 해제).
std::string json_str(const std::string& s, const char* key) {
	std::string pat = std::string("\"") + key + "\"";
	size_t k = s.find(pat);
	if (k == std::string::npos) return "";
	size_t c = s.find(':', k + pat.size());
	if (c == std::string::npos) return "";
	size_t i = c + 1;
	while (i < s.size() && (s[i] == ' ' || s[i] == '\t')) i++;
	if (i >= s.size() || s[i] != '"') return "";
	i++;
	std::string out;
	while (i < s.size() && s[i] != '"') {
		if (s[i] == '\\' && i + 1 < s.size()) {
			i++;
			char e = s[i];
			out += (e == 'n') ? '\n' : (e == 't') ? '\t' : e;
		} else {
			out += s[i];
		}
		i++;
	}
	return out;
}
// "key": N 의 숫자 값(strtol base 0 → 0x 16진 자동). envelope id와 params id 구분 위해 from에서 탐색.
bool json_num_from(const std::string& s, const char* key, long& out, size_t from) {
	std::string pat = std::string("\"") + key + "\"";
	size_t k = s.find(pat, from);
	if (k == std::string::npos) return false;
	size_t c = s.find(':', k + pat.size());
	if (c == std::string::npos) return false;
	size_t i = c + 1;
	while (i < s.size() && (s[i] == ' ' || s[i] == '\t' || s[i] == '"')) i++;
	// Windows(LLP64)는 long이 32비트라 strtol이 0x80000000 이상 DC 주소(0x8Cxxxxxx 캐시 미러)를
	// LONG_MAX로 saturate시킨다 — BP가 엉뚱한 주소에 걸리고 disasm이 딴 영역을 푼다. u64로 파싱해
	// 하위 32비트만 남기면 call site의 (uint32_t) 캐스트로 원값이 통과한다(64비트 long은 불변).
	out = (long)strtoull(s.c_str() + i, nullptr, 0);
	return true;
}
bool json_num(const std::string& s, const char* key, long& out) {
	return json_num_from(s, key, out, 0);
}
// "key": true/false/1/0 의 불리언 값(set_trace enabled·watch_register pause_on_hit).
bool json_bool(const std::string& s, const char* key, bool& out) {
	std::string pat = std::string("\"") + key + "\"";
	size_t k = s.find(pat);
	if (k == std::string::npos) return false;
	size_t c = s.find(':', k + pat.size());
	if (c == std::string::npos) return false;
	const char* p = s.c_str() + c + 1;
	while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
	if (!strncmp(p, "true", 4) || *p == '1') { out = true; return true; }
	if (!strncmp(p, "false", 5) || *p == '0') { out = false; return true; }
	return false;
}

// 바이너리를 base64로(screenshot PNG 응답용). 표준 알파벳, 패딩 포함.
std::string base64_encode(const u8* data, size_t len) {
	static const char* T =
	    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
	std::string out;
	out.reserve((len + 2) / 3 * 4);
	for (size_t i = 0; i < len; i += 3) {
		uint32_t n = (uint32_t)data[i] << 16;
		if (i + 1 < len) n |= (uint32_t)data[i + 1] << 8;
		if (i + 2 < len) n |= (uint32_t)data[i + 2];
		out += T[(n >> 18) & 63];
		out += T[(n >> 12) & 63];
		out += (i + 1 < len) ? T[(n >> 6) & 63] : '=';
		out += (i + 2 < len) ? T[n & 63] : '=';
	}
	return out;
}

void reply_ok(long id, const std::string& result_json) {
	char head[48];
	snprintf(head, sizeof(head), "{\"id\":%ld,\"ok\":true,\"result\":", id);
	send_line(std::string(head) + result_json + "}");
}
void reply_err(long id, const char* kind, const char* msg) {
	char head[96];
	snprintf(head, sizeof(head), "{\"id\":%ld,\"ok\":false,\"error\":{\"kind\":\"%s\",\"message\":\"", id, kind);
	send_line(std::string(head) + json_escape(msg) + "\"}}");
}

bool publish_native_failure(
	const char* operation,
	const char* reason,
	bool active,
	const char* execution_state) noexcept {
	try {
		std::lock_guard<std::mutex> lock(g_failure_artifact_mtx);
		if (g_failure_captured.load()) return false;
		std::string error;
		const bool written = emucap_publish_native_failure(
			"flycast-native",
			EMUCAP_BUILD_HASH,
			g_observed_frame.load(std::memory_order_relaxed),
			operation,
			reason,
			active,
			execution_state,
			&error);
		if (!written)
			fprintf(stderr, "emucap: cannot persist native adapter failure: %s\n", error.c_str());
		return written;
	} catch (const std::exception& error) {
		fprintf(stderr, "emucap: native adapter failure serialization failed: %s\n", error.what());
	} catch (...) {
		fprintf(stderr, "emucap: native adapter failure serialization failed\n");
	}
	return false;
}

void remember_active_native_failure(const char* operation, const char* reason) noexcept {
	g_internal_failure_active = true;
	snprintf(
		g_internal_failure_operation,
		sizeof(g_internal_failure_operation),
		"%s",
		operation != nullptr ? operation : "unknown");
	snprintf(
		g_internal_failure_reason,
		sizeof(g_internal_failure_reason),
		"%s",
		reason != nullptr ? reason : "unknown native adapter exception");
	(void)publish_native_failure(
		g_internal_failure_operation, g_internal_failure_reason, true, "unknown");
}

bool exclude_renderer_writes(long id) {
	if (!g_renderer_unverified
		&& rend_emucap_wait_writers(2000) == EmucapRenderFence::Result::complete)
		return true;
	g_renderer_unverified = true;
	g_frozen = true;
	g_step_remaining = 0;
	g_step_id = -1;
	g_input_override.set(0);
	if (!g_renderer_failure_pending.load())
		remember_active_native_failure("renderer_barrier", "renderer completion unverified; restart the managed session");
	if (id >= 0)
		reply_err(id, "emulator_error", "renderer completion unverified; restart the managed session");
	return false;
}

void recover_native_failure_after_status() noexcept {
	if (!g_internal_failure_active || g_renderer_unverified) return;
	const char* state = g_frozen ? "frozen" : "running";
	if (publish_native_failure(
			g_internal_failure_operation, g_internal_failure_reason, false, state)) {
		g_internal_failure_active = false;
	}
}

void flush_pending_internal_error(long id, const char* reason) noexcept {
	if (id < 0 || g_fd < 0) return;
	try {
		reply_err(id, "internal_error", reason);
		for (int guard = 0; guard < 16 && g_fd >= 0 && !g_tx.empty(); guard++) {
			const TxFlush status = flush_tx_once();
			if (status == TX_COMPLETE || status == TX_IDLE || status == TX_ERROR) break;
			emucap_sock_wait_ms(1);
		}
	} catch (...) {
	}
}

void contain_service_exception(const char* operation, const char* reason) noexcept {
	const long pending_id =
		g_test_adapter_exception_id >= 0 ? g_test_adapter_exception_id : g_step_id;
	g_frozen = true;
	flush_pending_internal_error(pending_id, reason);
	remember_active_native_failure(operation, reason);
	emucap_disconnect();
}

bool normalize_sync_advance(long id, long& count) {
	if (count < 1) count = 1;
	if (count <= MAX_SYNC_ADVANCE) return true;
	char msg[192];
	snprintf(msg, sizeof(msg),
	         "frame count %ld exceeds synchronous limit %ld; split the request and verify each terminal response",
	         count, MAX_SYNC_ADVANCE);
	reply_err(id, "bad_params", msg);
	return false;
}
// 지연 명령(run_frames/step) 진행 중 keepalive — 서버는 status:"working"을 건너뛰어 요청 타임아웃을
// 방지한다(긴 진행이 5초 읽기 타임아웃에 안 걸리게). 같은 id로 보내야 서버가 같은 호출로 인식한다.
void reply_working(long id) { reply_ok(id, "{\"status\":\"working\"}"); }

uint64_t monotonic_ms() {
	return (uint64_t)std::chrono::duration_cast<std::chrono::milliseconds>(
		std::chrono::steady_clock::now().time_since_epoch()).count();
}

int64_t monotonic_ns() {
	return (int64_t)std::chrono::duration_cast<std::chrono::nanoseconds>(
		std::chrono::steady_clock::now().time_since_epoch()).count();
}

void start_advance(long id, long frames) {
	g_step_id = id;
	g_step_remaining = frames;
	g_step_requested = frames;
	g_step_progress_ms = monotonic_ms();
	g_advance_deadline_ms = g_step_progress_ms + ADVANCE_BUDGET_MS;
}

bool advance_expired() {
	return g_step_id >= 0 && monotonic_ms() >= g_advance_deadline_ms;
}

bool observation_method(const std::string& method) {
	static const char* const names[] = {
		"hello", "status", "get_rom_info", "read_memory", "read_memory_batch", "find_pattern",
		"get_state", "screenshot", "save_state", "list_breakpoints", "poll_events", "disassemble",
		"get_trace", "call_stack", "execution_speed"};
	for (const char* name : names) {
		if (method == name) return true;
	}
	return false;
}

bool host_audio_enabled() { return (int)config::AudioVolume > 0; }

EmucapPacingObservation native_pacing() {
	EmucapPacingObservation o;
	o.percent = g_pace_percent;
	o.unlimited = g_pace_unlimited;
	o.fast_forward = settings.input.fastForwardMode;
	o.mute_audio = settings.aica.muteAudio;
	o.audio = host_audio_enabled();
	return o;
}

// Records one observation; a changed native tuple is a new policy revision.
EmucapPacingObservation observe_pacing() {
	const EmucapPacingObservation o = native_pacing();
	const std::string key = emucap_pacing_key(o);
	if (key != g_policy_key) {
		g_policy_revision++;
		g_policy_key = key;
	}
	return o;
}

std::string pacing_policy_json() {
	return emucap_pacing_policy_json(observe_pacing(), g_policy_revision);
}

void handle_execution_speed(long id, const std::string& line) {
	EmucapPacingRequest request;
	std::string error;
	if (!emucap_parse_pacing_request(line, request, error)) {
		reply_err(id, "bad_params", error.c_str());
		return;
	}
	const EmucapPacingObservation before = observe_pacing();
	const std::string previous = emucap_pacing_policy_json(before, g_policy_revision);
	if (request.query) {
		reply_ok(id, previous);
		return;
	}
	const std::uint32_t prior_percent = g_pace_percent;
	const bool prior_unlimited = g_pace_unlimited;
	g_pacing_control_unverified = true;
	g_pace_unlimited = request.unlimited;
	if (!request.unlimited) g_pace_percent = request.percent;
	// A new target starts now: a wait in progress ends and the clock re-anchors.
	g_pacer.reanchor();
	if (g_in_pacing_wait) g_pacing_released = true;
	if (!emucap_pacing_confirms(request, native_pacing())) {
		g_pace_percent = prior_percent;
		g_pace_unlimited = prior_unlimited;
		const bool restored = emucap_pacing_key(native_pacing()) == emucap_pacing_key(before);
		observe_pacing();
		g_pacing_control_unverified = !restored;
		reply_err(id, "emulator_error", restored
			? "execution_speed failed_restored: Flycast fast-forward or muted netplay audio owns the speed"
			: "execution_speed unverified: the previous policy was not restored");
		return;
	}
	const EmucapPacingObservation after = observe_pacing();
	g_pacing_control_unverified = false;
	reply_ok(id, std::string("{\"status\":\"completed\",\"state\":\"")
		+ (g_frozen ? "frozen" : "running") + "\",\"previous\":" + previous
		+ ",\"execution_speed\":" + emucap_pacing_policy_json(after, g_policy_revision)
		+ ",\"frame\":" + std::to_string(g_frame) + "}");
}

// 구조화 에러(균일 인터페이스): 미지원 memory_type은 silent-accept 말고 supported를 동반해
// 거부한다 — 친 시점에 in-context로 자가교정. Rust ProtocolError는 kind+message만 전달하므로(extra
// 필드는 드롭) field/value/supported를 message에 실어 에이전트에 노출한다.
void reply_unsupported_memtype(long id, const std::string& value) {
	std::string msg = "unsupported memory_type \"" + value +
	                  "\"; field=memory_type supported=" + kSupportedMemTypes;
	reply_err(id, "unsupported", msg.c_str());
}

struct DcButton {
	const char* name;
	u32 bit;
	bool canonical;
};

const DcButton kDcButtons[] = {
	{"a", DC_BTN_A, true}, {"b", DC_BTN_B, true}, {"c", DC_BTN_C, true},
	{"x", DC_BTN_X, true}, {"y", DC_BTN_Y, true}, {"z", DC_BTN_Z, true},
	{"d", DC_BTN_D, true}, {"start", DC_BTN_START, true},
	{"enter", DC_BTN_START, false}, {"return", DC_BTN_START, false},
	{"up", DC_DPAD_UP, true}, {"down", DC_DPAD_DOWN, true},
	{"left", DC_DPAD_LEFT, true}, {"right", DC_DPAD_RIGHT, true},
	{nullptr, 0, false},
};

bool dc_button_bit(const std::string& name, u32& bit) {
	for (const DcButton* b = kDcButtons; b->name; b++) {
		if (name == b->name) {
			bit = b->bit;
			return true;
		}
	}
	return false;
}

std::string dc_mask_to_buttons(u32 mask) {
	std::string out = "[";
	u32 seen = 0;
	bool first = true;
	for (const DcButton* b = kDcButtons; b->name; b++) {
		if (!b->canonical || !(mask & b->bit) || (seen & b->bit)) continue;
		if (!first) out += ",";
		out += "\""; out += b->name; out += "\"";
		first = false;
		seen |= b->bit;
	}
	out += "]";
	return out;
}

bool parse_buttons(const std::string& s, u32& mask, std::string& err) {
	mask = 0;
	size_t k = s.find("\"buttons\"");
	if (k == std::string::npos) return true;
	size_t lb = s.find('[', k), rb = s.find(']', k);
	if (lb == std::string::npos || rb == std::string::npos || rb < lb) {
		err = "buttons must be a list";
		return false;
	}
	std::vector<std::string> unknown;
	size_t i = lb + 1;
	while (i < rb) {
		size_t q1 = s.find('"', i);
		if (q1 == std::string::npos || q1 >= rb) break;
		size_t q2 = s.find('"', q1 + 1);
		if (q2 == std::string::npos || q2 > rb) {
			err = "malformed buttons array";
			return false;
		}
		std::string tok = s.substr(q1 + 1, q2 - q1 - 1);
		for (char& c : tok) c = (char)tolower((unsigned char)c);
		u32 bit = 0;
		if (dc_button_bit(tok, bit)) mask |= bit;
		else unknown.push_back(tok);
		i = q2 + 1;
	}
	if (!unknown.empty()) {
		err = "unsupported Dreamcast button";
		if (unknown.size() > 1) err += "s";
		err += ": ";
		for (size_t n = 0; n < unknown.size(); n++) {
			if (n) err += ",";
			err += unknown[n];
		}
		return false;
	}
	return true;
}

// ── 핸들러 ───────────────────────────────────────────────────
void handle_read_memory(long id, const std::string& line) {
	std::string mt = json_str(line, "memory_type");
	const DCRegion* r = find_region(mt);
	if (!r) { reply_unsupported_memtype(id, mt); return; }
	long addr = 0, len = 0;
	json_num(line, "address", addr);   // region 내 0-based 오프셋
	json_num(line, "length", len);
	if (len <= 0 || len > 0x100000) { reply_err(id, "bad_params", "length must be in 1..0x100000"); return; }
	if (addr < 0 || (uint64_t)addr + (uint64_t)len > (uint64_t)r->size) {
		char m[128];
		snprintf(m, sizeof(m), "address+length exceeds %s region size 0x%X", r->mt, (unsigned)r->size);
		reply_err(id, "bad_params", m); return;
	}
	std::string hex;
	hex.reserve((size_t)len * 2);
	for (long i = 0; i < len; i++) {
		u8 b = addrspace::read8((u32)(r->base + addr + i));
		char h[3]; snprintf(h, sizeof(h), "%02x", b);
		hex += h;
	}
	reply_ok(id, std::string("{\"hex\":\"") + hex + "\"}");
}
// Backing store of a region: main RAM, the linear 64-bit VRAM view and AICA RAM are plain host
// arrays, so reading them has no device side effects.
const u8* region_backing(const DCRegion& r) {
	RamRegion* backing = nullptr;
	size_t size = 0;
	if (r.base == 0x8C000000u) { backing = &mem_b; size = RAM_SIZE; }
	else if (r.base == 0x04000000u) { backing = &vram; size = VRAM_SIZE; }
	else if (r.base == 0x00800000u) { backing = &aica::aica_ram; size = ARAM_SIZE; }
	if (backing == nullptr || size < r.size) return nullptr;
	return &(*backing)[0];
}

std::string runtime_generation() {
	const char* launch_id = getenv("EMUCAP_LAUNCH_ID");
	if (launch_id && launch_id[0]) return launch_id;
	return "unmanaged-pid:" + std::to_string((long)getpid());
}

// Every range is validated before any read, then all are read at this one frozen stop.
void handle_read_memory_batch(long id, const std::string& line) {
	if (!g_frozen) {
		reply_err(id, "not_frozen", "read_memory_batch requires a frozen stop; call pause first");
		return;
	}
	std::vector<EmucapBatchRange> ranges;
	std::string error;
	if (!emucap_parse_batch_ranges(line, ranges, error)) {
		reply_err(id, "bad_params", error.c_str());
		return;
	}
	std::vector<const u8*> sources;
	for (size_t i = 0; i < ranges.size(); i++) {
		const DCRegion* r = find_region(ranges[i].memory_type);
		const u8* backing = r ? region_backing(*r) : nullptr;
		if (backing == nullptr || ranges[i].address > r->size
			|| ranges[i].length > r->size - ranges[i].address) {
			reply_err(id, "bad_params",
				("range " + std::to_string(i) + " is outside an advertised window").c_str());
			return;
		}
		sources.push_back(backing + ranges[i].address);
	}
	std::string reads;
	uint64_t total = 0;
	for (size_t i = 0; i < ranges.size(); i++) {
		std::string hex;
		hex.reserve((size_t)ranges[i].length * 2);
		for (uint64_t b = 0; b < ranges[i].length; b++) {
			char h[3];
			snprintf(h, sizeof(h), "%02x", sources[i][b]);
			hex += h;
		}
		if (!reads.empty()) reads += ",";
		reads += "{\"index\":" + std::to_string(i) + ",\"memory_type\":\"" + ranges[i].memory_type
			+ "\",\"address\":" + std::to_string(ranges[i].address) + ",\"length\":"
			+ std::to_string(ranges[i].length) + ",\"hex\":\"" + hex + "\"}";
		total += ranges[i].length;
	}
	const std::string epoch = "f" + std::to_string(g_frame) + "#s" + std::to_string(g_boundary_seq);
	reply_ok(id, "{\"state\":\"frozen\",\"consistency\":\"frozen_boundary\",\"boundary\":{"
		"\"runtime_generation\":\"" + json_escape(runtime_generation()) + "\",\"stop_epoch\":\""
		+ epoch + "\",\"memory_mapping_epoch\":\"" + epoch + "\",\"clocks\":[{\"domain\":"
		"\"flycast.vblank\",\"value\":" + std::to_string(g_frame) + "}]},\"total_bytes\":"
		+ std::to_string(total) + ",\"reads\":[" + reads + "]}");
}

void handle_write_memory(long id, const std::string& line) {
	std::string mt = json_str(line, "memory_type");
	const DCRegion* r = find_region(mt);
	if (!r) { reply_unsupported_memtype(id, mt); return; }
	long addr = 0;
	json_num(line, "address", addr);   // region 내 0-based 오프셋
	std::string hex = json_str(line, "hex");
	if (hex.empty() || hex.size() % 2 != 0) { reply_err(id, "bad_params", "hex must be a non-empty even-length hexadecimal string"); return; }
	uint64_t nbytes = hex.size() / 2;
	if (addr < 0 || (uint64_t)addr + nbytes > (uint64_t)r->size) {
		char m[128];
		snprintf(m, sizeof(m), "address+hex length exceeds %s region size 0x%X", r->mt, (unsigned)r->size);
		reply_err(id, "bad_params", m); return;
	}
	long n = 0;
	for (size_t i = 0; i + 1 < hex.size(); i += 2) {
		u8 b = (u8)strtol(hex.substr(i, 2).c_str(), nullptr, 16);
		addrspace::write8((u32)(r->base + addr + n), b);
		n++;
	}
	char buf[48];
	snprintf(buf, sizeof(buf), "{\"written\":%ld}", n);
	reply_ok(id, buf);
}
std::string live_registers(const char* prefix) {
	std::string out = "{";
	const auto add = [&](const std::string& name, uint32_t value) {
		if (out.size() > 1) out += ',';
		out += '"' + std::string(prefix) + name + "\":" + std::to_string(value);
	};
	for (size_t i = 0; i < 16; ++i) {
		const auto index = std::to_string(i);
		uint32_t fr, xf;
		std::memcpy(&fr, &Sh4cntx.fr[i], sizeof(fr));
		std::memcpy(&xf, &Sh4cntx.xf[i], sizeof(xf));
		add("r" + index, Sh4cntx.r[i]);
		add("fr" + index, fr);
		add("xf" + index, xf);
		if (i < 8) add("r_bank" + index, Sh4cntx.r_bank[i]);
	}
	add("pc", Sh4cntx.pc);
	add("pr", Sh4cntx.pr);
	add("sr", Sh4cntx.sr.getFull());
	add("gbr", Sh4cntx.gbr);
	add("vbr", Sh4cntx.vbr);
	add("ssr", Sh4cntx.ssr);
	add("spc", Sh4cntx.spc);
	add("sgr", Sh4cntx.sgr);
	add("dbr", Sh4cntx.dbr);
	add("mach", Sh4cntx.mac.h);
	add("macl", Sh4cntx.mac.l);
	add("fpul", Sh4cntx.fpul);
	add("fpscr", Sh4cntx.fpscr.full);
	return out + "}";
}

Json restored_field_json() {
	const auto& field = g_restored_field;
	Json result = {{"sha256", field.digest}, {"bytes", field.bytes}, {"epoch", field.epoch},
		{"receiver_frame", field.start_frame}, {"opening_tick", field.start_tick},
		{"clock_domain", "flycast.sh4_interpreter"}, {"first_dispatch", nullptr}, {"closing", nullptr}};
	if (field.has_first) {
		const auto& row = field.first;
		result["first_dispatch"] = {{"ordinal", row.ordinal}, {"tick", row.tick}, {"pc", row.pc},
			{"opcode", row.opcode}, {"slot_kind", row.slot_kind}, {"fetch_sr", row.fetch_sr},
			{"registers", Json::parse(row.registers_json())}};
	}
	if (field.closed)
		result["closing"] = {{"receiver_frame", field.start_frame + 1}, {"next_ordinal", field.end_ordinal},
			{"tick", field.end_tick}};
	return result;
}

void handle_get_state(long id) {
	std::string s = "{\"state\":" + live_registers("cpu.");
	if (g_pre_dispatch_park && Sh4Interpreter::Instance) {
		s += ",\"processor_observation\":{\"cpu_target\":\"main\",\"boundary\":\"pre_outer_dispatch\",\"pc\":"
			+ std::to_string(Sh4cntx.pc) + ",\"next_dispatch_ordinal\":" + std::to_string(g_emucap_dispatch_ordinal)
			+ ",\"runtime_generation\":\"" + json_escape(runtime_generation())
			+ "\",\"clock\":" + instruction_clock(Sh4Interpreter::Instance->instructionClock(), g_clock_epoch) + "}";
	}
	if (!g_restored_field.digest.empty())
		s += ",\"verified_restore_field\":" + restored_field_json().dump();
	reply_ok(id, s + "}");
}

// save/load_state: emucap 프로토콜은 path 기반(probe/regression). Flycast dc_savestate는 인덱스 기반이라
// raw Serializer/Deserializer로 내 path에 직접 쓴다(zip/헤더 우회, emucap 자족). vblank/frozen에서 호출되어
// scheduler callback 반환 후 SH-4가 멈춘 위치에서 renderer writer까지 배출한다.
std::vector<u8> snapshot_bytes(bool exact = false) {
	u32 timing_unit, timing_memory;
	Sh4Interpreter::Instance->saveTiming(timing_unit, timing_memory);
	Serializer sizer;            // 1패스: 크기 산출
	dc_serialize(sizer);
	size_t sz = sizer.size();
	if (!emucap_state_payload_size_valid(sz)) {
		throw std::runtime_error("state exceeds the 512 MiB managed artifact limit");
	}
	std::vector<u8> buf(sz + EMUCAP_FLYCAST_STATE_HEADER);
	emucap_state_header(buf, timing_unit, timing_memory);
	Serializer ser(buf.data() + EMUCAP_FLYCAST_STATE_HEADER, sz);
	dc_serialize(ser);           // 2패스: 실제 직렬화
	if (exact) {
		// The PVR TA list reserves its maximum capacity in the dry run.
		// Mark only the bytes actually produced by the second pass.
		buf.resize(EMUCAP_FLYCAST_STATE_HEADER + ser.size());
		emucap_state_header(buf, timing_unit, timing_memory);
	}
	return buf;
}
void handle_save_state(long id, const std::string& line) {
	if (!exclude_renderer_writes(id)) return;
	std::string path = json_str(line, "path");
	if (path.empty()) { reply_err(id, "bad_params", "path is required"); return; }
	if (!Sh4Interpreter::Instance) { reply_err(id, "unsupported", "state capture requires the interpreter continuation"); return; }
	try {
		auto buf = snapshot_bytes();
		EmucapAtomicFile::write(path, buf.data(), buf.size());
	} catch (std::exception& e) { reply_err(id, "io_error", e.what()); return; }
	reply_ok(id, "{\"status\":\"completed\"}");
}
void restore_bytes(const std::vector<u8>& buf, bool strict, bool& replacing) {
	u32 timing_unit, timing_memory;
	if (!emucap_state_parse(buf, timing_unit, timing_memory) || !Sh4Interpreter::Instance) {
		throw std::invalid_argument("state lacks a valid interpreter timing continuation");
	}
	Deserializer deser(buf.data() + EMUCAP_FLYCAST_STATE_HEADER,
	                   buf.size() - EMUCAP_FLYCAST_STATE_HEADER);
	if (!exclude_renderer_writes(-1)) throw std::runtime_error("renderer is not quiescent");
	replacing = true;
    if (emucap_fixed_aica_profile()) g_aica_fixed_state_replaced = true;
	emucap_clock_new_epoch();
	emu.loadstate(deser);
	rend_emucap_replace_generation();
	Sh4Interpreter::Instance->restoreTiming(timing_unit, timing_memory);
	// A state saved inside the vblank callback by an earlier build has no pending scanline
	// event; schedule the next one from the restored SPG state so the machine keeps running.
	if (!sh4_sched_is_scheduled(vblank_schid)) {
		if (strict) throw std::runtime_error("marked VBlank has no scheduled scanline");
		rescheduleSPG();
	}
	if (strict && deser.size() != buf.size() - EMUCAP_FLYCAST_STATE_HEADER)
		throw std::runtime_error("native deserializer did not consume the complete marked state");
	if (!exclude_renderer_writes(-1)) throw std::runtime_error("renderer is not quiescent");
}

void handle_load_state(long id, const std::string& line, bool verified) {
	std::string digest;
	size_t bytes = 0;
	if (verified && (!Sh4Interpreter::Instance || emu.getSh4Executor() != Sh4Interpreter::Instance || !g_frozen || g_step_remaining || g_pre_dispatch_park || !g_recording_at_vblank)) {
		reply_err(id, "unsafe_halt", "verified state restore requires a frozen interpreter VBlank");
		return;
	}
	std::string path = json_str(line, "path");
	if (path.empty()) { reply_err(id, "bad_params", "path is required"); return; }
	bool replacing = false;
	try {
		std::vector<u8> buf;
		try { buf = emucap_state_read(path.c_str()); }
		catch (const std::invalid_argument& e) { reply_err(id, "bad_params", e.what()); return; }
		if (verified) {
			const auto expected = Json::parse(line).at("params").at("expected_sha256").get<std::string>();
			digest = flycast_recording::sha256(buf.data(), buf.size());
			if (expected != digest) {
				reply_err(id, "bad_params", "state SHA-256 differs from expected_sha256");
				return;
			}
			bytes = buf.size();
		}
		restore_bytes(buf, false, replacing);
	} catch (std::exception& e) {
		if (replacing) {
			g_renderer_unverified = true;
			g_frozen = true;
			remember_active_native_failure("load_state", e.what());
		}
		reply_err(id, "io_error", e.what()); return;
	}
	{
		std::lock_guard<std::mutex> lk(g_fb_mtx);
		g_fb_fresh = false;
	}
	if (verified) {
		g_restored_field.digest = digest;
		g_restored_field.bytes = bytes;
		g_restored_field.start_frame = g_frame;
		g_restored_field.start_tick = Sh4Interpreter::Instance->instructionClock();
		g_restored_field.epoch = g_clock_epoch;
		g_emucap_dispatch_enabled = true;
		reply_ok(id, Json({{"status","completed"},{"bytes",bytes},{"sha256",digest}}).dump());
	} else
		reply_ok(id, "{\"status\":\"completed\"}");
}

// ── breakpoint(exec) ─────────────────────────────────────────
// SH-4 P0..P3 미러(같은 29비트 외부주소의 0x0C/0x8C/0xAC/0xCC… 폼)를 정규화된 29비트 폼으로 접는다.
// exec BP는 PC와 BP 양쪽을 이 폼으로 접어 비교하므로, get_state가 노출하는 PC 폼(캐시미러 0x8Cxxxxxx)이
// 아닌 언캐시드/물리 미러(0xAC/0x0C…)로 줘도 같은 명령에 걸린다(mirror-form BP의 조용한 미발화 방지).
// P4(온칩 0xE0000000+, 스토어큐·제어레지스터)는 PC가 실행하지 않으므로 접지 않는다.
static inline uint32_t sh4_fold_pc(uint32_t a) {
	return (a < 0xE0000000u) ? (a & 0x1FFFFFFFu) : a;
}
// g_bps에서 빠른 조회 집합 g_bp_addrs와 armed 플래그를 재구성한다(set/clear 후 호출).
// 조회 집합은 fold된 29비트 폼으로 채운다(EmuBp.addr는 list용으로 사용자가 준 원 폼을 보존).
void rearm_breakpoints() {
	g_bp_addrs.clear();
	for (const auto& b : g_bps) g_bp_addrs.insert(sh4_fold_pc(b.addr));
	g_emucap_bp_armed = !g_bp_addrs.empty();
}
void handle_set_breakpoint(long id, const std::string& line) {
	if (g_bps.size() >= 128) {
		reply_err(id, "bad_params", "breakpoint limit exceeded (128 active registrations)");
		return;
	}
	if (g_bp_next_id == std::numeric_limits<long>::max()) {
		reply_err(id, "bad_params", "breakpoint id space exhausted");
		return;
	}
	// exec(PC) BP만 지원. read/write 워치포인트는 메모리 접근 훅이 필요 → 미지원(거부).
	std::string kind = json_str(line, "kind");
	if (!kind.empty() && kind != "exec" && kind != "pc") {
		reply_err(id, "unsupported", "this adapter supports exec breakpoints only; read/write watchpoints require the GDB bridge");
		return;
	}
	long start = 0;
	if (!json_num(line, "start", start)) json_num(line, "address", start);  // start 우선, 없으면 address
	long bid = g_bp_next_id;
	g_bps.push_back(EmuBp{bid, (uint32_t)start});
	++g_bp_next_id;
	rearm_breakpoints();
	char buf[48];
	snprintf(buf, sizeof(buf), "{\"id\":%ld,\"set\":true}", bid);
	reply_ok(id, buf);
}
void handle_clear_breakpoint(long id, const std::string& line) {
	long bid = -1;
	// 봉투 id가 첫째라 둘째 "id"가 인자 — 최소 파서 한계로 재탐색.
	size_t first = line.find("\"id\"");
	if (first != std::string::npos) json_num_from(line, "id", bid, first + 4);
	size_t before = g_bps.size();
	std::vector<EmuBp> keep;
	for (const auto& b : g_bps) if (b.id != bid) keep.push_back(b);
	g_bps.swap(keep);
	rearm_breakpoints();
	char buf[48];
	snprintf(buf, sizeof(buf), "{\"cleared\":%zu}", before - g_bps.size());
	reply_ok(id, buf);
}
void handle_list_breakpoints(long id) {
	std::string arr = "[";
	for (size_t i = 0; i < g_bps.size(); i++) {
		char b[128];
		snprintf(b, sizeof(b), "%s{\"id\":%ld,\"kind\":\"exec\",\"start\":%u,\"end\":%u}",
		         i ? "," : "", g_bps[i].id, (unsigned)g_bps[i].addr, (unsigned)g_bps[i].addr);
		arr += b;
	}
	arr += "]";
	reply_ok(id, "{\"breakpoints\":" + arr + "}");
}
void handle_poll_events(long id) {
	std::string arr = "[";
	for (size_t i = 0; i < g_bp_hits.size(); i++) {
		char b[64];
		snprintf(b, sizeof(b), "%s{\"pc\":%u,", i ? "," : "", (unsigned)g_bp_hits[i].pc);
		arr += b;
		if (g_bp_hits[i].breakpoint_id > 0)
			arr += "\"breakpoint_id\":" + std::to_string(g_bp_hits[i].breakpoint_id) + ",";
		arr += "\"registers\":";
		arr += g_bp_hits[i].registers;  // {name:value} JSON(히트 순간 CPU 레지스터)
		arr += ",\"next_dispatch_ordinal\":" + std::to_string(g_bp_hits[i].ordinal);
		arr += ",\"clock\":" + instruction_clock(g_bp_hits[i].clock, g_bp_hits[i].epoch) + "}";
	}
	arr += "]";
	g_bp_hits.clear();
	const auto dropped = g_bp_hits_dropped;
	g_bp_hits_dropped = 0;
	reply_ok(id, "{\"events\":" + arr + ",\"dropped\":" + std::to_string(dropped) + "}");
}

// ── find_pattern / disassemble / get_rom_info(어댑터-위임 도구) ──
void handle_find_pattern(long id, const std::string& line) {
	std::string mt = json_str(line, "memory_type");
	const DCRegion* r = find_region(mt);
	if (!r) { reply_unsupported_memtype(id, mt); return; }
	std::string hex = json_str(line, "hex");
	long start = 0, length = 0, max_matches = 256, align = 1;   // start=region 내 0-based 오프셋
	json_num(line, "start", start);
	bool has_length = json_num(line, "length", length);
	json_num(line, "max_matches", max_matches);
	json_num(line, "align", align);
	if (hex.empty() || hex.size() % 2 != 0 || hex.size() > 2 * 0x1000000ull ||
        hex.find_first_not_of("0123456789abcdefABCDEF") != std::string::npos) { reply_err(id, "bad_params", "hex must be a non-empty even-length hexadecimal string"); return; }
	if (align < 1) align = 1;
	if (max_matches < 1) max_matches = 256;
	if (max_matches > 4096) max_matches = 4096;
	if (start < 0 || (uint64_t)start >= (uint64_t)r->size) {
		char m[128];
		snprintf(m, sizeof(m), "start exceeds %s region size 0x%X", r->mt, (unsigned)r->size);
		reply_err(id, "bad_params", m); return;
	}
	// length 미지정/<=0 → region의 남은 끝까지. 어댑터-내부 스캔이라 16MB도 ms 수준이므로 한 호출
	// 16MB까지 스캔한다(DC ram 16MB는 1콜로 전부; 매치 리스트는 max_matches·output_path가 제어).
	uint64_t available = (uint64_t)r->size - (uint64_t)start;
	uint64_t requested = (has_length && length > 0) ? (uint64_t)length : available;
	if (requested > available) requested = available;
	bool truncated = requested > 0x1000000ull;      // 한 호출 최대 16MB(초과 시 start를 옮겨 청크)
	uint64_t scan_len = truncated ? 0x1000000ull : requested;
	std::vector<u8> pat;
	for (size_t i = 0; i + 1 < hex.size(); i += 2) pat.push_back((u8)strtol(hex.substr(i, 2).c_str(), nullptr, 16));
	std::vector<u8> buf((size_t)scan_len);
	for (uint64_t i = 0; i < scan_len; i++) buf[(size_t)i] = addrspace::read8((u32)(r->base + start + i));
	std::string matches = "[";
	long count = 0;
	emucap_pattern_matches(buf.data(), buf.size(), pat.data(), pat.size(), [&](size_t off) {
        if (((uint64_t)start + off) % (uint64_t)align != 0) return true;
        if (count >= max_matches) { truncated = true; return false; }
        char b[24]; snprintf(b, sizeof(b), "%s%llu", count ? "," : "", (unsigned long long)((uint64_t)start + off));
        matches += b;
        ++count;
        return true;
    });
	matches += "]";
	char tail[112];
	snprintf(tail, sizeof(tail), ",\"count\":%ld,\"truncated\":%s,\"scanned\":%llu,\"start\":%ld}",
	         count, truncated ? "true" : "false", (unsigned long long)scan_len, start);
	reply_ok(id, "{\"matches\":" + matches + tail);
}
void handle_disassemble(long id, const std::string& line) {
	long addr = 0, count = 8;
	json_num(line, "address", addr);
	json_num(line, "count", count);
	if (count < 1) count = 1;
	if (count > 256) count = 256;
	std::string out = "[";
	for (long i = 0; i < count; i++) {
		u32 a = (u32)(addr + i * 2);                 // SH4 명령은 2바이트 고정
		u16 op = addrspace::read16(a);
		char buf[128]; buf[0] = 0;
		if (OpDesc[op]) OpDesc[op]->Disassemble(buf, a, op);
		char ab[20]; snprintf(ab, sizeof(ab), "0x%08X", (unsigned)a);
		out += i ? ",{\"addr\":\"" : "{\"addr\":\"";
		out += ab; out += "\",\"text\":\"";
		for (char* p = buf; *p; p++) {                // JSON 이스케이프
			unsigned char c = (unsigned char)*p;
			if (c == '"' || c == '\\') { out += '\\'; out += *p; }
			else if (c == '\t') out += ' ';
			else if (c >= 0x20) out += *p;
		}
		out += "\"}";
	}
	out += "]";
	reply_ok(id, out);
}
void handle_get_rom_info(long id) {
	std::string s = "{\"gameId\":\"" + json_escape(settings.content.gameId) +
	                "\",\"title\":\"" + json_escape(settings.content.title) +
	                "\",\"fileName\":\"" + json_escape(settings.content.fileName) + "\",\"system\":\"dreamcast\"}";
	reply_ok(id, s);
}

// ── 크래시경로 관측 헬퍼(trace/watch/callstack 공용) ──────────────────────────
// An armed watch may stop at the outer pre-fetch boundary.
// 셋 다 off면 armed=false → 인터프리터 핫루프 훅 비용 0.
void rebuild_trace_armed() { g_emucap_trace_armed = g_watch_enabled; }

// SH-4 레지스터를 이름으로 읽는다(watch_register용). get_state가 노출하는 "cpu.r0".."cpu.r15"/"cpu.pc" 등을
// 대소문자 무시·"cpu." 접두 무시로 매칭한다("r15"/"cpu.r15"/"pc"/"sp"(=r15) 모두 수용). Sh4cntx 직접 매핑
// (Flycast는 디버거 RegGroups가 없어 Mednafen의 read_register_by_name을 이 매핑으로 대체). 못 찾으면 false.
bool emucap_read_reg(const std::string& want, uint32_t& out) {
	std::string n;
	for (char c : want) n += (char)tolower((unsigned char)c);
	if (n.rfind("cpu.", 0) == 0) n = n.substr(4);  // "cpu." 접두 제거
	if (n.size() >= 2 && n[0] == 'r' && isdigit((unsigned char)n[1])) {
		char* end = nullptr;
		long idx = strtol(n.c_str() + 1, &end, 10);
		if (end && *end == 0 && idx >= 0 && idx <= 15) { out = Sh4cntx.r[idx]; return true; }
	}
	if (n == "sp")   { out = Sh4cntx.r[15]; return true; }  // SH-4 SP = R15
	if (n == "pc")   { out = Sh4cntx.pc;   return true; }
	if (n == "pr")   { out = Sh4cntx.pr;   return true; }
	if (n == "sr")   { out = Sh4cntx.sr.getFull(); return true; }
	if (n == "gbr")  { out = Sh4cntx.gbr;  return true; }
	if (n == "vbr")  { out = Sh4cntx.vbr;  return true; }
	if (n == "ssr")  { out = Sh4cntx.ssr;  return true; }
	if (n == "spc")  { out = Sh4cntx.spc;  return true; }
	if (n == "sgr")  { out = Sh4cntx.sgr;  return true; }
	if (n == "dbr")  { out = Sh4cntx.dbr;  return true; }
	if (n == "mach") { out = Sh4cntx.mac.h; return true; }
	if (n == "macl") { out = Sh4cntx.mac.l; return true; }
	if (n == "fpul") { out = Sh4cntx.fpul; return true; }
	return false;
}

// PC의 SH-4 명령을 call/return/other로 분류한다(shadow stack call_stack용). SH-4는 SH-2와 동일 인코딩:
// BSR (op&0xF000)==0xB000, BSRF Rn (op&0xF0FF)==0x0003, JSR @Rn (op&0xF0FF)==0x400B → CALL; RTS 0x000B → RETURN.
enum CallKind { CK_OTHER = 0, CK_CALL, CK_RETURN };
CallKind emucap_classify(uint16_t op) {
	if ((op & 0xF000) == 0xB000) return CK_CALL;   // BSR label
	if ((op & 0xF0FF) == 0x0003) return CK_CALL;   // BSRF Rn
	if ((op & 0xF0FF) == 0x400B) return CK_CALL;   // JSR @Rn
	if (op == 0x000B) return CK_RETURN;            // RTS
	return CK_OTHER;
}

// pc 1명령을 디스어셈블 텍스트로(get_trace/call_stack용, disassemble와 동일 OpDesc 경로). JSON 이스케이프는 호출부.
std::string emucap_disasm_text(uint32_t a, uint16_t op) {
	char buf[128]; buf[0] = 0;
	if (OpDesc[op]) OpDesc[op]->Disassemble(buf, a, op);
	return std::string(buf);
}

// set_trace(enabled): 실행추적 켜기/끄기. 켜면 인터프리터 훅이 매 명령 PC를 링버퍼에 기록한다(hunting 전용,
// 매 명령이라 느림 — 끝나면 끈다). 켤 때 링·shadow stack을 초기화한다.
void handle_set_trace(long id, const std::string& line) {
	bool enabled = false;
	json_bool(line, "enabled", enabled);
	if (enabled) {
		g_trace_ring.resize(TRACE_CAP);  // 링버퍼 확보·초기화
		g_trace_head = 0;
		g_trace_count = 0;
		g_trace_overwritten = 0;
		g_callstack.reserve(CALLSTACK_CAP);
		g_callstack.clear();
	}
	g_trace_enabled = enabled;
	g_emucap_dispatch_enabled = enabled || g_restored_field.needs_first();
	rebuild_trace_armed();  // armed 재계산(trace 활성→훅 무장, 비활성→watch도 없으면 비용 0)
	reply_ok(id, std::string("{\"enabled\":") + (enabled ? "true" : "false") + "}");
}

// get_trace(count): fatal quarantine에서는 always-on 512-PC ring, 평상시에는 opt-in hunting ring을 반환.
void handle_get_trace(long id, const std::string& line) {
	long count = 256;
	json_num(line, "count", count);
	if (count < 1) count = 1;
	const bool crash_ring = g_failure_captured.load();
	const uint64_t crash_sequence = g_emucap_crash_pc_sequence;
	const size_t crash_count = (size_t)std::min<uint64_t>(crash_sequence, EMUCAP_CRASH_PC_CAP);
	const size_t available = crash_ring ? crash_count : g_trace_count;
	const size_t capacity = crash_ring ? EMUCAP_CRASH_PC_CAP : TRACE_CAP;
	const size_t head = crash_ring
		? (size_t)(crash_sequence & (EMUCAP_CRASH_PC_CAP - 1)) : g_trace_head;
	size_t want = (size_t)count;
	if (want > available) want = available;
	std::string out = std::string("{\"trace_scope\":\"")
		+ (crash_ring ? "interpreter" : "opt_in") + "\",\"trace\":[";
	for (size_t i = 0; i < want; i++) {
		// 최근 want개: 링에서 (head-want)..(head-1) 순서. head는 다음 쓸 위치.
		size_t idx = (head + capacity - want + i) % capacity;
		uint32_t pc = crash_ring ? g_emucap_crash_pc_ring[idx] : g_trace_ring[idx].pc;
		char pcbuf[40];
		snprintf(pcbuf, sizeof(pcbuf), "%s{\"pc\":%u,\"text\":\"", i ? "," : "", (unsigned)pc);
		out += pcbuf;
		const auto opcode = crash_ring ? addrspace::read16(pc) : g_trace_ring[idx].opcode;
		out += json_escape(emucap_disasm_text(pc, opcode));
		out += '"';
		if (!crash_ring) {
			const auto& row = g_trace_ring[idx];
			out += ",\"ordinal\":" + std::to_string(row.ordinal) + ",\"frame\":" + std::to_string(row.frame)
				+ ",\"opcode\":" + std::to_string(row.opcode) + ",\"slot_kind\":" + std::to_string(row.slot_kind)
				+ ",\"fetch_sr\":" + std::to_string(row.fetch_sr) + ",\"clock\":" + instruction_clock(row.tick, row.epoch)
				+ ",\"registers\":" + row.registers_json();
		}
		out += '}';
	}
	out += "]";
	if (!crash_ring)
		out += ",\"ring_capacity\":" + std::to_string(TRACE_CAP) + ",\"overwritten\":" + std::to_string(g_trace_overwritten);
	out += "}";
	reply_ok(id, out);
}

// watch_register(register, min, max, pause_on_hit): register가 [min,max]를 벗어나는 명령에서 freeze한다
// (SP 폭주 등 derail 포착). register 이름은 get_state의 "cpu.r15"/"r15"/"sp"/"pc" 등. 매 명령 검사라 hunting 전용.
void handle_watch_register(long id, const std::string& line) {
	std::string reg = json_str(line, "register");
	if (reg.empty()) { reply_err(id, "bad_params", "register is required"); return; }
	uint32_t probe;
	if (!emucap_read_reg(reg, probe)) {
		std::string m = "register '" + reg +
		                "' was not found; read valid names from get_state (cpu.r0..cpu.r15, pc, pr, sr, gbr, vbr, sp)";
		reply_err(id, "bad_params", m.c_str());
		return;
	}
	long mn = 0, mx = 0;
	json_num(line, "min", mn);
	json_num(line, "max", mx);
	bool pause = true;
	json_bool(line, "pause_on_hit", pause);
	g_watch_reg = reg;
	g_watch_min = (uint32_t)mn;
	g_watch_max = (uint32_t)mx;
	g_watch_pause = pause;
	g_watch_enabled = true;
	rebuild_trace_armed();
	char buf[160];
	snprintf(buf, sizeof(buf), "{\"watching\":\"%s\",\"min\":%u,\"max\":%u}", json_escape(reg).c_str(),
	         (unsigned)g_watch_min, (unsigned)g_watch_max);
	reply_ok(id, buf);
}

// call_stack(): 현재 shadow stack(call-site PC 체인, 바깥→안)을 [{pc,text}]로 반환한다. set_trace(true)
// 선행 필요 — 추적 시작 이후의 call/return만 반영하며 스택 메모리 손상과 독립적이다.
void handle_call_stack(long id) {
	std::string out = "{\"call_stack\":[";
	for (size_t i = 0; i < g_callstack.size(); i++) {
		uint32_t pc = g_callstack[i].pc;  // g_callstack[0]=가장 바깥, back()=가장 안
		char pcbuf[40];
		snprintf(pcbuf, sizeof(pcbuf), "%s{\"pc\":%u,\"text\":\"", i ? "," : "", (unsigned)pc);
		out += pcbuf;
		out += json_escape(emucap_disasm_text(pc, g_callstack[i].opcode));
		out += "\"}";
	}
	out += "]}";
	reply_ok(id, out);
}

#include "emucap_saved_state.h"

// A staged optical image can take longer than the control read timeout to rehash.
void recording_progress(flycast_recording::Window& rec, uint64_t now, bool force = false) {
    if (!force && now - rec.last_progress < rec.progress_ms) return;
    if (!g_tx.empty() && flush_tx_once() != TX_COMPLETE) return;
    rec.last_progress = now;
    reply_ok(rec.id, Json({{"status", "working"}, {"capture_id", rec.capture}, {"sequence", rec.sequence++},
        {"frame", rec.frame}, {"frames", rec.frame - rec.start}, {"events", rec.events}, {"bytes", rec.bytes}}).dump());
}

void handle_record_window(long id, const std::string& line) {
    if (!recording_available() || (!g_elf_entry_park && (!g_recording_at_vblank || g_pre_dispatch_park)) || !g_bps.empty()
            || g_watch_enabled || g_step_id >= 0 || g_input_override.engaged()) {
        reply_err(id, "unsafe_halt", "recording requires the managed interpreter VBlank with its original media and no conflicting hooks");
        return;
    }
    try {
        const auto request = Json::parse(line).at("params");
        const auto& launch = launch_recording();
        const char* generation = getenv("EMUCAP_LAUNCH_ID");
        auto content = request.at("content_identity");
        content.erase("path_hint");
        if (!generation || request.at("launch_id") != generation || launch.at("content") != content)
            throw std::runtime_error("recording media or launch identity changed");

        const bool elf_entry = request.at("origin") == "launch_first_instruction";
        if (elf_entry != g_elf_entry_park || (elf_entry && (g_frame || g_emucap_dispatch_ordinal || Sh4cntx.pc != 0x8c010000)))
            throw std::runtime_error("SH-4 launch origin requires the untouched HLE ELF entry");
        const bool saved = request.at("origin") == "external_save_alignment";
        auto opening_frame = g_frame;
        auto opening_clock = emucap_aica_interpreter_selected() ? emucap_aica_work_cycles : Sh4Interpreter::Instance->instructionClock();
        auto opening_ordinal = emucap_aica_interpreter_selected() ? aica_trace.ordinal : g_emucap_dispatch_ordinal;
        const auto started = monotonic_ms();
        if (saved) {
            sh4_save::require_park();
            const auto& alignment = request.at("save_start").at("alignment");
            opening_frame = alignment.at("saved_frame").get<uint64_t>();
            opening_clock = alignment.at("opening_tick").get<uint64_t>();
            opening_ordinal = 0;
        }
        auto pending = std::make_unique<flycast_recording::Window>(id, request, launch.at("capability"),
            opening_frame, opening_ordinal, g_clock_epoch, opening_clock, started);
        if (elf_entry) pending->elf_opcode = launch.at("entry_opcode").get<uint16_t>();
        recording_progress(*pending, monotonic_ms(), true);
        bool matches = flycast_recording::file_matches(settings.content.path, content, [&] {
            const auto now = monotonic_ms();
            if (g_fd < 0 || now-pending->started >= pending->max_ms)
                throw std::runtime_error("recording admission disconnected or timed out");
            recording_progress(*pending, now);
        });
        if (!matches) throw std::runtime_error("recording media bytes changed");
        if (saved) {
            const auto& spec = request.at("save_start");
            const auto path = spec.at("path").get<std::string>();
            const auto bytes = emucap_state_read(path.c_str(), sh4_save::Final);
            pending->save_digest = flycast_recording::sha256(bytes.data(),bytes.size());
            if (spec.at("bytes") != bytes.size() || spec.at("sha256") != pending->save_digest)
                throw std::runtime_error("marked save member digest or size mismatch");
            Json marker;
            const auto state = sh4_save::parse(bytes,true,marker);
            if (marker != spec.at("alignment") || monotonic_ms()-started >= pending->max_ms)
                throw std::runtime_error("declared marked saved boundary differs or deadline expired");
            if (pending->maple && (!marker.contains("maple_queue_count") || marker.at("maple_queue_count") != 0))
                throw std::runtime_error("joint Maple saved origin requires a verified empty source queue");
            pending->first_tick = marker.at("first_tick");
            pending->first_cells = marker.at("first_cells_le");
            sh4_save::restore(state,marker);
            pending->epoch = g_clock_epoch;
        }
        if (pending->maple && (!g_fixed_boot_rtc_observed || !emucap_maple_standard_pad() ||
            !emucap_maple_identified_queue() || (saved && (!mapleDmaOut.empty() || emucap_maple_count != 0))))
            throw std::runtime_error("joint Maple origin requires standard port A and known pending requests");
        pending->arm(request, monotonic_ms());
        g_recording = std::move(pending);
        g_emucap_dispatch_enabled = g_recording->trace || g_trace_enabled;
        g_frozen = false;
    } catch (const std::exception& e) {
        reply_err(id, "bad_params", e.what());
    }
}

void handle_aica_trace(long id, const Json& p) {
    if (!emucap_aica_interpreter_selected() || !g_frozen)
        throw std::invalid_argument("AICA interpreter and frozen guest required");
    const std::string action = p.at("action");
    auto& t = aica_trace;
    Json out = {{"domain","flycast.aica_arm7_interpreter"},{"unit","modeled_arm7_work_cycle"},
        {"epoch",t.epoch},{"ordinal",t.ordinal},{"tick",emucap_aica_work_cycles},
        {"arm_resets",t.resets},{"arm_enabled",aica::arm::Arm7Enabled},{"frame",g_frame}};
    if (action == "start") t.start(p.at("capacity").get<size_t>());
    else if (action == "finish") {
        if (!t.active) throw std::invalid_argument("no active ARM7 interval in this epoch");
        t.active = false;
        t.sealed = (t.ordinal-t.begin == t.rows.size());
        out["complete"] = t.sealed;
        out["first_ordinal"] = t.begin;
        out["first_tick"] = t.begin_tick;
        out["retained"] = t.rows.size();
        out["dropped"] = t.ordinal-t.begin-t.rows.size();
    } else if (action == "read") {
        const auto i = p.at("offset").get<size_t>(), n = p.at("count").get<size_t>();
        if (!t.sealed || p.at("epoch").get<uint64_t>() != t.epoch
            || p.at("first_ordinal").get<uint64_t>() != t.begin || !n || n>128 || i>t.rows.size() || n>t.rows.size()-i)
            throw std::invalid_argument("unsealed, stale or out-of-range ARM7 trace page");
        Json rows = Json::array();
        for (size_t j=i; j<i+n; ++j) {
            const auto& r = t.rows[j];
            rows.push_back({{"ordinal",r.ordinal},{"tick",r.tick},{"arm_reset",r.reset},
                {"pc",r.pc},{"opcode",r.opcode},{"condition_passed",r.condition},
                {"cpsr",r.cpsr},{"spsr",r.spsr},{"spsr_valid",(r.cpsr&31)!=16 && (r.cpsr&31)!=31},{"r",r.r}});
        }
        out["rows"] = std::move(rows);
    } else if (action != "position") throw std::invalid_argument("unknown ARM7 trace action");
    reply_ok(id,out.dump());
}

void handle(const std::string& line) {
	std::string method = json_str(line, "method");
	long id = 0;
	json_num(line, "id", id);
	if (g_renderer_failure_pending.load() && !g_renderer_unverified)
		exclude_renderer_writes(-1);
	if (g_renderer_unverified && method != "hello" && method != "status"
		&& method != "get_failure_context") {
		reply_err(id, "emulator_error", "renderer completion unverified; restart the managed session");
		return;
	}
	if (g_pacing_control_unverified) {
		reply_err(id, "emulator_error", "execution_speed unverified: restart the managed session");
		return;
	}
	if (g_failure_active && !failure_method_allowed(method)) {
		reply_err(id, "crashed", "Flycast is quarantined at a fatal SH4 exception; mutation refused");
		return;
	}
	if (g_frozen && g_step_remaining == 0 && !g_renderer_unverified
		&& method != "hello" && method != "pause"
		&& !exclude_renderer_writes(id)) return;
	if (!observation_method(method)) g_boundary_seq++;
	if (method == "write_memory" || method == "set_input") {
        g_save_park_valid = false;
        g_elf_entry_park = false;
    }
	if (g_restored_field.observing() && (method == "write_memory" || method == "set_input")) {
		g_restored_field = {};
		g_emucap_dispatch_enabled = g_trace_enabled || (g_recording && g_recording->trace);
	}
	try {
		if (g_recording && method=="abort_recording") {
            if (json_str(line,"capture_id")==g_recording->capture) g_recording->failure="recording_aborted";
            reply_ok(id,"{}");return;
        }
        if (g_recording && method!="hello" && method!="status") { reply_err(id,"busy","recording owns guest progress");return; }
        if (method == "save_state_marked" || method == "calibrate_saved_dispatch") {
			try {
				const auto params=Json::parse(line).at("params");
				if (method == "save_state_marked") sh4_save::mark(id,params);
				else sh4_save::calibrate(id,params);
			} catch (const std::exception& e) { reply_err(id,"bad_params",e.what()); }
			return;
		}
        if (method=="aica_trace") {
            try {handle_aica_trace(id,Json::parse(line).at("params"));}
            catch (const std::exception& e) {reply_err(id,"bad_params",e.what());}
            return;
        }
        if (method=="record_window") { handle_record_window(id,line);return; }
        if (method == "hello") {
			std::string r = "{\"protocol_version\":1,\"system\":\"dreamcast\",\"adapter\":\"flycast-native\",\"build\":\"" EMUCAP_BUILD_HASH "\",\"name\":\"";
			const char* nm = getenv("EMUCAP_NAME");
			r += json_escape((nm && nm[0]) ? std::string(nm) : std::string(PROTOCOL_NAME));
			r += "\",\"methods\":[\"hello\",\"status\",\"read_memory\",\"write_memory\",\"get_state\","
			     "\"save_state\",\"load_state\",\"run_frames\",\"screenshot\","
			     "\"set_input\",\"pause\",\"resume\",\"step\",\"reset\","
			     "\"set_breakpoint\",\"clear_breakpoint\",\"clear_all_breakpoints\",\"list_breakpoints\",\"poll_events\","
			     "\"find_pattern\",\"disassemble\",\"get_rom_info\","
			     "\"set_trace\",\"get_trace\",\"watch_register\",\"call_stack\",\"dismiss_failure\","
			     "\"read_memory_batch\",\"execution_speed\"";
			if (Sh4Interpreter::Instance && emu.getSh4Executor() == Sh4Interpreter::Instance)
				r += ",\"load_state_verified\"";
			if (emucap_aica_interpreter_selected() && settings.platform.isConsole()) r += ",\"aica_trace\"";
			if (recording_available()) r += ",\"record_window\"";
			if (sh4_save::available()) r += ",\"save_state_marked\",\"calibrate_saved_dispatch\"";
			if (env_enabled("EMUCAP_ENABLE_TEST_FATAL")) r += ",\"test_fatal\"";
			if (env_enabled("EMUCAP_ENABLE_TEST_ADAPTER_EXCEPTION"))
				r += ",\"test_adapter_exception\"";
			r += "],"
			     // Advertise the memory types accepted by read_memory, write_memory, and find_pattern.
			     "\"memory_types\":[\"ram\",\"vram\",\"aica\"],"
			     "\"host_features\":[\"native_renderer_fence\"" + std::string(launch_recording().is_object() && launch_recording().value("elf_entry", false) ? ",\"controlled_start\"]," : "],") +
			     "\"state_groups\":[\"cpu\"],"
			     "\"cpu_targets\":[{\"id\":\"main\",\"aliases\":[\"sh4\"],\"default\":true,"
			     "\"disassembly_modes\":[\"auto\",\"sh4\"]}],"
			     "\"breakpoint_kinds\":[{\"kind\":\"exec\",\"range_unit\":\"address\","
			     "\"range_mode\":\"exact\",\"memory_type_used\":false,\"snapshot\":false}],"
			     "\"execution_limits\":{\"max_sync_advance_count\":";
			r += std::to_string(MAX_SYNC_ADVANCE);
			r += "}" + processor_clock_capability_field();
			r += ",\"execution_speed_capability\":" + emucap_pacing_capability_json(host_audio_enabled());
			r += ",\"memory_batch_capability\":{\"max_ranges\":64,\"max_range_bytes\":65536,"
			     "\"max_total_bytes\":65536,\"consistency\":\"frozen_boundary\","
			     "\"halt_kinds\":[\"vblank_park\",\"exec_breakpoint_park\"],\"windows\":[";
			for (size_t w = 0; w < sizeof(kDCRegions) / sizeof(kDCRegions[0]); w++) {
				if (w) r += ",";
				r += "{\"memory_type\":\"" + std::string(kDCRegions[w].mt) + "\",\"address\":0,\"length\":"
					+ std::to_string(kDCRegions[w].size) + "}";
			}
			r += "]}";
			r += ",\"contracts\":{\"catalog\":\"emucap-feature-contracts/v3\","
			     "\"active_exceptions\":[\"flycast.execution.instruction-step-absent\","
			     "\"flycast.call-stack.best-effort\",\"flycast.input-hold.port-zero-only\"]}}";
			if (recording_available()) {
                r.pop_back();
                r+=",\"recording\":"+launch_recording().at("capability").dump()+",\"host_build\":"+recording_host().dump()+"}";
            }
            if (!recording_available() && emucap_aica_interpreter_selected() && launch_recording().is_object() && !g_firmware.is_null()) {
                r.pop_back(); r += ",\"host_build\":" + recording_host().dump() + "}";
            }
            const char* content = getenv("EMUCAP_CONTENT");
			if (content && content[0] && !r.empty() && r.back() == '}') {
				std::string s(content);
				if (s.size() > 512) s.resize(512);
				r.pop_back();
				r += ",\"content\":\"" + json_escape(s) + "\"}";
			}
			const char* launch_id = getenv("EMUCAP_LAUNCH_ID");
			if (launch_id && launch_id[0] && !r.empty() && r.back() == '}') {
				std::string s(launch_id);
				if (s.size() > 128) s.resize(128);
				r.pop_back();
				r += ",\"launch_id\":\"" + json_escape(s) + "\"}";
			}
			reply_ok(id, r);
		} else if (method == "status") {
			std::string state = g_failure_captured.load() ? "crashed" : (g_renderer_unverified ? "unknown" : (g_frozen && g_step_remaining == 0 ? "frozen" : "running"));
			std::string result = "{\"connected\":true,\"frame\":" + std::to_string(g_frame)
				+ ",\"state\":\"" + state + "\",\"adapter\":\"flycast\""
				+ processor_clock_capability_field()
				+ ",\"input_override\":{\"observable\":true,\"engaged\":"
				+ (g_input_override.engaged() ? std::string("true") : std::string("false"))
				+ ",\"mode\":\"" + (g_input_override.engaged() ? std::string("persistent") : std::string("native"))
				+ "\",\"pressed_mask\":" + std::to_string(g_input_override.pressed_mask()) + "}"
				+ ",\"execution_limits\":{\"max_sync_advance_count\":" + std::to_string(MAX_SYNC_ADVANCE) + "}";
			{
				std::lock_guard<std::mutex> lk(g_fb_mtx);
				result += std::string(",\"framebuffer_fresh\":") + (g_fb_fresh ? "true" : "false");
			}
			if (g_failure_captured.load()) {
				result += ",\"reason\":\"" + json_escape(g_failure_reason) + "\""
					+ std::string(",\"failure_context_available\":")
					+ (g_failure_file_written ? "true" : "false")
					+ ",\"quarantine_active\":" + (g_failure_active ? std::string("true") : std::string("false"))
					+ ",\"dismissed\":" + (g_failure_dismissed ? std::string("true") : std::string("false"))
					+ ",\"epc\":" + std::to_string(g_failure_epc)
					+ ",\"incoming_event\":" + std::to_string(g_failure_event)
					+ ",\"trace_scope\":\"interpreter\"";
			}
			if (g_internal_failure_active) {
				result += ",\"adapter_failure_active\":true,\"adapter_failure_operation\":\""
					+ json_escape(g_internal_failure_operation) + "\"";
			}
			if (recording_available()) {
				Json recording={{"last",g_recording_last},{"active",g_recording!=nullptr}};
				if (g_elf_entry_park) {
                    recording["park_origin"]="launch_first_instruction";
                    result += ",\"launch_start\":{\"controlled\":true,\"boundary\":\"pre_first_instruction\",\"scope\":\"reios_elf_title_entry\"}";
                }
				if (g_fixed_boot_rtc_observed) recording["execution_profile"]=launch_recording().at("execution_profile");
				result+=",\"recording\":"+recording.dump();
			}
            result += std::string(",\"frame_capture_available\":")
				+ (g_capture_disabled.load() ? "false" : "true");
			result += ",\"execution_speed\":" + pacing_policy_json();
			result += "}";
			reply_ok(id, result);
			recover_native_failure_after_status();
		} else if (method == "dismiss_failure") {
			if (!g_failure_active) {
				reply_err(id, "no_active_failure", "no active fatal quarantine");
			} else {
				reply_ok(id, std::string("{\"dismissed\":true,\"process_will_exit\":")
					+ (g_failure_synthetic ? "false" : "true") + "}");
				for (int guard = 0; guard < 100 && g_fd >= 0 && !g_tx.empty(); guard++) {
					TxFlush status = flush_tx_once();
					if (status == TX_COMPLETE || status == TX_IDLE || status == TX_ERROR) break;
					emucap_sock_wait_ms(1);
				}
				g_failure_dismissed = true;
				g_failure_active = false;
			}
		} else if (method == "test_fatal" && env_enabled("EMUCAP_ENABLE_TEST_FATAL")) {
			g_synthetic_fatal_pending = true;
			reply_ok(id, "{\"scheduled\":true}");
		} else if (
			method == "test_adapter_exception"
			&& env_enabled("EMUCAP_ENABLE_TEST_ADAPTER_EXCEPTION")) {
			g_test_adapter_exception_id = id;
		} else if (method == "read_memory_batch") {
			handle_read_memory_batch(id, line);
		} else if (method == "execution_speed") {
			handle_execution_speed(id, line);
		} else if (method == "read_memory") {
			handle_read_memory(id, line);
		} else if (method == "write_memory") {
			handle_write_memory(id, line);
		} else if (method == "get_state") {
			handle_get_state(id);
		} else if (method == "save_state") {
			handle_save_state(id, line);
		} else if (method == "load_state" || method == "load_state_verified") {
			handle_load_state(id, line, method == "load_state_verified");
		} else if (method == "run_frames") {
			// N프레임 진행 후 완료 응답(지연 — emucap_service가 카운트다운). run_frames의
			// terminal state는 항상 running; frozen으로 끝내는 exact advance는 step이 소유한다.
			long n = 1;
			json_num(line, "n", n);
			if (!normalize_sync_advance(id, n)) return;
			g_frozen = false;
			start_advance(id, n);
		} else if (method == "set_input") {
            if (emucap_fixed_aica_profile()) {
                reply_err(id,"unsupported_input","fixed AICA profile supplies neutral input");
                return;
            }
			long port = 0;
			if (json_num(line, "port", port) && port != 0) {
				reply_err(id, "bad_params", "Flycast input supports only controller port 0");
				return;
			}
			// 홀드: Maple 소비 지점에서 kcode를 덮어쓴다. 빈 배열은 0 강제가 아니라 네이티브 입력권 반환.
			u32 mask = 0;
			std::string input_err;
			if (!parse_buttons(line, mask, input_err)) { reply_err(id, "bad_params", input_err.c_str()); return; }
			g_input_override.set(mask);
			char rbuf[256];
			snprintf(rbuf, sizeof(rbuf), "{\"applied\":true,\"applied_mask\":\"0x%08x\",\"applied_buttons\":%s}",
			         (unsigned)mask, dc_mask_to_buttons(mask).c_str());
			reply_ok(id, rbuf);
		} else if (method == "pause") {
			g_frozen = true;
			if (!exclude_renderer_writes(id)) return;
			reply_ok(id, "{\"state\":\"frozen\"}");
		} else if (method == "resume") {
			g_frozen = false;
			g_step_remaining = 0;
			g_step_id = -1;
			reply_ok(id, "{\"state\":\"running\"}");
		} else if (method == "step") {
			// 프레임 step(frozen에서). 명령 단위는 vblank-스핀 freeze 모델로 불가 → 명시 거부
			// (조용히 프레임 진행하면 1명령씩 좁히려던 호출이 수천 명령을 건너뛴다).
			std::string unit = json_str(line, "unit");
			if (unit == "instructions") {
				reply_err(id, "unsupported", "instruction stepping is unavailable; use step(unit=frames)");
				return;
			}
			long frames = 1;
			json_num(line, "frames", frames);
			if (!normalize_sync_advance(id, frames)) return;
			g_frozen = true;
			start_advance(id, frames);  // 완료 응답은 emucap_service가 frames 경과 후
		} else if (method == "step_instructions") {
			reply_err(id, "unsupported", "instruction stepping is unavailable with the vblank frame-freeze model; use frame step or run_frames");
		} else if (method == "reset") {
			// Stop() clears the current slice budget before the native reset runs.
			g_pre_dispatch_park = false;
			emu.requestReset();
			reply_ok(id, "{\"reset\":true}");
		} else if (method == "screenshot") {
			if (g_capture_disabled.load()) {
				reply_err(
					id,
					"internal_error",
					"frame capture was disabled after a native adapter exception; inspect get_failure_context");
				return;
			}
			// Renderer publication is ordered before the parked-owner fence.
			std::vector<u8> raw; int w = 0, h = 0; bool fresh = false;
			{
				std::lock_guard<std::mutex> lk(g_fb_mtx);
				raw = g_fb_raw; w = g_fb_w; h = g_fb_h; fresh = g_fb_fresh;
			}
			if (raw.empty() || w <= 0 || h <= 0) { reply_err(id, "no_frame", "no rendered frame is available"); return; }
			if (!fresh) {
				reply_err(id, "bad_state",
					"no fresh rendered frame exists after load_state; advance until the guest presents a frame");
				return;
			}
			std::vector<u8> png;
			emucap_encode_png(raw.data(), w, h, png);
			if (png.empty()) { reply_err(id, "io_error", "PNG encoding failed"); return; }
			reply_ok(id, std::string("{\"png_base64\":\"") + base64_encode(png.data(), png.size())
				+ "\",\"freshness\":\"current\",\"frame\":" + std::to_string(g_frame) + "}");
		} else if (method == "set_breakpoint") {
			handle_set_breakpoint(id, line);
		} else if (method == "clear_breakpoint") {
			handle_clear_breakpoint(id, line);
		} else if (method == "clear_all_breakpoints") {
			g_bps.clear();
			rearm_breakpoints();
			reply_ok(id, "{\"cleared\":true}");
		} else if (method == "list_breakpoints") {
			handle_list_breakpoints(id);
		} else if (method == "poll_events") {
			handle_poll_events(id);
		} else if (method == "find_pattern") {
			handle_find_pattern(id, line);
		} else if (method == "disassemble") {
			handle_disassemble(id, line);
		} else if (method == "get_rom_info") {
			handle_get_rom_info(id);
		} else if (method == "set_trace") {
			handle_set_trace(id, line);
		} else if (method == "get_trace") {
			handle_get_trace(id, line);
		} else if (method == "watch_register") {
			handle_watch_register(id, line);
		} else if (method == "call_stack") {
			handle_call_stack(id);
		} else {
			reply_err(id, "unknown_method", method.c_str());
		}
	} catch (const std::exception& e) {
		reply_err(id, "internal_error", g_pacing_control_unverified
		? "execution_speed unverified: native pacing operation threw" : e.what());
	} catch (...) {
		reply_err(id, "internal_error", g_pacing_control_unverified
		? "execution_speed unverified: native pacing operation threw" : "unknown exception");
	}
}

// The owner drains complete requests before acquiring another socket chunk.
// Retain at most one payload budget plus its delimiter; oversize retires the link.
bool receive_request_bytes() {
	static constexpr size_t RX_CAP = 8 * 1024 * 1024;
	const size_t newline = g_rx.find('\n');
	if ((newline == std::string::npos ? g_rx.size() : newline) > RX_CAP) {
		emucap_disconnect();
		return false;
	}
	if (newline != std::string::npos) return true;
	char tmp[8192];
	const size_t remaining = RX_CAP + 1 - g_rx.size();
	const ssize_t n = recv(g_fd, tmp, std::min(sizeof(tmp), remaining), 0);
	if (n == 0 || (n < 0 && !emucap_sock_wouldblock() && !emucap_sock_eintr())) {
		emucap_disconnect();
		return false;
	}
	if (n > 0) g_rx.append(tmp, static_cast<size_t>(n));
	const size_t end = g_rx.find('\n');
	if ((end == std::string::npos ? g_rx.size() : end) > RX_CAP) {
		emucap_disconnect();
		return false;
	}
	return true;
}

void serve_socket_once() {
	if (g_fd < 0) return;
	if (!g_tx.empty()) {
		flush_tx_once();
		if (g_fd < 0 || !g_tx.empty()) return;
	}
	if (!receive_request_bytes()) return;
	size_t pos;
	while ((pos = g_rx.find('\n')) != std::string::npos) {
		std::string l = g_rx.substr(0, pos);
		g_rx.erase(0, pos + 1);
		if (!l.empty()) handle(l);
		if (g_step_remaining > 0 || !g_frozen) break;
	}
}

// Requests a pacing wait answers in place. Waits run inside a frame on the emulation thread; none of
// these reads or changes guest state.
bool pacing_wait_method(const std::string& method) {
	static const char* const names[] = {
		"hello", "status", "get_rom_info", "poll_events", "list_breakpoints", "execution_speed",
		"read_memory_batch"};
	for (const char* name : names) {
		if (method == name) return true;
	}
	return false;
}

// One sleep slice of a pacing wait. Returns true to end the wait: a request that needs the vblank
// service is buffered, the policy changed, or an advance spent its host budget.
bool pacing_idle() {
	if (g_pacing_released) return true;
	if (g_step_id >= 0) {
		// An advance accepts no request until its terminal reply; keep its reply stream alive.
		if (!g_tx.empty()) flush_tx_once();
		if (g_tx.empty() && monotonic_ms() - g_step_progress_ms >= PROGRESS_INTERVAL_MS) {
			g_step_progress_ms = monotonic_ms();
			reply_working(g_step_id);
		}
		if (advance_expired()) g_pacing_released = true;
		return g_pacing_released;
	}
	if (g_fd < 0) {
		const uint64_t now = monotonic_ms();
		if (now - g_pacing_reconnect_ms < 20) return false;
		g_pacing_reconnect_ms = now;
		emucap_connect();
		if (g_fd < 0) return false;
	}
	if (!g_tx.empty()) {
		flush_tx_once();
		if (g_fd < 0 || !g_tx.empty()) return false;
	}
	if (!receive_request_bytes()) return false;
	size_t pos;
	while (!g_pacing_released && (pos = g_rx.find('\n')) != std::string::npos) {
		const std::string line = g_rx.substr(0, pos);
		if (!line.empty() && !pacing_wait_method(json_str(line, "method"))) {
			g_pacing_released = true;
			break;
		}
		g_rx.erase(0, pos + 1);
		if (!line.empty()) handle(line);
	}
	return g_pacing_released;
}

}  // namespace

bool emucap_audio_wait() { return emucap_pacing_device_wait(native_pacing()); }

bool emucap_vsync_released() { return g_pace_unlimited || g_pace_percent > 100; }

void emucap_pace_samples(uint32_t samples) {
	try {
		if (g_pace_unlimited) {
			g_pacer.reanchor();
			return;
		}
		const int64_t deadline = g_pacer.deadline_after(samples, g_pace_percent, monotonic_ns());
		for (;;) {
			const int64_t remaining = deadline - monotonic_ns();
			if (remaining <= 0) return;
			usleep((useconds_t)std::min<int64_t>(remaining / 1000, 10000));
			g_in_pacing_wait = true;
			const bool released = pacing_idle();
			g_in_pacing_wait = false;
			if (released) {
				g_pacer.reanchor();
				return;
			}
		}
	} catch (const std::exception& error) {
		g_in_pacing_wait = false;
		contain_service_exception("pacing_wait", error.what());
	} catch (...) {
		g_in_pacing_wait = false;
		contain_service_exception("pacing_wait", "unknown native adapter exception");
	}
}

void emucap_capture_fatal_sh4(
	const char* reason,
	uint32_t epc,
	uint32_t incoming_event,
	uint32_t existing_expevt,
	uint32_t existing_intevt,
	uint32_t tea) noexcept {
	// Copy all SH4 and ring fields before any file, socket, allocation-heavy, or quarantine work.
	EmucapSh4FailureSnapshot snapshot;
	snapshot.observed_at_unix_ms = unix_time_ms();
	snapshot.frame = g_frame;
	snapshot.epc = epc;
	snapshot.incoming_event = incoming_event;
	snapshot.existing_expevt = existing_expevt;
	snapshot.existing_intevt = existing_intevt;
	snapshot.tea = tea;
	for (size_t i = 0; i < snapshot.r.size(); i++) snapshot.r[i] = Sh4cntx.r[i];
	for (size_t i = 0; i < snapshot.r_bank.size(); i++) snapshot.r_bank[i] = Sh4cntx.r_bank[i];
	snapshot.pc = Sh4cntx.pc;
	snapshot.pr = Sh4cntx.pr;
	snapshot.gbr = Sh4cntx.gbr;
	snapshot.vbr = Sh4cntx.vbr;
	snapshot.mach = Sh4cntx.mac.h;
	snapshot.macl = Sh4cntx.mac.l;
	snapshot.sr = Sh4cntx.sr.getFull();
	snapshot.ssr = Sh4cntx.ssr;
	snapshot.spc = Sh4cntx.spc;
	snapshot.sgr = Sh4cntx.sgr;
	snapshot.dbr = Sh4cntx.dbr;
	snapshot.fpul = Sh4cntx.fpul;
	snapshot.fpscr = Sh4cntx.fpscr.full;
	for (size_t i = 0; i < EMUCAP_CRASH_PC_CAP; i++)
		snapshot.pc_ring[i] = g_emucap_crash_pc_ring[i];
	const uint64_t crash_sequence = g_emucap_crash_pc_sequence;
	snapshot.pc_ring_head = (size_t)(crash_sequence & (EMUCAP_CRASH_PC_CAP - 1));
	snapshot.pc_ring_count = (size_t)std::min<uint64_t>(crash_sequence, EMUCAP_CRASH_PC_CAP);

	g_failure_active = true;
	{
		std::lock_guard<std::mutex> lock(g_failure_artifact_mtx);
		g_failure_captured.store(true);
	}
	g_failure_dismissed = false;
	g_failure_synthetic = incoming_event == 0xFFFFFFFFu;
	g_failure_shutdown_requested.store(false);
	g_failure_file_written = false;
	g_failure_epc = epc;
	g_failure_event = incoming_event;
	try {
		g_failure_reason = reason != nullptr ? reason : "Fatal SH4 exception";
		snapshot.reason = g_failure_reason;
		const char* launch_id = getenv("EMUCAP_LAUNCH_ID");
		snapshot.launch_id = launch_id != nullptr ? launch_id : "";
		snapshot.emulator_build = EMUCAP_BUILD_HASH;
		const char* content = getenv("EMUCAP_CONTENT");
		snapshot.content = content != nullptr ? content : "";
		const std::string failure_json = emucap_failure_json(snapshot);
		#ifdef _WIN32
		const wchar_t* failure_path = _wgetenv(L"EMUCAP_FAILURE_FILE");
		if (failure_path != nullptr && failure_path[0] != L'\0') {
			std::string error;
			g_failure_file_written = emucap_write_failure_atomic_wide(
				failure_path, failure_json, &error);
		#else
		const char* failure_path = getenv("EMUCAP_FAILURE_FILE");
		if (failure_path != nullptr && failure_path[0] != '\0') {
			std::string error;
			g_failure_file_written = emucap_write_failure_atomic(failure_path, failure_json, &error);
		#endif
			if (!g_failure_file_written)
				fprintf(stderr, "emucap: cannot persist fatal context: %s\n", error.c_str());
		} else {
			fprintf(stderr, "emucap: EMUCAP_FAILURE_FILE missing; fatal context is live-only\n");
		}
	} catch (const std::exception& error) {
		fprintf(stderr, "emucap: fatal snapshot serialization failed: %s\n", error.what());
	} catch (...) {
		fprintf(stderr, "emucap: fatal snapshot serialization failed\n");
	}

	// SH-4 is held here; drain host writers before exposing fatal-state observations.
	exclude_renderer_writes(-1);
	const uint64_t hold_ms = failure_hold_ms();
	const auto started = std::chrono::steady_clock::now();
	while (g_failure_active && !g_failure_shutdown_requested.load()) {
		if (hold_ms != 0) {
			const uint64_t elapsed = (uint64_t)std::chrono::duration_cast<std::chrono::milliseconds>(
				std::chrono::steady_clock::now() - started).count();
			if (elapsed >= hold_ms) {
				fprintf(stderr, "emucap: fatal quarantine hold expired after %llu ms\n",
					(unsigned long long)elapsed);
				g_failure_active = false;
				break;
			}
		}
		try {
			if (g_fd < 0) emucap_connect();
			if (g_fd >= 0) serve_socket_once();
		} catch (const std::exception& error) {
			fprintf(stderr, "emucap: fatal quarantine socket service failed: %s\n", error.what());
			emucap_disconnect();
		} catch (...) {
			fprintf(stderr, "emucap: fatal quarantine socket service failed\n");
			emucap_disconnect();
		}
		emucap_sock_wait_ms(2);
	}
	// Flycast's normal fatal catch calls dc_exit(), whose unload path can wait forever after this
	// blocked exception. Quarantine completion is a lifecycle decision, not recovery: terminate on
	// dismiss, deadline, or UI shutdown without re-entering cleanup on corrupted guest state.
	if (!g_failure_synthetic)
		std::_Exit(EXIT_FAILURE);
	if (g_failure_synthetic && g_failure_dismissed) {
		std::lock_guard<std::mutex> lock(g_failure_artifact_mtx);
		g_failure_captured.store(false);
	}
}

// Renderer-thread failure must survive even if native stop removes the socket owner.
void emucap_renderer_failed(const char* reason) noexcept {
	g_renderer_failure_pending.store(true);
	rend_emucap_fail_writers();
	g_capture_disabled.store(true);
	(void)publish_native_failure("renderer", reason, true, "unknown");
}

void emucap_notify_shutdown() noexcept {
	g_failure_shutdown_requested.store(true);
	rend_emucap_fail_writers();
}

// vblank마다(emu 스레드). 예외는 프레임 루프 밖으로 내보내지 않고 현재 요청과 세션을 닫는다.
void emucap_service() {
	try {
		g_frame++;
		g_observed_frame.store(g_frame, std::memory_order_relaxed);
		// 입력 주입은 MapleConfigMap::GetInput(emu 스레드 소비 지점)의 pjs->kcode override에서 이뤄진다
		// (maple_cfg.cpp, build.sh 주입). 여기선 kcode[] 전역을 쓰지 않는다: 게임 입력엔 불필요(GetInput
		// override가 항상 이김)하고 UI 스레드 gamepad 핸들러와 경쟁하므로 주입 상태는 emucap_kcode()에서 합친다.
		g_pacing_released = false;
		if (g_fd < 0 && !g_frozen) { emucap_connect(); return; }   // running이면 매 프레임 재연결 시도
		// step(frames)/run_frames: 카운트다운 — 이 프레임은 진행시킨다(return → vblank 반환 → 1프레임 진행).
        if (g_step_remaining > 0) {
            if (!g_tx.empty()) flush_tx_once();
			// 긴 진행은 1초마다 keepalive를 보내 서버 읽기 타임아웃(5s)을 막는다(인터프리터나 느린
			// pacing에서 수백 프레임이 5s를 넘는다). 서버는 status:"working"을 건너뛰므로 같은 호출이 유지된다.
			if (g_step_id >= 0 && g_tx.empty() && monotonic_ms() - g_step_progress_ms >= PROGRESS_INTERVAL_MS) {
				g_step_progress_ms = monotonic_ms();
				reply_working(g_step_id);
			}
			g_step_remaining--;
			if (g_step_remaining > 0 && advance_expired()) {
				g_boundary_reply_id = g_step_id;
				g_boundary_reply = "{\"status\":\"interrupted\",\"reason\":\"host_deadline\","
					"\"unit\":\"frames\",\"requested\":" + std::to_string(g_step_requested)
					+ ",\"completed\":" + std::to_string(g_step_requested - g_step_remaining)
					+ ",\"frame\":" + std::to_string(g_frame) + ",\"state\":\"frozen\"}";
				g_step_id = -1;
				g_step_remaining = 0;
				g_frozen = true;
			} else if (g_step_remaining == 0 && g_step_id >= 0) {
				char buf[96];
				snprintf(buf, sizeof(buf), "{\"status\":\"completed\",\"frame\":%llu,\"state\":\"%s\"}",
					(unsigned long long)g_frame, g_frozen ? "frozen" : "running");
				g_boundary_reply_id = g_step_id;
				g_boundary_reply = buf;
				g_step_id = -1;
			}
			// A step parks at the vblank it reports; run_frames stays running.
			if (g_step_remaining > 0) {
				if (g_restored_field.observing()) {
					g_restore_field_sample_only = true;
					g_emucap_park_pending = true;
				}
				return;
			}
		}

		// Dispatch requests and terminal replies after the scheduler callback returns.
		g_emucap_park_pending = true;
	} catch (const std::exception& error) {
		contain_service_exception("service", error.what());
	} catch (...) {
		contain_service_exception("service", "unknown native adapter exception");
	}
}

// Spin serving only the socket, so no guest instruction runs until a resume or step. A lost
// connection is re-established in place, like emucap_bp_spin, so the frozen scene is kept.
static bool publish_park_observations(bool post_opcode) {
	g_recording_at_vblank = !g_pre_dispatch_park;
	g_save_park_valid = g_recording_at_vblank;
	g_park_kind = g_pre_dispatch_park ? nullptr : post_opcode ? "post_opcode" : "post_scheduler";
	if (g_recording_at_vblank && g_restored_field.observing()) {
		auto& field = g_restored_field;
		if (g_frame == field.start_frame + 1 && field.epoch == g_clock_epoch &&
				(field.has_first || g_emucap_dispatch_ordinal == 0)) {
			field.closed = true;
			field.end_tick = Sh4Interpreter::Instance->instructionClock();
			field.end_ordinal = g_emucap_dispatch_ordinal;
		} else {
			field = {};
		}
		g_emucap_dispatch_enabled = g_trace_enabled || (g_recording && g_recording->trace);
	}
	if (g_calibration && !g_pre_dispatch_park) sh4_save::complete_calibration();
	if (g_restore_field_sample_only) {
		g_restore_field_sample_only = false;
		g_recording_at_vblank = false;
		return true;
	}
	if (g_recording) {
            auto& rec=*g_recording;
            const auto ord = rec.arm7 ? aica_trace.ordinal : g_emucap_dispatch_ordinal;
            const auto tick = rec.arm7 ? emucap_aica_work_cycles : Sh4Interpreter::Instance->instructionClock();
            if (rec.boundary(g_frame,ord,g_clock_epoch,tick,monotonic_ms())) {
                g_boundary_reply_id=rec.id;
                const auto t=rec.terminal(g_frame,ord,g_clock_epoch,monotonic_ms());
                g_recording_last={{"capture_id",rec.capture},{"operation_outcome",t.at("operation_outcome")},
                    {"execution_outcome",t.at("execution_outcome")},{"integrity",t.at("integrity")},
                    {"reason",t.at("reason")},{"cleanup",t.at("cleanup")},{"final_execution_state","frozen"},{"final_frame",g_frame},
                    {"counters",{{"frames",t.at("frames")},{"events",rec.events},{"bytes",rec.bytes},{"dropped",t.at("dropped")}}}};
                g_boundary_reply=t.dump();
                g_recording.reset(); g_emucap_dispatch_enabled=g_trace_enabled; g_frozen=true;
            }
        }
	return false;
}

void emucap_park(bool post_opcode) {
	g_emucap_park_pending = false;
	try {
		if (publish_park_observations(post_opcode)) return;
		const bool stopping = g_frozen && g_step_remaining == 0;
		if (stopping) exclude_renderer_writes(-1);
		if (g_boundary_reply_id >= 0) {
			const long id = g_boundary_reply_id;
			g_boundary_reply_id = -1;
			if (g_renderer_unverified)
				reply_err(id, "emulator_error", "renderer completion unverified; restart the managed session");
			else
				reply_ok(id, g_boundary_reply);
			g_boundary_reply.clear();
		}
		// The first service call can release an already frozen owner.
		bool pacing_parked = stopping;
		do {
			if (g_failure_shutdown_requested.load()) break;
			if (g_fd < 0) emucap_connect();
			if (g_fd >= 0) serve_socket_once();
			if (g_test_adapter_exception_id >= 0)
				throw std::runtime_error("injected native adapter service exception");
			if (g_synthetic_fatal_pending) {
				g_synthetic_fatal_pending = false;
				emucap_capture_fatal_sh4("Synthetic SH4 fatal (test gate)", Sh4cntx.pc, 0xFFFFFFFFu, 0, 0, 0);
			}
			if (!g_frozen || g_step_remaining > 0) break;
			pacing_parked = true;
			usleep(2000);
		} while (true);
		g_recording_at_vblank = false;
		if (pacing_parked) g_pacer.reanchor();
	} catch (const std::exception& error) {
		contain_service_exception("park", error.what());
	} catch (...) {
		contain_service_exception("park", "unknown native adapter exception");
	}
}

// 입력 소비 지점(MapleConfigMap::GetInput, emu 스레드 maple DMA)에서 직접 override하기 위한 헬퍼.
// kcode[] 전역 쓰기는 os_UpdateInputState(UI 스레드)가 매 프레임 리셋해 경합·드롭이 났다 → 게임이
// 실제 읽는 pjs->kcode를 GetInput에서 덮으면 emu 스레드 동기라 경합 zero(결정론적 입력).
bool emucap_input_engaged() { return g_input_override.engaged(); }
uint32_t emucap_kcode() { return g_input_override.kcode(); }  // Active-low: pressed bits are clear.

// 인터프리터 Run() 훅(주입)이 매 명령 전 호출 — pc가 exec BP면 true. armed(전역 bool)가 true일 때만
// 불리므로(핫루프 보호) 여기선 집합 조회만. emu 스레드 단독 접근이라 락 불필요.
bool emucap_exec_bp_check(uint32_t pc) { return g_bp_addrs.find(sh4_fold_pc(pc)) != g_bp_addrs.end(); }

// 히트 순간 CPU 레지스터를 {name:value} JSON으로 — exec BP 히트에 pc뿐 아니라 D0등 문맥을 싣는다(MD와 동형).
// Flycast BP는 exec 전용이라 firehose 걱정이 없어 모든 히트에 캡처한다(예: 렌더진입 collect BP+step으로
// registers.rN=문자코드를 쌓아 화면텍스트와 대조 → 인코딩테이블 추출, MD 어댑터 워크플로와 동일).


// BP 히트 시(명령 실행 직전) 그 자리에서 정지 — 히트 PC를 기록하고 frozen 스핀하며 소켓을 서비스한다.
// resume(g_frozen=false) 또는 step/run_frames(g_step_remaining>0) 시 반환 → 호출부가 BP 명령을 실행하고
// 진행을 잇는다. 명령-정밀(BP 주소에서 정확히 멈춤). emu 스레드라 락 불필요.
static void record_breakpoint_hit(uint32_t pc, bool execution_breakpoint) {
	const auto registers = live_registers("");
	const auto clock = Sh4Interpreter::Instance->instructionClock();
	const auto append = [&](long breakpoint_id) {
		if (g_bp_hits.size() < 4096)
			g_bp_hits.push_back({breakpoint_id, pc, registers, clock, g_clock_epoch, g_emucap_dispatch_ordinal});
		else
			++g_bp_hits_dropped;
	};
	if (execution_breakpoint) {
		// Retain every matching identity now, including SH-4 address aliases.
		// A later clear must not erase the origin of an already queued hit.
		for (const auto& breakpoint : g_bps)
			if (sh4_fold_pc(breakpoint.addr) == sh4_fold_pc(pc))
				append(breakpoint.id);
	} else {
		append(0); // A register watch is not an execution-breakpoint hit.
	}
}

void emucap_sh4_dispatch(uint64_t ordinal, Sh4Context& ctx, uint16_t op, uint8_t slot,
                         uint32_t fetch_sr, uint64_t tick) {
	if (g_restored_field.needs_first()) {
		auto& field = g_restored_field;
		if (ordinal == 0 && field.epoch == g_clock_epoch) {
			field.first.capture(ctx, op, slot, fetch_sr, ordinal, g_clock_epoch, g_frame, tick);
			field.has_first = true;
		} else {
			field = {};
		}
		g_emucap_dispatch_enabled = g_trace_enabled || (g_recording && g_recording->trace);
	}
	if (g_recording && g_recording->trace) {
        auto& rec=*g_recording;
        if(!rec.arm7 && rec.failure.empty()) {
            EmucapSh4Dispatch r;
            r.capture(ctx,op,slot,fetch_sr,ordinal,g_clock_epoch,rec.frame,tick);
            rec.dispatch(r);
        }
        if ((ordinal & 1023)==0) {
            auto now=monotonic_ms();
            if(now-rec.started>=rec.max_ms && rec.failure.empty()) rec.failure="host_deadline_exceeded";
            recording_progress(rec, now);
        }
    }
    if (!g_trace_enabled) return;
    g_trace_ring[g_trace_head].capture(ctx, op, slot, fetch_sr, ordinal, g_clock_epoch, g_frame, tick);
	g_trace_head = (g_trace_head + 1) % TRACE_CAP;
	if (g_trace_count < TRACE_CAP) ++g_trace_count;
	else ++g_trace_overwritten;

	const uint32_t sp = ctx.r[15];
	if (!g_callstack.empty() && sp < g_callstack.back().sp)
		g_callstack.back().established = true;
	bool popped = false;
	while (!g_callstack.empty() && g_callstack.back().established && sp >= g_callstack.back().sp) {
		g_callstack.pop_back();
		popped = true;
	}
	const auto kind = emucap_classify(op);
	if (kind == CK_CALL && g_callstack.size() < CALLSTACK_CAP)
		g_callstack.push_back({ctx.pc - 2, sp, op});
	else if (kind == CK_RETURN && !popped && !g_callstack.empty() && !g_callstack.back().established)
		g_callstack.pop_back();  // Return from a leaf with no allocated stack frame.
}

void emucap_clock_new_epoch() {
	aica_trace.new_epoch();
    flycast_recording::Window::upload_count=0;
    EmucapWaveDma::reset();
	g_elf_entry_park = false;
	g_save_park_valid = false;
	g_restored_field = {};
	g_restore_field_sample_only = false;
	g_emucap_dispatch_enabled = g_trace_enabled || (g_recording && g_recording->trace);
	g_recording_at_vblank = false;
	++g_clock_epoch;
	emucap_maple_count = 0;
	g_emucap_dispatch_ordinal = 0;
	g_pre_dispatch_park = false;
}

static void emucap_debugger_spin(uint32_t pc, bool execution_breakpoint) {
	try {
		g_frozen = true;
		if (g_step_id >= 0) {
			g_boundary_reply_id = g_step_id;
			g_boundary_reply = "{\"status\":\"interrupted\",\"reason\":\"breakpoint\",\"state\":\"frozen\",\"frame\":"
				+ std::to_string(g_frame) + "}";
			g_step_id = -1;
		}
		g_step_remaining = 0;
		if (exclude_renderer_writes(-1))
			record_breakpoint_hit(pc, execution_breakpoint);
		g_pre_dispatch_park = true;
		emucap_park();
		g_pre_dispatch_park = false;
	} catch (const std::exception& error) {
		g_pre_dispatch_park = false;
		contain_service_exception("breakpoint_spin", error.what());
	} catch (...) {
		g_pre_dispatch_park = false;
		contain_service_exception("breakpoint_spin", "unknown native adapter exception");
	}
}

void emucap_bp_spin(uint32_t pc) {
	emucap_debugger_spin(pc, true);
}

// An outer-dispatch register watch can park before the instruction fetch.
void emucap_trace_hook(uint32_t pc) {
	try {
		// 레지스터 워치: register가 [min,max] 밖이면 이 명령에서 정지(derail 포착). 1회성(히트 후 해제 — resume
		// 재freeze 방지; 재무장은 watch_register 재호출). pause면 공통 정지 경로에서 히트 PC를
		// g_bp_hits에 싣고 freeze), pause=false면 히트만 기록. 해제 후 rebuild로 armed 재계산(trace만 남으면 유지).
		if (g_watch_enabled) {
			uint32_t rv;
			if (emucap_read_reg(g_watch_reg, rv) && (rv < g_watch_min || rv > g_watch_max)) {
				g_watch_enabled = false;
				rebuild_trace_armed();
				if (g_watch_pause) emucap_debugger_spin(pc, false);
				else record_breakpoint_hit(pc, false);
			}
		}
	} catch (const std::exception& error) {
		g_trace_enabled = false;
		g_emucap_dispatch_enabled = false;
		g_watch_enabled = false;
		rebuild_trace_armed();
		(void)publish_native_failure("trace", error.what(), false, "running");
	} catch (...) {
		g_trace_enabled = false;
		g_emucap_dispatch_enabled = false;
		g_watch_enabled = false;
		rebuild_trace_armed();
		(void)publish_native_failure(
			"trace", "unknown native adapter exception", false, "running");
	}
}

// Called on the renderer/context owner after successful Present. Never sample:
// a skipped publication could leave a completed park with an older capture.
void emucap_capture_latest() {
	if (g_capture_disabled.load()) return;
	try {
		std::lock_guard<std::mutex> lk(g_fb_mtx);
		emucap_capture_raw(g_fb_raw, g_fb_w, g_fb_h);
		g_fb_fresh = !g_fb_raw.empty() && g_fb_w > 0 && g_fb_h > 0;
	} catch (const std::exception& error) {
		g_capture_disabled.store(true);
		(void)publish_native_failure("frame_capture", error.what(), false, "running");
	} catch (...) {
		g_capture_disabled.store(true);
		(void)publish_native_failure(
			"frame_capture", "unknown native adapter exception", false, "running");
	}
}

bool emucap_fixed_aica_profile() {
    static const bool selected=[] {
        const auto& launch=launch_recording();
        if (!emucap_aica_interpreter_selected() || !launch.is_object() || !launch.contains("execution_profile")) return false;
        const auto& profile=launch.at("execution_profile");
        return profile.is_object() && profile.value("id",std::string())=="flycast_aica_repeatable"
            && profile.value("conditions_sha256",std::string())=="7c3729759953f5d06f0669333ff91875ebc2d47fa0df773bfcf7465dedebef48";
    }();
    return selected;
}

bool emucap_fixed_boot_rtc(uint32_t& rtc) {
    const auto& launch = launch_recording();
    if (!launch.is_object() || !launch.contains("execution_profile")) return false;
    const auto& profile = launch.at("execution_profile");
    if (!emucap_fixed_aica_profile() && (!profile.is_object() || profile.value("id",std::string()) != "flycast_sh4_instruction_recording"
        || profile.value("conditions_sha256",std::string()) != "3d9d1a7fbe5a9a390e4c56997bc18fedc6f3a93c22a2cdecdd6578f3910c0fce")) return false;
    rtc = 0x77000000;
    g_fixed_boot_rtc_observed = true;
    return true;
}

void emucap_firmware_loaded(bool hle) {
    if (!launch_recording().is_object() || !settings.platform.isConsole()) return;
    g_firmware={{"boot",hle?"reios_hle":"external_bios"},
        {"rom_sha256",flycast_recording::sha256(nvmem::getBiosData(),settings.platform.bios_size)},
        {"rom_bytes",settings.platform.bios_size},
        {"initial_flash_sha256",flycast_recording::sha256(nvmem::getFlashData(),settings.platform.flash_size)},
        {"flash_bytes",settings.platform.flash_size}};
    if (g_fixed_boot_rtc_observed) g_firmware["boot_rtc"] = 0x77000000;
}
void emucap_record_disc_change(bool loaded) { ++g_record_media_changes; g_record_disc=loaded; }


uint64_t emucap_maple_count = 0;
void emucap_maple_commit(const EmucapMapleReply& reply, uint32_t* ram) {
    // Only the actual successful scheduler-side 16-byte write enters the count.
    const auto index = emucap_maple_count++;
    if (g_recording && g_recording->maple) {
        g_recording->publish_maple(reply, ram, index, g_emucap_dispatch_ordinal);
    } else {
        std::memcpy(ram, reply.second.data(), 16);
    }
}

// Reios has loaded the standalone ELF. The current HLE opcode still has to retire.
bool g_emucap_elf_entry_pending = false;
void emucap_elf_loaded() {
    static bool initial_load = true;
    const auto& contract = launch_recording();
    g_emucap_elf_entry_pending = initial_load && contract.is_object() && contract.value("elf_entry", false);
    initial_load = false;
}
void emucap_elf_entry_before_fetch(uint32_t pc) {
    g_emucap_elf_entry_pending = false;
    if (pc != 0x8c010000 || g_frame != 0 || !recording_available() || !g_fixed_boot_rtc_observed)
        return;
    emucap_clock_new_epoch();
    g_pre_dispatch_park = true;
    g_elf_entry_park = true;
    g_frozen = true;
    emucap_park();
    g_pre_dispatch_park = false;
    g_elf_entry_park = false;
}

// This callback is issued only by successful scalar MOV.L Rm,@Rn stores to the direct P2 wave RAM aperture.
void emucap_sh4_arm_upload(uint32_t pc, uint16_t op, uint32_t address, uint32_t data) {
    if (!emucap_aica_interpreter_selected() || !settings.platform.isConsole()) return;
    const auto index = flycast_recording::Window::upload_count++;
    if (!g_recording || !g_recording->uploads) return;
    const auto offset = address & 0x1fffff;
    uint32_t stored;
    std::memcpy(&stored,&aica::aica_ram[offset],sizeof(stored));
    auto& rec = *g_recording;
    rec.event(rec.UPLOAD, rec.ARM_CLOCK, rec.frame, emucap_aica_work_cycles, Json({
        {"epoch",rec.epoch},{"index",index},{"next_arm_ordinal",aica_trace.ordinal},
        {"sh4_ordinal",g_emucap_dispatch_ordinal-1},{"sh4_tick",Sh4Interpreter::Instance->instructionClock()},
        {"sh4_pc",pc},{"sh4_opcode",op},{"address",address},{"offset",offset},{"data",data},{"stored",stored}
    }).dump());
}

bool emucap_wave_dma_range(uint32_t src,uint32_t dst,uint32_t size) {
    return emucap_aica_interpreter_selected() && settings.platform.isConsole()
        && src>=0x0c000000 && src<0x0d000000 && dst>=0x00800000 && dst<0x00a00000
        && size && ((src|dst|size)&31)==0 && size<=0x0d000000-src && size<=0x00a00000-dst;
}

static void emit_wave_dma(uint32_t part, uint64_t scheduler, const uint8_t* bytes, uint32_t size,
                          uint32_t interrupts=0, uint32_t status=0, uint32_t suspend=0) {
    const auto sequence=EmucapWaveDma::rows++;
    if (!g_recording || !g_recording->wave_dma) return;
    static constexpr char digits[]="0123456789abcdef";
    std::string data;
    data.reserve(2*size);
    for (uint32_t i=0;i<size;++i) {data+=digits[bytes[i]>>4];data+=digits[bytes[i]&15];}
    auto& r=*g_recording;
    r.event(EmucapWaveDma::EVENT,r.ARM_CLOCK,r.frame,emucap_aica_work_cycles,Json({
        {"epoch",r.epoch},{"sequence",sequence},{"transfer",EmucapWaveDma::count-1},
        {"next_arm_ordinal",aica_trace.ordinal},{"scheduler_tick",scheduler},{"source",EmucapWaveDma::src},
        {"destination",EmucapWaveDma::dst},{"length",EmucapWaveDma::length},{"part_offset",part},
        {"completed",size==0},{"data_le",data},{"istnrm",interrupts},{"adst",status},{"adsusp",suspend}
    }).dump());
}

void emucap_wave_dma_copied(uint32_t src,uint32_t dst,uint32_t size,uint64_t scheduler,
                            const uint8_t* source,const uint8_t* stored) {
    EmucapWaveDma::active=true; ++EmucapWaveDma::count;
    EmucapWaveDma::src=src;EmucapWaveDma::dst=dst;EmucapWaveDma::length=size;
    if (!g_recording || !g_recording->wave_dma) {
        EmucapWaveDma::rows+=(size+255)/256;
        return;
    }
    if (std::memcmp(source,stored,size)) g_recording->failure="wave_dma_backing_differs_from_source";
    for (uint32_t offset=0;offset<size;offset+=256)
        emit_wave_dma(offset,scheduler,stored+offset,std::min(256u,size-offset));
}

void emucap_wave_dma_completed(uint64_t scheduler,uint32_t interrupts,uint32_t status,uint32_t suspend) {
    if (!EmucapWaveDma::active) return;
    emit_wave_dma(EmucapWaveDma::length,scheduler,nullptr,0,interrupts,status,suspend);
    EmucapWaveDma::active=false;
}
