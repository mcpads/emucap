#pragma once
#include "deps/json/json.hpp"
#include "emucap_recording_sink.h"
#include "emucap_sh4_dispatch.h"
#include "emucap_aica_trace.h"
#include "emucap_maple.h"
#include "emucap_wave_dma.h"
#include <algorithm>
#include <limits>
#include <map>

namespace flycast_recording {
using Json = nlohmann::json;
static constexpr char OPCODE[] = "dreamcast_sh4_instruction";
static constexpr char FENCE[] = "dreamcast_sh4_instruction_fence";
static constexpr char SAVED_FENCE[] = "dreamcast_sh4_save_fence";
static constexpr char CLOCK_DOMAIN[] = "flycast.sh4_interpreter";

template <size_t N> std::string bank_hex(const uint32_t (&words)[N]) {
  constexpr char digits[] = "0123456789abcdef";
  std::string out(N * 8, '0');
  size_t cursor = 0;
  for (auto word : words)
    for (int i = 0; i < 4; ++i, word >>= 8) {
      out[cursor++] = digits[(word >> 4) & 15];
      out[cursor++] = digits[word & 15];
    }
  return out;
}

struct Window {
  long id;
  std::string capture;
  std::map<std::string, std::string> hashes;
  static constexpr char ELF_FENCE[] = "dreamcast_sh4_elf_launch_fence";
  static constexpr char ARM[] = "dreamcast_aica_arm7_instruction";
  static constexpr char ARM_FENCE[] = "dreamcast_aica_arm7_instruction_fence";
  static constexpr char ARM_CLOCK[] = "flycast.aica_arm7_interpreter";
  static constexpr char UPLOAD[] = "dreamcast_aica_sh4_upload";
  static constexpr char UPLOAD_FENCE[] = "dreamcast_aica_upload_fence";
  bool arm7 = false, uploads = false, wave_dma = false;
  uint64_t dma_start_rows = 0;
  uint64_t upload_start = 0;
  inline static uint64_t upload_count = 0;
  bool elf_entry = false;
  uint16_t elf_opcode = 0;
  bool trace, completed, saved = false, maple = false, replay = false;
  uint64_t first_publication = 0, field_publication = 0, consumed = 0;
  std::vector<uint16_t> inputs;
  static constexpr char PUBLICATION[] = "dreamcast_maple_publication";
  static constexpr char MAPLE_FENCE[] = "dreamcast_maple_fence";
  static constexpr char MAPLE_CLOCK[] = "flycast.maple_scheduler";
  std::string save_digest, first_cells;
  uint64_t first_tick = 0;
  uint64_t start, frame, first, next, epoch, tick, frames, started, last_progress, sequence = 0;
  uint64_t max_events, max_bytes, max_line, max_ms, progress_ms;
  uint64_t events = 0, bytes = 0, physical = 0;
  std::unique_ptr<EmucapRecordingSink> sink;
  std::string pending, failure;
  std::vector<size_t> ends;

  Window(long request_id, const Json &req, const Json &cap, uint64_t f, uint64_t ord, uint64_t generation,
         uint64_t clock, uint64_t now)
      : id(request_id), capture(req.at("capture_id")), trace(false), completed(false), start(f), frame(f),
        first(ord), next(ord), epoch(generation), tick(clock), frames(req.at("frames")), started(now),
        last_progress(now) {
    if (capture.empty() || capture.size() > 96 ||
        capture.find_first_not_of("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-") !=
            std::string::npos)
      throw std::runtime_error("invalid capture id");
    for (auto field = req.begin(); field != req.end(); ++field) {
      const auto &key = field.key();
      if (key != "capture_id" && key != "launch_id" && key != "request_digest_sha256" &&
          key != "capability_revision" && key != "origin" && key != "frames" && key != "warmup_frames" &&
          key != "event_classes" && key != "event_filters" && key != "limits" && key != "sink" &&
          key != "content_identity" && key != "save_start" && key != "poll_replay")
        throw std::runtime_error("unsupported recording option: " + key);
    }
    const std::string digest = req.at("request_digest_sha256");
    if (digest.size() != 64 || digest.find_first_not_of("0123456789abcdef") != std::string::npos)
      throw std::runtime_error("invalid recording request digest");
    const auto &limits = req.at("limits");
    max_events = limits.at("max_events");
    max_bytes = limits.at("max_bytes");
    max_line = limits.at("max_line_bytes");
    max_ms = limits.at("max_host_ms");
    progress_ms = limits.at("progress_interval_ms");
    elf_entry = req.at("origin") == "launch_first_instruction";
    saved = req.at("origin") == "external_save_alignment";
    if (saved != req.contains("save_start"))
      throw std::runtime_error("explicit marked save required for saved origin only");
    if ((!saved && !elf_entry && req.at("origin") != "next_frame_boundary") || req.at("capability_revision") != cap.at("revision") ||
        frames == 0 || frames > 16 || limits.at("max_frames") != frames || start > UINT64_MAX - frames ||
        !max_events || max_events > 2000008 || !max_line || max_line > 65536 || max_bytes < max_line ||
        max_bytes > 3ULL * 1024 * 1024 * 1024 || !max_ms || max_ms > 120000 || !progress_ms ||
        progress_ms >= max_ms || req.value("warmup_frames", 0) != 0 ||
        !req.value("event_filters", Json::array()).empty())
      throw std::runtime_error("unsupported recording origin, parameters or limits");
    for (const auto &c : req.at("event_classes")) {
      const std::string name = c.at("id");
      const auto &available = cap.at("event_classes");
      auto match = std::find_if(available.begin(), available.end(), [&](const Json &v) {
        return v.at("id") == name && v.at("contract_sha256") == c.at("contract_sha256");
      });
      if (match == available.end() ||
          !hashes.emplace(name, c.at("contract_sha256").get<std::string>()).second)
        throw std::runtime_error("unknown, duplicate or conflicting event class");
    }
    arm7 = emucap_aica_interpreter_selected();
    if (arm7) {
      uploads = hashes.count(UPLOAD);
      wave_dma = hashes.count(EmucapWaveDma::EVENT);
      const auto* selected_fence = wave_dma ? EmucapWaveDma::FENCE : uploads ? UPLOAD_FENCE : ARM_FENCE;
      if (saved || elf_entry || req.contains("poll_replay") || hashes.size() != (wave_dma ? 6u : uploads ? 5u : 4u) || (wave_dma && !uploads) ||
          !hashes.count(ARM) || !hashes.count(selected_fence) || !hashes.count("frame_boundary") ||
          !hashes.count("frame_completed"))
        throw std::runtime_error("ARM7 requires its four VBlank classes");
      completed = trace = true;
      return;
    }
    const char* fence_name = saved ? SAVED_FENCE : elf_entry ? ELF_FENCE : FENCE;
    maple = hashes.count(PUBLICATION) != 0;
    if (maple != (hashes.count(MAPLE_FENCE) != 0) ||
        (maple && (hashes.size() != 6 || !hashes.count(OPCODE) || !hashes.count("frame_completed"))))
      throw std::runtime_error("Maple requires SH-4 dispatch and both native fence classes");
    replay = req.contains("poll_replay");
    if (elf_entry && replay) throw std::runtime_error("ELF launch requires native controller input");
    if (replay) {
      const auto& plan = req.at("poll_replay");
      const auto& entries = plan.at("entries");
      if (!maple || plan.at("format") != "dreamcast_maple_pad0_replay_v1" || !entries.is_array() || entries.size() > 1024)
        throw std::runtime_error("invalid Maple publication replay plan");
      for (const auto& row : entries) {
        if (row.size() != 2 || row.at("selector") != 0 || !row.at("controller_word").is_number_unsigned())
          throw std::runtime_error("invalid Maple selector or word");
        const auto word = row.at("controller_word").get<uint64_t>();
        if ((word & ~uint64_t(0x06fe)) != 0) throw std::runtime_error("invalid standard pad bits");
        inputs.push_back(static_cast<uint16_t>(word));
      }
    }
    if (hashes.count(ELF_FENCE) != static_cast<size_t>(elf_entry) ||
        hashes.count(saved || elf_entry ? FENCE : SAVED_FENCE) || (elf_entry && hashes.count(SAVED_FENCE)) ||
        ((saved || elf_entry) && (hashes.size() != (maple ? 6u : 4u) || !hashes.count(OPCODE) || !hashes.count("frame_completed"))) ||
        !hashes.count("frame_boundary") || hashes.count(OPCODE) != hashes.count(fence_name))
      throw std::runtime_error("instruction and fence classes must be selected together");
    trace = hashes.count(OPCODE);
    completed = hashes.count("frame_completed");
  }
  void arm(const Json &req, uint64_t now) {
    if (now - started >= max_ms)
      throw std::runtime_error("recording admission exceeded its deadline");
    if (wave_dma && (EmucapWaveDma::active || EmucapWaveDma::hardware_pending()))
      throw std::runtime_error("active G2 DMA at opening fence");
    std::string error;
    const auto &endpoint = req.at("sink");
    sink = emucap_open_recording_sink(endpoint.at("endpoint"), endpoint.at("token"), capture,
                                      max_ms - (now - started), error);
    if (!sink)
      throw std::runtime_error(error);
    event("frame_boundary", "frame", start, start, "{}");
    if (trace)
      fence(false, first, tick);
    if (maple) {
      first_publication = field_publication = emucap_maple_count;
      maple_fence(false, first);
    }
  }
  void flush() {
    if (pending.empty())
      return;
    std::string error;
    auto written = sink->write(pending.data(), pending.size(), error);
    size_t sent = written < 0 ? 0 : size_t(written);
    auto complete = std::upper_bound(ends.begin(), ends.end(), sent);
    events += std::distance(ends.begin(), complete);
    bytes += complete == ends.begin() ? 0 : *(complete - 1);
    physical += sent;
    if (sent != pending.size())
      failure = "sink_write_failed: " + error;
    pending.clear();
    ends.clear();
  }
  void event(const std::string &cls, const char *domain, uint64_t f, uint64_t clock,
             const std::string &payload) {
    if (!failure.empty())
      return;
    auto line = "{\"sequence\":" + std::to_string(events + ends.size()) + ",\"class\":\"" + cls +
                "\",\"contract_sha256\":\"" + hashes.at(cls) + "\",\"clock\":{\"domain\":\"" + domain +
                "\",\"tick\":" + std::to_string(clock) + "},\"frame\":" + std::to_string(f) +
                ",\"payload\":" + payload + "}\n";
    if (events + ends.size() >= max_events)
      failure = "event_limit_exceeded";
    else if (line.size() > max_line || bytes + pending.size() + line.size() > max_bytes)
      failure = "byte_limit_exceeded";
    else {
      pending += line;
      ends.push_back(pending.size());
      if (pending.size() >= 128 * 1024)
        flush();
    }
  }
  void fence(bool closing, uint64_t ordinal, uint64_t clock) {
    const std::string binding = saved ? ",\"save_sha256\":\"" + save_digest + "\"" : elf_entry ? ",\"entry_pc\":2348875776,\"entry_opcode\":" + std::to_string(elf_opcode) : "";
    if (arm7) {
      Json payload = {{"ordinal",ordinal},{"epoch",epoch},{"closing",closing}};
      if (uploads) {
        if (!closing) upload_start = upload_count;
        payload["uploads"] = upload_count;
      }
      if (wave_dma) {
        if (!closing) dma_start_rows=EmucapWaveDma::rows;
        if (closing && (EmucapWaveDma::active || EmucapWaveDma::hardware_pending()))
          failure="active_g2_dma_at_closing_fence";
        payload["dma_rows"]=EmucapWaveDma::rows;
        payload["dma_count"]=EmucapWaveDma::count;
      }
      event(wave_dma ? EmucapWaveDma::FENCE : uploads ? UPLOAD_FENCE : ARM_FENCE, ARM_CLOCK, frame, clock, payload.dump());
      return;
    }
    event(saved ? SAVED_FENCE : elf_entry ? ELF_FENCE : FENCE, CLOCK_DOMAIN, frame, clock,
          "{\"ordinal\":" + std::to_string(ordinal) + ",\"epoch\":" + std::to_string(epoch) +
              binding + ",\"closing\":" + (closing ? "true}" : "false}"));
  }
  void maple_fence(bool closing, uint64_t cpu) {
    event(MAPLE_FENCE, MAPLE_CLOCK, frame, emucap_maple_clock(), Json({
      {"ordinal", emucap_maple_count}, {"next_cpu_ordinal", cpu}, {"epoch", epoch},
      {"pending", mapleDmaOut.size()}, {"closing", closing}
    }).dump());
  }
  void publish_maple(const EmucapMapleReply& packet, uint32_t* ram, uint64_t index, uint64_t cpu) {
    const auto& words = packet.second;
    uint32_t native[4], applied[4];
    std::memcpy(native, words.data(), sizeof(native));
    std::memcpy(applied, native, sizeof(applied));
    uint32_t supplied = 0;
    const bool replace = failure.empty() && replay && consumed < inputs.size();
    if (replace) {
      supplied = inputs[consumed++];
      uint32_t mask = 0x06fe, value = supplied;
      if (packet.swapped) {
        mask = ((mask & 255) << 24) | (mask >> 8 << 16);
        value = ((value & 255) << 24) | (value >> 8 << 16);
      }
      applied[2] = (native[2] & ~mask) | value;
    } else if (failure.empty() && replay) {
      failure = "Maple publication exceeded replay plan";
    }
    std::memcpy(ram, applied, sizeof(applied));
    if (index < field_publication || index - field_publication >= 8192 || cpu != next) {
      failure = "Maple field capacity or SH-4 coordinate mismatch";
      return;
    }
    event(PUBLICATION, MAPLE_CLOCK, frame, emucap_maple_clock(), Json({
      {"ordinal",index},{"epoch",epoch},{"next_cpu_ordinal",cpu},{"sample_tick",packet.sample_tick},
      {"descriptor",packet.descriptor},{"destination",packet.first},{"request",packet.request},
      {"swapped",packet.swapped},{"native_le",bank_hex(native)},{"applied_le",bank_hex(applied)},
      {"supplied_word",supplied},{"replayed",replace}
    }).dump());
  }
  void arm_dispatch(uint64_t ordinal, uint64_t work, uint64_t reset, uint32_t pc, uint32_t op,
                    bool condition, uint32_t cpsr, const aica::arm::reg_pair* regs) {
    if (!arm7 || !failure.empty()) return;
    if (next != ordinal || work < tick || next == UINT64_MAX) {
      failure = "native_arm7_coordinate_mismatch";
      return;
    }
    ++next;
    tick = work;
    uint32_t gpr[16];
    for (unsigned i = 0; i < 16; ++i) gpr[i] = regs[i].I;
    const auto mode = cpsr & 31;
    const bool valid = mode != 16 && mode != 31;
    event(ARM, ARM_CLOCK, frame, work, Json({{"ordinal",ordinal},{"epoch",epoch},{"pc",pc},{"opcode",op},
      {"cpsr",cpsr},{"spsr",valid ? regs[aica::arm::RN_SPSR].I : 0u},{"spsr_valid",valid},
      {"reset_count",reset},{"condition_passed",condition},{"gpr_le",bank_hex(gpr)}}).dump());
  }
  void dispatch(const EmucapSh4Dispatch &r) {
    if (arm7) return;
    if (!trace || !failure.empty())
      return;
    if (r.ordinal != next || r.epoch != epoch || r.frame != frame || r.tick < tick || next == UINT64_MAX) {
      failure = "native_dispatch_coordinate_mismatch";
      return;
    }
    if (elf_entry && r.ordinal == 0 && (r.slot_kind != 0 || r.tick != tick || r.pc != 0x8c010000 || r.opcode != elf_opcode)) {
      failure = "ELF entry differs from first SH-4 dispatch";
      return;
    }
    if (saved && r.ordinal == 0 && (r.slot_kind != 0 || r.tick != first_tick || r.cells_le() != first_cells)) {
      failure = "restored_first_dispatch_mismatch";
      return;
    }
    ++next;
    tick = r.tick;
    std::string p = "{";
    auto add = [&](const char *name, uint64_t v) {
      p += '"';
      p += name;
      p += "\":";
      p += std::to_string(v);
      p += ',';
    };
    add("ordinal", r.ordinal);
    add("epoch", r.epoch);
    add("pc", r.pc);
    add("opcode", r.opcode);
    add("slot_kind", r.slot_kind);
    add("fetch_sr", r.fetch_sr);
    add("sr", r.sr);
    add("fpscr", r.fpscr);
    add("pr", r.pr);
    add("gbr", r.gbr);
    add("vbr", r.vbr);
    add("ssr", r.ssr);
    add("spc", r.spc);
    add("sgr", r.sgr);
    add("dbr", r.dbr);
    add("fpul", r.fpul);
    add("mach", r.mach);
    add("macl", r.macl);
    p += "\"gpr_le\":\"" + bank_hex(r.r) + "\",\"r_bank_le\":\"" + bank_hex(r.r_bank) +
         "\",\"fr_bits_le\":\"" + bank_hex(r.fr) + "\",\"xf_bits_le\":\"" + bank_hex(r.xf) + "\"}";
    event(OPCODE, CLOCK_DOMAIN, frame, r.tick, p);
  }
  bool boundary(uint64_t f, uint64_t ord, uint64_t generation, uint64_t clock, uint64_t now) {
    if (f != frame + 1 || generation != epoch) {
      failure = "native_vblank_generation_or_frame_gap";
      return true; // No witnessed consecutive endpoint for this interval.
    }
    if (trace && (ord != next || clock < tick)) {
      if (failure.empty())
        failure = "native_fence_mismatch";
    }
    if (now - started >= max_ms && failure.empty())
      failure = "host_deadline_exceeded";
    bool last = f == start + frames;
    if ((saved || elf_entry) && !next && failure.empty())
      failure = "missing_restored_first_dispatch";
    if (maple) {
      maple_fence(true, ord);
      if (last && replay && consumed != inputs.size() && failure.empty())
        failure = "Maple replay entries remain unconsumed";
    }
    if (last && trace)
      fence(true, ord, clock);
    if (completed)
      event("frame_completed", "frame", frame, f, "{}");
    frame = f;
    if (!last)
      event("frame_boundary", "frame", f, f, "{}");
    if (maple && !last) {
      field_publication = emucap_maple_count;
      maple_fence(false, ord);
    }
    flush();
    return last || !failure.empty();
  }
  Json terminal(uint64_t parked_frame, uint64_t ord, uint64_t generation, uint64_t now) {
    flush();
    std::string error;
    bool closed = sink->close(error);
    if (!closed && failure.empty())
      failure = "sink_close_failed: " + error;
    uint64_t count = frame - start;
    uint64_t expected = count * (completed ? 2 : 1);
    if (trace && generation == epoch && ord >= first)
      expected += ord - first + 2;
    if (maple && generation == epoch && emucap_maple_count >= first_publication)
      expected += count * 2 + emucap_maple_count - first_publication;
    if (uploads && generation == epoch && upload_count >= upload_start) expected += upload_count-upload_start;
    if (wave_dma && generation==epoch) expected += EmucapWaveDma::rows-dma_start_rows;
    bool good = failure.empty() && count == frames && expected == events && physical == bytes;
    uint64_t dropped = expected > events ? expected - events : 0;
    const bool aborted = failure == "recording_aborted";
    return {{"status", good      ? "completed"
                       : aborted ? "interrupted"
                                 : "failed"},
            {"capture_id", capture},
            {"operation_outcome", good      ? "completed"
                                  : aborted ? "aborted"
                                            : "failed"},
            {"execution_outcome", good      ? "target_reached"
                                  : dropped ? "loss_detected"
                                            : "adapter_error"},
            {"integrity", good      ? "complete"
                          : dropped ? "lossy"
                                    : "unverifiable"},
            {"reason", good ? Json(nullptr) : Json(failure)},
            {"f_start", start},
            {"f_end", frame},
            {"final_frame", parked_frame},
            {"frames", count},
            {"events", events},
            {"bytes", bytes},
            {"physical_bytes", physical},
            {"dropped", dropped},
            {"truncated", !good},
            {"first_sequence_gap", nullptr},
            {"wall_ms", now - started},
            {"stop_event", nullptr},
            {"final_execution_state", "frozen"},
            {"cleanup",
             {{"hooks", trace ? "released" : "not_acquired"},
              {"transient_input", "not_acquired"},
              {"sink", closed ? "released" : "unverifiable"}}}};
  }
};
} // namespace flycast_recording
