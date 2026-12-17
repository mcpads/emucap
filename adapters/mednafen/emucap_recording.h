#pragma once

#include "emucap_instruction_block.h"
#include "emucap_recording_sink.h"
#include "emucap_md_clock.h"
#include "emucap_psx_trace.h"
#include "emucap_pce_trace.h"
#include "emucap_wswan_trace.h"
#include "emucap_ngp_trace.h"
#include "emucap_pcfx_trace.h"
#include "emucap_saturn_scu.h"
#include "emucap_saturn_shared.h"
#include "emucap_saturn_clock.h"
#include <array>
#include <cstdint>
#include <functional>
#include <memory>
#include <string>
#include <vector>

static const char* const EMUCAP_RECORDING_FRAME_CONTRACT_SHA256 =
    "498fcd52f2fa2327e0af9e9730b4314f0854a6047f57dcde16961b8a4ecb80cd";
static const char* const EMUCAP_RECORDING_COMPLETED_CONTRACT_SHA256 =
    "a335a785a0c109cc7edc6ecab27ff429e386c2ad2eb34769cac4f9cc47378b91";
static const char* const EMUCAP_MD_INSTRUCTION_CONTRACT =
    "c41ae2b162b1c9d1af91d35c553325cf5d621470210afb8c154bb34aaf60cf3d";
static const char* const EMUCAP_MD_FENCE_CONTRACT =
    "83a2a0ecb982edf5c1fb295cefcf3fd6c1af64182f79fc7ee6f4dcd868a35426";
static const char* const EMUCAP_RECORDING_CAPABILITY_REVISION =
    "fb6acdcc8e5d8a9ff21f49f22c2d08425d414d5d39af52ee04553a578a0b1224";
static const char* const EMUCAP_RECORDING_RESET_CAPABILITY_REVISION =
    "7daa3baefbe5f7b3455d52827349ff943841e6f5e3b572aacd1ef94245b85272";
static const char* const EMUCAP_RECORDING_MD_REPEATABLE_CAPABILITY_REVISION =
    "0e5ba98588edea193990a8059f5aaf1e613a12fa219fab24b0d68bf6caf69748";
static const char* const EMUCAP_RECORDING_MD_REPEATABLE_PROFILE =
    "mednafen_md_repeatable";
static const char* const EMUCAP_RECORDING_INPUT_MOVIE_FORMAT = "frame-full-state-1";

struct EmucapRecordingLimits {
  std::uint64_t max_frames = 0;
  std::uint64_t max_events = 0;
  std::uint64_t max_bytes = 0;
  std::uint64_t max_line_bytes = 0;
  std::uint64_t max_host_ms = 0;
  std::uint64_t progress_interval_ms = 0;
};

inline EmucapTracePosition emucap_trace_position(const EmucapMdTracePosition& position) {
  return {position.ordinal, position.tick, position.valid};
}

struct EmucapTraceContracts {
  const char* system;
  const char* opcode;
  const char* opcode_hash;
  const char* fence;
  const char* fence_hash;
  const char* domain;
};

extern const EmucapTraceContracts EMUCAP_SATURN_SCU_TRACE;
extern const EmucapTraceContracts EMUCAP_SATURN_SOUND_TRACE;
extern const EmucapTraceContracts EMUCAP_SATURN_JOINT_TRACE, EMUCAP_SATURN_BUS_TRACE;
extern const EmucapTraceContracts EMUCAP_MD_TRACE, EMUCAP_MD_FETCH_TRACE, EMUCAP_MD_SAVE_TRACE, EMUCAP_MD_JOINT_TRACE, EMUCAP_MD_Z80_TRACE, EMUCAP_PSX_TRACE, EMUCAP_PCE_TRACE, EMUCAP_PCE_CARD_PROFILE, EMUCAP_PCE_CARD_DIRECT_PROFILE, EMUCAP_PCE_FETCH_TRACE, EMUCAP_PCE_PROGRAM_TRACE, EMUCAP_PCE_DIRECT_PROFILE, EMUCAP_PCE_PAD_TRACE, EMUCAP_WS_TRACE, EMUCAP_WS_CARD_PROFILE, EMUCAP_WS_FETCH_TRACE, EMUCAP_NGP_TRACE, EMUCAP_NGP_Z80_TRACE, EMUCAP_PCFX_TRACE, EMUCAP_SATURN_TRACE, EMUCAP_SATURN_SLAVE_TRACE;

extern const EmucapTraceContracts EMUCAP_PSX_EXE_PROFILE;
extern const EmucapTraceContracts EMUCAP_MD_STREAM_TRACE;
extern const EmucapTraceContracts EMUCAP_PCFX_PAD_PROFILE, EMUCAP_PCFX_PAD_TRACE, EMUCAP_PCFX_OPTICAL_PROFILE, EMUCAP_PCFX_SAVE_TRACE;
extern const EmucapTraceContracts EMUCAP_PCFX_BLOCK_TRACE, EMUCAP_PCFX_PROGRAM_TRACE;
inline bool emucap_pcfx_dispatch_trace(const EmucapTraceContracts* trace) {
  return trace == &EMUCAP_PCFX_PROGRAM_TRACE || trace == &EMUCAP_PCFX_BLOCK_TRACE || trace == &EMUCAP_PCFX_TRACE || trace == &EMUCAP_PCFX_SAVE_TRACE;
}
extern const EmucapTraceContracts EMUCAP_SATURN_PAD_PROFILE, EMUCAP_SATURN_OPTICAL_PROFILE, EMUCAP_SATURN_SAVE_TRACE;
inline bool emucap_ss_master_trace(const EmucapTraceContracts* trace) {
  return trace == &EMUCAP_SATURN_TRACE || trace == &EMUCAP_SATURN_SAVE_TRACE;
}
inline std::uint64_t emucap_recording_event_bound(const EmucapTraceContracts* trace) {
  if (trace == &EMUCAP_PSX_EXE_PROFILE) return 800000;
  if(trace==&EMUCAP_SATURN_PAD_PROFILE) return 800000;
  return (emucap_pcfx_dispatch_trace(trace) || trace == &EMUCAP_PCFX_OPTICAL_PROFILE || trace == &EMUCAP_PCFX_PAD_PROFILE || emucap_ss_master_trace(trace) || trace == &EMUCAP_SATURN_OPTICAL_PROFILE || trace == &EMUCAP_SATURN_PAD_PROFILE || trace == &EMUCAP_SATURN_SLAVE_TRACE || trace == &EMUCAP_SATURN_SOUND_TRACE) ? 400000 : 100000;
}
inline std::uint64_t emucap_recording_byte_bound(const EmucapTraceContracts* trace) {
  if (trace == &EMUCAP_PSX_EXE_PROFILE) return 768ULL * 1024 * 1024;
  return ((emucap_pcfx_dispatch_trace(trace) || trace == &EMUCAP_PCFX_OPTICAL_PROFILE || trace == &EMUCAP_PCFX_PAD_PROFILE || emucap_ss_master_trace(trace) || trace == &EMUCAP_SATURN_OPTICAL_PROFILE || trace == &EMUCAP_SATURN_PAD_PROFILE || trace == &EMUCAP_SATURN_SLAVE_TRACE || trace == &EMUCAP_SATURN_SOUND_TRACE) ? 512ULL : 64ULL) * 1024 * 1024;
}

extern const EmucapTraceContracts EMUCAP_NGP_PROGRAM_TRACE, EMUCAP_NGP_PORT_TRACE;
extern const EmucapTraceContracts EMUCAP_NGP_INPUT_TRACE, EMUCAP_PSX_COP0_TRACE;
extern const EmucapTraceContracts EMUCAP_PCE_IRQ_TRACE, EMUCAP_PCE_RTI_TRACE;
extern const EmucapTraceContracts EMUCAP_WS_SAVE_TRACE, EMUCAP_NGP_SAVE_TRACE;
inline bool emucap_ngp_cpu_profile(const EmucapTraceContracts* trace) {
  return trace == &EMUCAP_NGP_TRACE || trace == &EMUCAP_NGP_SAVE_TRACE || trace == &EMUCAP_NGP_PROGRAM_TRACE;
}
extern const EmucapTraceContracts EMUCAP_WS_STREAM_TRACE;
inline bool emucap_ws_fetch_profile(const EmucapTraceContracts* trace) {
  return trace == &EMUCAP_WS_FETCH_TRACE || trace == &EMUCAP_WS_STREAM_TRACE || trace == &EMUCAP_WS_SAVE_TRACE;
}
extern const EmucapTraceContracts EMUCAP_WS_DMA_TRACE;
extern const EmucapTraceContracts EMUCAP_MD_BUS_TRACE, EMUCAP_MD_FM_TRACE;
extern const EmucapTraceContracts EMUCAP_WS_KEYPAD_TRACE, EMUCAP_MD_PAD_TRACE, EMUCAP_MD_DIRECT_PROFILE, EMUCAP_PCE_CONTROLLER_TRACE, EMUCAP_PCE_SAVE_TRACE;
extern const EmucapTraceContracts EMUCAP_PSX_DIRECT_PROFILE, EMUCAP_PSX_PAD_TRACE,
    EMUCAP_PSX_SAVE_TRACE;
inline bool emucap_psx_cpu_profile(const EmucapTraceContracts* trace) {
  return trace == &EMUCAP_PSX_TRACE || trace == &EMUCAP_PSX_SAVE_TRACE;
}
struct EmucapSsPadPosition {
  std::uint64_t samples=0, reports=0, aborts=0;
  std::uint16_t packed=0;
  std::uint8_t stage=0;
  bool valid=false;
};
extern const EmucapTraceContracts EMUCAP_SATURN_PAD_PROFILE, EMUCAP_SATURN_PAD_TRACE;
struct EmucapPsxSerialCounters {
  std::uint64_t bytes = 0, polls = 0, port0 = 0;
  std::array<unsigned, 2> replies{{65536, 65536}};
  unsigned direct_ports = 0;
  bool valid = true;
};
// opcode names the accepted-interrupt class; the RTE class shares the fence.
extern const EmucapTraceContracts EMUCAP_MD_SERVICE_TRACE;
extern const char *const EMUCAP_MD_RTE_CLASS, *const EMUCAP_MD_RTE_CONTRACT;
struct EmucapRecordingRequest {
  std::string ss_bios_sha256;
  std::string psx_bios_sha256;
  std::uint64_t psx_preceding_transitions = 0;
  std::function<TLCS900H::EmucapNgpProgramFence()> ngp_program_position;
  std::function<EmucapPcfxProgramFence()> pcfx_program_position;
  std::function<EmucapPcfxPadState()> pcfx_pad_position;
  std::function<EmucapSsPadPosition()> ss_pad_position;
  std::function<EmucapPsxSerialCounters()> psx_pad_counts;
  std::function<TLCS900H::EmucapNgpInputFence()> ngp_input_fence;
  std::function<std::uint64_t()> ws_latch_count;
  bool saturn_scu = false;
  bool saturn_shared = false;
  bool ws_dma = false;
  bool md_fm = false;
  std::function<EmucapMdBusFence()> md_bus;
  std::function<std::pair<std::uint64_t,std::string>()> ngp_port_position;
  bool md_pad = false, pce_pad = false, direct_pad_replay = false;
  // If armed, returns the independent native acceptance counter sampled at a frame fence.
  std::function<EmucapTracePosition()> psx_transition_position;
  std::function<EmucapTracePosition()> pce_irq_position, pce_rti_position;
  // If armed, returns the independent native interrupt and RTE counters sampled at a frame fence.
  std::function<const EmucapMdIrqHistory&()> md_service_history;
  std::function<EmucapPcePortPosition()> pce_port_position;
  std::function<EmucapMdPadPosition()> pad_position;
  std::vector<std::pair<std::uint16_t,std::uint16_t>> poll_plan;
  long request_id = -1;
  std::string capture_id;
  std::string launch_id;
  std::string request_digest_sha256;
  std::uint64_t frames = 0;
  bool reset_release = false;
  bool save_continuation = false;
  std::string save_sha256, content_sha256, content_md5;
  std::uint64_t save_bytes = 0;
  std::function<bool(const EmucapMdInstruction&)> matches_save_boundary;
  std::function<bool(const EmucapPceInstruction&)> matches_pce_save;
  std::function<bool()> matches_first_after_load;
  bool ngp_partial_frame = false;
  std::uint8_t ngp_first_pad = 0, ngp_first_input_ram = 0;
  bool include_frame_completed = false;
  const EmucapTraceContracts* trace = nullptr;
  bool stop_on_frame_completed = false;
  std::uint64_t stop_occurrence = 0;
  std::vector<std::uint16_t> input_masks;
  EmucapRecordingLimits limits;
};

using EmucapRecordingInputHandler =
    std::function<bool(bool engaged, std::uint16_t mask, std::string& error)>;
using EmucapRecordingButtonLookup =
    std::function<bool(const std::string& name, std::uint16_t& bit)>;

std::string emucap_recording_capability_json(
    bool reset_release,
    const char* repeatability_conditions = nullptr, const EmucapTraceContracts* trace = nullptr);
const char* emucap_recording_capability_revision(
    bool reset_release,
    bool repeatable = false, const EmucapTraceContracts* trace = nullptr);
bool emucap_recording_exact_event_classes(
    const std::string& line,
    bool& include_frame_completed, const EmucapTraceContracts** selection = nullptr,
    const EmucapTraceContracts* available = nullptr);
bool emucap_parse_recording_input_movie(
    const std::string& text,
    std::uint64_t frames,
    const EmucapRecordingButtonLookup& lookup,
    std::vector<std::uint16_t>& masks,
    std::string& error);

enum class EmucapRecordingEffect {
  none,
  working,
  terminal,
};

struct EmucapRecordingResult {
  std::string status;
  std::string operation_outcome;
  std::string execution_outcome;
  std::string integrity;
  std::string reason;
  std::string final_execution_state;
  std::uint64_t f_start = 0;
  std::uint64_t f_end = 0;
  std::uint64_t final_frame = 0;
  std::uint64_t frames = 0;
  std::uint64_t events = 0;
  std::uint64_t bytes = 0;
  std::uint64_t physical_bytes = 0;
  std::uint64_t dropped = 0;
  bool truncated = false;
  std::uint64_t wall_ms = 0;
  bool input_acquired = false;
  bool input_released = false;
  bool sink_released = false;
  bool instruction_hook_released = false;
  bool has_stop_event = false;
  std::uint64_t stop_sequence = 0;
  std::uint64_t stop_clock_tick = 0;
  std::uint64_t stop_frame = 0;
  std::uint64_t stop_occurrence = 0;
};

struct EmucapMdJointInstruction {
  EmucapMdSchedulerPosition scheduler;
  const EmucapMdInstruction* main;
  const EmucapMdZ80Instruction* sound;
};

class EmucapRecording {
 public:
  EmucapRecording(
      const EmucapRecordingRequest& request,
      std::uint64_t current_boundary,
      std::uint64_t now_ms,
      std::unique_ptr<EmucapRecordingSink> sink,
      EmucapRecordingInputHandler input_handler = EmucapRecordingInputHandler());
  ~EmucapRecording();

  EmucapRecordingEffect tick(std::uint64_t boundary, std::uint64_t now_ms,
                             const EmucapTracePosition* position = nullptr,
                             std::uint64_t epoch = 0, const EmucapMdZ80Status* z80 = nullptr,
                             const MDFN_IEN_NGP::EmucapNgpZ80Status* ngp = nullptr,
                             const MDFN_IEN_SS::EmucapSaturnSlaveStatus* slave = nullptr,
                             const EmucapMdSchedulerPosition* joint = nullptr, const EmucapCartridgeFetchFence* fetch = nullptr);
  const EmucapTraceContracts* trace() const { return request_.trace; }
  void saturn_scu(const MDFN_IEN_SS::ScuWordService&, std::uint64_t epoch, std::uint64_t now_ms);
  unsigned saturn_lane = 0;
  void saturn_bus(const MDFN_IEN_SS::SaturnSharedRow&, std::uint64_t, std::uint64_t);
  void saturn_instruction(const MDFN_IEN_SS::EmucapSaturnInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  void pcfx_instruction(const EmucapPcfxInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  bool observes_ngp_port() const { return bool(request_.ngp_port_position); }
  uint8_t ngp_port_read(uint64_t seq, uint64_t owner, uint64_t tick, uint32_t pc, uint8_t opcode,
                        uint32_t address, uint8_t width, uint8_t native, uint64_t epoch);
  void ngp_input(const TLCS900H::EmucapNgpInputEvent&, std::uint64_t epoch, std::uint64_t now_ms);
  void ngp_instruction(const TLCS900H::EmucapNgpInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  void ws_instruction(const MDFN_IEN_WSWAN::EmucapWsInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  void pce_pad_read(const EmucapPcePadRead&, std::uint64_t epoch, std::uint64_t now_ms);
  void pce_instruction(const EmucapPceInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  std::uint32_t pcfx_pad_event(const EmucapTracePosition&, const EmucapPcfxPadState&, unsigned width,
                               std::uint32_t address, std::uint32_t word, std::uint16_t value, std::uint64_t epoch);
  bool ss_pad_active() const { return bool(request_.ss_pad_position); }
  void ss_pad_event(unsigned kind, const EmucapTracePosition&, std::uint64_t index, std::uint64_t epoch,
                    unsigned selector,unsigned bus,unsigned applied,bool replayed,
                    unsigned high,unsigned low,unsigned last);
  bool psx_serial_active() const { return bool(request_.psx_pad_counts); }
  void psx_pad_byte(const EmucapPsxPadByte&, EmucapTracePosition edge, std::uint64_t service,
                    std::uint64_t index, std::uint64_t epoch);
  void psx_transition(const EmucapPsxTransitionEvent&, std::uint64_t epoch, std::uint64_t now_ms);
  void psx_instruction(const EmucapPsxInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  void md_joint_instruction(const EmucapMdJointInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  void sound_z80_instruction(const EmucapMdZ80Instruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  std::uint16_t direct_pad_supply(std::uint16_t selector, std::uint16_t native_word);
  void pce_rti(const EmucapPceRtiEvent&, std::uint64_t epoch, std::uint64_t now_ms);
  void md_service(const EmucapMdServiceEvent&, std::uint64_t epoch, std::uint64_t now_ms);
  void pce_irq(const EmucapPceIrqEvent&, std::uint64_t epoch, std::uint64_t now_ms);
  void pce_controller_read(const EmucapPceControllerRead&, std::uint64_t epoch, std::uint64_t now_ms);
  void ws_dma_access(const MDFN_IEN_WSWAN::EmucapWsDmaRow&, std::uint64_t epoch, std::uint64_t now_ms);
  void md_fm_access(const EmucapMdFmWrite&, std::uint64_t epoch, std::uint64_t now_ms);
  void md_bus_access(const EmucapMdBusEvent&, std::uint64_t epoch, std::uint64_t now_ms);
  void md_pad_transaction(const EmucapMdPadTransaction&, std::uint64_t epoch, std::uint64_t now_ms);
  void md_instruction(const EmucapMdInstruction& instruction, std::uint64_t epoch, std::uint64_t now_ms);
  EmucapRecordingEffect cancel(
      std::uint64_t boundary,
      std::uint64_t now_ms,
      const std::string& reason,
      const std::string& final_execution_state);
  std::size_t consumed_poll_words() const { return replay_index_; }
  bool ws_keypad_active() const { return bool(request_.ws_latch_count); }
  void ws_latch(const MDFN_IEN_WSWAN::EmucapWsLatch&, std::uint64_t count, std::uint8_t value, std::uint64_t epoch);
  bool direct_pad_replay() const { return request_.direct_pad_replay; }
  bool permits_md_continuation() const {
    return bool(request_.matches_save_boundary) || request_.save_continuation ||
        (request_.reset_release && (request_.trace == &EMUCAP_MD_TRACE || request_.trace == &EMUCAP_MD_FETCH_TRACE || request_.trace == &EMUCAP_MD_STREAM_TRACE) &&
         request_.include_frame_completed && !request_.stop_on_frame_completed);
  }
  bool active() const { return active_; }
  long request_id() const { return request_.request_id; }
  const std::string& capture_id() const { return request_.capture_id; }
  const std::string& launch_id() const { return request_.launch_id; }
  bool progress_due(std::uint64_t now_ms);
  std::string progress_json();
  EmucapRecordingResult result(std::uint64_t now_ms) const;

 private:
  EmucapRecordingEffect write_event(
      const char* event_class,
      const char* contract_sha256,
      std::uint64_t frame,
      std::uint64_t tick);
  bool write_line(const std::string& line);
  EmucapRecordingEffect fail_stream(std::uint64_t boundary);
  bool accept_dispatch(const EmucapTracePosition& position, std::uint64_t epoch, std::uint64_t now_ms);
  void write_dispatch(const EmucapTracePosition& position, const std::string& payload);
  bool write_fence(const EmucapTracePosition* position, std::uint64_t epoch, bool closing, const EmucapMdZ80Status* z80,
                   const MDFN_IEN_NGP::EmucapNgpZ80Status* ngp, const MDFN_IEN_SS::EmucapSaturnSlaveStatus* slave,
                   const EmucapMdSchedulerPosition* joint, const EmucapCartridgeFetchFence* fetch);
  EmucapRecordingEffect apply_movie_frame(std::uint64_t offset, std::uint64_t boundary);
  bool release_input(std::string& error);
  EmucapRecordingEffect terminal(
      const char* status,
      const char* operation,
      const char* execution,
      const char* integrity,
      std::uint64_t boundary,
      const std::string& reason,
      const char* final_execution_state);
  bool close_sink();

  EmucapRecordingRequest request_;
  std::unique_ptr<EmucapRecordingSink> sink_;
  EmucapRecordingInputHandler input_handler_;
  bool active_ = true;
  bool sink_close_attempted_ = false;
  bool sink_released_ = false;
  std::uint64_t started_ms_ = 0;
  std::uint64_t last_progress_ms_ = 0;
  std::uint64_t progress_sequence_ = 0;
  std::uint64_t last_boundary_ = 0;
  std::uint64_t f_start_ = 0;
  std::uint64_t f_end_ = 0;
  std::uint64_t final_frame_ = 0;
  std::uint64_t events_ = 0;
  std::uint64_t bytes_ = 0;
  std::uint64_t physical_bytes_ = 0;
  std::uint64_t completed_frames_ = 0;
  std::string stream_error_;
  bool controller_fence(const EmucapTracePosition*, std::uint64_t epoch, bool closing);
  TLCS900H::EmucapNgpInputCounts expected_ngp_{};
  std::uint64_t ngp_frames_with_input_ = 0;
  std::uint64_t expected_ws_latches_ = 0, ws_owner_tick_ = 0;
  EmucapPcePortPosition expected_pce_{};
  bool md_pad_fence(const EmucapTracePosition*, std::uint64_t epoch, bool closing);
  uint64_t fm_next_ = 0;
  EmucapMdBusFence expected_bus_{};
  EmucapMdPadPosition expected_pad_;
  std::size_t replay_index_ = 0;
  EmucapPsxSerialCounters serial_expected_;
  EmucapPcfxPadState pcfx_expected_{};
  bool pcfx_pad_fence(const EmucapTracePosition*, std::uint64_t, bool);
  EmucapSsPadPosition ss_expected_;
  bool ss_pad_fence(const EmucapTracePosition*,std::uint64_t,bool);
  bool psx_pad_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing);
  bool psx_transition_boundary(const EmucapTracePosition* cpu, std::uint64_t epoch, bool opening, bool closing);
  std::uint64_t expected_transition_ = 0, first_transition_ = 0, frame_transition_start_ = 0;
  bool psx_owner_valid_ = false;
  EmucapPsxInstruction psx_owner_{};
  bool rti_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing);
  std::uint64_t expected_rti_ = 0, frame_rti_start_ = 0, rti_events_ = 0;
  bool pending_rti_ = false;
  EmucapPceRtiReturn rti_owner_{};
  bool irq_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing);
  bool irq_frame_complete(const EmucapTracePosition* cpu, std::uint64_t epoch);
  std::uint64_t expected_irq_ = 0, irq_events_ = 0, frame_irq_start_ = 0;
  bool pending_irq_ = false;
  EmucapPceAcceptedIrq pending_service_{};
  std::uint64_t ngp_next_port_ = 0;
  std::uint64_t scu_first = 0, scu_next = 0, scu_open_reads = 0, scu_open_writes = 0;
  bool scu_fence(const EmucapTracePosition*, std::uint64_t epoch, bool closing);
  std::uint64_t saturn_bus_next = 0;
  std::uint64_t saturn_first_owner[2]{};
  std::uint64_t pad_events_ = 0;
  std::uint64_t next_ordinal_ = 0;
  std::uint64_t epoch_ = 0;
  bool flush_pcfx_block();
  void append_pcfx_block(const EmucapPcfxInstruction& op);
  emucap::instruction_block::Encoder<45> pcfx_block_;
  std::uint64_t block_first_tick_ = 0, block_events_ = 0, block_last_tick_ = 0;
  std::uint64_t dispatches_ = 0;
  std::uint64_t boundary_records_ = 0;
  std::uint64_t completed_records_ = 0;
  std::uint64_t dropped_ = 0;
  bool truncated_ = false;
  bool initial_boundary_written_ = false;
  bool input_acquired_ = false;
  bool input_released_ = false;
  bool has_stop_event_ = false;
  std::uint64_t stop_sequence_ = 0;
  std::uint64_t stop_clock_tick_ = 0;
  std::uint64_t stop_frame_ = 0;
  std::uint64_t stop_occurrence_ = 0;
  std::string status_ = "working";
  std::string operation_outcome_;
  std::string execution_outcome_;
  std::string integrity_;
  std::string reason_;
  std::string final_execution_state_ = "unknown";
  bool md_service_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing);
  bool md_service_resume(std::uint32_t pc, std::uint16_t sr, const std::uint32_t* stack);
  std::uint64_t md_accepted_ = 0, md_returns_ = 0, md_service_events_ = 0, md_frame_services_ = 0, md_service_frame_ = 0;
  // The CPU state the next dispatch or accepted interrupt must show after a service.
  struct { bool armed, stack_known; std::uint32_t pc, stack; std::uint16_t sr; } md_resume_{};
  struct { std::uint64_t ordinal; std::uint32_t stack; std::uint16_t opcode, sr; bool valid; } md_last_{};
};

// Reads the declared movie extent plus at most one excess byte before parsing.
bool emucap_read_recording_input_movie(const std::string& path,
    std::uint64_t expected_bytes, std::string& text, std::string& error);
