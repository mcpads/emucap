#include <fstream>
#include <cstdio>
#include "emucap_recording.h"
#include "emucap_input.h"
#include "emucap_saturn_sound.h"

#include <cassert>
#include <cstring>
#include <memory>
#include <string>
#include <vector>

// Native observation sources the recorder links against; a unit build has no emulator core.
EmucapMdSchedulerPosition emucap_md_scheduler_position() { return {}; }
EmucapMdFmFence emucap_md_fm_fence() { return {}; }
namespace MDFN_IEN_SS {
EmucapSaturnSlaveStatus emucap_ss_slave_status() { return {}; }
EmucapTracePosition emucap_ss_master_position() { return {}; }
EmucapTracePosition emucap_ss_joint_position() { return {}; }
ScuWordFence emucap_scu_word_fence() { return {}; }
std::array<std::uint8_t,32> emucap_ss_shared_digest() { return {}; }
const SaturnSharedWindow& emucap_ss_shared_window() { static const SaturnSharedWindow window{}; return window; }
const SaturnSoundHistory& emucap_ss_sound_history() { static const SaturnSoundHistory history{}; return history; }
bool emucap_ss_sound_reset_pending() { return false; }
bool emucap_ss_sound_enabled() { return false; }
bool emucap_ss_sound_stopped() { return false; }
}
namespace MDFN_IEN_WSWAN {
const EmucapWsDmaHistory& emucap_ws_dma_history() { static const EmucapWsDmaHistory history{}; return history; }
}

class TestSink : public EmucapRecordingSink {
 public:
  explicit TestSink(
      std::size_t fail_after = static_cast<std::size_t>(-1),
      std::size_t partial_bytes = 0,
      std::vector<std::string>* order = nullptr)
      : fail_after_(fail_after), partial_bytes_(partial_bytes), order_(order) {}

  std::int64_t write(const char* data, std::size_t size, std::string& error) override {
    if (bytes_.size() >= fail_after_) {
      if (partial_bytes_ > 0) {
        const std::size_t sent = partial_bytes_ < size ? partial_bytes_ : size;
        bytes_.append(data, sent);
        return static_cast<std::int64_t>(sent);
      }
      error = "injected";
      return -1;
    }
    bytes_.append(data, size);
    if (order_) {
      order_->push_back(
          std::strstr(data, "\"class\":\"frame_completed\"")
              ? "event:completed"
              : "event:boundary");
    }
    return static_cast<std::int64_t>(size);
  }

  bool close(std::string& error) override {
    (void)error;
    closed_ = true;
    return true;
  }

  const std::string& bytes() const { return bytes_; }
  bool closed() const { return closed_; }
  void fail_after_current() { fail_after_ = bytes_.size(); }

 private:
  std::size_t fail_after_;
  std::size_t partial_bytes_;
  std::vector<std::string>* order_;
  std::string bytes_;
  bool closed_ = false;
};

EmucapRecordingRequest request(std::uint64_t frames) {
  EmucapRecordingRequest request;
  request.request_id = 7;
  request.capture_id = "capture-test";
  request.launch_id = "launch-test";
  request.request_digest_sha256 = std::string(64, '1');
  request.frames = frames;
  request.limits.max_frames = frames;
  request.limits.max_events = frames * 2;
  request.limits.max_bytes = 1024 * 1024;
  request.limits.max_line_bytes = 64 * 1024;
  request.limits.max_host_ms = 30000;
  request.limits.progress_interval_ms = 250;
  return request;
}

void exact_capture(std::uint64_t frames, bool completed_events) {
  EmucapRecordingRequest value = request(frames);
  value.include_frame_completed = completed_events;
  TestSink* sink_view = new TestSink();
  EmucapRecording recording(
      value, 100, 1000, std::unique_ptr<EmucapRecordingSink>(sink_view));
  assert(recording.tick(100, 1000) == EmucapRecordingEffect::none);
  for (std::uint64_t offset = 1; offset <= frames; ++offset) {
    const EmucapRecordingEffect effect = recording.tick(100 + offset, 1001 + offset);
    if (offset == frames) assert(effect == EmucapRecordingEffect::terminal);
    else assert(effect == EmucapRecordingEffect::none || effect == EmucapRecordingEffect::working);
  }
  assert(recording.progress_json().find("\"frames\":" + std::to_string(frames)) !=
         std::string::npos);
  const EmucapRecordingResult result = recording.result(2000);
  assert(!recording.active());
  assert(result.status == "completed");
  assert(result.operation_outcome == "completed");
  assert(result.execution_outcome == "target_reached");
  assert(result.integrity == "complete");
  assert(result.f_start == 100);
  assert(result.f_end == 100 + frames);
  assert(result.final_frame == 100 + frames);
  assert(result.frames == frames);
  assert(result.events == frames * (completed_events ? 2 : 1));
  assert(!result.input_acquired);
  assert(result.sink_released);
  assert(sink_view->closed());
  assert(sink_view->bytes().find("\"sequence\":0") != std::string::npos);
}

void event_stop_capture(std::uint64_t occurrence) {
  EmucapRecordingRequest value = request(3);
  value.include_frame_completed = true;
  value.stop_on_frame_completed = true;
  value.stop_occurrence = occurrence;
  EmucapRecording recording(
      value, 200, 1000,
      std::unique_ptr<EmucapRecordingSink>(new TestSink()));
  assert(recording.tick(200, 1000) == EmucapRecordingEffect::none);
  EmucapRecordingEffect effect = EmucapRecordingEffect::none;
  std::uint64_t boundary = 200;
  while (effect != EmucapRecordingEffect::terminal) {
    ++boundary;
    effect = recording.tick(boundary, 1000 + boundary - 200);
  }
  const EmucapRecordingResult result = recording.result(1100);
  assert(result.execution_outcome == "event_stop");
  assert(result.frames == occurrence);
  assert(result.events == occurrence * 2);
  assert(result.stop_occurrence == occurrence);
}

std::vector<std::string> movie_schedule(std::uint64_t host_step_ms) {
  EmucapRecordingRequest value = request(3);
  value.include_frame_completed = true;
  value.input_masks.push_back(1);
  value.input_masks.push_back(2);
  value.input_masks.push_back(0);
  std::vector<std::string> order;
  EmucapInputOverride input;
  EmucapRecording recording(
      value, 300, 100, std::unique_ptr<EmucapRecordingSink>(new TestSink(
          static_cast<std::size_t>(-1), 0, &order)),
      [&order, &input](bool engaged, std::uint16_t mask, std::string&) {
        order.push_back(engaged ? "input:" + std::to_string(mask) : "input:release");
        if (engaged) input.engage(mask);
        else input.release();
        return true;
      });
  assert(recording.tick(300, 100) == EmucapRecordingEffect::none);
  for (std::uint64_t offset = 1; offset <= 3; ++offset) {
    const EmucapRecordingEffect effect =
        recording.tick(300 + offset, 100 + host_step_ms * offset);
    if (offset == 3) assert(effect == EmucapRecordingEffect::terminal);
    else assert(effect == EmucapRecordingEffect::none ||
                effect == EmucapRecordingEffect::working);
  }
  const EmucapRecordingResult result = recording.result(100 + host_step_ms * 3);
  assert(result.status == "completed");
  assert(result.frames == 3 && result.events == 6);
  assert(result.input_acquired && result.input_released);
  assert(!input.engaged());

  unsigned char native_port[2] = {0xA5, 0x5A};
  input.apply(native_port, 2);
  assert(native_port[0] == 0xA5 && native_port[1] == 0x5A);
  return order;
}

// A missing emitted opcode must still change the independently sampled native
// counter at the closing fence. Pending reset/idle can legitimately dispatch zero.
void md_dispatch_fences() {
  for (unsigned actual : {0u, 1u, 2u, 3u}) {
    EmucapRecordingRequest value = request(1);
    value.trace = &EMUCAP_MD_TRACE;
    value.reset_release = true;
    value.limits.max_events = 16;
    TestSink* sink = new TestSink();
    EmucapRecording recording(value, 3, 100, std::unique_ptr<EmucapRecordingSink>(sink));
    EmucapTracePosition start{0, 9, true};
    assert(recording.tick(3, 100, &start, 1) == EmucapRecordingEffect::none);
    if (actual) {
      EmucapMdInstruction op{};
      op.position = {0, 14, true};
      op.pc = 0x200;
      op.opcode = 0x4e71;
      recording.md_instruction(op, 1, actual == 3 ? 101 + value.limits.max_host_ms : 100);
    }
    EmucapTracePosition end{actual, 18, true};
    assert(recording.tick(4, 101, &end, 1) == EmucapRecordingEffect::terminal);
    const auto result = recording.result(101);
    assert(result.sink_released && result.f_end == 4);
    if (actual == 3) {
      assert(result.reason == "host_deadline_exceeded" && result.events == 2);
      assert(result.integrity == "unverifiable");
    } else if (actual == 2) {
      assert(result.reason == "md_dispatch_fence_mismatch");
      assert(result.integrity == "unverifiable");
    } else {
      assert(result.integrity == "complete");
      assert(result.events == actual + 3);
    }
  }
}
// The native counters advance for unowned transactions too. A VDP/Z80 read
// cannot be reported as an access made by the last dispatched 68000 opcode.
void md_pad_accounting() {
  for (unsigned scenario = 0; scenario < 4; ++scenario) {
    EmucapRecordingRequest value = request(1);
    value.include_frame_completed = true;
    value.limits.max_events = 12;
    value.trace = &EMUCAP_MD_TRACE;
    value.md_pad = true;
    EmucapMdPadPosition pad;
    pad.valid = pad.direct = true;
    pad.topology = 1;
    value.pad_position = [&pad] { return pad; };
    auto sink = new TestSink();
    EmucapRecording recording(value, 3, 100, std::unique_ptr<EmucapRecordingSink>(sink));
    EmucapTracePosition begin{0, 14, true};
    recording.tick(3, 100, &begin, 1);
    EmucapMdInstruction op{};
    op.position = {0, 14, true};
    op.pc = 0x200; op.opcode = 0x1039;
    recording.md_instruction(op, 1, 100);
    EmucapMdPadTransaction sample;
    sample.position = pad; sample.owner = op.position;
    sample.pc = op.pc; sample.opcode = op.opcode;
    sample.kind = 0; sample.width = 1; sample.address = 0xa10003;
    sample.master_tick = 126; sample.owner_valid = scenario != 1;
    sample.response_seen = true;
    if (scenario != 2) recording.md_pad_transaction(sample, 1, 100);
    ++pad.transactions; ++pad.reads;
    if (scenario == 3) ++pad.topology;
    EmucapTracePosition end{1, 22, true};
    recording.tick(4, 101, &end, 1);
    const auto result = recording.result(101);
    if (!scenario) assert(result.integrity == "complete" && result.events == 8);
    else assert(result.integrity != "complete");
  }
}


// Native decode IDs include real exception-producing instructions and scheduler pseudo-ops.
void saturn_dispatch_accounting() {
  MDFN_IEN_SS::EmucapSaturnDispatch cpu;
  auto dispatch = [&](unsigned decoded, bool wait) {
    if (!cpu.begin(decoded, wait)) return false;
    cpu.advance();
    return true;
  };
  for (unsigned pseudo : {0x7eu, 0xfeu, 0x7fu, 0xffu}) assert(!dispatch(pseudo, false));
  for (unsigned guest : {0x00u, 0x80u, 0x7du, 0xfdu, 0x01u, 0x81u}) assert(dispatch(guest, false));
  assert(cpu.ordinal == 6);
  assert(dispatch(0x78, true));
  for (unsigned i = 0; i < 100; ++i) assert(!dispatch(0x78, true));
  assert(!dispatch(0x78, false));  // Waking the pending SLEEP.
  assert(cpu.ordinal == 7 && cpu.sleep_phase == 0);
  assert(dispatch(0xf8, false));    // A new slot SLEEP entering standby.
  assert(!dispatch(0x7e, false));
  assert(cpu.ordinal == 8);
  cpu.sleep_phase = 2;             // Old state restored at a possibly-dispatched SLEEP.
  assert(!cpu.valid());
  assert(!dispatch(0x78, true) && !cpu.valid());
  assert(!dispatch(0x78, false) && cpu.valid());
  cpu.ordinal = std::numeric_limits<std::uint64_t>::max() - 1;
  assert(dispatch(0x01, false) && !cpu.valid());
  cpu.advance();
  assert(cpu.ordinal == std::numeric_limits<std::uint64_t>::max());
}

void md_joint_fences() {
  for (bool lose_main : {false, true}) {
    auto req = request(1);
    req.trace = &EMUCAP_MD_JOINT_TRACE;
    req.limits.max_events = 16;
    TestSink* sink = new TestSink();
    EmucapRecording rec(req, 30, 100, std::unique_ptr<EmucapRecordingSink>(sink));
    EmucapMdSchedulerPosition pos{};
    pos.frontier = {17, 70, true};
    pos.m68k = {10, 10, true};
    pos.z80.position = {7, 990, true};
    auto endpoint = emucap_trace_position(pos.frontier);
    assert(rec.tick(30, 100, &endpoint, 2, nullptr, nullptr, nullptr, &pos) == EmucapRecordingEffect::none);
    EmucapMdZ80Instruction z{};
    z.position = pos.z80.position;
    z.opcode = 0x76;
    ++pos.z80.position.ordinal;
    ++pos.frontier.ordinal;
    pos.frontier.tick = 98;
    rec.md_joint_instruction({pos, nullptr, &z}, 2, 100);
    EmucapMdInstruction main{};
    main.position = pos.m68k;
    main.opcode = 0x4e71;
    ++pos.m68k.ordinal;
    ++pos.frontier.ordinal;
    if (!lose_main) rec.md_joint_instruction({pos, &main, nullptr}, 2, 100);
    pos.m68k.tick = 14;
    endpoint = emucap_trace_position(pos.frontier);
    assert(rec.tick(31, 101, &endpoint, 2, nullptr, nullptr, nullptr, &pos) == EmucapRecordingEffect::terminal);
    const auto result = rec.result(101);
    if (lose_main) {
      assert(result.reason == "md_dispatch_fence_mismatch" && result.integrity == "unverifiable");
    } else {
      assert(result.status == "completed");
      assert(sink->bytes().find("\"cpu_id\":1,\"local_ordinal\":7,\"cpu_tick\":990") != std::string::npos);
      assert(sink->bytes().find("\"cpu_id\":0,\"local_ordinal\":10,\"cpu_tick\":10") != std::string::npos);
    }
  }
}

void pce_irq_frame_accounting() {
  enum Scenario { normal, missing_service, missing_handler, wrong_handler, wrong_epoch, wrong_index, overflow };
  for (auto scenario : {normal, missing_service, missing_handler, wrong_handler, wrong_epoch, wrong_index, overflow}) {
    EmucapRecordingRequest r = request(1);
    r.include_frame_completed = true;
    r.trace = &EMUCAP_PCE_TRACE;
    r.limits.max_events = 20000;
    r.limits.max_bytes = 16 * 1024 * 1024;
    EmucapTracePosition counter{5, 200, true}, cursor{11, 200, true};
    r.pce_irq_position = [&] { return counter; };
    auto* sink = new TestSink();
    EmucapRecording rec(r, 5, 100, std::unique_ptr<EmucapRecordingSink>(sink));
    assert(rec.tick(5, 100, &cursor, 7) == EmucapRecordingEffect::none);
    const std::uint8_t mpr[8] = {0xff, 0xf8, 0, 0, 0, 0, 0, 0};
    for (unsigned i = 0; i < (scenario == overflow ? 8193u : 1u); ++i) {
      EmucapPceAcceptedIrq irq{};
      irq.before = cursor;
      irq.after = {cursor.ordinal, cursor.tick + 24, true};
      irq.interrupted_pc = 0x4400; irq.vector = 0xfffa; irq.handler_pc = 0x9876;
      irq.sp = 1; irq.handler_sp = 0xfe; irq.handler_p = 4; irq.stack_bank = 0xf8; irq.speed = 1;
      const auto index = counter.ordinal++;
      if (scenario != missing_service)
        rec.pce_irq({index + (scenario == wrong_index ? 1u : 0u), irq}, scenario == wrong_epoch ? 8 : 7, 100);
      cursor = irq.after;
      if (scenario != missing_handler) {
        const EmucapPceInstruction handler{cursor, 0x1876,
            static_cast<std::uint16_t>(irq.handler_pc + (scenario == wrong_handler)), 0x40,
            0, 0, 0, irq.handler_sp, irq.handler_p, irq.speed, mpr, {}, nullptr, 0};
        rec.pce_instruction(handler, 7, 100);
        ++cursor.ordinal;
        cursor.tick += 24;
      }
    }
    counter.tick = cursor.tick;
    assert(rec.tick(6, 102, &cursor, 7) == EmucapRecordingEffect::terminal);
    const auto result = rec.result(102);
    assert((result.integrity == "complete") == (scenario == normal));
    if (scenario == normal) {
      assert(result.events == 8);
      assert(sink->bytes().find("\"index\":5,\"next_cpu_ordinal\":11") != std::string::npos);
      assert(sink->bytes().find("\"accepted\":6,\"next_cpu_ordinal\":12,\"closing\":true") != std::string::npos);
    }
    if (scenario == overflow) assert(result.dropped && result.integrity == "lossy");
  }
}

void pce_rti_frame_accounting() {
  enum Scenario { normal, skip_completion, wrong_pop, wrong_epoch, wrong_index,
                  wrong_opcode, extra_native_return, overflow };
  for (auto scenario : {normal, skip_completion, wrong_pop, wrong_epoch, wrong_index,
                        wrong_opcode, extra_native_return, overflow}) {
    EmucapRecordingRequest r = request(1);
    r.include_frame_completed = true;
    r.trace = &EMUCAP_PCE_TRACE;
    r.limits.max_events = 70000;
    r.limits.max_bytes = 64 * 1024 * 1024;
    EmucapTracePosition cursor{11, 200, true}, irq{0, 200, true}, rti{3, 200, true};
    r.pce_irq_position = [&] { return irq; };
    r.pce_rti_position = [&] { return rti; };
    auto* sink = new TestSink();
    EmucapRecording rec(r, 5, 100, std::unique_ptr<EmucapRecordingSink>(sink));
    assert(rec.tick(5, 100, &cursor, 7) == EmucapRecordingEffect::none);
    const std::uint8_t mpr[8] = {0xff, 0xf8, 0, 0, 0, 0, 0, 0};
    for (unsigned i = 0; i < (scenario == overflow ? 32769u : 1u); ++i) {
      EmucapPceInstruction op{cursor, 0x100, 0xe100, 0x40, 0, 0, 0, 0xfe, 4, 1, mpr, {}, nullptr, 0};
      if (scenario == wrong_opcode) op.opcode = 0xea;
      rec.pce_instruction(op, 7, 100);
      const EmucapPceRtiReturn e{cursor, {cursor.ordinal + 1, cursor.tick + 21, true},
        op.pc, 0xe100, op.s, 1, op.p, 0xc1, std::uint8_t(scenario == wrong_pop ? 1 : 0xc1),
        0, 0xe1, mpr[1], op.speed};
      const auto index = rti.ordinal++;
      if (scenario != skip_completion)
        rec.pce_rti({index + (scenario == wrong_index), e}, scenario == wrong_epoch ? 8 : 7, 100);
      cursor = e.after;
    }
    irq.tick = rti.tick = cursor.tick;
    if (scenario == extra_native_return) ++rti.ordinal;
    assert(rec.tick(6, 102, &cursor, 7) == EmucapRecordingEffect::terminal);
    const auto result = rec.result(102);
    assert((result.integrity == "complete") == (scenario == normal));
    if (scenario == normal) {
      assert(result.events == 10);
      assert(sink->bytes().find("\"cpu_ordinal\":11,\"next_cpu_ordinal\":12") != std::string::npos);
      assert(sink->bytes().find("\"completed\":4,\"next_cpu_ordinal\":12,\"closing\":true") != std::string::npos);
    }
    if (scenario == overflow) assert(result.dropped && result.integrity == "lossy");
  }
}

void psx_transition_accounting() {
  enum Scenario { normal, skipped, duplicate, wrong_owner, wrong_epoch, wrong_clock, overflowing };
  for (auto scenario : {normal, skipped, duplicate, wrong_owner, wrong_epoch, wrong_clock, overflowing}) {
    EmucapRecordingRequest r = request(1);
    r.include_frame_completed = true;
    r.trace = &EMUCAP_PSX_TRACE;
    r.limits.max_events = 70000;
    r.limits.max_bytes = 64 * 1024 * 1024;
    EmucapTracePosition cpu{8, 100, true}, count{5, 100, true};
    r.psx_transition_position = [&] { return count; };
    auto* sink = new TestSink();
    EmucapRecording rec(r, 5, 10, std::unique_ptr<EmucapRecordingSink>(sink));
    assert(rec.tick(5, 10, &cpu, 3) == EmucapRecordingEffect::none);
    std::uint32_t gpr[32]{};
    for (unsigned i = 0; i < (scenario == overflowing ? 32769u : 1u); ++i) {
      EmucapPsxInstruction op{cpu,0x80000080,0xc,0x80000084,0,0,0,32,0,0,32,0x80000080,gpr};
      rec.psx_instruction(op, 3, 10);
      ++cpu.ordinal;
      cpu.tick += 5;
      EmucapPsxTransition e{EmucapPsxTransitionKind::instruction_exception,cpu,op.position.tick,
                            8,op.pc,op.next_pc,op.opcode,0,0,0,32,op.pc,0,0,0x80000080};
      if (scenario == wrong_owner) e.pc += 4;
      const auto index = count.ordinal++;
      if (scenario != skipped) rec.psx_transition({index,e}, scenario == wrong_epoch ? 4 : 3, 10);
      if (scenario == duplicate) rec.psx_transition({index,e},3,10);
    }
    count.tick = cpu.tick + (scenario == wrong_clock);
    assert(rec.tick(6,11,&cpu,3) == EmucapRecordingEffect::terminal);
    auto result = rec.result(11);
    assert((result.integrity == "complete") == (scenario == normal));
    if (scenario == normal) {
      assert(result.events == 8);
      assert(sink->bytes().find("\"count\":6,\"next_cpu_ordinal\":9,\"closing\":true") != std::string::npos);
    }
    if (scenario == overflowing) assert(result.dropped && result.integrity == "lossy");
  }
}

int main(int argc, char** argv) {
  psx_transition_accounting();
  pce_rti_frame_accounting();
  pce_irq_frame_accounting();
  saturn_dispatch_accounting();
  assert(argc > 0);
  const std::string movie_path = std::string(argv[0]) + ".movie";
  std::string admitted, admission_error;
  for (const std::string& data : {std::string("0:\n"), std::string("0:"), std::string("0:\nx"), std::string("xxx")}) {
    { std::ofstream file(movie_path.c_str(), std::ios::binary); file << data; }
    const bool accepted = emucap_read_recording_input_movie(movie_path, 3, admitted, admission_error);
    assert(accepted == (data == "0:\n"));
    assert(accepted ? admitted == data : admitted.empty());
  }
  {
    std::ofstream file(movie_path.c_str(), std::ios::binary);
    file.seekp(1024 * 1024 * 1024); file.put('x');
  }
  assert(!emucap_read_recording_input_movie(movie_path, 3, admitted, admission_error));
  assert(!emucap_read_recording_input_movie(movie_path, 0, admitted, admission_error));
  assert(!emucap_read_recording_input_movie(movie_path, 1048577, admitted, admission_error));
  {
    std::ofstream file(movie_path.c_str(), std::ios::binary);
    file << std::string(1048575, 'x') << '\n';
  }
  assert(emucap_read_recording_input_movie(movie_path, 1048576, admitted, admission_error));
  assert(admitted.size() == 1048576);
  assert(std::remove(movie_path.c_str()) == 0);
  assert(!emucap_read_recording_input_movie(movie_path, 3, admitted, admission_error));
  assert(admission_error == "input_movie open failed");

  assert(emucap_recording_capability_json(false).find(
             std::string("\"revision\":\"") + EMUCAP_RECORDING_CAPABILITY_REVISION) !=
         std::string::npos);
  assert(emucap_recording_capability_json(false).find("reset_release") == std::string::npos);
  assert(emucap_recording_capability_json(true).find(
             std::string("\"revision\":\"") + EMUCAP_RECORDING_RESET_CAPABILITY_REVISION) !=
         std::string::npos);
  assert(emucap_recording_capability_json(true).find("reset_release") != std::string::npos);
  assert(emucap_recording_capability_json(true).find("frame_completed") != std::string::npos);
  assert(emucap_recording_capability_json(true).find(EMUCAP_RECORDING_INPUT_MOVIE_FORMAT) !=
         std::string::npos);
  const std::string repeatable = emucap_recording_capability_json(
      true, "c2e0f5529d92090521831109ff2e757f48140234c2f145651c790f0e41ef6d69");
  assert(repeatable.find(std::string("\"revision\":\"") +
             EMUCAP_RECORDING_MD_REPEATABLE_CAPABILITY_REVISION) != std::string::npos);
  assert(repeatable.find(EMUCAP_RECORDING_MD_REPEATABLE_PROFILE) != std::string::npos);
  assert(repeatable.find("\"requires_input_movie\":true") != std::string::npos);

  bool completed = true;
  const std::string boundary =
      std::string("{\"event_classes\":[{\"id\":\"frame_boundary\",\"contract_sha256\":\"") +
      EMUCAP_RECORDING_FRAME_CONTRACT_SHA256 + "\"}]}";
  assert(emucap_recording_exact_event_classes(boundary, completed));
  assert(!completed);
  auto add_class = [](const std::string& list, const char* id, const char* digest) {
    return list.substr(0, list.size() - 2) + ",{\"id\":\"" + id +
        "\",\"contract_sha256\":\"" + digest + "\"}]}";
  };
  const std::string instruction = add_class(boundary, "md_cpu_instruction", EMUCAP_MD_INSTRUCTION_CONTRACT);
  const std::string fence = add_class(boundary, "md_instruction_fence", EMUCAP_MD_FENCE_CONTRACT);
  const std::string trace = add_class(fence, "md_cpu_instruction", EMUCAP_MD_INSTRUCTION_CONTRACT);
  const EmucapTraceContracts* selection = nullptr;
  assert(!emucap_recording_exact_event_classes(instruction, completed, &selection, &EMUCAP_MD_TRACE));
  assert(!emucap_recording_exact_event_classes(fence, completed, &selection, &EMUCAP_MD_TRACE));
  assert(emucap_recording_exact_event_classes(trace, completed, &selection, &EMUCAP_MD_TRACE) && selection == &EMUCAP_MD_TRACE);
  assert(!emucap_recording_exact_event_classes(trace, completed));
  const auto z80f = add_class(boundary, EMUCAP_MD_Z80_TRACE.fence, EMUCAP_MD_Z80_TRACE.fence_hash);
  const auto z80 = add_class(z80f, EMUCAP_MD_Z80_TRACE.opcode, EMUCAP_MD_Z80_TRACE.opcode_hash);
  assert(emucap_recording_exact_event_classes(z80, completed, &selection, &EMUCAP_MD_TRACE));
  assert(selection == &EMUCAP_MD_Z80_TRACE);
  assert(!emucap_recording_exact_event_classes(z80f, completed, &selection, &EMUCAP_MD_TRACE));
  assert(!emucap_recording_exact_event_classes(add_class(z80f, EMUCAP_MD_TRACE.opcode, EMUCAP_MD_TRACE.opcode_hash),
                                             completed, &selection, &EMUCAP_MD_TRACE));
  assert(!emucap_recording_exact_event_classes(z80, completed, &selection, &EMUCAP_NGP_TRACE));

  const auto ngp_fence = add_class(boundary, EMUCAP_NGP_Z80_TRACE.fence, EMUCAP_NGP_Z80_TRACE.fence_hash);
  const auto ngp_sound = add_class(ngp_fence, EMUCAP_NGP_Z80_TRACE.opcode, EMUCAP_NGP_Z80_TRACE.opcode_hash);
  assert(emucap_recording_exact_event_classes(ngp_sound, completed, &selection, &EMUCAP_NGP_TRACE));
  assert(selection == &EMUCAP_NGP_Z80_TRACE);
  assert(!emucap_recording_exact_event_classes(ngp_sound, completed, &selection, &EMUCAP_MD_TRACE));
  assert(!emucap_recording_exact_event_classes(ngp_fence, completed, &selection, &EMUCAP_NGP_TRACE));
  assert(!emucap_recording_exact_event_classes(
      add_class(ngp_sound, EMUCAP_NGP_TRACE.opcode, EMUCAP_NGP_TRACE.opcode_hash), completed, &selection, &EMUCAP_NGP_TRACE));

  const std::string both =
      boundary.substr(0, boundary.size() - 2) +
      ",{\"contract_sha256\":\"" + EMUCAP_RECORDING_COMPLETED_CONTRACT_SHA256 +
      "\",\"id\":\"frame_completed\"}]}";
  assert(emucap_recording_exact_event_classes(both, completed));
  assert(completed);
  assert(!emucap_recording_exact_event_classes(
      boundary.substr(0, boundary.size() - 2) +
          ",{\"id\":\"frame_boundary\",\"contract_sha256\":\"" +
          EMUCAP_RECORDING_FRAME_CONTRACT_SHA256 + "\"}]}",
      completed));

  {
    const EmucapRecordingButtonLookup lookup =
        [](const std::string& name, std::uint16_t& bit) {
          if (name == "a") bit = 1;
          else if (name == "b") bit = 2;
          else if (name == "confirm") bit = 1;
          else return false;
          return true;
        };
    std::vector<std::uint16_t> masks;
    std::string error;
    assert(emucap_parse_recording_input_movie(
        "0:a,b\n1:\n2:b\n", 3, lookup, masks, error));
    assert(masks.size() == 3 && masks[0] == 3 && masks[1] == 0 && masks[2] == 2);
    assert(!emucap_parse_recording_input_movie(
        "0:b,a\n1:\n", 2, lookup, masks, error));
    assert(!emucap_parse_recording_input_movie(
        "0:a,confirm\n1:\n", 2, lookup, masks, error));
    assert(!emucap_parse_recording_input_movie(
        "0:unknown\n1:\n", 2, lookup, masks, error));
    assert(!emucap_parse_recording_input_movie(
        "0:a\n2:b\n", 2, lookup, masks, error));
  }

  md_dispatch_fences();
  md_pad_accounting();
  md_joint_fences();
  exact_capture(1, false);
  exact_capture(300, false);
  exact_capture(3, true);
  event_stop_capture(1);
  event_stop_capture(3);

  {
    const std::vector<std::string> fast = movie_schedule(1);
    const std::vector<std::string> delayed = movie_schedule(5000);
    const std::vector<std::string> expected = {
        "input:1", "event:boundary", "event:completed",
        "input:2", "event:boundary", "event:completed",
        "input:0", "event:boundary", "event:completed", "input:release"};
    assert(fast == expected);
    assert(delayed == expected);
  }

  {
    EmucapRecordingRequest value = request(3);
    value.include_frame_completed = true;
    value.stop_on_frame_completed = true;
    value.stop_occurrence = 2;
    value.input_masks.push_back(1);
    value.input_masks.push_back(2);
    value.input_masks.push_back(0);
    std::vector<std::string> order;
    std::vector<std::uint16_t> applied;
    TestSink* sink_view = new TestSink(
        static_cast<std::size_t>(-1), 0, &order);
    EmucapRecording recording(
        value, 10, 100, std::unique_ptr<EmucapRecordingSink>(sink_view),
        [&order, &applied](bool engaged, std::uint16_t mask, std::string&) {
          order.push_back(engaged ? "input:" + std::to_string(mask) : "input:release");
          if (engaged) applied.push_back(mask);
          return true;
        });
    assert(recording.tick(10, 100) == EmucapRecordingEffect::none);
    assert(recording.tick(11, 101) == EmucapRecordingEffect::none);
    assert(recording.tick(12, 102) == EmucapRecordingEffect::terminal);
    const EmucapRecordingResult result = recording.result(103);
    assert(result.status == "completed");
    assert(result.execution_outcome == "event_stop");
    assert(result.integrity == "complete");
    assert(result.frames == 2);
    assert(result.events == 4);
    assert(result.f_end == 12);
    assert(result.has_stop_event);
    assert(result.stop_sequence == 3);
    assert(result.stop_clock_tick == 12);
    assert(result.stop_frame == 11);
    assert(result.stop_occurrence == 2);
    assert(result.input_acquired && result.input_released);
    assert(applied.size() == 2 && applied[0] == 1 && applied[1] == 2);
    const std::vector<std::string> expected = {
        "input:1", "event:boundary", "event:completed", "input:2",
        "event:boundary", "event:completed", "input:release"};
    assert(order == expected);
  }

  {
    EmucapRecordingRequest value = request(3);
    value.input_masks.assign(3, 1);
    bool engaged = false;
    TestSink* sink_view = new TestSink(0);
    EmucapRecording recording(
        value, 10, 100, std::unique_ptr<EmucapRecordingSink>(sink_view),
        [&engaged](bool acquire, std::uint16_t, std::string&) {
          engaged = acquire;
          return true;
        });
    assert(recording.tick(10, 101) == EmucapRecordingEffect::terminal);
    const EmucapRecordingResult result = recording.result(102);
    assert(result.status == "failed");
    assert(result.integrity == "unverifiable");
    assert(result.events == 0);
    assert(result.input_acquired && result.input_released);
    assert(!engaged);
    assert(result.sink_released);
  }

  {
    EmucapRecording recording(
        request(3), 10, 100,
        std::unique_ptr<EmucapRecordingSink>(new TestSink(0, 7)));
    assert(recording.tick(10, 101) == EmucapRecordingEffect::terminal);
    const EmucapRecordingResult result = recording.result(102);
    assert(result.status == "failed");
    assert(result.integrity == "unverifiable");
    assert(result.events == 0);
    assert(result.physical_bytes == 7);
    assert(result.truncated);
  }

  {
    EmucapRecordingRequest value = request(3);
    value.include_frame_completed = true;
    TestSink* sink_view = new TestSink();
    EmucapRecording recording(
        value, 10, 100, std::unique_ptr<EmucapRecordingSink>(sink_view));
    assert(recording.tick(10, 100) == EmucapRecordingEffect::none);
    sink_view->fail_after_current();
    assert(recording.tick(11, 101) == EmucapRecordingEffect::terminal);
    const EmucapRecordingResult result = recording.result(102);
    assert(result.status == "failed");
    assert(result.frames == 1);
    assert(result.f_end == 11);
    assert(result.events == 1);
  }

  {
    EmucapRecording recording(
        request(3), 10, 100,
        std::unique_ptr<EmucapRecordingSink>(new TestSink()));
    assert(recording.tick(10, 100) == EmucapRecordingEffect::none);
    assert(recording.cancel(10, 101, "request_cancelled", "frozen") ==
           EmucapRecordingEffect::terminal);
    const EmucapRecordingResult result = recording.result(102);
    assert(result.status == "interrupted");
    assert(result.operation_outcome == "aborted");
    assert(result.integrity == "unverifiable");
    assert(result.frames == 0);
  }

  return 0;
}
