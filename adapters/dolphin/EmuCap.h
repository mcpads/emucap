// Native emucap adapter hooks for Dolphin (GameCube and Wii).
// The embedded service exposes the supported Dolphin control surface without a GDB relay.
//
// The Control MCP accepts the adapter connection on its current listening port. This service is
// the TCP client and answers NDJSON {"v":1,"id","method","params"} requests with
// {"id","ok","result|error"}.
//
// When EMUCAP_PORT is set, Core::Init calls Start() to create the service thread. The hello
// response carries EMUCAP_SESSION_TOKEN, EMUCAP_NAME, and EMUCAP_CONTENT when present.
#pragma once

#include <atomic>
#include <cstddef>
#include <deque>
#include <span>
#include "Core/EmuCapWiiACL.h"

#include "Common/CommonTypes.h"

struct GCPadStatus;
struct BootParameters;

namespace WiimoteEmu
{
struct DesiredWiimoteState;
}

namespace PowerPC
{
struct TryReadInstResult;
}

namespace Core
{
class System;
}

namespace EmuCap
{
// Apply explicit managed audio selection once, before native stream initialization.
void ConfigureAudioOutput();

// Start the adapter thread once when EMUCAP_PORT is set; otherwise do nothing.
void Start(Core::System& system);

// Stop and join the adapter thread during core shutdown.
void Stop();

// Replace a polled GCPad status when set_input owns that controller. Leave native input unchanged
// when no override is engaged.
void ApplyInputOverride(int pad_num, GCPadStatus* status);

// Replace only an emulated Wii Remote's core-button field when set_input owns it. Motion, IR, and
// extension state remain owned by Dolphin.
void ApplyWiimoteInputOverride(int wiimote_num, WiimoteEmu::DesiredWiimoteState* state);

// Native CPU execution and state restore invalidate a previously published stop.
void InvalidateInstructionStop();
void BeginProcessorClockEpoch();
WiiACL::Tag NewWiiReport(Core::System& system, u16 cid, u8 report);
void OnWiiIOSWrite(Core::System& system, const WiiACL::Tag& tag, bool queued, u16 handle,
                   u8 endpoint, u32 request_address, u32 guest_address, u32 capacity,
                   std::span<u8> data);
void OnWiiSourceChanged(bool emulated_remote);
void OnWiiACLEnqueue(const WiiACL::Tag& tag);
void OnWiiACLDrop(const WiiACL::Tag& tag);
void WiiACLState(size_t offset, std::span<const u8> raw, std::deque<WiiACL::Tag>& tags, bool read);

extern std::atomic<bool> g_dispatch_observer;
void ObserveInstructionFetch(Core::System& system, const PowerPC::TryReadInstResult& fetch,
                             int pending_cycles);
void NotifyHLEHook(bool replaced);
void ObserveGCPort(int port, bool qualified);
bool ObserveGCPublication(Core::System& system, bool direct, u32* hi, u32 lo);

// Called by the PowerPC breakpoint handler after it has confirmed a real adapter-owned hit.
void NotifyBreakpointHit(Core::System& system, u32 address, u64 breakpoint_id);

// Called by Dolphin's native memory-check path before a matching write commits or after a read has
// fetched its value, but before the PowerPC instruction completes.
void NotifyMemoryBreakpointHit(Core::System& system, u64 value, u32 address, bool write,
                               size_t size, u32 pc, u64 breakpoint_id);

// Recording uses every native VI field, including duplicate presentations.
bool HoldExecutableEntry(Core::System& system);
void ObserveRecordingBoot(const BootParameters& boot);
void ObserveRecordingDiscChange(bool had_disc, bool has_disc);
bool RecordEveryVIField();
void NotifyFrameStepComplete(Core::System& system);

// Called by the adapter-owned reset-button release event on the CPU thread. The token prevents a
// user, movie, or other native reset tap from completing an emucap request.
// CPU-owner callbacks must validate before touching the button or notifying IOS.
bool IsResetTapActive(u64 token);
void NotifyResetTapComplete(Core::System& system, u64 token);
}  // namespace EmuCap
