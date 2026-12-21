// Copyright 2026 emucap
// SPDX-License-Identifier: GPL-2.0-or-later
//
// Native Dolphin adapter for GameCube and Wii. A dedicated thread connects to the Control MCP
// listener and translates NDJSON requests into Dolphin APIs.

#include "Core/EmuCap.h"
#include "Core/EmuCapFrontAuth.h"
#include "Core/EmuCapInput.h"
#include "Core/EmuCapTemporal.h"
#include "Core/EmuCapWire.h"
#include "Core/EmuCapPacing.h"
#include "Core/EmuCapPPCFrame.h"
#include "Core/EmuCapRecordWindow.h"
#include "Core/Boot/Boot.h"
#include <filesystem>
#include <fmt/ranges.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <chrono>
#include <cctype>
#include <cmath>
#include <condition_variable>
#include <cstdio>
#include <cstdint>
#include <cstdlib>
#include <deque>
#include <fstream>
#include <iterator>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <thread>
#include <tuple>
#include <vector>

#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
#else
#include <arpa/inet.h>
#include <sys/socket.h>
#include <fcntl.h>
#include <unistd.h>
using SOCKET = int;
#define INVALID_SOCKET (-1)
#define closesocket close
#endif

#include <picojson.h>

#include "AudioCommon/AudioCommon.h"
#include "Common/Config/Config.h"
#include "Common/Event.h"
#include "Common/GekkoDisassembler.h"
#include "Common/FileUtil.h"
#include "Common/SocketContext.h"
#include "Common/StringUtil.h"
#include "Core/AchievementManager.h"
#include "Core/Config/MainSettings.h"
#include "Core/Config/WiimoteSettings.h"
#include "Core/Core.h"
#include "Core/CoreTiming.h"
#include "Core/DSPEmulator.h"
#include "Core/Debugger/Debugger_SymbolMap.h"
#include "Core/Debugger/PPCDebugInterface.h"
#include "Core/HW/CPU.h"
#include "Core/HW/DSP.h"
#include "Core/HW/ProcessorInterface.h"
#include "Core/HW/Memmap.h"
#include "Core/HW/Wiimote.h"
#include "Core/HW/WiimoteEmu/DesiredWiimoteState.h"
#include "Core/HW/WiimoteEmu/WiimoteEmu.h"
#include "Core/Movie.h"
#include "Core/PowerPC/BreakPoints.h"
#include "Core/PowerPC/Gekko.h"
#include "Core/PowerPC/JitInterface.h"
#include "Core/PowerPC/MMU.h"
#include "Core/PowerPC/PowerPC.h"
#include "Core/State.h"
#include "Core/WiiUtils.h"
#include "Core/System.h"
#include "InputCommon/GCPadStatus.h"
#include "InputCommon/InputConfig.h"
#include "Core/HW/GCPad.h"
#include "VideoCommon/Fifo.h"
#include "VideoCommon/FrameDumper.h"
#include "VideoCommon/VideoBackendBase.h"

namespace EmuCap
{
std::atomic<bool> g_dispatch_observer{false};
namespace
{
std::thread s_thread;
std::atomic<bool> s_stop{false};
// Uncertain native mutations retire control for this process, including automatic reconnects.
// A fresh managed launch is the recovery boundary; Stop still performs normal process cleanup.
std::atomic<bool> s_control_retired{false};
std::atomic<uint64_t> s_runtime_generation{0};
std::atomic<bool> s_started{false};
std::atomic<bool> s_request_cancelled{false};

std::mutex s_socket_mutex;
SOCKET s_active_socket = INVALID_SOCKET;

std::mutex s_ev_mutex;
constexpr size_t MAX_PENDING_EVENTS = 256;
constexpr size_t MAX_PENDING_EVENT_BYTES = 1024 * 1024;
constexpr uint64_t MAX_REPORTED_EVENT_DROPS = (uint64_t{1} << 53) - 1;
struct PendingEvent
{
  picojson::value value;
  size_t bytes;
};
std::deque<PendingEvent> s_events;
size_t s_event_bytes = 0;
uint64_t s_dropped_events = 0;

std::mutex s_bp_mutex;
enum class BreakpointKind
{
  Exec,
  Read,
  Write,
};

struct PublicBreakpoint
{
  BreakpointKind kind;
  u32 start;
  u32 end;
};

std::map<int, PublicBreakpoint> s_breakpoints;
int s_next_bp = 1;
std::atomic<u64> s_file_sequence{0};
std::string s_handler_error_kind;
std::string s_handler_error;

constexpr uint64_t MAX_SYNC_ADVANCE_COUNT = Temporal::MAX_ADVANCE_COUNT;
constexpr uint64_t MAX_MEMORY_READ_BYTES = 16 * 1024 * 1024;
constexpr uint64_t MAX_MEMORY_WRITE_BYTES = 16 * 1024;
constexpr size_t MAX_BREAKPOINTS = 128;
constexpr u64 MAX_BREAKPOINT_SPAN = 64 * 1024;
constexpr u64 MAX_POWERPC_ACCESS_WIDTH = 8;
constexpr auto SYNC_RESPONSE_BUDGET = Temporal::OPERATION_BUDGET;
constexpr auto FRAME_STEP_WORK_BUDGET = Temporal::OPERATION_BUDGET;
constexpr auto RESET_WORK_BUDGET = Temporal::OPERATION_BUDGET;
constexpr auto STEP_WAIT_SLICE = std::chrono::seconds(1);

std::mutex s_frame_step_mutex;
std::condition_variable s_frame_step_cv;
u64 s_frame_step_completions = 0;
u64 s_breakpoint_interruptions = 0;

std::mutex s_reset_mutex;
std::condition_variable s_reset_cv;
std::atomic<u64> s_next_reset_token{1};
u64 s_completed_reset_token = 0;
u64 s_active_reset_token = 0;

// GameCube and Wii input have separate identities and consumer clocks.
std::mutex s_input_mutex;
struct GameCubeInputOverride
{
  bool engaged = false;
  GCPadStatus status;  // The default constructor initializes a neutral controller state.
};
GameCubeInputOverride s_gamecube_input[4];
Input::WiiOverride s_wii_input;
uint64_t s_wii_sample_sequence = 0;
uint16_t s_wii_last_core_buttons = 0;
bool s_wii_last_sample_overridden = false;

std::mutex s_cancel_mutex;
std::optional<std::chrono::steady_clock::time_point> s_cancel_origin;
void ResetRequestCancellation()
{
  std::lock_guard lock(s_cancel_mutex);
  s_cancel_origin.reset();
  s_request_cancelled.store(false);
}
void CancelRequest()
{
  {
    std::lock_guard lock(s_cancel_mutex);
    if (!s_cancel_origin) s_cancel_origin = std::chrono::steady_clock::now();
    s_request_cancelled.store(true);
  }
  s_frame_step_cv.notify_all();
  s_reset_cv.notify_all();
}

static_assert(Input::WII_PAD_LEFT == WiimoteEmu::Wiimote::PAD_LEFT);
static_assert(Input::WII_PAD_RIGHT == WiimoteEmu::Wiimote::PAD_RIGHT);
static_assert(Input::WII_PAD_DOWN == WiimoteEmu::Wiimote::PAD_DOWN);
static_assert(Input::WII_PAD_UP == WiimoteEmu::Wiimote::PAD_UP);
static_assert(Input::WII_BUTTON_PLUS == WiimoteEmu::Wiimote::BUTTON_PLUS);
static_assert(Input::WII_BUTTON_TWO == WiimoteEmu::Wiimote::BUTTON_TWO);
static_assert(Input::WII_BUTTON_ONE == WiimoteEmu::Wiimote::BUTTON_ONE);
static_assert(Input::WII_BUTTON_B == WiimoteEmu::Wiimote::BUTTON_B);
static_assert(Input::WII_BUTTON_A == WiimoteEmu::Wiimote::BUTTON_A);
static_assert(Input::WII_BUTTON_MINUS == WiimoteEmu::Wiimote::BUTTON_MINUS);
static_assert(Input::WII_BUTTON_HOME == WiimoteEmu::Wiimote::BUTTON_HOME);

std::string Base64(const uint8_t* data, size_t n)
{
  static const char* T = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  std::string out;
  out.reserve((n + 2) / 3 * 4);
  size_t i = 0;
  for (; i + 3 <= n; i += 3)
  {
    uint32_t v = (data[i] << 16) | (data[i + 1] << 8) | data[i + 2];
    out.push_back(T[(v >> 18) & 63]);
    out.push_back(T[(v >> 12) & 63]);
    out.push_back(T[(v >> 6) & 63]);
    out.push_back(T[v & 63]);
  }
  if (n - i == 1)
  {
    uint32_t v = data[i] << 16;
    out.push_back(T[(v >> 18) & 63]);
    out.push_back(T[(v >> 12) & 63]);
    out.push_back('=');
    out.push_back('=');
  }
  else if (n - i == 2)
  {
    uint32_t v = (data[i] << 16) | (data[i + 1] << 8);
    out.push_back(T[(v >> 18) & 63]);
    out.push_back(T[(v >> 12) & 63]);
    out.push_back(T[(v >> 6) & 63]);
    out.push_back('=');
  }
  return out;
}

bool ButtonBit(const std::string& name, u16& bit)
{
  std::string normalized;
  normalized.reserve(name.size());
  for (const unsigned char character : name)
    normalized.push_back(static_cast<char>(std::tolower(character)));

  if (normalized == "a") bit = PAD_BUTTON_A;
  else if (normalized == "b") bit = PAD_BUTTON_B;
  else if (normalized == "x") bit = PAD_BUTTON_X;
  else if (normalized == "y") bit = PAD_BUTTON_Y;
  else if (normalized == "start") bit = PAD_BUTTON_START;
  else if (normalized == "z") bit = PAD_TRIGGER_Z;
  else if (normalized == "l") bit = PAD_TRIGGER_L;
  else if (normalized == "r") bit = PAD_TRIGGER_R;
  else if (normalized == "up") bit = PAD_BUTTON_UP;
  else if (normalized == "down") bit = PAD_BUTTON_DOWN;
  else if (normalized == "left") bit = PAD_BUTTON_LEFT;
  else if (normalized == "right") bit = PAD_BUTTON_RIGHT;
  else return false;
  return true;
}

std::string EnvOr(const char* key, const char* fallback)
{
  const char* v = std::getenv(key);
  return v ? std::string(v) : std::string(fallback);
}

bool IsGameCubeSystem(const std::string& system)
{
  return system == "gamecube" || system == "gc" || system == "ngc";
}

bool IsWiiSystem(const std::string& system)
{
  return system == "wii";
}

const char* BreakpointKindName(BreakpointKind kind)
{
  switch (kind)
  {
  case BreakpointKind::Exec:
    return "exec";
  case BreakpointKind::Read:
    return "read";
  case BreakpointKind::Write:
    return "write";
  }
  return "unknown";
}

bool AccessIdentityConflicts(const PublicBreakpoint& left, const PublicBreakpoint& right)
{
  if (left.kind == BreakpointKind::Exec || right.kind == BreakpointKind::Exec)
    return left.kind == right.kind && left.start == right.start;

  const u64 margin = MAX_POWERPC_ACCESS_WIDTH - 1;
  return static_cast<u64>(left.start) <= static_cast<u64>(right.end) + margin &&
         static_cast<u64>(right.start) <= static_cast<u64>(left.end) + margin;
}

bool WiiInputAvailable()
{
  return Config::Get(Config::WIIMOTE_1_SOURCE) == WiimoteSource::Emulated;
}

const char* WiiSourceName()
{
  switch (Config::Get(Config::WIIMOTE_1_SOURCE))
  {
  case WiimoteSource::None:
    return "none";
  case WiimoteSource::Emulated:
    return "emulated";
  case WiimoteSource::Real:
    return "real";
  }
  return "unknown";
}

std::string ToHex(const uint8_t* data, size_t n)
{
  static const char* k = "0123456789abcdef";
  std::string out;
  out.reserve(n * 2);
  for (size_t i = 0; i < n; ++i)
  {
    out.push_back(k[data[i] >> 4]);
    out.push_back(k[data[i] & 0xF]);
  }
  return out;
}

bool FromHex(const std::string& s, std::vector<uint8_t>& out)
{
  if (s.size() % 2)
    return false;
  auto nib = [](char c) -> int {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
  };
  out.clear();
  for (size_t i = 0; i < s.size(); i += 2)
  {
    int hi = nib(s[i]), lo = nib(s[i + 1]);
    if (hi < 0 || lo < 0)
      return false;
    out.push_back(static_cast<uint8_t>((hi << 4) | lo));
  }
  return true;
}

// Read an integer parameter from either a JSON number or a prefixed string.
bool GetU64(const picojson::object& p, const char* key, uint64_t& out)
{
  auto it = p.find(key);
  if (it == p.end())
    return false;
  if (it->second.is<double>())
  {
    const double value = it->second.get<double>();
    if (!std::isfinite(value) || value < 0 || std::floor(value) != value ||
        value >= 18446744073709551616.0)
    {
      return false;
    }
    out = static_cast<uint64_t>(value);
    return true;
  }
  if (it->second.is<std::string>())
  {
    const std::string& s = it->second.get<std::string>();
    if (s.empty() || s.front() == '+' || s.front() == '-')
      return false;
    size_t offset = 0;
    int base = 10;
    if (s.front() == '$')
    {
      offset = 1;
      base = 16;
    }
    else if (s.size() >= 2 && s.front() == '0' && (s[1] == 'x' || s[1] == 'X'))
    {
      offset = 2;
      base = 16;
    }
    if (offset == s.size())
      return false;
    errno = 0;
    char* end = nullptr;
    const char* begin = s.c_str() + offset;
    const unsigned long long value = std::strtoull(begin, &end, base);
    if (errno == ERANGE || end == begin || *end != '\0')
      return false;
    out = static_cast<uint64_t>(value);
    return true;
  }
  return false;
}

// Retained event admission counts compact JSON without allocating an encoded copy.
struct EventByteCounter
{
  using iterator_category = std::output_iterator_tag;
  using value_type = void;
  using difference_type = void;
  using pointer = void;
  using reference = void;
  size_t* bytes;
  EventByteCounter& operator*() { return *this; }
  EventByteCounter& operator++() { return *this; }
  EventByteCounter operator++(int) { return *this; }
  // picojson uses an unqualified copy for escaped control characters.
  friend EventByteCounter copy(const char* first, const char* last, EventByteCounter output)
  {
    return std::copy(first, last, output);
  }
  void operator=(char)
  {
    if (*bytes <= MAX_PENDING_EVENT_BYTES)
      ++*bytes;
  }
};

void NoteDroppedEvent()
{
  if (s_dropped_events < MAX_REPORTED_EVENT_DROPS)
    ++s_dropped_events;
}

void PushEvent(picojson::value ev)
{
  size_t bytes = 0;
  // Native notifications have fixed fields and a bounded register map. Saturation avoids
  // overflow and supports Dolphin's no-exceptions build while measuring their encoded size.
  ev.serialize(EventByteCounter{&bytes});
  if (bytes > MAX_PENDING_EVENT_BYTES)
  {
    std::lock_guard<std::mutex> lk(s_ev_mutex);
    NoteDroppedEvent();
    return;
  }
  std::lock_guard<std::mutex> lk(s_ev_mutex);
  while (s_events.size() >= MAX_PENDING_EVENTS || bytes > MAX_PENDING_EVENT_BYTES - s_event_bytes)
  {
    s_event_bytes -= s_events.front().bytes;
    s_events.pop_front();
    NoteDroppedEvent();
  }
  s_event_bytes += bytes;
  s_events.push_back({std::move(ev), bytes});
}

// Request handlers return a result object on success and set the request-scoped error on failure.

picojson::value MakeError(const std::string& kind, const std::string& msg)
{
  picojson::object e;
  e["kind"] = picojson::value(kind);
  e["message"] = picojson::value(msg);
  return picojson::value(e);
}

picojson::object Fail(const std::string& message)
{
  s_handler_error_kind = "emulator_error";
  s_handler_error = message;
  return {};
}

picojson::object Fail(const std::string& kind, const std::string& message)
{
  s_handler_error_kind = kind;
  s_handler_error = message;
  return {};
}

// Guard PowerPC and memory access against concurrent CPU-thread execution.
struct SafeAccess
{
  Core::System& system;
  Core::CPUThreadGuard guard;
  explicit SafeAccess(Core::System& sys) : system(sys), guard(sys) {}
};

void AddExecutionLimits(picojson::object& result)
{
  picojson::object limits;
  limits["max_sync_advance_count"] =
      picojson::value(static_cast<double>(MAX_SYNC_ADVANCE_COUNT));
  limits["max_sync_operation_ms"] =
      picojson::value(static_cast<double>(
          std::chrono::duration_cast<std::chrono::milliseconds>(SYNC_RESPONSE_BUDGET).count()));
  result["execution_limits"] = picojson::value(limits);
}

// ---- Agent pacing and batched observation ----
constexpr uint32_t PACING_MIN_PERCENT = 1;
constexpr uint32_t PACING_MAX_PERCENT = 10000;
constexpr size_t BATCH_MAX_RANGES = 64;
constexpr uint64_t BATCH_MAX_BYTES = 65536;
constexpr u32 MEM1_BASE = 0x80000000;
constexpr u32 MEM2_BASE = 0x90000000;
// Bumped by every request outside the observation set, since those can change memory or the stop
// without changing the frame count.
std::atomic<u64> s_boundary_seq{0};

bool ObservationMethod(const std::string& method)
{
  static const char* const names[] = {
      "hello",       "status",    "read_memory",      "read_memory_batch", "get_state",
      "disassemble", "call_stack", "list_breakpoints", "poll_events",       "save_state",
      "screenshot",  "execution_speed", "get_trace"};
  return std::any_of(std::begin(names), std::end(names),
                     [&](const char* name) { return method == name; });
}

u64 CurrentFrame(Core::System& system)
{
  return system.GetMovie().GetCurrentFrame();
}

using PacingObservation = Pacing::Observation;

// Caller holds the settings gate across values and mutation stamps.
PacingObservation NativePacing()
{
  return {Config::Get(Config::MAIN_EMULATION_SPEED), Core::GetIsThrottlerTempDisabled(),
          {Config::GetSettingWriteRevision(Config::MAIN_EMULATION_SPEED.GetLocation()),
           Config::GetLayerViewRevision(), Core::GetThrottlerOverrideRevision()}};
}

// Integer percent of a limited native speed inside the domain, or 0.
uint32_t LimitedPercent(float speed)
{
  if (!(speed > 0.0f))
    return 0;
  const double scaled = static_cast<double>(speed) * 100.0;
  const double percent = std::round(scaled);
  if (std::fabs(scaled - percent) > 1e-3 || percent < PACING_MIN_PERCENT ||
      percent > PACING_MAX_PERCENT)
    return 0;
  return static_cast<uint32_t>(percent);
}

// The throttler's temporary disable (fast-forward hotkey) and speed 0 are unlimited; a speed
// outside the integer domain is custom.
picojson::object PacingPolicy(const PacingObservation& o)
{
  picojson::object r;
  std::string mode = "custom";
  picojson::value percent;
  if (o.temp_disabled || o.speed <= 0.0f)
  {
    mode = "unlimited";
  }
  else if (const uint32_t limited = LimitedPercent(o.speed))
  {
    mode = "limited";
    percent = picojson::value(static_cast<double>(limited));
  }
  r["mode"] = picojson::value(mode);
  r["percent"] = percent;
  r["source"] = picojson::value(std::string("native"));
  r["policy_revision"] = picojson::value(std::to_string(o.revision[0]) + ":" +
                                         std::to_string(o.revision[1]) + ":" +
                                         std::to_string(o.revision[2]));
  r["host_constraints"] = picojson::value(picojson::array{});
  picojson::object diagnostics;
  diagnostics["emulation_speed"] = picojson::value(static_cast<double>(o.speed));
  diagnostics["throttler_temp_disabled"] = picojson::value(o.temp_disabled);
  r["diagnostics"] = picojson::value(diagnostics);
  return r;
}

picojson::object CurrentPacingPolicy()
{
  Config::SettingsTransaction transaction(std::try_to_lock);
  if (!transaction.OwnsLock())
    return Fail("busy", "native settings are being changed; retry the query");
  return PacingPolicy(NativePacing());
}

picojson::object PacingCapability()
{
  picojson::object percent;
  percent["min"] = picojson::value(static_cast<double>(PACING_MIN_PERCENT));
  percent["max"] = picojson::value(static_cast<double>(PACING_MAX_PERCENT));
  percent["quantum"] = picojson::value(1.0);
  picojson::object r;
  r["modes"] = picojson::value(
      picojson::array{picojson::value(std::string("limited")), picojson::value(std::string("unlimited"))});
  r["percent"] = picojson::value(percent);
  r["states"] = picojson::value(
      picojson::array{picojson::value(std::string("running")), picojson::value(std::string("frozen"))});
  r["scope"] = picojson::value(std::string("host_pacing"));
  r["source"] = picojson::value(std::string("native"));
  r["control_service_ms"] = picojson::value(20.0);
  r["host_constraints"] = picojson::value(picojson::array{});
  return r;
}

// Side-effect-free windows of the flat main address space: MEM1 and, on Wii, MEM2.
std::vector<std::pair<u32, u32>> BatchWindows(Core::System& system)
{
  std::vector<std::pair<u32, u32>> windows;
  auto& memory = system.GetMemory();
  if (memory.GetRamSizeReal() != 0)
    windows.emplace_back(MEM1_BASE, memory.GetRamSizeReal());
  if (memory.GetExRamSizeReal() != 0)
    windows.emplace_back(MEM2_BASE, memory.GetExRamSizeReal());
  return windows;
}

picojson::object BatchCapability(Core::System& system)
{
  picojson::array windows;
  for (const auto& [base, size] : BatchWindows(system))
  {
    picojson::object window;
    window["memory_type"] = picojson::value(std::string("main"));
    window["address"] = picojson::value(static_cast<double>(base));
    window["length"] = picojson::value(static_cast<double>(size));
    windows.push_back(picojson::value(window));
  }
  picojson::object r;
  r["max_ranges"] = picojson::value(static_cast<double>(BATCH_MAX_RANGES));
  r["max_range_bytes"] = picojson::value(static_cast<double>(BATCH_MAX_BYTES));
  r["max_total_bytes"] = picojson::value(static_cast<double>(BATCH_MAX_BYTES));
  r["consistency"] = picojson::value(std::string("frozen_boundary"));
  r["halt_kinds"] = picojson::value(picojson::array{picojson::value(std::string("core_paused"))});
  r["windows"] = picojson::value(windows);
  return r;
}

// Native host dispatch with cancellation shared by the caller and the queued callback.
struct PacingJobResult
{
  Temporal::HostJobOutcome job;
  Pacing::Change change;
};

PacingJobResult SetNativeSpeed(float speed)
{
  const auto deadline = std::chrono::steady_clock::now() + STEP_WAIT_SLICE;
  auto job = std::make_shared<Temporal::HostJob>(deadline);
  auto change = std::make_shared<Pacing::Change>();
  const uint64_t generation = s_runtime_generation.load();
  Core::QueueHostJob([speed, job, change, generation, deadline](Core::System&) {
    const auto admit = [generation, deadline] {
      return !s_stop.load() && !s_control_retired.load() &&
             s_runtime_generation.load() == generation &&
             std::chrono::steady_clock::now() < deadline;
    };
    job->Execute(admit, [&] {
      *change = Pacing::Apply(speed, admit, NativePacing, [](float target) {
        Config::SetBaseOrCurrent(Config::MAIN_EMULATION_SPEED, target);
        Core::SetIsThrottlerTempDisabled(false);
      });
      return true;
    });
  });
  const auto outcome = job->Wait();
  // A timed-out callback can still be filling change. Only completion publishes its fields.
  if (outcome != Temporal::HostJobOutcome::Completed)
    return {outcome, {}};
  return {outcome, *change};
}

picojson::object ExecutionSpeed(Core::System& system, const picojson::object& p)
{
  const auto mode_it = p.find("mode");
  const auto percent_it = p.find("percent");
  if (mode_it == p.end() && percent_it == p.end())
    return CurrentPacingPolicy();
  const std::string mode =
      mode_it != p.end() && mode_it->second.is<std::string>() ? mode_it->second.get<std::string>() : "";
  uint64_t percent = 0;
  const bool unlimited = mode == "unlimited" && percent_it == p.end();
  const bool limited = mode == "limited" && GetU64(p, "percent", percent) &&
                       percent >= PACING_MIN_PERCENT && percent <= PACING_MAX_PERCENT;
  if (!unlimited && !limited)
  {
    return Fail("bad_params", "use limited with an integer percent in 1..10000, unlimited without "
                              "percent, or omit both");
  }
  if ((unlimited || (limited && percent < 100)) &&
      AchievementManager::GetInstance().IsHardcoreModeActive())
  {
    return Fail("emulator_error", "execution_speed failed_restored: achievements hardcore mode "
                                  "keeps the speed at or above 100 percent");
  }
  const picojson::object last_verified = CurrentPacingPolicy();
  if (!s_handler_error.empty())
    return {};
  const float target = unlimited ? 0.0f : static_cast<float>(percent) / 100.0f;
  const auto result = SetNativeSpeed(target);
  if (result.job == Temporal::HostJobOutcome::Cancelled ||
      (result.job == Temporal::HostJobOutcome::Completed &&
       result.change.outcome == Pacing::Outcome::Cancelled))
    return Fail("timeout", "execution_speed: queued change cancelled before application");
  if (result.job == Temporal::HostJobOutcome::Completed &&
      result.change.outcome == Pacing::Outcome::Busy)
    return Fail("busy", "native settings are being changed; retry execution_speed");
  if (result.job != Temporal::HostJobOutcome::Completed ||
      result.change.outcome != Pacing::Outcome::Completed)
  {
    s_control_retired.store(true);
    return Fail("emulator_error", "execution_speed unverified: native application or policy "
                "verification did not complete; control retired; guest progress is unknown; "
                "last verified policy=" + picojson::value(last_verified).serialize());
  }
  picojson::object r;
  r["status"] = picojson::value(std::string("completed"));
  r["state"] = picojson::value(
      std::string(Core::GetState(system) == Core::State::Paused ? "frozen" : "running"));
  r["previous"] = picojson::value(PacingPolicy(result.change.previous));
  r["execution_speed"] = picojson::value(PacingPolicy(result.change.verified));
  r["frame"] = picojson::value(static_cast<double>(CurrentFrame(system)));
  return r;
}

std::string RuntimeGeneration()
{
  const std::string launch_id = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (!launch_id.empty())
    return launch_id;
#ifdef _WIN32
  return "unmanaged-pid:" + std::to_string(static_cast<long>(GetCurrentProcessId()));
#else
  return "unmanaged-pid:" + std::to_string(static_cast<long>(getpid()));
#endif
}

// Every range is validated before any read, then all are read under one CPU guard at the paused
// core.
picojson::object ReadMemoryBatch(Core::System& system, const picojson::object& p)
{
  if (Core::GetState(system) != Core::State::Paused)
    return Fail("not_frozen", "read_memory_batch requires a frozen core; call pause first");
  const auto ranges_it = p.find("ranges");
  if (ranges_it == p.end() || !ranges_it->second.is<picojson::array>())
    return Fail("bad_params", "ranges must be an array");
  const auto& ranges = ranges_it->second.get<picojson::array>();
  if (ranges.empty() || ranges.size() > BATCH_MAX_RANGES)
    return Fail("bad_params", "ranges must contain 1..64 entries");
  struct Range
  {
    std::string memory_type;
    u32 address;
    u32 length;
  };
  std::vector<Range> parsed;
  uint64_t total = 0;
  const auto windows = BatchWindows(system);
  for (size_t i = 0; i < ranges.size(); ++i)
  {
    const std::string index = std::to_string(i);
    if (!ranges[i].is<picojson::object>())
      return Fail("bad_params", "range " + index + " must be an object");
    const auto& range = ranges[i].get<picojson::object>();
    const auto type_it = range.find("memory_type");
    uint64_t address = 0, length = 0;
    if (type_it == range.end() || !type_it->second.is<std::string>() ||
        type_it->second.get<std::string>() != "main" || !GetU64(range, "address", address) ||
        !GetU64(range, "length", length) || length == 0)
    {
      return Fail("bad_params", "range " + index + " needs memory_type main, address and length");
    }
    total += length;
    if (total > BATCH_MAX_BYTES)
      return Fail("bad_params", "ranges exceed 65536 bytes");
    const bool inside = std::any_of(windows.begin(), windows.end(), [&](const auto& window) {
      return address >= window.first && length <= window.second &&
             address - window.first <= window.second - length;
    });
    if (!inside)
      return Fail("bad_params", "range " + index + " is outside an advertised window");
    parsed.push_back({"main", static_cast<u32>(address), static_cast<u32>(length)});
  }
  const u64 parked_epoch = Core::EmucapWithParkedMemory(system, 0, [] {});
  if (!parked_epoch)
    return Fail("busy", "native memory writers have not completed the halt");
  picojson::array reads;
  u64 frame = 0;
  const u64 copied_epoch = Core::EmucapWithParkedMemory(system, parked_epoch, [&] {
    frame = CurrentFrame(system);
    for (size_t i = 0; i < parsed.size(); ++i)
    {
      std::vector<uint8_t> buf(parsed[i].length);
      system.GetMemory().CopyFromEmu(buf.data(), parsed[i].address, buf.size());
      picojson::object read;
      read["index"] = picojson::value(static_cast<double>(i));
      read["memory_type"] = picojson::value(parsed[i].memory_type);
      read["address"] = picojson::value(static_cast<double>(parsed[i].address));
      read["length"] = picojson::value(static_cast<double>(parsed[i].length));
      read["hex"] = picojson::value(ToHex(buf.data(), buf.size()));
      reads.push_back(picojson::value(read));
    }
  });
  if (!copied_epoch)
    return Fail("busy", "native memory halt changed before acquisition");
  const std::string epoch =
      "f" + std::to_string(frame) + "#s" + std::to_string(s_boundary_seq.load());
  picojson::object clock;
  clock["domain"] = picojson::value(std::string("dolphin.vi_frame"));
  clock["value"] = picojson::value(static_cast<double>(frame));
  picojson::object boundary;
  boundary["runtime_generation"] = picojson::value(RuntimeGeneration());
  boundary["stop_epoch"] = picojson::value(epoch);
  boundary["memory_mapping_epoch"] = picojson::value(epoch);
  boundary["clocks"] = picojson::value(picojson::array{picojson::value(clock)});
  picojson::object r;
  r["state"] = picojson::value(std::string("frozen"));
  r["consistency"] = picojson::value(std::string("frozen_boundary"));
  r["boundary"] = picojson::value(boundary);
  r["total_bytes"] = picojson::value(static_cast<double>(total));
  r["reads"] = picojson::value(reads);
  return r;
}

// Only the interpreter commits its partially executed block at a breakpoint.
std::atomic<bool> s_instruction_stop{false};
std::atomic<u64> s_clock_epoch{0};
u32 s_instruction_pc = 0;
u64 s_instruction_tick = 0;

bool HasInstructionClock(Core::System& system)
{
  return Config::Get(Config::MAIN_CPU_CORE) == PowerPC::CPUCore::Interpreter &&
         std::string_view(system.GetPowerPC().GetCPUName()) == "Interpreter64";
}

picojson::object ProcessorClockFields()
{
  picojson::object clock;
  clock["domain"] = picojson::value(std::string("dolphin.ppc_core_timing"));
  clock["unit"] = picojson::value(std::string("core_timing_tick"));
  return clock;
}

void AddProcessorClockCapability(picojson::object& r)
{
  if (Config::Get(Config::MAIN_CPU_CORE) == PowerPC::CPUCore::Interpreter)
  {
    auto capability = ProcessorClockFields();
    capability["engine"] = picojson::value(std::string("Interpreter64"));
    capability["boundary"] = picojson::value(std::string("before_instruction"));
    capability["bulk"] = picojson::value(std::string("none"));
    r["processor_clock_capability"] = picojson::value(capability);
  }
}

picojson::object InstructionObservation(u32 pc, u64 tick)
{
  auto clock = ProcessorClockFields();
  const bool exact = tick <= ((u64{1} << 53) - 1);
  clock["valid"] = picojson::value(exact);
  clock["value"] = exact ? picojson::value(static_cast<double>(tick)) : picojson::value();
  picojson::object sample;
  sample["clock"] = picojson::value(clock);
  sample["pc"] = picojson::value(static_cast<double>(pc));
  sample["cpu"] = picojson::value(std::string("main"));
  sample["boundary"] = picojson::value(std::string("before_instruction"));
  sample["runtime_generation"] = picojson::value(RuntimeGeneration());
  sample["clock_epoch"] = picojson::value(static_cast<double>(s_clock_epoch.load()));
  return sample;
}

// The CPU thread owns these counters and the ring. RPC handlers access them only
// while the scheduler holds the CPU at a native park.
constexpr size_t DISPATCH_CAPACITY = 512;
struct DispatchRow
{
  u64 ordinal, tick, frame;
  u32 pc, physical_address, opcode, msr, cr, xer, lr, ctr, fpscr, srr0, srr1;
  bool from_bat, ir;
  std::array<u32, 32> gpr;
  std::array<u32, 8> gqr;
  std::array<u32, 16> sr;
  std::array<u64, 64> paired;
};

std::array<DispatchRow, DISPATCH_CAPACITY> s_dispatch_ring;
bool s_trace_enabled = false;
// Set/cleared by the control worker under the CPU guard. Only the CPU writes
// rows. A field marker remains valid only until that CPU executes again.
PowerPCDispatch::Field* s_record_field = nullptr;
// SI and PPC callbacks run on the emulation thread. Only the published topology
// is read by live status without a CPU guard.
std::atomic<u32> s_si_ports{0};
std::atomic<u64> s_si_layout_generation{0};
Recording::SICounts s_si_counts{};
Recording::ACLCounts s_acl_counts{};
u64& s_wii_next_source=s_acl_counts.generated;
Recording::ACLField* s_acl_field=nullptr;
Recording::Window* s_acl_window=nullptr;
std::atomic<size_t> s_wii_unknown{0};
std::atomic<bool> s_wii_emulated_source{false};
std::atomic<u64> s_wii_source_generation{0};
size_t s_wii_restored_pending=0;
std::atomic<bool> s_wii_save_capture{false};
Temporal::Json s_wii_save_queue, s_wii_restore_queue;
bool s_wii_queue_restored = false;
Recording::SIField* s_si_field=nullptr;
Recording::Window* s_si_window=nullptr;
std::atomic<bool> s_step_each_vi{false};
struct FieldFence
{
  u64 frame, ordinal, epoch, tick;
};
std::optional<FieldFence> s_field_fence, s_save_field_fence;
struct FirstFetch
{
  bool seen=false, invalid=false;
  u64 tick=0;
  PowerPCDispatch::Cells cells{};
};
FirstFetch* s_calibration=nullptr;
// Read/write the coordinates under native CPU ownership. Publish availability to the socket thread.
std::atomic<bool> s_entry_requested{false}, s_entry_checked{false}, s_entry_available{false};
bool s_preboot_guest_seen = false;
u32 s_entry_pc = 0;
FieldFence s_entry_position{};

u64 s_next_dispatch = 0, s_trace_records = 0;
u64 s_fetch_faults = 0, s_zero_words = 0, s_hle_replaced = 0, s_hle_start = 0;

picojson::value Number(u64 n)
{
  if (n > (u64{1} << 53) - 1)
    return picojson::value(std::to_string(n));
  return picojson::value(static_cast<double>(n));
}

// All bits, including guest NaN payloads, survive JSON number rounding.
std::string Bits64(u64 n)
{
  char text[17];
  std::snprintf(text, sizeof(text), "%016llx", static_cast<unsigned long long>(n));
  return text;
}

void CopyRegisters(DispatchRow& row, const PowerPC::PowerPCState& ppc)
{
  row.pc = ppc.pc;
  row.msr = ppc.msr.Hex;
  row.ir = ppc.msr.IR;
  row.cr = ppc.cr.Get();
  row.xer = ppc.GetXER().Hex;
  row.lr = LR(ppc);
  row.ctr = CTR(ppc);
  row.fpscr = ppc.fpscr.Hex;
  row.srr0 = SRR0(ppc);
  row.srr1 = SRR1(ppc);
  std::copy_n(ppc.gpr, row.gpr.size(), row.gpr.begin());
  std::copy_n(ppc.spr + SPR_GQR0, row.gqr.size(), row.gqr.begin());
  row.sr = ppc.sr;
  for (size_t i = 0; i < std::size(ppc.ps); ++i)
  {
    row.paired[i * 2] = ppc.ps[i].PS0AsU64();
    row.paired[i * 2 + 1] = ppc.ps[i].PS1AsU64();
  }
}

picojson::object Registers(const DispatchRow& row)
{
  picojson::object regs;
  regs["cpu.pc"] = Number(row.pc);
  regs["cpu.cr"] = Number(row.cr);
  regs["cpu.xer"] = Number(row.xer);
  regs["cpu.msr"] = Number(row.msr);
  regs["cpu.lr"] = Number(row.lr);
  regs["cpu.ctr"] = Number(row.ctr);
  regs["cpu.fpscr"] = Number(row.fpscr);
  regs["cpu.srr0"] = Number(row.srr0);
  regs["cpu.srr1"] = Number(row.srr1);
  for (size_t i = 0; i < row.gpr.size(); ++i)
  {
    regs["cpu.r" + std::to_string(i)] = Number(row.gpr[i]);
    regs["cpu.ps0_" + std::to_string(i)] = picojson::value(Bits64(row.paired[i * 2]));
    regs["cpu.ps1_" + std::to_string(i)] = picojson::value(Bits64(row.paired[i * 2 + 1]));
  }
  for (size_t i = 0; i < row.gqr.size(); ++i)
    regs["cpu.gqr" + std::to_string(i)] = Number(row.gqr[i]);
  for (size_t i = 0; i < row.sr.size(); ++i)
    regs["cpu.sr" + std::to_string(i)] = Number(row.sr[i]);
  return regs;
}

picojson::object CpuState(const PowerPC::PowerPCState& ppc)
{
  DispatchRow registers;
  CopyRegisters(registers, ppc);
  return Registers(registers);
}

picojson::object TraceRow(const DispatchRow& row)
{
  picojson::object r;
  r["pc"] = Number(row.pc);
  r["physical_address"] = Number(row.physical_address);
  r["mapping"] = picojson::value(std::string(!row.ir ? "real" :
                                            row.from_bat ? "bat" : "page_table"));
  r["opcode"] = Number(row.opcode);
  r["text"] = picojson::value(Common::GekkoDisassembler::Disassemble(row.opcode, row.pc));
  r["ordinal"] = Number(row.ordinal);
  r["frame"] = Number(row.frame);
  r["clock"] = InstructionObservation(row.pc, row.tick).at("clock");
  r["registers"] = picojson::value(Registers(row));
  return r;
}

picojson::object SetTrace(Core::System& system, const picojson::object& params)
{
  const auto enabled = params.find("enabled");
  if (enabled == params.end() || !enabled->second.is<bool>())
    return Fail("bad_params", "enabled must be boolean");
  if (!HasInstructionClock(system))
    return Fail("unsupported", "PowerPC fetch tracing requires Interpreter64");
  const bool armed = enabled->second.get<bool>();
  if (!system.GetCPU().EmucapWithParkedCPU([&](u64) {
        if (armed)
          s_trace_records = 0;
        s_trace_enabled = armed;
        return true;
      }))
    return Fail("bad_state", "set_trace requires a parked CPU");
  return {{"enabled", picojson::value(armed)}};
}

picojson::object GetTrace(Core::System& system, const picojson::object& params)
{
  u64 count = 0;
  if (!GetU64(params, "count", count) || !count || count > DISPATCH_CAPACITY)
    return Fail("bad_params", "count must be in 1..512");
  if (!HasInstructionClock(system))
    return Fail("unsupported", "PowerPC fetch tracing requires Interpreter64");
  picojson::object result;
  if (!system.GetCPU().EmucapWithParkedCPU([&](u64) {
        picojson::array rows;
        const u64 available = std::min<u64>(s_trace_records, DISPATCH_CAPACITY);
        for (u64 i = s_trace_records - std::min(count, available); i < s_trace_records; ++i)
          rows.emplace_back(TraceRow(s_dispatch_ring[i % DISPATCH_CAPACITY]));
        result["trace"] = picojson::value(std::move(rows));
        result["runtime_generation"] = picojson::value(RuntimeGeneration());
        result["clock_epoch"] = Number(s_clock_epoch.load());
        result["next_dispatch_ordinal"] = Number(s_next_dispatch);
        result["ring_capacity"] = Number(DISPATCH_CAPACITY);
        result["overwritten"] = Number(s_trace_records - available);
        result["fetch_faults"] = Number(s_fetch_faults);
        result["zero_words"] = Number(s_zero_words);
        result["hle_replacements"] = Number(s_hle_replaced);
        result["hle_start_hooks"] = Number(s_hle_start);
        return true;
      }))
    return Fail("bad_state", "get_trace requires a parked CPU");
  return result;
}

// Boot parameters are set by the emulation thread before starting the adapter.
std::string s_record_boot_path;
bool s_record_boot_disc = false;
std::atomic<unsigned> s_record_mounts{0};
std::mutex s_record_status_mutex;
Temporal::Json s_record_last = nullptr;

const Temporal::Json& DolphinRecordingIdentity()
{
  static const auto identity = Temporal::Json::parse(
      EnvOr("EMUCAP_DOLPHIN_RECORDING_IDENTITY", ""), nullptr, false);
  return identity;
}

Temporal::Json RecordingCapability(Core::System& system)
{
  const auto& id = DolphinRecordingIdentity();
  if (!id.is_object() || !id.contains("capability") || !id["capability"].is_object() ||
      !id.contains("primary_content_sha256") || !id.contains("primary_content_sha1") ||
      !id.contains("primary_content_bytes") || !id.contains("host_binary_sha256") ||
      !id.contains("host_patchset_sha256") || !id.contains("host_source_commit") ||
      !id.contains("firmware_manifest_sha256") || !id.contains("runtime_components_sha256") ||
      !id.contains("upstream") || !HasInstructionClock(system) || system.IsDualCoreMode() ||
      !Config::Get(Config::MAIN_DSP_HLE) || !Config::Get(Config::MAIN_SKIP_IPL) ||
      s_record_boot_path.empty() || s_record_boot_path != EnvOr("EMUCAP_DOLPHIN_RECORDING_BOOT_PATH", "") ||
      s_record_mounts.load() != (s_record_boot_disc ? 1u : 0u) ||
      system.IsWii() != IsWiiSystem(EnvOr("EMUCAP_SYSTEM", "")))
    return {};
  auto sys = StringToPath(File::GetSysDirectory()).lexically_normal();
  if (sys.filename().empty()) sys = sys.parent_path();
  if (!sys.is_absolute() || sys != StringToPath(EnvOr("EMUCAP_DOLPHIN_RECORDING_SYS_PATH", "")).lexically_normal())
    return {};
  if (!system.IsWii() && id.contains("gc_si_capability") && id["gc_si_capability"].is_object() &&
      s_si_ports.load()==15 && Pad::HasUnmappedConnectedPadZero())
  {
    std::lock_guard lock(s_input_mutex);
    if (std::none_of(std::begin(s_gamecube_input),std::end(s_gamecube_input),
                     [](const auto& port){return port.engaged;}))
      return id["gc_si_capability"];
  }
  if (system.IsWii() && id.contains("wii_acl_capability") && id["wii_acl_capability"].is_object() &&
      WiiInputAvailable() && s_wii_emulated_source.load() && WiiUtils::GetBluetoothEmuDevice() &&
      !s_wii_unknown.load() && !Wiimote::GetConfig()->ControllersNeedToBeCreated() &&
      static_cast<WiimoteEmu::Wiimote*>(Wiimote::GetConfig()->GetController(0))->HasUnmappedControls() &&
      Config::Get(Config::WIIMOTE_2_SOURCE)==WiimoteSource::None &&
      Config::Get(Config::WIIMOTE_3_SOURCE)==WiimoteSource::None &&
      Config::Get(Config::WIIMOTE_4_SOURCE)==WiimoteSource::None &&
      Config::Get(Config::WIIMOTE_BB_SOURCE)==WiimoteSource::None)
  {
    std::lock_guard lock(s_input_mutex);
    if (!s_wii_input.engaged) return id["wii_acl_capability"];
  }
  return id["capability"];
}

picojson::value RecordingValue(const Temporal::Json& j)
{
  picojson::value v;
  picojson::parse(v, j.dump());
  return v;
}

picojson::object Hello(Core::System& core_system, const picojson::object&)
{
  const std::string system = EnvOr("EMUCAP_SYSTEM", "gamecube");
  const bool gamecube = IsGameCubeSystem(system);
  const bool wii_input = IsWiiSystem(system) && WiiInputAvailable();
  picojson::object r;
  r["protocol_version"] = picojson::value(1.0);
  r["name"] = picojson::value(EnvOr("EMUCAP_NAME", "dolphin"));
  r["system"] = picojson::value(system);
  r["adapter"] = picojson::value(std::string("dolphin-native"));
  AddProcessorClockCapability(r);
  picojson::array methods;
  for (const char* m :
       {"read_memory", "write_memory", "get_state", "status", "pause", "resume",
        "step", "step_instructions", "set_breakpoint", "clear_breakpoint", "list_breakpoints",
        "clear_all_breakpoints", "poll_events", "disassemble", "call_stack", "save_state",
        "load_state", "screenshot", "reset", "execution_speed", "read_memory_batch"})
  {
    methods.push_back(picojson::value(std::string(m)));
  }
  if (Config::Get(Config::MAIN_CPU_CORE) == PowerPC::CPUCore::Interpreter)
  {
    methods.emplace_back(std::string("set_trace"));
    methods.emplace_back(std::string("get_trace"));
  }
  if (gamecube || wii_input)
    methods.push_back(picojson::value(std::string("set_input")));
  const auto recording = RecordingCapability(core_system);
  if (!recording.empty())
  {
    methods.emplace_back(std::string("record_window"));
    methods.emplace_back(std::string("save_state_marked"));
    methods.emplace_back(std::string("calibrate_saved_dispatch"));
    r["recording"] = RecordingValue(recording);
    Temporal::Json features = {"effective_recording_capability"};
    if (core_system.IsWii() && DolphinRecordingIdentity().contains("wii_acl_capability"))
      features.push_back("wii_acl_recording");
    if (s_entry_requested.load() && s_entry_checked.load())
      features.push_back("controlled_start");
    r["host_features"] = RecordingValue(features);
    const auto& id = DolphinRecordingIdentity();
    r["build"] = picojson::value("dolphin-native@" + id.at("host_patchset_sha256").get<std::string>());
    r["host_build"] = RecordingValue({
        {"upstream", id["upstream"]}, {"commit", id["host_source_commit"]},
        {"binary_sha256", id["host_binary_sha256"]}, {"patchset_sha256", id["host_patchset_sha256"]},
        {"firmware_manifest_sha256", id["firmware_manifest_sha256"]},
        {"runtime_components_sha256", id["runtime_components_sha256"]}});
  }
  r["methods"] = picojson::value(methods);
  picojson::array state_groups;
  state_groups.push_back(picojson::value(std::string("cpu")));
  r["state_groups"] = picojson::value(state_groups);
  picojson::object cpu_target;
  cpu_target["id"] = picojson::value(std::string("main"));
  picojson::array cpu_aliases;
  cpu_aliases.push_back(picojson::value(std::string("ppc")));
  cpu_aliases.push_back(picojson::value(std::string("powerpc")));
  cpu_target["aliases"] = picojson::value(cpu_aliases);
  cpu_target["default"] = picojson::value(true);
  picojson::array disassembly_modes;
  disassembly_modes.push_back(picojson::value(std::string("auto")));
  disassembly_modes.push_back(picojson::value(std::string("ppc")));
  cpu_target["disassembly_modes"] = picojson::value(disassembly_modes);
  picojson::array cpu_targets;
  cpu_targets.push_back(picojson::value(cpu_target));
  r["cpu_targets"] = picojson::value(cpu_targets);
  picojson::array breakpoint_kinds;
  for (const auto [kind, range_mode, memory_type_used] :
       {std::tuple{"exec", "exact", false}, std::tuple{"read", "inclusive", true},
        std::tuple{"write", "inclusive", true}})
  {
    picojson::object breakpoint_kind;
    breakpoint_kind["kind"] = picojson::value(std::string(kind));
    breakpoint_kind["range_unit"] = picojson::value(std::string("address"));
    breakpoint_kind["range_mode"] = picojson::value(std::string(range_mode));
    breakpoint_kind["memory_type_used"] = picojson::value(memory_type_used);
    breakpoint_kind["snapshot"] = picojson::value(false);
    breakpoint_kinds.push_back(picojson::value(breakpoint_kind));
  }
  r["breakpoint_kinds"] = picojson::value(breakpoint_kinds);
  picojson::array active_exceptions;
  for (const char* id :
       {"dolphin.breakpoint.pausing-subset", "dolphin.state-save.frozen-only",
        "dolphin.state-load.frozen-only", "dolphin.screenshot.running-only",
        "dolphin.call-stack.best-effort", "dolphin.reset.native-button-tap"})
  {
    active_exceptions.push_back(picojson::value(std::string(id)));
  }
  if (gamecube || wii_input)
  {
    active_exceptions.push_back(
        picojson::value(std::string("dolphin.input-hold.port-zero-only")));
  }
  picojson::object contracts;
  contracts["catalog"] =
      picojson::value(std::string("emucap-feature-contracts/v3"));
  contracts["active_exceptions"] = picojson::value(active_exceptions);
  r["contracts"] = picojson::value(contracts);
  AddExecutionLimits(r);
  picojson::array mt;
  mt.push_back(picojson::value(std::string("main")));
  r["memory_types"] = picojson::value(mt);
  r["execution_speed_capability"] = picojson::value(PacingCapability());
  r["memory_batch_capability"] = picojson::value(BatchCapability(core_system));
  if (IsWiiSystem(system))
  {
    picojson::object input_device;
    input_device["port"] = picojson::value(0.0);
    input_device["device"] = picojson::value(std::string("wii_remote"));
    input_device["source"] = picojson::value(std::string(WiiSourceName()));
    input_device["surface"] = picojson::value(std::string("core_buttons"));
    input_device["clock"] = picojson::value(std::string("wiimote_prepare_input"));
    r["input_device"] = picojson::value(input_device);
  }
  const std::string content = EnvOr("EMUCAP_CONTENT", "");
  if (!content.empty())
    r["content"] = picojson::value(content);
  const std::string launch_id = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (!launch_id.empty())
    r["launch_id"] = picojson::value(launch_id);
  return r;
}

picojson::object AudioOutput()
{
  const auto observed = AudioCommon::GetOutputObservation();
  picojson::object output;
  output["stream_generation"] = picojson::value(std::to_string(observed.generation));
  output["backend"] = observed.backend.empty() ? picojson::value() : picojson::value(observed.backend);
  output["initialized"] = picojson::value(observed.initialized);
  output["phase"] = picojson::value(std::string(observed.phase));
  output["last_run_result"] = picojson::value(std::string(observed.last_run_result));
  output["start_verified"] = picojson::value(observed.start_verified);
  output["failure"] = observed.failure ? picojson::value(std::string(observed.failure)) : picojson::value();
  output["fallback"] = observed.fallback ? picojson::value(std::string(observed.fallback)) : picojson::value();
  return output;
}

picojson::object Status(Core::System& system, const picojson::object&)
{
  picojson::object r;
  const std::string active_system = EnvOr("EMUCAP_SYSTEM", "gamecube");
  const Core::State st = Core::GetState(system);
  r["connected"] = picojson::value(true);
  r["system"] = picojson::value(active_system);
  r["state"] = picojson::value(std::string(st == Core::State::Paused ? "frozen" : "running"));
  r["adapter"] = picojson::value(std::string("dolphin-native"));
  AddProcessorClockCapability(r);
  r["frame"] = picojson::value(static_cast<double>(CurrentFrame(system)));
  if (s_entry_requested.load())
    r["launch_start"] = RecordingValue({{"controlled",s_entry_available.load() && st==Core::State::Paused},
          {"requested_frozen",true},{"boundary","pre_first_instruction"},{"boot","hle_direct_executable"},
          {"entry_pc",s_entry_pc}});
  const auto effective_recording = RecordingCapability(system);
  r["effective_recording_capability"] = effective_recording.empty() ?
      picojson::value() : RecordingValue(effective_recording);
  if (!effective_recording.empty())
  {
    std::lock_guard lock(s_record_status_mutex);
    r["recording"] = RecordingValue({{"frame", CurrentFrame(system)}, {"active", s_step_each_vi.load()},
                                     {"last", s_record_last}});
  }
  r["audio_output"] = picojson::value(AudioOutput());
  r["execution_speed"] = picojson::value(CurrentPacingPolicy());
  if (!s_handler_error.empty())
    return {};
  // Lightweight breakpoint diagnostics. dbg_effective is Config::IsDebuggingEnabled()
  // (MAIN_ENABLE_DEBUGGING and not achievements-hardcore) and must be true for core checks.
  // cpu_core: 0=Interpreter, 1=JIT64, 4=JITARM64, 5=CachedInterpreter.
  r["dbg_config"] = picojson::value(Config::Get(Config::MAIN_ENABLE_DEBUGGING));
  r["dbg_effective"] = picojson::value(Config::IsDebuggingEnabled());
  r["cpu_core"] = picojson::value(static_cast<double>(static_cast<int>(Config::Get(Config::MAIN_CPU_CORE))));
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    r["breaking_enabled"] = picojson::value(true);
    r["dolphin_bp_count"] =
        picojson::value(static_cast<double>(s_breakpoints.size()));
  }
  {
    std::lock_guard<std::mutex> lk(s_input_mutex);
    const bool wii = IsWiiSystem(active_system);
    const bool engaged = wii ? s_wii_input.engaged : s_gamecube_input[0].engaged;
    picojson::object input_override;
    input_override["observable"] = picojson::value(true);
    input_override["authority"] = picojson::value(std::string("adapter_local"));
    input_override["engaged"] = picojson::value(engaged);
    input_override["mode"] =
        picojson::value(std::string(engaged ? "persistent" : "native"));
    input_override["port"] = picojson::value(0.0);
    input_override["surface"] =
        picojson::value(std::string(wii ? "core_buttons" : "gamecube_pad"));
    r["input_override"] = picojson::value(input_override);
  }
  if (IsWiiSystem(active_system))
  {
    picojson::object input_device;
    input_device["port"] = picojson::value(0.0);
    input_device["device"] = picojson::value(std::string("wii_remote"));
    input_device["source"] = picojson::value(std::string(WiiSourceName()));
    input_device["surface"] = picojson::value(std::string("core_buttons"));
    input_device["clock"] = picojson::value(std::string("wiimote_prepare_input"));
    {
      std::lock_guard<std::mutex> lk(s_input_mutex);
      picojson::object last_sample;
      last_sample["sequence"] =
          picojson::value(static_cast<double>(s_wii_sample_sequence));
      last_sample["core_buttons"] =
          picojson::value(static_cast<double>(s_wii_last_core_buttons));
      last_sample["overridden"] = picojson::value(s_wii_last_sample_overridden);
      input_device["last_sample"] = picojson::value(last_sample);
    }
    r["input_device"] = picojson::value(input_device);
  }
  AddExecutionLimits(r);
  return r;
}

picojson::object ReadMemory(Core::System& system, const picojson::object& p)
{
  uint64_t addr = 0, len = 0;
  if (!GetU64(p, "address", addr) || !GetU64(p, "length", len))
    return Fail("bad_params", "read_memory requires integer address and length");
  if (addr > UINT32_MAX || len > MAX_MEMORY_READ_BYTES ||
      len > 0x100000000ULL - addr)
  {
    return Fail("bad_params", "read_memory range is outside the bounded 32-bit memory space");
  }
  std::vector<uint8_t> buf(static_cast<size_t>(len));
  {
    SafeAccess sa(system);
    if (len != 0 &&
        system.GetMemory().GetPointerForRange(static_cast<u32>(addr), buf.size()) == nullptr)
    {
      return Fail("bad_params", "read_memory range is not mapped Dolphin memory");
    }
    system.GetMemory().CopyFromEmu(buf.data(), static_cast<u32>(addr), buf.size());
  }
  picojson::object r;
  r["hex"] = picojson::value(ToHex(buf.data(), buf.size()));
  return r;
}

picojson::object WriteMemory(Core::System& system, const picojson::object& p)
{
  uint64_t addr = 0;
  auto it = p.find("hex");
  if (!GetU64(p, "address", addr) || it == p.end() || !it->second.is<std::string>())
    return Fail("bad_params", "write_memory requires an integer address and hex bytes");
  std::vector<uint8_t> data;
  if (!FromHex(it->second.get<std::string>(), data))
    return Fail("bad_params", "write_memory hex must contain complete hexadecimal bytes");
  if (addr > UINT32_MAX || data.size() > MAX_MEMORY_WRITE_BYTES ||
      data.size() > 0x100000000ULL - addr)
  {
    return Fail("bad_params", "write_memory range is outside the bounded 32-bit memory space");
  }
  {
    SafeAccess sa(system);
    if (!data.empty() &&
        system.GetMemory().GetPointerForRange(static_cast<u32>(addr), data.size()) == nullptr)
    {
      return Fail("bad_params", "write_memory range is not mapped Dolphin memory");
    }
    if (!data.empty() && s_entry_available.exchange(false)) InvalidateInstructionStop();
    system.GetMemory().CopyToEmu(static_cast<u32>(addr), data.data(), data.size());
  }
  picojson::object r;
  r["written"] = picojson::value(static_cast<double>(data.size()));
  return r;
}

picojson::object GetState(Core::System& system, const picojson::object&)
{
  const bool was_paused = Core::GetState(system) == Core::State::Paused;
  picojson::object r;
  picojson::value components;
  {
    SafeAccess sa(system);
    r["state"] = picojson::value(CpuState(system.GetPPCState()));
    // The same exclusive CPU access protects both registers and the published exec halt.
    // A transient guard on a previously running core cannot manufacture an instruction stop.
    if (was_paused && s_instruction_stop.load() && HasInstructionClock(system) &&
        system.GetPPCState().pc == s_instruction_pc &&
        system.GetCoreTiming().GetTicks() == s_instruction_tick)
    {
      r["processor_observation"] =
          picojson::value(InstructionObservation(s_instruction_pc, s_instruction_tick));
      r["next_dispatch_ordinal"] = Number(s_next_dispatch);
    }
    const auto core_state = Core::GetState(system);
    if (core_state == Core::State::Paused || core_state == Core::State::Running)
    {
      const auto* dsp = system.GetDSP().GetDSPEmulator();
      if (dsp && g_video_backend)
      {
        picojson::object observed;
        observed["cpu_engine"] = picojson::value(std::string(system.GetPowerPC().GetCPUName()));
        observed["dual_core"] = picojson::value(system.IsDualCoreMode());
        observed["deterministic_gpu_thread"] =
            picojson::value(system.GetFifo().UseDeterministicGPUThread());
        observed["dsp_engine"] = picojson::value(std::string(dsp->IsLLE() ? "lle" : "hle"));
        observed["dsp_worker_present"] = picojson::value(dsp->HasWorkerThread());
        observed["video_backend"] = picojson::value(g_video_backend->GetConfigName());
        components = picojson::value(observed);
      }
    }
  }
  r["runtime_components"] = std::move(components);
  return r;
}

picojson::object Disassemble(Core::System& system, const picojson::object& p)
{
  uint64_t address = 0;
  uint64_t count = 8;
  if (!GetU64(p, "address", address))
    return Fail("bad_params", "disassemble requires an address");
  if (p.count("count") && !GetU64(p, "count", count))
    return Fail("bad_params", "disassemble count must be an integer");
  if (address > UINT32_MAX || (address & 3) != 0)
    return Fail("bad_params", "PowerPC disassembly address must be an aligned 32-bit address");
  if (count == 0 || count > 256)
    return Fail("bad_params", "disassemble count must be in 1..256");
  if (address + (count - 1) * 4 > UINT32_MAX)
    return Fail("bad_params", "disassemble range exceeds the 32-bit address space");

  picojson::array instructions;
  {
    SafeAccess sa(system);
    const auto& debug = system.GetPowerPC().GetDebugInterface();
    for (uint64_t index = 0; index < count; ++index)
    {
      const u32 current = static_cast<u32>(address + index * 4);
      if (!PowerPC::MMU::HostIsRAMAddress(sa.guard, current))
        return Fail("bad_params", "disassemble address is not mapped PowerPC RAM");
      const u32 opcode = debug.ReadInstruction(sa.guard, current);
      const uint8_t bytes[] = {
          static_cast<uint8_t>(opcode >> 24),
          static_cast<uint8_t>(opcode >> 16),
          static_cast<uint8_t>(opcode >> 8),
          static_cast<uint8_t>(opcode),
      };
      picojson::object instruction;
      instruction["addr"] = picojson::value(static_cast<double>(current));
      instruction["bytes"] = picojson::value(ToHex(bytes, sizeof(bytes)));
      instruction["text"] = picojson::value(debug.Disassemble(&sa.guard, current));
      instructions.push_back(picojson::value(instruction));
    }
  }

  picojson::object r;
  r["instructions"] = picojson::value(instructions);
  return r;
}

picojson::object CallStack(Core::System& system, const picojson::object&)
{
  std::vector<Dolphin_Debugger::CallstackEntry> entries;
  bool valid = false;
  {
    SafeAccess sa(system);
    valid = Dolphin_Debugger::GetCallstack(sa.guard, entries);
  }

  picojson::array frames;
  for (auto entry = entries.rbegin(); entry != entries.rend(); ++entry)
  {
    picojson::object frame;
    frame["pc"] = picojson::value(static_cast<double>(entry->vAddress));
    std::string text = entry->Name;
    while (!text.empty() && (text.back() == '\n' || text.back() == '\r'))
      text.pop_back();
    frame["text"] = picojson::value(text);
    frames.push_back(picojson::value(frame));
  }

  picojson::object r;
  r["call_stack"] = picojson::value(frames);
  r["depth"] = picojson::value(static_cast<double>(entries.size()));
  r["valid"] = picojson::value(valid);
  return r;
}

picojson::object Pause(Core::System& system, const picojson::object&)
{
  Core::SetState(system, Core::State::Paused);
  picojson::object r;
  r["state"] = picojson::value(std::string("frozen"));
  return r;
}

picojson::object Resume(Core::System& system, const picojson::object&)
{
  Core::SetState(system, Core::State::Running);
  picojson::object r;
  r["state"] = picojson::value(std::string("running"));
  return r;
}

bool FinishResetTap(u64 token)
{
  auto cleanup = std::make_shared<Temporal::HostJob>(
      Temporal::HostJob::Clock::now() + STEP_WAIT_SLICE);
  Core::QueueHostJob([cleanup, token](Core::System& owner) {
    cleanup->Execute([&] { return Core::IsRunning(owner); }, [&] {
      // Finish an admitted operation even if ordinary pause permission changed.
      Core::SetState(owner, Core::State::Paused, true, true);
      SafeAccess access(owner);
      if (Core::GetState(owner) != Core::State::Paused)
        return false;
      {
        std::lock_guard lock(s_reset_mutex);
        if (s_active_reset_token == token)
          s_active_reset_token = 0;
      }
      owner.GetProcessorInterface().CancelEmucapResetButtonTap();
      return true;
    });
  });
  if (cleanup->Wait() == Temporal::HostJobOutcome::Completed)
    return true;
  s_control_retired.store(true);
  return false;
}

picojson::object Reset(Core::System& system, const picojson::object& p)
{
  if (!p.empty())
    return Fail("bad_params", "reset does not accept parameters");
  const Core::State state = Core::GetState(system);
  if (state != Core::State::Running && state != Core::State::Paused)
    return Fail("bad_state", "reset requires a running or frozen core");

  const u64 token = s_next_reset_token.fetch_add(1);
  if (token == 0 || token > (std::numeric_limits<u64>::max() >> 1))
  {
    s_control_retired.store(true);
    return Fail("bad_state", "reset token space exhausted; control retired");
  }
  u64 interruption_before;
  {
    std::lock_guard lock(s_frame_step_mutex);
    interruption_before = s_breakpoint_interruptions;
  }
  auto start = std::make_shared<Temporal::HostJob>(
      Temporal::HostJob::Clock::now() + STEP_WAIT_SLICE);
  auto admitted = std::make_shared<std::atomic<bool>>(false);
  auto hit_before_arm = std::make_shared<std::atomic<bool>>(false);
  Core::QueueHostJob([start, admitted, hit_before_arm, token, interruption_before](Core::System& owner) {
    start->Execute([] { return !s_stop.load() && !s_request_cancelled.load(); }, [&] {
      Core::SetState(owner, Core::State::Paused);
      if (Core::GetState(owner) != Core::State::Paused)
        return true;  // Native pause rejection: no reset tap was armed.
      {
        SafeAccess access(owner);
        {
          std::lock_guard lock(s_frame_step_mutex);
          if (s_breakpoint_interruptions != interruption_before)
          {
            hit_before_arm->store(true);
            return true;
          }
        }
        if (s_stop.load() || s_request_cancelled.load())
          return true;
        {
          std::lock_guard lock(s_reset_mutex);
          s_active_reset_token = token;
        }
        owner.GetProcessorInterface().EmucapResetButtonTap(token);
        admitted->store(true);
      }
      Core::SetState(owner, Core::State::Running);
      return true;
    });
  });
  const auto dispatch = start->Wait();
  if (dispatch != Temporal::HostJobOutcome::Completed)
  {
    if (dispatch == Temporal::HostJobOutcome::Unverified)
      s_control_retired.store(true);
    return Fail("timeout", dispatch == Temporal::HostJobOutcome::Unverified ?
        "reset admission unverified; control retired" : "reset cancelled before admission");
  }
  if (!admitted->load())
  {
    if (hit_before_arm->load())
    {
      picojson::object r;
      r["status"] = picojson::value(std::string("interrupted"));
      r["reset"] = picojson::value(std::string("native_button_tap"));
      r["state"] = picojson::value(std::string("frozen"));
      return r;
    }
    if (s_stop.load() || s_request_cancelled.load())
      return Fail("not_connected", "reset cancelled before its button was armed");
    return Fail("bad_state", "native pause rejected reset admission");
  }

  const auto deadline = std::chrono::steady_clock::now() + RESET_WORK_BUDGET;
  bool completed = false;
  bool interrupted = false;
  {
    std::unique_lock lock(s_reset_mutex);
    const auto terminal = [&] {
      completed = s_completed_reset_token == token;
      {
        std::lock_guard frame_lock(s_frame_step_mutex);
        interrupted = s_breakpoint_interruptions != interruption_before;
      }
      return completed || interrupted || s_stop.load() || s_request_cancelled.load();
    };
    while (!terminal() && std::chrono::steady_clock::now() < deadline)
      s_reset_cv.wait_until(lock, std::min(deadline,
          std::chrono::steady_clock::now() + std::chrono::milliseconds(100)), terminal);
  }
  if (!FinishResetTap(token))
    return Fail("timeout", "reset stop or button cleanup unverified; control retired");
  if (completed)
  {
    picojson::object r;
    r["status"] = picojson::value(std::string("completed"));
    r["reset"] = picojson::value(std::string("native_button_tap"));
    r["completion_boundary"] = picojson::value(std::string("button_release"));
    r["state"] = picojson::value(std::string("frozen"));
    return r;
  }
  if (interrupted)
  {
    picojson::object r;
    r["status"] = picojson::value(std::string("interrupted"));
    r["reset"] = picojson::value(std::string("native_button_tap"));
    r["state"] = picojson::value(std::string("frozen"));
    return r;
  }
  if (s_stop.load() || s_request_cancelled.load())
    return Fail("not_connected", "Dolphin reset cancelled during shutdown or connection loss");
  return Fail("timeout", "reset button did not reach its native release boundary");
}

picojson::object AdvanceOutcome(uint64_t completed, uint64_t requested, const char *reason)
{
  picojson::object result;
  result["status"] = picojson::value(std::string(reason ? "interrupted" : "completed"));
  result["count"] = picojson::value(static_cast<double>(completed));
  result["requested"] = picojson::value(static_cast<double>(requested));
  result["state"] = picojson::value(std::string("frozen"));
  if (reason)
    result["reason"] = picojson::value(std::string(reason));
  return result;
}

bool WaitForAdvanceEvent(Common::Event& event,
                         std::chrono::steady_clock::time_point deadline)
{
  while (!s_stop.load() && !s_request_cancelled.load())
  {
    const auto remaining = deadline - std::chrono::steady_clock::now();
    if (remaining <= std::chrono::steady_clock::duration::zero())
      return false;
    if (event.WaitFor(std::min(remaining, std::chrono::steady_clock::duration(
                                            std::chrono::milliseconds(100)))))
      return true;
  }
  return false;
}

picojson::object StepInstructions(Core::System& system, const picojson::object& p)
{
  uint64_t count = 1;
  if (p.count("count") && !GetU64(p, "count", count))
    return Fail("bad_params", "count must be an integer");
  if (!Temporal::ValidAdvanceCount(count))
    return Fail("bad_params", "instruction count must be in 1..5000");

  auto& cpu = system.GetCPU();
  cpu.SetStepping(true);
  auto& power_pc = system.GetPowerPC();
  const PowerPC::CoreMode old_mode = power_pc.GetMode();
  power_pc.SetMode(PowerPC::CoreMode::Interpreter);
  uint64_t completed_count = 0;
  const char *interrupted_reason = nullptr;
  bool completed_all = true;
  bool can_restore_mode = true;
  const auto operation_deadline = std::chrono::steady_clock::now() + SYNC_RESPONSE_BUDGET;
  for (uint64_t i = 0; i < count; ++i)
  {
    const auto remaining = operation_deadline - std::chrono::steady_clock::now();
    if (s_stop.load() || s_request_cancelled.load() ||
        remaining <= std::chrono::steady_clock::duration::zero())
    {
      interrupted_reason = s_stop.load()                ? "shutdown"
                           : s_request_cancelled.load() ? "disconnected"
                                                        : "host_deadline";
      break;
    }
    u64 interruption_before;
    {
      std::lock_guard lock(s_frame_step_mutex);
      interruption_before = s_breakpoint_interruptions;
    }
    Common::Event completed;
    cpu.StepOpcode(&completed);
    const bool signaled = WaitForAdvanceEvent(completed, operation_deadline);
    // The event flag can wake us before the CPU's notification returns. Fence its publisher
    // on every path before this stack event leaves scope, not only on cancellation.
    can_restore_mode = cpu.ReleaseStepEvent(&completed);
    if (!signaled || !can_restore_mode)
    {
      completed_all = false;
      break;
    }
    ++completed_count;
    {
      std::lock_guard lock(s_frame_step_mutex);
      if (s_breakpoint_interruptions != interruption_before)
      {
        interrupted_reason = "breakpoint";
        break;
      }
    }
  }
  if (can_restore_mode)
    power_pc.SetMode(old_mode);
  else
  {
    s_control_retired.store(true);
    return Fail("emulator_error", "instruction step unverified: CPU is still active after event "
                                  "release; control retired");
  }
  if (!completed_all)
    return Fail("timeout", "instruction step did not complete within the operation deadline");
  return AdvanceOutcome(completed_count, count, interrupted_reason);
}

picojson::object StepFramesUntil(Core::System& system, const picojson::object& p,
                                std::chrono::steady_clock::time_point operation_deadline)
{
  uint64_t count = 1;
  if (p.count("frames"))
  {
    if (!GetU64(p, "frames", count))
      return Fail("bad_params", "frames must be an integer");
  }
  else if (p.count("count") && !GetU64(p, "count", count))
  {
    return Fail("bad_params", "count must be an integer");
  }
  if (!Temporal::ValidAdvanceCount(count))
    return Fail("bad_params", "frame count must be in 1..5000");
  if (Core::GetState(system) != Core::State::Paused)
    return Fail("bad_state", "frame step requires a frozen core");
  // Pace this advance from now: a frame advance from a pause reports no state change, so the time
  // spent frozen would otherwise be owed and run unpaced up to the fallback limit.
  system.GetCoreTiming().RestartThrottle();

  struct FrameStart
  {
    Common::Event dispatched;
    std::atomic<bool> cancelled{false};
    std::atomic<bool> accepted{false};
  };
  auto stop_deadline = Temporal::HostJob::Clock::time_point::max();
  const auto cancel_frame_step = [&stop_deadline, operation_deadline]
  {
    if (s_control_retired.load())
      return false;
    const auto now = Temporal::HostJob::Clock::now();
    if (stop_deadline == Temporal::HostJob::Clock::time_point::max())
      stop_deadline = now + std::chrono::seconds(5);
    {
      std::lock_guard lock(s_cancel_mutex);
      if (now >= operation_deadline)
        s_cancel_origin = s_cancel_origin ? std::min(*s_cancel_origin, operation_deadline) : operation_deadline;
      if (s_cancel_origin)
        stop_deadline = std::min(stop_deadline, *s_cancel_origin + std::chrono::seconds(5));
    }
    auto cleanup = std::make_shared<Temporal::HostJob>(
        std::min(stop_deadline, now + STEP_WAIT_SLICE));
    Core::QueueHostJob([cleanup](Core::System& host_system) {
      cleanup->Execute([] { return !s_control_retired.load(); }, [&] {
        Core::CancelFrameStep(host_system);
        SafeAccess access(host_system);
        return Core::GetState(host_system) == Core::State::Paused;
      });
    });
    if (cleanup->Wait() == Temporal::HostJobOutcome::Completed)
      return true;
    // A queued timeout revokes that callback; an applying timeout leaves control retired.
    // Neither may be followed by a fresh session claiming successful cleanup.
    s_control_retired.store(true);
    return false;
  };

  const auto run = [&]() -> picojson::object
  {
    // The session writer emits working responses independently while this worker owns the advance.
    // Leave terminal cleanup below the outer link's 300-second deferred deadline.
    uint64_t completed = 0;
    for (; completed < count; ++completed)
    {
      if (s_stop.load() || s_request_cancelled.load() ||
          std::chrono::steady_clock::now() >= operation_deadline)
      {
        if (!cancel_frame_step())
          return Fail("timeout", "frame advance terminal cleanup did not complete");
        return AdvanceOutcome(completed, count,
                              s_stop.load()                ? "shutdown"
                              : s_request_cancelled.load() ? "disconnected"
                                                           : "host_deadline");
      }
      u64 completion_before = 0;
      u64 interruption_before = 0;
      {
        std::lock_guard<std::mutex> lock(s_frame_step_mutex);
        completion_before = s_frame_step_completions;
        interruption_before = s_breakpoint_interruptions;
      }

      auto start = std::make_shared<FrameStart>();
      const bool keep_audio = completed + 1 < count;
      Core::QueueHostJob([start, keep_audio](Core::System& host_system) {
        if (!start->cancelled.load() && !s_control_retired.load() &&
            !s_stop.load() && !s_request_cancelled.load())
          start->accepted.store(Core::DoFrameStep(host_system, keep_audio));
        start->dispatched.Set();
      });

      if (!WaitForAdvanceEvent(start->dispatched, operation_deadline))
      {
        start->cancelled.store(true);
        if (!cancel_frame_step())
        {
          return Fail("timeout",
                      "frame step dispatch timed out and cleanup did not complete on the host thread");
        }
        {
          std::lock_guard lock(s_frame_step_mutex);
          if (s_frame_step_completions != completion_before)
            ++completed;
        }
        return AdvanceOutcome(completed, count,
                              s_stop.load() ? "shutdown"
                              : s_request_cancelled.load() ? "disconnected" : "dispatch_deadline");
      }
      if (!start->accepted.load())
      {
        if (completed != 0)
          return AdvanceOutcome(completed, count, "native_rejected");
        return Fail("bad_state", "Dolphin did not accept frame step from the frozen state");
      }

      std::unique_lock<std::mutex> lock(s_frame_step_mutex);
      const bool signaled =
          s_frame_step_cv.wait_until(lock, operation_deadline,
                                     [&]
                                     {
                                       return s_frame_step_completions != completion_before ||
                                              s_breakpoint_interruptions != interruption_before ||
                                              s_stop.load() || s_request_cancelled.load();
                                     });
      const bool frame_completed = s_frame_step_completions != completion_before;
      const bool interrupted = s_breakpoint_interruptions != interruption_before;
      lock.unlock();

      if (frame_completed && !interrupted && !s_request_cancelled.load() && !s_stop.load())
        continue;
      if (!cancel_frame_step())
        return Fail("timeout", "frame step stopped but cleanup did not complete on the host thread");
      // A frame may finish between the wakeup and host-thread cancellation. Count it only after
      // cleanup has made the completion counter stable.
      {
        std::lock_guard counter_lock(s_frame_step_mutex);
        if (s_frame_step_completions != completion_before)
          ++completed;
      }
      if (interrupted || s_request_cancelled.load() || s_stop.load())
        return AdvanceOutcome(completed, count,
                              interrupted                  ? "breakpoint"
                              : s_request_cancelled.load() ? "disconnected"
                                                           : "shutdown");
      if (!signaled || std::chrono::steady_clock::now() >= operation_deadline)
        return AdvanceOutcome(completed, count, "host_deadline");
      return Fail("not_connected", "Dolphin stopped while frame step was in progress");
    }

    picojson::object r;
    r["status"] = picojson::value(std::string("completed"));
    r["count"] = picojson::value(static_cast<double>(completed));
    r["state"] = picojson::value(std::string("frozen"));
    return r;
  };
  auto result = run();
  if (!cancel_frame_step())
    return Fail("timeout", "frame advance terminal cleanup did not complete");
  if (s_handler_error.empty())
  {
    result["unit"] = picojson::value(std::string("frames"));
    result["requested"] = picojson::value(static_cast<double>(count));
    const auto reason = result.find("reason");
    if (reason != result.end() && reason->second.is<std::string>() &&
        (reason->second.get<std::string>() == "disconnected" ||
         reason->second.get<std::string>() == "host_deadline"))
    {
      if (result.at("count").get<double>() == static_cast<double>(count))
      {
        result["status"] = picojson::value(std::string("completed"));
        result.erase("reason");
      }
      else if (reason->second.get<std::string>() == "disconnected" && !s_stop.load())
        result["reason"] = picojson::value(std::string("cancelled"));
    }
  }
  return result;
}

picojson::object StepFrames(Core::System& system, const picojson::object& p)
{
  return StepFramesUntil(system, p, std::chrono::steady_clock::now() + FRAME_STEP_WORK_BUDGET);
}

#include "Core/EmuCapPPCWindow.inl"

picojson::object SetBreakpoint(Core::System& system, const picojson::object& p)
{
  BreakpointKind kind = BreakpointKind::Exec;
  const auto kind_it = p.find("kind");
  if (kind_it != p.end())
  {
    if (!kind_it->second.is<std::string>())
      return Fail("bad_params", "kind must be exec, read, or write");
    const std::string& requested_kind = kind_it->second.get<std::string>();
    if (requested_kind == "read")
      kind = BreakpointKind::Read;
    else if (requested_kind == "write")
      kind = BreakpointKind::Write;
    else if (requested_kind != "exec")
      return Fail("bad_params", "kind must be exec, read, or write");
  }
  uint64_t addr = 0;
  if (!GetU64(p, "start", addr))
    return Fail("bad_params", "start is required");
  uint64_t end = addr;
  if (p.count("end") && !GetU64(p, "end", end))
    return Fail("bad_params", "end must be an integer");
  if (end < addr || end > UINT32_MAX)
    return Fail("bad_params", "breakpoint range must be an inclusive 32-bit range");
  if (kind == BreakpointKind::Exec)
  {
    if (end != addr)
      return Fail("bad_params", "PowerPC exec breakpoints require start equal to end");
    if ((addr & 3) != 0)
      return Fail("bad_params", "PowerPC exec breakpoint address must be four-byte aligned");
  }
  else
  {
    const u64 span = end - addr + 1;
    if (span > MAX_BREAKPOINT_SPAN)
      return Fail("bad_params", "Dolphin read/write breakpoint span exceeds 65536 bytes");
  }
  const auto memory_type_it = p.find("memory_type");
  if (memory_type_it != p.end() &&
      (!memory_type_it->second.is<std::string>() ||
       memory_type_it->second.get<std::string>() != "main"))
  {
    return Fail("bad_params", "Dolphin breakpoints use memory_type main");
  }
  const auto pause_it = p.find("pause_on_hit");
  if (pause_it != p.end() &&
      (!pause_it->second.is<bool>() || !pause_it->second.get<bool>()))
  {
    return Fail("bad_params", "Dolphin breakpoints must pause on hit");
  }
  const auto auto_state_it = p.find("auto_savestate");
  if (auto_state_it != p.end() &&
      (!auto_state_it->second.is<bool>() || auto_state_it->second.get<bool>()))
  {
    return Fail("bad_params", "auto_savestate is not supported");
  }
  for (const char* field :
       {"value", "value_mask", "value_len", "pc_min", "pc_max", "snapshot"})
  {
    if (p.count(field))
      return Fail("bad_params", std::string(field) + " is not supported for Dolphin breakpoints");
  }

  const PublicBreakpoint breakpoint{kind, static_cast<u32>(addr), static_cast<u32>(end)};
  int id = 0;
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    if (s_breakpoints.size() >= MAX_BREAKPOINTS)
      return Fail("bad_params", "Dolphin supports at most 128 public breakpoints");
    for (const auto& [existing_id, existing] : s_breakpoints)
    {
      if (AccessIdentityConflicts(existing, breakpoint))
      {
        return Fail("bad_params", "Dolphin breakpoint could share one native access with public "
                                  "breakpoint id " +
                                      std::to_string(existing_id));
      }
    }
    id = s_next_bp++;
    s_breakpoints.emplace(id, breakpoint);
  }

  bool armed = false;
  if (kind == BreakpointKind::Exec)
  {
    SafeAccess sa(system);
    auto& breakpoints = system.GetPowerPC().GetBreakPoints();
    breakpoints.EnableBreaking(true);
    TBreakPoint native_breakpoint;
    native_breakpoint.address = breakpoint.start;
    native_breakpoint.is_enabled = true;
    native_breakpoint.break_on_hit = true;
    native_breakpoint.emucap_breakpoint_id = static_cast<u64>(id);
    armed = breakpoints.AddEmuCap(std::move(native_breakpoint));
    if (armed)
      system.GetJitInterface().ClearCache(sa.guard);
  }
  else
  {
    auto& memchecks = system.GetPowerPC().GetMemChecks();
    memchecks.EnableBreaking(true);
    TMemCheck native_breakpoint;
    native_breakpoint.start_address = breakpoint.start;
    native_breakpoint.end_address = breakpoint.end;
    native_breakpoint.is_ranged = breakpoint.start != breakpoint.end;
    native_breakpoint.is_break_on_read = kind == BreakpointKind::Read;
    native_breakpoint.is_break_on_write = kind == BreakpointKind::Write;
    native_breakpoint.break_on_hit = true;
    native_breakpoint.emucap_breakpoint_id = static_cast<u64>(id);
    armed = memchecks.AddEmuCap(std::move(native_breakpoint),
                                static_cast<u32>(MAX_POWERPC_ACCESS_WIDTH - 1));
  }
  if (!armed)
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    s_breakpoints.erase(id);
    return Fail("bad_params", "Dolphin has a native breakpoint that conflicts with this range");
  }
  picojson::object r;
  r["id"] = picojson::value(static_cast<double>(id));
  r["kind"] = picojson::value(std::string(BreakpointKindName(kind)));
  r["memory_type"] = picojson::value(std::string("main"));
  r["start"] = picojson::value(static_cast<double>(breakpoint.start));
  r["end"] = picojson::value(static_cast<double>(breakpoint.end));
  r["pause_on_hit"] = picojson::value(true);
  return r;
}

picojson::object ClearBreakpoint(Core::System& system, const picojson::object& p)
{
  uint64_t id = 0;
  if (!GetU64(p, "id", id))
    return Fail("id required");
  PublicBreakpoint breakpoint{};
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    const auto it = s_breakpoints.find(static_cast<int>(id));
    if (it == s_breakpoints.end())
      return Fail("breakpoint not found");
    breakpoint = it->second;
  }
  bool native_removed = false;
  if (breakpoint.kind == BreakpointKind::Exec)
  {
    SafeAccess sa(system);
    native_removed = system.GetPowerPC().GetBreakPoints().RemoveEmuCap(id);
    if (native_removed)
      system.GetJitInterface().ClearCache(sa.guard);
  }
  else
  {
    native_removed = system.GetPowerPC().GetMemChecks().RemoveEmuCap(id);
  }
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    s_breakpoints.erase(static_cast<int>(id));
  }
  picojson::object r;
  r["cleared"] = picojson::value(static_cast<double>(id));
  r["native_removed"] = picojson::value(native_removed);
  return r;
}

picojson::object ListBreakpoints(Core::System&, const picojson::object&)
{
  picojson::array bps;
  std::lock_guard<std::mutex> lk(s_bp_mutex);
  for (const auto& [id, breakpoint] : s_breakpoints)
  {
    picojson::object b;
    b["id"] = picojson::value(static_cast<double>(id));
    b["kind"] = picojson::value(std::string(BreakpointKindName(breakpoint.kind)));
    b["memory_type"] = picojson::value(std::string("main"));
    b["start"] = picojson::value(static_cast<double>(breakpoint.start));
    b["end"] = picojson::value(static_cast<double>(breakpoint.end));
    b["pause_on_hit"] = picojson::value(true);
    bps.push_back(picojson::value(b));
  }
  picojson::object r;
  r["breakpoints"] = picojson::value(bps);
  return r;
}

picojson::object ClearAllBreakpoints(Core::System& system, const picojson::object&)
{
  std::vector<std::pair<int, PublicBreakpoint>> breakpoints;
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    breakpoints.assign(s_breakpoints.begin(), s_breakpoints.end());
  }
  size_t native_removed = 0;
  for (const auto& [id, breakpoint] : breakpoints)
  {
    bool removed = false;
    if (breakpoint.kind == BreakpointKind::Exec)
    {
      SafeAccess sa(system);
      removed = system.GetPowerPC().GetBreakPoints().RemoveEmuCap(static_cast<u64>(id));
      if (removed)
        system.GetJitInterface().ClearCache(sa.guard);
    }
    else
    {
      removed = system.GetPowerPC().GetMemChecks().RemoveEmuCap(static_cast<u64>(id));
    }
    if (removed)
      ++native_removed;
  }
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    s_breakpoints.clear();
  }
  picojson::object r;
  r["cleared"] = picojson::value(static_cast<double>(breakpoints.size()));
  r["native_removed"] = picojson::value(static_cast<double>(native_removed));
  return r;
}

picojson::object PollEvents(Core::System&, const picojson::object&)
{
  picojson::array out;
  uint64_t dropped;
  {
    std::lock_guard<std::mutex> lk(s_ev_mutex);
    while (!s_events.empty())
    {
      out.push_back(std::move(s_events.front().value));
      s_events.pop_front();
    }
    s_event_bytes = 0;
    dropped = s_dropped_events;
    s_dropped_events = 0;
  }
  picojson::object r;
  r["events"] = picojson::value(out);
  r["dropped"] = picojson::value(static_cast<double>(dropped));
  return r;
}

picojson::object SaveState(Core::System& system, const picojson::object& p)
{
  const auto path_value = p.find("path");
  if (path_value == p.end() || !path_value->second.is<std::string>() ||
      path_value->second.get<std::string>().empty())
  {
    return Fail("bad_params", "save_state requires a non-empty path");
  }
  if (Core::GetState(system) != Core::State::Paused)
    return Fail("bad_state", "save_state requires a frozen core");

  const std::string path = path_value->second.get<std::string>();
  if (!File::CreateFullPath(path))
    return Fail("io_error", "failed to create the savestate directory");
  const std::string staging =
      path + ".emucap-" + std::to_string(s_file_sequence.fetch_add(1)) + ".stage";
  // A staging name is derived from caller-selected state output, so an existing entry is never
  // ours to remove.  MCP saves are serialized, and their final destination is already reserved by
  // Control; this check also preserves caller data for direct adapter clients.  A same-user local
  // process racing this pathname remains outside the adapter's isolation boundary.
  std::error_code staging_error;
  const auto staging_status = std::filesystem::symlink_status(staging, staging_error);
  if (staging_status.type() != std::filesystem::file_type::not_found ||
      (staging_error && staging_error != std::errc::no_such_file_or_directory))
  {
    return Fail("io_error", "savestate staging path is not fresh");
  }
  if (!State::SaveAsSynchronous(system, staging))
  {
    std::remove(staging.c_str());
    return Fail("emulator_error", "Dolphin failed to create a complete savestate");
  }
  if (!File::MoveWithOverwrite(staging, path) || !File::IsFile(path))
  {
    std::remove(staging.c_str());
    return Fail("io_error", "failed to publish the completed savestate");
  }

  picojson::object r;
  r["status"] = picojson::value(std::string("saved"));
  r["path"] = picojson::value(path);
  r["bytes"] = picojson::value(static_cast<double>(File::GetSize(path)));
  r["state"] = picojson::value(std::string("frozen"));
  const std::string launch_id = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (!launch_id.empty())
    r["generation"] = picojson::value(launch_id);
  return r;
}

picojson::object LoadState(Core::System& system, const picojson::object& p)
{
  const auto path_value = p.find("path");
  if (path_value == p.end() || !path_value->second.is<std::string>() ||
      path_value->second.get<std::string>().empty())
  {
    return Fail("bad_params", "load_state requires a non-empty path");
  }
  if (Core::GetState(system) != Core::State::Paused)
    return Fail("bad_state", "load_state requires a frozen core");

  const std::string path = path_value->second.get<std::string>();
  if (!File::IsFile(path))
    return Fail("bad_params", "savestate path is not a file");
  const auto result = State::LoadAsSynchronous(system, path);
  if (result == State::LoadResult::Unrecoverable)
  {
    s_control_retired.store(true);
    return Fail("recovery_failed", "Dolphin state rollback failed; restart the managed session");
  }
  if (result == State::LoadResult::RolledBack)
    return Fail("emulator_error", "Dolphin rejected the savestate and restored the previous state");
  if (result != State::LoadResult::Loaded && result != State::LoadResult::LoadedLegacy)
    return Fail("emulator_error", "Dolphin rejected the savestate before target decoding");

  picojson::object r;
  r["presentation_history"] = picojson::value(std::string(
      result == State::LoadResult::Loaded ? "restored" : "legacy_unavailable"));
  r["status"] = picojson::value(std::string("loaded"));
  r["path"] = picojson::value(path);
  r["state"] = picojson::value(std::string("frozen"));
  const std::string launch_id = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (!launch_id.empty())
    r["generation"] = picojson::value(launch_id);
  return r;
}

picojson::object SetInput(Core::System&, const picojson::object& p)
{
  const std::string system = EnvOr("EMUCAP_SYSTEM", "gamecube");
  if (IsWiiSystem(system))
  {
    if (!WiiInputAvailable())
      return Fail("bad_state", "Wii Remote 1 is not using Dolphin's emulated source");
    std::lock_guard<std::mutex> lk(s_input_mutex);
    const Input::ApplyResult applied = Input::ApplyWiiRequest(p, s_wii_input);
    if (!applied.ok)
      return Fail("bad_params", applied.error);
    picojson::object r;
    r["engaged"] = picojson::value(applied.engaged);
    r["port"] = picojson::value(0.0);
    r["surface"] = picojson::value(std::string("core_buttons"));
    return r;
  }
  if (!IsGameCubeSystem(system))
    return Fail("bad_state", "set_input is not available for this Dolphin system");

  int port = 0;
  uint64_t v = 0;
  const char* port_field = p.count("port") ? "port" : (p.count("pad") ? "pad" : nullptr);
  if (port_field)
  {
    if (!GetU64(p, port_field, v))
      return Fail("bad_params", "controller port must be an integer");
    if (v > 3)
      return Fail("bad_params", "controller port must be in 0..3");
    port = static_cast<int>(v);
  }
  if (port != 0)
    return Fail("bad_params", "only controller port 0 is supported");

  std::lock_guard<std::mutex> lk(s_input_mutex);
  auto engaged = p.find("engaged");
  const auto buttons = p.find("buttons");
  if (buttons != p.end() && !buttons->second.is<picojson::array>())
    return Fail("bad_params", "buttons must be an array");
  const bool empty_buttons =
      buttons != p.end() && buttons->second.is<picojson::array>() &&
      buttons->second.get<picojson::array>().empty();
  if ((engaged != p.end() && engaged->second.is<bool>() && !engaged->second.get<bool>()) ||
      empty_buttons)
  {
    s_gamecube_input[port].engaged = false;
    picojson::object r;
    r["engaged"] = picojson::value(false);
    r["port"] = picojson::value(static_cast<double>(port));
    return r;
  }

  GCPadStatus st;  // Neutral defaults.
  if (buttons != p.end() && buttons->second.is<picojson::array>())
  {
    u16 bits = 0;
    for (const auto& button : buttons->second.get<picojson::array>())
    {
      if (!button.is<std::string>())
        return Fail("bad_params", "buttons must contain strings");
      u16 bit = 0;
      if (!ButtonBit(button.get<std::string>(), bit))
        return Fail("bad_params", "unsupported GameCube button: " + button.get<std::string>());
      bits |= bit;
    }
    st.button = bits;
  }
  const auto set_axis = [&](const char* name, u8& destination) {
    if (!p.count(name))
      return true;
    if (!GetU64(p, name, v) || v > UINT8_MAX)
      return false;
    destination = static_cast<u8>(v);
    return true;
  };
  if (!set_axis("stickX", st.stickX) || !set_axis("stickY", st.stickY) ||
      !set_axis("substickX", st.substickX) || !set_axis("substickY", st.substickY) ||
      !set_axis("triggerL", st.triggerLeft) || !set_axis("triggerR", st.triggerRight))
  {
    return Fail("bad_params", "controller axes and triggers must be integers in 0..255");
  }
  s_gamecube_input[port].status = st;
  s_gamecube_input[port].engaged = true;

  picojson::object r;
  r["engaged"] = picojson::value(true);
  r["port"] = picojson::value(static_cast<double>(port));
  return r;
}

picojson::object Screenshot(Core::System& system, const picojson::object&)
{
  // Dolphin fulfills screenshot requests on the next present. Reject a frozen core before arming
  // a request: resuming behind the caller's back would make this observation mutate guest time,
  // while arming and timing out would leave work owned by a completed request.
  if (Core::GetState(system) == Core::State::Paused)
    return Fail("bad_state", "screenshot requires a running core");
  if (!g_frame_dumper)
    return Fail("bad_state", "frame dumper is not initialized");

  const u64 sequence = s_file_sequence.fetch_add(1);
  const std::string path =
      File::GetUserPath(D_CACHE_IDX) + "emucap-screenshot-" + std::to_string(sequence) + ".png";
  if (!File::CreateFullPath(path))
    return Fail("io_error", "failed to create the screenshot directory");
  std::remove(path.c_str());

  const ScreenshotWaitResult wait_result =
      g_frame_dumper->SaveScreenshotAndWait(path, std::chrono::seconds(2));
  if (wait_result == ScreenshotWaitResult::Busy)
    return Fail("bad_state", "another screenshot request is active");
  if (wait_result == ScreenshotWaitResult::TimedOut)
  {
    std::remove(path.c_str());
    return Fail("emulator_error", "screenshot did not complete within 2 seconds");
  }

  std::vector<uint8_t> bytes;
  {
    std::ifstream f(path, std::ios::binary | std::ios::ate);
    if (f)
    {
      const std::streamsize size = f.tellg();
      if (size > 0)
      {
        f.seekg(0);
        bytes.resize(static_cast<size_t>(size));
        f.read(reinterpret_cast<char*>(bytes.data()), size);
        if (!f)
          bytes.clear();
      }
    }
  }
  std::remove(path.c_str());
  static constexpr uint8_t png_signature[] = {0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a};
  if (bytes.size() < 24 ||
      !std::equal(std::begin(png_signature), std::end(png_signature), bytes.begin()))
  {
    return Fail("io_error", "screenshot output was missing or was not a PNG");
  }
  const auto read_be32 = [&bytes](size_t offset) {
    return (static_cast<u32>(bytes[offset]) << 24) |
           (static_cast<u32>(bytes[offset + 1]) << 16) |
           (static_cast<u32>(bytes[offset + 2]) << 8) |
           static_cast<u32>(bytes[offset + 3]);
  };

  picojson::object r;
  r["png_base64"] = picojson::value(Base64(bytes.data(), bytes.size()));
  r["bytes"] = picojson::value(static_cast<double>(bytes.size()));
  r["format"] = picojson::value(std::string("png"));
  r["width"] = picojson::value(static_cast<double>(read_be32(16)));
  r["height"] = picojson::value(static_cast<double>(read_be32(20)));
  r["freshness"] = picojson::value(std::string("current"));
  r["state"] = picojson::value(std::string("running"));
  const std::string launch_id = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (!launch_id.empty())
    r["generation"] = picojson::value(launch_id);
  return r;
}

using Handler = picojson::object (*)(Core::System&, const picojson::object&);

Handler Lookup(const std::string& m)
{
  if (m == "hello") return Hello;
  if (m == "status") return Status;
  if (m == "read_memory") return ReadMemory;
  if (m == "write_memory") return WriteMemory;
  if (m == "set_trace") return SetTrace;
  if (m == "get_trace") return GetTrace;
  if (m == "get_state") return GetState;
  if (m == "disassemble") return Disassemble;
  if (m == "call_stack") return CallStack;
  if (m == "pause") return Pause;
  if (m == "resume") return Resume;
  if (m == "reset") return Reset;
  if (m == "step") return StepFrames;
  if (m == "step_instructions") return StepInstructions;
  if (m == "set_breakpoint") return SetBreakpoint;
  if (m == "clear_breakpoint") return ClearBreakpoint;
  if (m == "list_breakpoints") return ListBreakpoints;
  if (m == "clear_all_breakpoints") return ClearAllBreakpoints;
  if (m == "poll_events") return PollEvents;
  if (m == "save_state_marked") return SaveMarked;
  if (m == "calibrate_saved_dispatch") return CalibrateSaved;
  if (m == "save_state") return SaveState;
  if (m == "load_state") return LoadState;
  if (m == "screenshot") return Screenshot;
  if (m == "set_input") return SetInput;
  if (m == "execution_speed") return ExecutionSpeed;
  if (m == "read_memory_batch") return ReadMemoryBatch;
  return nullptr;
}

// A state operation keeps the actual CPU/context owner until the caller has attempted
// its response. The shared object also fences queued work after caller cancellation.
// A CPU pause request is not a completed memory-writer halt. Observations never
// complete pending work; explicit control may wait for the native writers to finish.
bool AwaitMemoryPark(Core::System& system, std::chrono::steady_clock::time_point deadline)
{
  const char* rejected_by = "unobserved";
  do
  {
    if (Core::EmucapWithParkedMemory(system, 0, [] {}, &rejected_by)) return true;
    if (s_stop.load()) break;
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  } while (std::chrono::steady_clock::now() < deadline);
  std::fprintf(stderr, "[emucap] memory park incomplete: %s\n", rejected_by);
  std::fflush(stderr);
  return false;
}

bool VerifyFrozenPublication(Core::System& system, const picojson::object& result,
                             bool wait_for_writers)
{
  const auto state = result.find("state");
  if (state == result.end() || !state->second.is<std::string>() ||
      state->second.get<std::string>() != "frozen") return true;
  if (Core::EmucapWithParkedMemory(system, 0, [] {})) return true;
  if (wait_for_writers)
  {
    auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(5);
    {
      std::lock_guard lock(s_cancel_mutex);
      if (s_cancel_origin) deadline = std::min(deadline, *s_cancel_origin + std::chrono::seconds(5));
    }
    if (AwaitMemoryPark(system, deadline)) return true;
    s_control_retired.store(true);
    Fail("emulator_error", "native memory halt unverified after control; control retired");
  }
  else
    Fail("busy", "native memory writers have not completed the halt");
  return false;
}

class StateCall : public std::enable_shared_from_this<StateCall>
{
public:
  picojson::object Run(Core::System& system, Handler handler, picojson::object params)
  {
    if (Core::GetState(system) != Core::State::Paused)
    {
      std::lock_guard lock(mutex);
      phase = Phase::Cancelled;
      return Fail("bad_state", "state operation requires a frozen core");
    }
    if (!Core::EmucapWithParkedMemory(system, 0, [] {}))
    {
      std::lock_guard lock(mutex);
      phase = Phase::Cancelled;
      return Fail("busy", "state operation requires completed native memory writers");
    }
    const auto self = shared_from_this();
    Core::RunOnCPUThreadWithHostLock(system, [self, &system, handler, params = std::move(params)] {
      {
        std::lock_guard lock(self->mutex);
        if (self->phase != Phase::Queued)
          return;
        if (s_stop.load() || s_request_cancelled.load() || Clock::now() >= self->deadline)
        {
          self->phase = Phase::Cancelled;
          self->changed.notify_all();
          return;
        }
        if (Core::GetState(system) != Core::State::Paused ||
            !Core::EmucapWithParkedMemory(system, 0, [] {}))
        {
          self->boundary_rejected = true;
          self->phase = Phase::Cancelled;
          self->changed.notify_all();
          return;
        }
        self->phase = Phase::Applying;
      }
      auto result = handler(system, params);
      if (s_handler_error.empty()) VerifyFrozenPublication(system, result, true);
      std::unique_lock lock(self->mutex);
      self->result = std::move(result);
      self->phase = Phase::Ready;
      self->changed.notify_all();
      self->changed.wait(lock, [&] { return self->release_requested; });
      self->phase = Phase::Finished;
      self->changed.notify_all();
    });
    std::unique_lock lock(mutex);
    while (phase == Phase::Queued || phase == Phase::Applying)
    {
      if (phase == Phase::Queued &&
          (s_stop.load() || s_request_cancelled.load() || Clock::now() >= deadline))
      {
        phase = Phase::Cancelled;
        changed.notify_all();
        break;
      }
      // Started serialization cannot be abandoned safely. Retire admission if it
      // exceeds its owner budget, then join its native result before releasing it.
      if (phase == Phase::Applying && Clock::now() >= deadline)
        s_control_retired.store(true);
      changed.wait_for(lock, std::chrono::milliseconds(10));
    }
    if (phase == Phase::Cancelled)
      return boundary_rejected ? Fail("bad_state", "state operation requires a frozen core") :
                                 Fail("cancelled", "state operation cancelled before native execution");
    lock.unlock();
    JoinCompletion(system);
    if (s_control_retired.load())
      return Fail("emulator_error", "native state completion could not verify a memory halt; control retired");
    return result;
  }

  void JoinCompletion(Core::System& system)
  {
    std::unique_lock lock(mutex);
    release_requested = true;
    changed.notify_all();
    changed.wait(lock, [&] { return phase == Phase::Finished || phase == Phase::Cancelled; });
    const bool applied = phase == Phase::Finished;
    lock.unlock();
    // Finished releases this callback, but CPUManager clears its active-job flag
    // only after the callback and host-lock wrapper return. Join that native
    // boundary before admitting another request on this session.
    if (applied)
    {
      auto cleanup_deadline = Clock::now() + std::chrono::seconds(5);
      {
        std::lock_guard cancel_lock(s_cancel_mutex);
        if (s_cancel_origin)
          cleanup_deadline = std::min(cleanup_deadline, *s_cancel_origin + std::chrono::seconds(5));
      }
      if (!AwaitMemoryPark(system, cleanup_deadline)) s_control_retired.store(true);
    }
  }

private:
  using Clock = std::chrono::steady_clock;
  enum class Phase { Queued, Applying, Ready, Finished, Cancelled };
  const Clock::time_point deadline = Clock::now() + Temporal::OPERATION_BUDGET;
  std::mutex mutex;
  std::condition_variable changed;
  Phase phase = Phase::Queued;
  bool release_requested = false;
  bool boundary_rejected = false;
  picojson::object result;
};

bool SendLine(SOCKET sock, const std::string& line)
{
  if (line.size() > EmuCap::MAX_NDJSON_FRAME_BYTES)
    return false;
  const std::string out = line + "\n";
  size_t offset = 0;
  while (offset < out.size())
  {
#ifdef MSG_NOSIGNAL
    constexpr int flags = MSG_NOSIGNAL;
#else
    constexpr int flags = 0;
#endif
    const int sent =
        send(sock, out.data() + offset, static_cast<int>(out.size() - offset), flags);
    if (sent <= 0)
      return false;
    offset += static_cast<size_t>(sent);
  }
  return true;
}

bool LoadRecordingRaw(Core::System& system,const std::string& path)
{
  auto result=std::make_shared<StateCall>()->Run(system,LoadState,{{"path",picojson::value(path)}});
  auto it=result.find("presentation_history");
  return s_handler_error.empty() && it!=result.end() &&
         it->second.is<std::string>() && it->second.get<std::string>()=="restored";
}
#include "Core/EmuCapOwned.inl"

void ServeSession(Core::System& system, SOCKET sock)
{
  std::string buf;
  char chunk[4096];
  while (!s_stop.load())
  {
    size_t nl;
    while ((nl = buf.find('\n')) != std::string::npos)
    {
      if (nl > EmuCap::MAX_NDJSON_FRAME_BYTES)
        return;
      std::string line = buf.substr(0, nl);
      buf.erase(0, nl + 1);
      if (line.empty())
        continue;

      picojson::value req;
      const std::string perr = picojson::parse(req, line);
      if (!perr.empty() || !req.is<picojson::object>())
        continue;
      const picojson::object& env = req.get<picojson::object>();
      double id = 0;
      if (auto it = env.find("id"); it != env.end() && it->second.is<double>())
        id = it->second.get<double>();
      const std::string method =
          env.count("method") ? env.at("method").to_str() : std::string();
      picojson::object params;
      if (auto it = env.find("params"); it != env.end() && it->second.is<picojson::object>())
        params = it->second.get<picojson::object>();

      picojson::object resp;
      resp["id"] = picojson::value(id);
      Handler h = Lookup(method);
      const bool state_operation = h == SaveState || h == SaveMarked || h == LoadState;
      const auto state_call = state_operation ? std::make_shared<StateCall>() : nullptr;
      if (!h)
      {
        resp["ok"] = picojson::value(false);
        resp["error"] = MakeError("unknown_method", method);
      }
      else
      {
        s_handler_error_kind.clear();
        s_handler_error.clear();
        s_request_cancelled.store(false);
        if (!ObservationMethod(method))
          ++s_boundary_seq;
        const bool advance = h == StepFrames || h == StepInstructions || h == Reset;
        picojson::object result =
            (advance || state_operation) ? Temporal::RunWithProgress(
                          [&] {
                            return state_call ? state_call->Run(system, h, params) : h(system, params);
                          },
                          [&]
                          {
                            picojson::object progress;
                            progress["id"] = picojson::value(id);
                            progress["ok"] = picojson::value(true);
                            picojson::object state;
                            state["status"] = picojson::value(std::string("working"));
                            progress["result"] = picojson::value(state);
                            return SendLine(sock, picojson::value(progress).serialize());
                          },
                          []
                          {
                            s_request_cancelled.store(true);
                            s_frame_step_cv.notify_all();
                            s_reset_cv.notify_all();
                          })
                    : h(system, params);
        if (s_handler_error.empty() && !state_operation)
          VerifyFrozenPublication(system, result, !ObservationMethod(method));
        if (s_handler_error.empty())
        {
          resp["ok"] = picojson::value(true);
          resp["result"] = picojson::value(result);
        }
        else
        {
          resp["ok"] = picojson::value(false);
          resp["error"] =
              MakeError(s_handler_error_kind.empty() ? "emulator_error" : s_handler_error_kind,
                        s_handler_error);
        }
      }
      const bool sent = SendLine(sock, picojson::value(resp).serialize());
      if (!sent || s_control_retired.load())
        return;
    }

    if (buf.size() > EmuCap::MAX_NDJSON_FRAME_BYTES)
      return;
    const int got = recv(sock, chunk, sizeof(chunk), 0);
    if (got <= 0)
      return;
    buf.append(chunk, static_cast<size_t>(got));
  }
}

void ThreadMain(Core::System& system, unsigned short port)
{
  while (s_entry_requested && !s_entry_checked && !s_stop)
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  Common::SocketContext socket_context;  // Windows WSAStartup RAII
  while (!s_stop.load() && !s_control_retired.load())
  {
    SOCKET sock = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (sock == INVALID_SOCKET)
    {
      std::this_thread::sleep_for(std::chrono::milliseconds(200));
      continue;
    }
#ifdef __APPLE__
    int no_sigpipe = 1;
    setsockopt(sock, SOL_SOCKET, SO_NOSIGPIPE, &no_sigpipe, sizeof(no_sigpipe));
#endif
#ifdef _WIN32
    DWORD send_timeout = 1000;
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, reinterpret_cast<const char *>(&send_timeout),
               sizeof(send_timeout));
#else
    timeval send_timeout{1, 0};
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, &send_timeout, sizeof(send_timeout));
#endif
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(port);
    inet_pton(AF_INET, "127.0.0.1", &addr.sin_addr);
    if (connect(sock, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) == 0)
    {
      const std::string front_key = EnvOr("EMUCAP_SESSION_TOKEN", "");
      const std::string launch_id = EnvOr("EMUCAP_LAUNCH_ID", "");
      const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(5);
      const auto remaining_ms = [&] {
        const auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(
            deadline - std::chrono::steady_clock::now()).count();
        return remaining <= 0 ? 0 : static_cast<int>(std::min<long long>(remaining, 5000));
      };
      const auto set_timeout = [&](int option, int milliseconds) {
#ifdef _WIN32
        const DWORD timeout = static_cast<DWORD>(std::max(milliseconds, 1));
        return setsockopt(sock, SOL_SOCKET, option, reinterpret_cast<const char*>(&timeout),
                          sizeof(timeout)) == 0;
#else
        const timeval timeout{milliseconds / 1000, (milliseconds % 1000) * 1000};
        return setsockopt(sock, SOL_SOCKET, option, &timeout, sizeof(timeout)) == 0;
#endif
      };
      const auto interrupted = [] {
#ifdef _WIN32
        return WSAGetLastError() == WSAEINTR;
#else
        return errno == EINTR;
#endif
      };
      const auto read_exact = [&](std::uint8_t* bytes, size_t size) {
        size_t offset = 0;
        while (offset < size)
        {
          const int budget = remaining_ms();
          if (budget == 0 || !set_timeout(SO_RCVTIMEO, budget))
            return false;
          const int count = recv(sock, reinterpret_cast<char*>(bytes + offset),
                                 static_cast<int>(size - offset), 0);
          if (count <= 0)
          {
            if (count < 0 && interrupted())
              continue;
            return false;
          }
          offset += static_cast<size_t>(count);
        }
        return true;
      };
      const auto write_all = [&](const std::uint8_t* bytes, size_t size) {
        size_t offset = 0;
        while (offset < size)
        {
          const int budget = remaining_ms();
          if (budget == 0 || !set_timeout(SO_SNDTIMEO, budget))
            return false;
#ifdef MSG_NOSIGNAL
          constexpr int flags = MSG_NOSIGNAL;
#else
          constexpr int flags = 0;
#endif
          const int count = send(sock, reinterpret_cast<const char*>(bytes + offset),
                                 static_cast<int>(size - offset), flags);
          if (count <= 0)
          {
            if (count < 0 && interrupted())
              continue;
            return false;
          }
          offset += static_cast<size_t>(count);
        }
        return true;
      };
      if (!emucap_front_auth::Authenticate(front_key, launch_id, port, read_exact, write_all))
      {
        closesocket(sock);
        if (!s_stop.load())
          std::this_thread::sleep_for(std::chrono::milliseconds(200));
        continue;
      }
#ifdef _WIN32
      const DWORD receive_timeout = 0;
      const DWORD service_send_timeout = 1000;
      setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO,
                 reinterpret_cast<const char*>(&receive_timeout), sizeof(receive_timeout));
      setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO,
                 reinterpret_cast<const char*>(&service_send_timeout),
                 sizeof(service_send_timeout));
#else
      const timeval receive_timeout{0, 0};
      const timeval service_send_timeout{1, 0};
      setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &receive_timeout, sizeof(receive_timeout));
      setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, &service_send_timeout,
                 sizeof(service_send_timeout));
#endif
      {
        std::lock_guard<std::mutex> lk(s_socket_mutex);
        s_active_socket = sock;
      }
      ServeOwnedSession(system, sock);
      {
        std::lock_guard<std::mutex> lk(s_socket_mutex);
        if (s_active_socket == sock)
          s_active_socket = INVALID_SOCKET;
      }
    }
    closesocket(sock);
    if (!s_stop.load())
      std::this_thread::sleep_for(std::chrono::milliseconds(200));
  }
}
}  // namespace

void ApplyInputOverride(int pad_num, GCPadStatus* status)
{
  if (pad_num < 0 || pad_num > 3 || status == nullptr)
    return;
  std::lock_guard<std::mutex> lk(s_input_mutex);
  if (s_gamecube_input[pad_num].engaged)
    *status = s_gamecube_input[pad_num].status;
}

void ApplyWiimoteInputOverride(int wiimote_num, WiimoteEmu::DesiredWiimoteState* state)
{
  if (wiimote_num != 0 || state == nullptr)
    return;
  std::lock_guard<std::mutex> lk(s_input_mutex);
  if (s_wii_input.engaged)
  {
    state->buttons.hex = s_wii_input.buttons;
    s_wii_last_sample_overridden = true;
  }
  else
  {
    s_wii_last_sample_overridden = false;
  }
  s_wii_last_core_buttons = state->buttons.hex;
  ++s_wii_sample_sequence;
}

void SignalBreakpointInterruption()
{
  {
    std::lock_guard<std::mutex> lock(s_frame_step_mutex);
    ++s_breakpoint_interruptions;
  }
  s_frame_step_cv.notify_all();
  s_reset_cv.notify_all();
}

void InvalidateInstructionStop()
{
  s_instruction_stop.store(false);
}

void ObserveGCPort(int port, bool qualified)
{
  if (port < 0 || port >= 4) return;
  const u32 bit=1u<<port;
  if (qualified) s_si_ports.fetch_or(bit);
  else s_si_ports.fetch_and(~bit);
  ++s_si_layout_generation;
}

bool ObserveGCPublication(Core::System& system, bool direct, u32* hi, u32 lo)
{
  if (system.IsWii()) return false;
  const u64 index=s_si_counts.Total();
  (direct ? s_si_counts.direct : s_si_counts.periodic)++;
  if (!s_si_field || !s_si_window || !s_record_field || s_record_field->Error())
    return false;
  if (s_si_ports.load()!=15 || !Pad::HasUnmappedConnectedPadZero() ||
      s_si_field->publications.size()>=8192 ||
      s_request_cancelled.load() || s_stop.load())
  {
    s_record_field->Fail("SI recording lost topology, owner or publication capacity");
    return false;
  }
  s_record_field->Seal();
  u32 applied=*hi, supplied=0;
  if (s_record_field->Error() || !s_si_window->ApplyPublication(direct,*hi,&applied,&supplied))
  {
    s_record_field->Fail("GC SI replay selector or plan length differs from native publication");
    return false;
  }
  s_si_field->publications.push_back({index,s_next_dispatch,system.GetCoreTiming().GetTicks(),
      static_cast<u32>(direct),*hi,lo,applied,supplied,s_si_window->Replaying()});
  *hi=applied;
  return s_si_window->Replaying();
}

WiiACL::Tag NewWiiReport(Core::System& system, u16 cid, u8 report)
{
  return {WiiACL::Role::Remote1, report, cid, s_wii_next_source++,
          system.GetCoreTiming().GetTicks(), s_clock_epoch.load()};
}

void WiiACLState(size_t offset, std::span<const u8> raw, std::deque<WiiACL::Tag>& tags, bool read)
{
  if (read) s_wii_unknown.store(tags.size());
  if ((!read && !s_wii_save_capture.load()) || (read && !s_wii_restore_queue.is_object()))
    return;
  if (!read) s_wii_save_queue = nullptr;
  if (read) s_wii_queue_restored = false;
  const size_t count = tags.size();
  if (count > 100 || raw.size() != 4 + count * 344 || WiiACL::Get(raw.first(4)) != count)
    return;
  emucap_front_auth::detail::Sha256 sha;
  sha.Update(raw.data(), raw.size());
  const auto digest = fmt::format("{:02x}", fmt::join(sha.Finish(), ""));
  Temporal::Json m = {{"version",2},{"offset",offset},{"count",count},{"raw_sha256",digest}};
  std::vector<u8> packed;
  std::string report_bytes;
  std::deque<WiiACL::Tag> verified;
  if (read)
  {
    const auto& r=s_wii_restore_queue;
    for (auto it=m.begin(); it!=m.end(); ++it)
      if (!r.contains(it.key()) || r.at(it.key()) != it.value()) return;
    if (r.size()!=7 || !r.contains("reports_le") || !r.at("reports_le").is_string() ||
        r.at("reports_le").get_ref<const std::string&>().size() > count*46 || !r.contains("tags_le") || !r.at("tags_le").is_string() ||
        !r.contains("next_source_ordinal") || !r.at("next_source_ordinal").is_number_unsigned() ||
        !FromHex(r.at("tags_le"), packed) || packed.size()!=count*28 ||
        ToHex(packed.data(),packed.size()) != r.at("tags_le")) return;
  }
  const u64 next = read ? s_wii_restore_queue.at("next_source_ordinal").get<u64>() : s_wii_next_source;
  std::optional<u64> prior;
  for (size_t i=0; i<count; ++i)
  {
    const auto packet=raw.subspan(4 + i*344,344);
    const auto n=WiiACL::Word(packet.subspan(340)), handle=WiiACL::Word(packet.subspan(342));
    if (n>339) return;
    auto tag=std::optional{tags[i]};
    if (read) tag=WiiACL::Decode(std::span<const u8,28>(packed.data()+28*i,28));
    if (!tag || tag->role == WiiACL::Role::Unknown) return;
    if (tag->role == WiiACL::Role::Remote1)
    {
      if (!WiiACL::Matches(*tag,handle,packet.first(n)) || tag->ordinal >= next ||
          (prior && *prior >= tag->ordinal)) return;
      report_bytes += ToHex(packet.data()+4, n-4);
      prior = tag->ordinal;
    }
    else if (n>=8 && handle==0x100 && packet[4]==0xa1 && WiiACL::ReportSize(packet[5]))
      return;
    if (read) verified.push_back(*tag);
    else
    {
      auto encoded=WiiACL::Encode(*tag);
      packed.insert(packed.end(),encoded.begin(),encoded.end());
    }
  }
  if (read)
  {
    if (s_wii_restore_queue.at("reports_le") != report_bytes) return;
    s_wii_restored_pending=std::count_if(verified.begin(),verified.end(),[](const auto& t){return t.role==WiiACL::Role::Remote1;});
    tags=std::move(verified);
    s_wii_unknown.store(0);
    s_wii_queue_restored=true;
  }
  else
  {
    m["next_source_ordinal"]=next;
    m["tags_le"]=ToHex(packed.data(),packed.size());
    m["reports_le"]=std::move(report_bytes);
    s_wii_save_queue=std::move(m);
  }
}

void OnWiiSourceChanged(bool emulated_remote)
{
  s_wii_emulated_source.store(emulated_remote);
  ++s_wii_source_generation;
}
void OnWiiACLEnqueue(const WiiACL::Tag& tag)
{
  if (tag.role==WiiACL::Role::Remote1) ++s_acl_counts.pending;
}

void OnWiiACLDrop(const WiiACL::Tag& tag)
{
  if (tag.role!=WiiACL::Role::Remote1) return;
  ++s_acl_counts.dropped;
  if (s_acl_field && s_record_field) s_record_field->Fail("qualified Wii HID report dropped by IOS queue");
}

void OnWiiIOSWrite(Core::System& system, const WiiACL::Tag& tag, bool queued, u16 handle,
                   u8 endpoint, u32 request_address, u32 guest_address, u32 capacity,
                   std::span<u8> data)
{
  if (tag.role==WiiACL::Role::Unknown)
  {
    if (queued && s_wii_unknown.load()) --s_wii_unknown;
    if (s_acl_field && s_record_field) s_record_field->Fail("unattributed inherited ACL packet");
    return;
  }
  if (tag.role!=WiiACL::Role::Remote1) return;
  const auto index=s_acl_counts.Total();
  (queued ? s_acl_counts.queued : s_acl_counts.immediate)++;
  if (queued && s_acl_counts.pending) --s_acl_counts.pending;
  if (!s_acl_field || !s_acl_window || !s_record_field || s_record_field->Error()) return;
  if (capacity < data.size()+4 || (endpoint&0x80)==0 || !WiiACL::Matches(tag,handle,data) ||
      s_acl_field->publications.size()>=8192 || s_request_cancelled.load() || s_stop.load() ||
      !system.GetMemory().GetPointerForRange(guest_address,static_cast<u32>(4+data.size())))
  {
    s_record_field->Fail("invalid native Wii ACL delivery, endpoint or publication capacity"); return;
  }
  s_record_field->Seal();
  u32 supplied=0;
  if (s_record_field->Error() || !s_acl_window->TakeACLWord(tag.report,&supplied))
  {
    s_record_field->Fail("Wii ACL replay selector or plan length differs from native delivery"); return;
  }
  const auto native=ToHex(data.data()+4,data.size()-4);
  if (s_acl_window->Replaying())
    WiiACL::Put(data.subspan(6,2),WiiACL::ApplyButtons(WiiACL::Word(data.subspan(6)),supplied));
  const u64 tick=system.GetCoreTiming().GetTicks();
  s_acl_field->publications.push_back({s_next_dispatch,tick,index,queued,
    {{"epoch",s_clock_epoch.load()},{"index",index},{"next_cpu_ordinal",s_next_dispatch},
     {"source_epoch",tag.epoch},{"source_ordinal",tag.ordinal},{"source_tick",tag.tick},
     {"inherited",tag.inherited},{"queued",queued},{"handle",handle},{"cid",tag.cid},
     {"report_id",tag.report},{"guest_address",guest_address},{"ios_request_address",request_address},
     {"endpoint",endpoint},{"native_report_hex",native},{"applied_report_hex",ToHex(data.data()+4,data.size()-4)},
     {"replayed",s_acl_window->Replaying()},{"supplied_word",supplied}}});
}

void BeginProcessorClockEpoch()
{
  InvalidateInstructionStop();
  s_entry_available=false;
  s_field_fence.reset();
  s_save_field_fence.reset();
  ++s_clock_epoch;
  s_si_counts = {};
  s_acl_counts={};
  s_next_dispatch = 0;
  s_trace_records = 0;
  s_fetch_faults = s_zero_words = s_hle_replaced = s_hle_start = 0;
}

void ObserveRecordingBoot(const BootParameters& boot)
{
  const auto& identity = DolphinRecordingIdentity();
  s_entry_requested = identity.is_object() && identity.value("entry_requested",false);
  s_entry_checked=false;
  s_entry_available=false;
  s_preboot_guest_seen=false;
  if (s_entry_requested) g_dispatch_observer=true;  // Includes any boot-time interpreter calls.
  s_record_boot_path.clear();
  s_record_mounts.store(0);
  s_record_boot_disc = false;
  if (const auto* d = std::get_if<BootParameters::Disc>(&boot.parameters))
  {
    if (d->volume && d->auto_disc_change_paths.empty())
    {
      s_record_boot_disc = true;
      s_record_boot_path = d->path;
    }
  }
  else if (const auto* e = std::get_if<BootParameters::Executable>(&boot.parameters); e && e->reader)
  {
    s_record_boot_path = e->path;
    s_entry_pc = e->reader->GetEntryPoint();
  }
}

bool HoldExecutableEntry(Core::System& system)
{
  if (!s_entry_requested) return false;
  const bool exact = !s_record_boot_disc && !s_preboot_guest_seen && !RecordingCapability(system).empty() &&
      !s_next_dispatch && !CurrentFrame(system) && system.GetPPCState().pc==s_entry_pc;
  s_entry_position={CurrentFrame(system), s_next_dispatch, s_clock_epoch.load(), system.GetCoreTiming().GetTicks()};
  if (exact)
  {
    s_instruction_pc = s_entry_pc;
    s_instruction_tick = s_entry_position.tick;
    s_instruction_stop = true;
  }
  s_entry_available=exact;
  s_entry_checked=true;
  // A rejected admission must also stay parked until the launcher cleans it up.
  return true;
}

void ObserveRecordingDiscChange(bool had_disc, bool has_disc)
{
  if (had_disc || has_disc)
    ++s_record_mounts;
}

bool RecordEveryVIField()
{
  return s_step_each_vi.load(std::memory_order_relaxed);
}

void NotifyHLEHook(bool replaced)
{
  if (s_entry_requested.load(std::memory_order_relaxed)) {
    if (!s_entry_checked.load(std::memory_order_relaxed)) s_preboot_guest_seen=true;
    if (s_entry_available.load(std::memory_order_relaxed)) s_entry_available=false;
  }
  s_field_fence.reset();
  s_save_field_fence.reset();
  if (s_calibration && !s_calibration->seen) s_calibration->invalid=true;
  if (s_record_field)
    s_record_field->Fail("native HLE hook crossed the requested PowerPC field");
  if (replaced)
    ++s_hle_replaced;
  else
    ++s_hle_start;
}

void ObserveInstructionFetch(Core::System& system, const PowerPC::TryReadInstResult& fetch,
                             int pending_cycles)
{
  if (s_entry_requested.load(std::memory_order_relaxed)) {
    if (!s_entry_checked.load(std::memory_order_relaxed)) s_preboot_guest_seen=true;
    if (s_entry_available.load(std::memory_order_relaxed)) s_entry_available=false;
  }
  s_field_fence.reset();
  s_save_field_fence.reset();
  if (s_calibration && !s_calibration->seen && (!fetch.valid || !fetch.hex)) s_calibration->invalid=true;
  if (!fetch.valid)
  {
    if (s_record_field)
      s_record_field->Fail("PowerPC instruction fetch failed inside the requested field");
    ++s_fetch_faults;
    return;
  }
  if (!fetch.hex)
  {
    // The upstream interpreter routes a zero word through its exception check.
    if (s_record_field)
      s_record_field->Fail("PowerPC zero-word exception crossed the requested field");
    ++s_zero_words;
    return;
  }
  const u64 ordinal = s_next_dispatch++;
  if (s_calibration && !s_calibration->seen)
  {
    s_calibration->invalid |= ordinal != 0;
    s_calibration->seen=true;
    s_calibration->tick=system.GetCoreTiming().GetTicksWithPendingCycles(pending_cycles);
    PowerPCDispatch::Capture(system.GetPPCState(), fetch, s_calibration->cells);
  }
  if (!s_trace_enabled && !s_record_field)
    return;
  const u64 tick = system.GetCoreTiming().GetTicksWithPendingCycles(pending_cycles);
  if (s_record_field && !s_record_field->Error())
  {
    PowerPCDispatch::Cells cells;
    PowerPCDispatch::Capture(system.GetPPCState(), fetch, cells);
    s_record_field->Append(ordinal, tick, cells);
  }
  if (!s_trace_enabled)
    return;
  auto& row = s_dispatch_ring[s_trace_records++ % DISPATCH_CAPACITY];
  row.ordinal = ordinal;
  row.tick = tick;
  row.frame = CurrentFrame(system);
  row.physical_address = fetch.physical_address;
  row.from_bat = fetch.from_bat;
  row.opcode = fetch.hex;
  CopyRegisters(row, system.GetPPCState());
}

void NotifyBreakpointHit(Core::System& system, u32 address, u64 breakpoint_id)
{
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    const auto it = s_breakpoints.find(static_cast<int>(breakpoint_id));
    if (it == s_breakpoints.end() || it->second.kind != BreakpointKind::Exec ||
        it->second.start != address)
    {
      return;
    }
  }
  picojson::object event;
  event["type"] = picojson::value(std::string("breakpoint_hit"));
  event["breakpoint_id"] = picojson::value(static_cast<double>(breakpoint_id));
  event["kind"] = picojson::value(std::string("exec"));
  event["memory_type"] = picojson::value(std::string("main"));
  event["address"] = picojson::value(static_cast<double>(address));
  event["pc"] = picojson::value(static_cast<double>(address));
  if (HasInstructionClock(system))
  {
    event["next_dispatch_ordinal"] = Number(s_next_dispatch);
    s_instruction_pc = address;
    s_instruction_tick = system.GetCoreTiming().GetTicks();
    s_instruction_stop.store(true);
    event["processor_observation"] =
        picojson::value(InstructionObservation(address, s_instruction_tick));
  }
  event["registers"] = picojson::value(CpuState(system.GetPPCState()));
  PushEvent(picojson::value(event));
  SignalBreakpointInterruption();
}

void NotifyMemoryBreakpointHit(Core::System& system, u64 value, u32 address, bool write,
                               size_t size, u32 pc, u64 breakpoint_id)
{
  BreakpointKind kind = write ? BreakpointKind::Write : BreakpointKind::Read;
  {
    std::lock_guard<std::mutex> lk(s_bp_mutex);
    const auto it = s_breakpoints.find(static_cast<int>(breakpoint_id));
    if (it == s_breakpoints.end() || it->second.kind != kind || size == 0 ||
        static_cast<u64>(address) + size - 1 < it->second.start || address > it->second.end)
    {
      return;
    }
  }

  const u64 masked_value =
      size >= sizeof(u64) ? value : value & ((static_cast<u64>(1) << (size * 8)) - 1);
  char encoded_value[17]{};
  std::snprintf(encoded_value, sizeof(encoded_value), "%0*llx", static_cast<int>(size * 2),
                static_cast<unsigned long long>(masked_value));
  picojson::object event;
  event["type"] = picojson::value(std::string("breakpoint_hit"));
  event["breakpoint_id"] = picojson::value(static_cast<double>(breakpoint_id));
  event["kind"] = picojson::value(std::string(BreakpointKindName(kind)));
  event["memory_type"] = picojson::value(std::string("main"));
  event["address"] = picojson::value(static_cast<double>(address));
  event["length"] = picojson::value(static_cast<double>(size));
  event["pc"] = picojson::value(static_cast<double>(pc));
  event["value_hex"] = picojson::value(std::string(encoded_value));
  event["access_phase"] = picojson::value(
      std::string(write ? "before_write_commit" : "after_read_before_instruction_complete"));
  if (size <= 4)
    event["value"] = picojson::value(static_cast<double>(masked_value));
  event["registers"] = picojson::value(CpuState(system.GetPPCState()));
  PushEvent(picojson::value(event));
  SignalBreakpointInterruption();
}

void NotifyFrameStepComplete(Core::System& system)
{
  s_save_field_fence = FieldFence{CurrentFrame(system), s_next_dispatch, s_clock_epoch.load(),
                               system.GetCoreTiming().GetTicks()};
  if (RecordEveryVIField()) s_field_fence=s_save_field_fence;
  {
    std::lock_guard<std::mutex> lock(s_frame_step_mutex);
    ++s_frame_step_completions;
  }
  s_frame_step_cv.notify_all();
}

bool IsResetTapActive(u64 token)
{
  std::lock_guard lock(s_reset_mutex);
  return token != 0 && s_active_reset_token == token;
}

void NotifyResetTapComplete(Core::System& system, u64 token)
{
  BeginProcessorClockEpoch();
  // Stop in the same CPU-thread callback that releases the adapter-owned reset button. The
  // adapter thread may observe this only after the guest can no longer advance beyond it.
  system.GetCPU().Break();
  {
    std::lock_guard<std::mutex> lock(s_reset_mutex);
    s_completed_reset_token = token;
    s_active_reset_token = 0;
  }
  s_reset_cv.notify_all();
}

void ConfigureAudioOutput()
{
  if (EnvOr("EMUCAP_PORT", "").empty())
    return;
  const std::string sound = EnvOr("EMUCAP_DOLPHIN_SOUND", "");
  if (sound != "0" && sound != "1")
    return;
  const std::string backend = sound == "1" ? AudioCommon::GetDefaultSoundBackend() : "No Audio Output";
  // This scope ends (and callbacks run) before any device initialization.
  Config::SettingsTransaction transaction;
  Config::SetCurrent(Config::MAIN_AUDIO_BACKEND, backend);
  if (sound == "1")
  {
    Config::SetCurrent(Config::MAIN_AUDIO_MUTED, false);
    Config::SetCurrent(Config::MAIN_AUDIO_VOLUME, Config::MAIN_AUDIO_VOLUME.GetDefaultValue());
  }
}

void Start(Core::System& system)
{
  if (s_control_retired.load())
    return;
  if (s_started.exchange(true))
    return;
  const char* port_env = std::getenv("EMUCAP_PORT");
  if (!port_env || !*port_env)
    return;
  const unsigned short port = static_cast<unsigned short>(std::atoi(port_env));
  if (port == 0)
    return;
  // Dolphin checks exec breakpoints only while debugging is enabled. Turn it on whenever this
  // adapter is active so breakpoint behavior does not depend on a user-profile setting.
  Config::SetBaseOrCurrent(Config::MAIN_ENABLE_DEBUGGING, true);
  s_stop.store(false);
  BeginProcessorClockEpoch();
  ++s_runtime_generation;
  s_trace_enabled = false;
  g_dispatch_observer = true;
  s_thread = std::thread([&system, port] { ThreadMain(system, port); });
}

void Stop()
{
  g_dispatch_observer = false;
  s_stop.store(true);
  ++s_runtime_generation;
  s_frame_step_cv.notify_all();
  s_reset_cv.notify_all();
  {
    std::lock_guard<std::mutex> lk(s_socket_mutex);
    if (s_active_socket != INVALID_SOCKET)
    {
#ifdef _WIN32
      shutdown(s_active_socket, SD_BOTH);
#else
      shutdown(s_active_socket, SHUT_RDWR);
#endif
    }
  }
  if (s_thread.joinable())
    s_thread.join();
  s_started.store(false);
}
}  // namespace EmuCap
