// emucap — Flycast(Dreamcast) 어댑터 훅. build.sh가 이 헤더/소스를 Flycast 트리(core/)에 넣고
// core/emulator.cpp의 vblank()에 emucap_service() 호출을 주입한다. emu 스레드에서 돌아 락 불필요.
#pragma once
#include <cstdint>   // uint32_t
#include "emucap_failure.h"

// vblank마다(에뮬 1프레임 경계, emu 스레드) 호출. 소켓을 폴해 emucap-mcp 요청을 처리하고,
// frozen이면 스핀해 프레임 진행을 막는다(freeze). 예외는 내부에서 전부 삼킨다(프레임 루프 보호).
void emucap_service();

// MapleConfigMap::GetInput(emu 스레드 maple DMA — 게임이 입력을 읽는 소비 지점)에서 pjs->kcode를
// 덮어쓰기 위한 헬퍼. engaged면 emucap_kcode()로 override → UI 스레드 os_UpdateInputState 리셋과
// 경합 없이 결정론적 입력. (kcode[] 전역 직접 쓰기는 경합/드롭 발생.)
bool emucap_input_engaged();
uint32_t emucap_kcode();

// Agent pacing hooks injected into core/audio/audiostream.cpp. WriteSample pushes each 512-sample
// chunk with emucap_audio_wait() (the audio device paces only an audible limited 100 percent) and
// otherwise calls emucap_pace_samples(), which waits on a host clock over the generated guest
// samples in 10 ms slices while answering read-only requests.
bool emucap_audio_wait();
void emucap_pace_samples(uint32_t samples);
// A swap that waits for the host display refresh would cap a target above 100 percent at the
// display rate, so the renderers' swap-interval choice treats it like Flycast fast-forward.
bool emucap_vsync_released();

// PVR/context owner: publish each successful Present before the observation fence.
void emucap_capture_latest();

// Frozen park — the vblank service requests it and the sh4_interpreter Run() loop (injected) parks
// right after UpdateSystem_INTC(), between timeslices. No scheduler callback or tick is in flight
// there, so a state saved or loaded while parked is the whole machine and execution resumes from it
// exactly; parking inside the vblank callback let the scheduler continue with the pre-load timeline.
extern bool g_emucap_park_pending;
void emucap_park(bool post_opcode = false);
bool emucap_fixed_boot_rtc(uint32_t& rtc);

// exec breakpoint 훅 — sh4_interpreter Run() 루프(주입)가 매 명령 전 사용한다. g_emucap_bp_armed가
// true일 때만 emucap_exec_bp_check(pc)를 보고(핫루프 비용 0), 히트면 emucap_bp_spin(pc)로 명령-정밀 정지.
extern bool g_emucap_bp_armed;
bool emucap_exec_bp_check(uint32_t pc);
void emucap_bp_spin(uint32_t pc);
void emucap_clock_new_epoch();

// Interpreter owner only. The ordinal counts every successfully fetched opcode
// entering ExecuteOpcode, including nested branch and RTE delay slots.
struct Sh4Context;
extern uint64_t g_emucap_dispatch_ordinal;
extern bool g_emucap_dispatch_enabled;
void emucap_sh4_dispatch(uint64_t ordinal, Sh4Context& ctx, uint16_t op, uint8_t slot,
                         uint32_t fetch_sr, uint64_t tick);

// 크래시경로 관측 훅(set_trace/get_trace/watch_register/call_stack) — 같은 Run() 루프(주입)가 매 명령 전 사용한다.
// g_emucap_trace_armed(trace 또는 watch 활성 시 true)일 때만 emucap_trace_hook(pc)를 호출해(핫루프 비용 0)
// PC를 실행추적 링·shadow 콜스택에 기록하고, 워치 레지스터가 범위를 벗어나면 그 명령에서 freeze한다.
extern bool g_emucap_trace_armed;
void emucap_trace_hook(uint32_t pc);

// Fatal capture ring — always on, fixed-size, allocation/decode/lock free. The interpreter writes
// the next PC immediately before every instruction; the blocked-exception hook copies it before
// Flycast mutates exception state. Power-of-two capacity keeps the hot path to a mask operation.
extern uint32_t g_emucap_crash_pc_ring[EMUCAP_CRASH_PC_CAP];
extern uint64_t g_emucap_crash_pc_sequence;
inline void emucap_crash_pc_hook(uint32_t pc)
{
#ifndef EMUCAP_DISABLE_CRASH_PC_RING
	const uint64_t sequence = g_emucap_crash_pc_sequence++;
	g_emucap_crash_pc_ring[sequence & (EMUCAP_CRASH_PC_CAP - 1)] = pc;
#else
	(void)pc; // compile-time ring-off baseline for performance measurement only
#endif
}

// Called from Do_Exception() before CCN/SSR/SPC/SR/PC are changed. It snapshots exact incoming
// state, durably publishes adapter-failure.json, and services a bounded read-only quarantine.
// Explicit dismissal flushes its reply and terminates without unsafe fatal-state cleanup.
void emucap_capture_fatal_sh4(
	const char* reason,
	uint32_t epc,
	uint32_t incoming_event,
	uint32_t existing_expevt,
	uint32_t existing_intevt,
	uint32_t tea) noexcept;

// UI shutdown can arrive on another thread while the emulation thread is quarantined.
void emucap_notify_shutdown() noexcept;

// Renderer-thread failure publication; does not access socket-owner state.
void emucap_renderer_failed(const char* reason) noexcept;

void emucap_firmware_loaded(bool hle);
void emucap_record_disc_change(bool loaded);

extern bool g_emucap_elf_entry_pending;
void emucap_elf_loaded();
void emucap_elf_entry_before_fetch(uint32_t pc);

void emucap_sh4_arm_upload(uint32_t pc, uint16_t op, uint32_t address, uint32_t data);

bool emucap_wave_dma_range(uint32_t src, uint32_t dst, uint32_t size);
void emucap_wave_dma_copied(uint32_t src,uint32_t dst,uint32_t size,uint64_t scheduler,
                            const uint8_t* source, const uint8_t* stored);
void emucap_wave_dma_completed(uint64_t scheduler, uint32_t interrupts, uint32_t status, uint32_t suspend);

bool emucap_fixed_aica_profile();
bool emucap_aica_fixed_topology();
