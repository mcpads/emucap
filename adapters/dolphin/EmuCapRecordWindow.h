// SPDX-License-Identifier: GPL-2.0-or-later
#pragma once

#include "EmuCapRecordSink.h"
#include <json.hpp>

#include <chrono>
#include <functional>
#include <initializer_list>
#include <mutex>

namespace EmuCap::Recording
{
using Json = nlohmann::json;
using Clock = std::chrono::steady_clock;
inline constexpr char BlockClass[] = "dolphin_ppc_instruction_block";
inline constexpr char SIEvent[] = "dolphin_gc_si_publication";
inline constexpr char SIFence[] = "dolphin_gc_si_fence";
inline constexpr char SIDomain[] = "dolphin.si_core_timing";

inline constexpr char ACLEvent[] = "dolphin_wii_acl_publication";
inline constexpr char ACLFence[] = "dolphin_wii_acl_fence";
inline constexpr char ACLDomain[] = "dolphin.wii_ios_acl_delivery";
struct ACLCounts
{
  uint64_t immediate=0, queued=0, generated=0, pending=0, dropped=0;
  uint64_t Total() const {return immediate+queued;}
};
struct ACLPublication
{
  uint64_t next_cpu,tick,index;
  bool queued;
  Json data;
};
struct ACLField
{
  ACLCounts begin,end;
  std::vector<ACLPublication> publications;
};
struct SICounts
{
  uint64_t periodic = 0, direct = 0;
  uint64_t Total() const { return periodic + direct; }
};
struct SIPublication
{
  uint64_t index, next_cpu, tick;
  uint32_t selector, hi, lo, applied, supplied;
  bool replayed;
};
struct SIField
{
  SICounts begin, end;
  std::vector<SIPublication> publications;
};
inline constexpr char SaveFence[] = "dolphin_ppc_save_fence";
inline constexpr char LaunchFence[] = "dolphin_ppc_launch_fence";
inline constexpr char FenceClass[] = "dolphin_ppc_instruction_fence";
inline constexpr char Domain[] = "dolphin.ppc_core_timing";

struct Position
{
  uint64_t frame, ordinal, epoch, tick;
  bool operator==(const Position&) const = default;
};

// Only the session thread emits packets. A worker may be hashing a disc, running a
// complete VI field, or waiting for socket capacity when its next heartbeat is due.
struct Progress
{
  explicit Progress(uint64_t frame, bool external_save = false)
      : saved_origin(external_save), frame(frame) {}
  const bool saved_origin;
  bool restored = false;
  std::mutex mutex;
  uint64_t frame, frames = 0, events = 0, bytes = 0;

  Json Snapshot(const std::string& capture, uint64_t sequence)
  {
    std::lock_guard lock(mutex);
    Json snapshot = {{"status", "working"}, {"capture_id", capture}, {"sequence", sequence},
                     {"frame", frame}, {"frames", frames}, {"events", events}, {"bytes", bytes}};
    if (saved_origin) snapshot["phase"] = restored ? "recording" : "restoring";
    return snapshot;
  }
};

class Window
{
public:
  Window(const Json& request, const Json& capability, Progress& progress,
         std::function<bool()> cancelled, Clock::time_point started)
      : p(progress), cancelled(std::move(cancelled)), started(started)
  {
    start.frame = pos.frame = progress.frame;
    if (!Validate(request, capability))
      Fail("unsupported recording identity, class, option or limit");
  }

  const std::string& Error() const { return error; }
  void Fail(std::string why)
  {
    if (error.empty())
      error = std::move(why);
  }
  bool Stopped()
  {
    if (cancelled())
      Fail("recording_aborted");
    else if (Clock::now() >= Deadline())
      Fail("host_deadline_exceeded");
    return !error.empty();
  }
  Clock::time_point Deadline() const { return started + std::chrono::milliseconds(max_ms); }
  uint64_t RemainingBytes() const { return max_bytes - bytes; }
  uint64_t Frames() const { return frames; }
  bool WithSI() const { return si; }
  bool ApplyPublication(uint32_t selector, uint32_t native_hi, uint32_t* applied, uint32_t* supplied)
  {
    if (!replay)
      return true;
    if (consumed >= plan.size() || plan[consumed].first != selector)
      return false;
    *supplied = plan[consumed++].second;
    *applied = (native_hi & ~0x1f7f0000u) | (*supplied << 16);
    return true;
  }
  bool WithACL() const { return acl; }
  bool TakeACLWord(uint32_t report, uint32_t* supplied)
  {
    if (!replay) return true;
    if (consumed>=plan.size() || plan[consumed].first!=report) return false;
    *supplied=plan[consumed++].second;
    return true;
  }
  bool Replaying() const { return replay; }
  bool AtSave() const { return saved; }
  bool AtLaunch() const { return launch; }
  bool Trace() const { return block; }

  bool Open(Position at,uint32_t pc=0)
  {
    if (Stopped())
      return false;
    if (opened || at.frame > UINT64_MAX - frames)
    {
      Fail("invalid opening VI field");
      return false;
    }
    entry_pc=pc;
    start = pos = at;
    sink_attempted = true;
    if (!sink.Open(endpoint, token, capture, [&] { return Stopped(); }))
    {
      Fail("sink connection or authentication write failed");
      return false;
    }
    opened = true;
    expected = 1 + static_cast<uint64_t>(block);
    Publish();
    Event("frame_boundary", "frame", pos.frame, Json::object());
    if (block)
      Fence(false, pos);
    return !Stopped();
  }

  template <class Blocks>
  bool FinishField(Position close, const Blocks& blocks, const char* source_error = nullptr, const SIField* pad = nullptr, const ACLField* acl_field = nullptr)
  {
    if (!opened || pos.frame - start.frame >= frames || close.frame != pos.frame + 1 ||
        close.epoch != pos.epoch || close.ordinal < pos.ordinal || close.tick < pos.tick)
    {
      Fail("native VI field, epoch, ordinal or tick discontinuity");
      return false;
    }
    const bool last = close.frame - start.frame == frames;
    // Count complete on-wire envelopes, including a known omitted suffix when write limits fire.
    // A lost native buffer cannot establish how many blocks would have encoded its missing rows.
    if (source_error)
      Fail(source_error);
    uint64_t next = pos.ordinal, tick = pos.tick;
    size_t publication = 0;
    SICounts observed;
    if (si)
    {
      if (!pad) { Fail("missing native SI field"); return false; }
      observed = pad->begin;
      expected += 2 + pad->publications.size();
      EmitSIFence(false, pos, observed);
    }
    ACLCounts acl_seen{};
    if (acl)
    {
      if (!acl_field) { Fail("missing native IOS ACL field"); return false; }
      acl_seen=acl_field->begin;
      expected+=2+acl_field->publications.size();
      EmitACLFence(false,pos,acl_seen);
    }
    auto drain_publications = [&] {
      while (acl_field && publication < acl_field->publications.size())
      {
        const auto& e=acl_field->publications[publication];
        if (e.next_cpu!=next) break;
        if (e.index!=acl_seen.Total() || e.tick<pos.tick || e.tick>close.tick ||
            (publication && e.tick<acl_field->publications[publication-1].tick))
        {
          Fail("IOS ACL publication counter or tick discontinuity");
          break;
        }
        Event(ACLEvent,ACLDomain,e.tick,e.data);
        (e.queued ? acl_seen.queued : acl_seen.immediate)++;
        ++publication;
      }
      while (pad && publication < pad->publications.size())
      {
        const auto& e = pad->publications[publication];
        if (e.next_cpu != next) break;
        if (e.index != observed.Total() || e.tick < pos.tick || e.tick > close.tick ||
            (publication && e.tick < pad->publications[publication-1].tick))
        {
          Fail("SI publication counter or tick discontinuity");
          break;
        }
        Event(SIEvent, SIDomain, e.tick, {{"epoch",pos.epoch},{"index",e.index},
              {"next_cpu_ordinal",next},{"selector",e.selector},{"native_hi",e.hi},
              {"native_lo",e.lo},{"applied_hi",e.applied},{"applied_lo",e.lo},
              {"supplied_word",e.supplied},{"replayed",e.replayed}});
        (e.selector ? observed.direct : observed.periodic)++;
        ++publication;
      }
    };
    if (block && !source_error)
    {
      expected += blocks.size();
      for (const auto& b : blocks)
      {
        drain_publications();
        if (Stopped())
          break;
        if (b.rows == 0 || b.rows > 4096 || b.rows > close.ordinal - next || b.ordinal != next ||
            b.tick < tick || b.tick > close.tick || !HeaderMatches(b))
        {
          Fail("invalid native PowerPC block extent");
          break;
        }
        if (saved && !next)
        {
          const auto& marker=save["alignment"];
          if (b.data.size()<24+237*4 || marker["first_tick"]!=b.tick ||
              marker["first_cells_le"]!=Hex(std::vector<uint8_t>(b.data.begin()+24,b.data.begin()+972)))
          {
            Fail("restored first PowerPC instruction differs from calibration");
            break;
          }
        }
        if (launch && !next)
        {
          const auto& d=b.data;
          const uint32_t pc=uint32_t(d[24]) | (uint32_t(d[25])<<8) |
              (uint32_t(d[26])<<16) | (uint32_t(d[27])<<24);
          if (pc!=entry_pc) { Fail("first dispatched PC differs from executable entry"); break; }
        }
        next += b.rows;
        tick = b.tick;
        Event(BlockClass, Domain, b.tick,
              {{"ordinal", b.ordinal},
               {"epoch", pos.epoch},
               {"rows", b.rows},
               {"block_hex", Hex(b.data)}});
      }
      if (saved && !next) Fail("restored VI field contains no guest dispatch");
      if (next != close.ordinal)
        Fail("native PowerPC dispatch coverage mismatch");
    }
    if (pad)
    {
      drain_publications();
      if (publication != pad->publications.size() || observed.direct != pad->end.direct ||
          observed.periodic != pad->end.periodic || (last && replay && consumed != plan.size()))
        Fail("incomplete SI publication coverage or replay plan");
      EmitSIFence(true, close, pad->end);
    }
    if (acl_field)
    {
      drain_publications();
      const auto& begin=acl_field->begin;
      const auto& end=acl_field->end;
      if (publication!=acl_field->publications.size() || end.generated<begin.generated ||
          end.pending>100 || begin.pending>100 || end.dropped!=begin.dropped ||
          end.immediate!=acl_seen.immediate || end.queued!=acl_seen.queued ||
          begin.pending+(end.generated-begin.generated)!=end.pending+acl_field->publications.size() ||
          (last && replay && consumed!=plan.size()))
        Fail("incomplete Wii ACL sources, deliveries, backlog or replay plan");
      EmitACLFence(true,close,end);
    }
    if (block && last)
    {
      ++expected;
      Fence(true, close);
    }
    if (completed)
    {
      ++expected;
      Event("frame_completed", "frame", close.frame, Json::object());
    }
    pos = close;
    Publish();
    if (!last)
    {
      ++expected;
      Event("frame_boundary", "frame", pos.frame, Json::object());
    }
    return !Stopped();
  }

  Json Terminal(bool frozen, bool hooks_released)
  {
    Stopped();
    const bool closed = sink.Close();
    if (!closed)
      Fail("sink_close_failed");
    if (!frozen)
      Fail("native_park_unverified");
    if (block && !hooks_released)
      Fail("native_hook_release_unverified");
    const uint64_t count = opened ? pos.frame - start.frame : 0;
    if (!opened || count != frames || expected != events || bytes != physical)
      Fail("incomplete native interval or archive");
    const bool good = error.empty();
    const bool aborted = error == "recording_aborted";
    const uint64_t dropped = expected > events ? expected - events : 0;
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
            {"reason", good ? Json(nullptr) : Json(error)},
            {"f_start", start.frame},
            {"f_end", pos.frame},
            {"final_frame", pos.frame},
            {"frames", count},
            {"events", events},
            {"bytes", bytes},
            {"physical_bytes", physical},
            {"dropped", dropped},
            {"truncated", !good},
            {"first_sequence_gap", nullptr},
            {"wall_ms",
             std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - started).count()},
            {"stop_event", nullptr},
            {"final_execution_state", frozen ? "frozen" : "unknown"},
            {"cleanup",
             {{"hooks", !block || !opened ? "not_acquired"
                        : hooks_released  ? "released"
                                          : "unverifiable"},
              {"transient_input", "not_acquired"},
              {"sink", !sink_attempted ? "not_acquired"
                       : closed        ? "released"
                                       : "unverifiable"}}}};
  }

private:
  Progress& p;
  std::function<bool()> cancelled;
  Clock::time_point started;
  Sink sink;
  Position start{}, pos{};
  std::string capture, endpoint, token, error;
  Json classes = Json::object();
  uint64_t frames = 0, max_ms = 0, max_events = 0, max_bytes = 0, max_line = 0;
  uint64_t events = 0, expected = 0, bytes = 0, physical = 0;
  uint32_t entry_pc=0;
  bool launch=false, saved=false, si=false, acl=false, replay=false;
  size_t consumed=0;
  std::vector<std::pair<uint32_t,uint32_t>> plan;
  Json save;
  bool opened = false, block = false, completed = false, sink_attempted = false;

  static bool Only(const Json& obj, std::initializer_list<std::string_view> names)
  {
    if (!obj.is_object())
      return false;
    for (auto it = obj.begin(); it != obj.end(); ++it)
      if (std::find(names.begin(), names.end(), it.key()) == names.end())
        return false;
    return true;
  }
  static bool Digest(const Json& v)
  {
    if (!v.is_string())
      return false;
    const auto& s = v.get_ref<const std::string&>();
    return s.size() == 64 && s.find_first_not_of("0123456789abcdef") == s.npos;
  }
  bool Validate(const Json& req, const Json& cap)
  {
    if (!Only(req, {"capture_id", "launch_id", "request_digest_sha256", "capability_revision",
                    "origin", "frames", "warmup_frames", "event_classes", "event_filters", "limits",
                    "sink", "content_identity","save_start","poll_replay"}) ||
        !cap.is_object() || !cap.contains("revision") || !cap.contains("event_classes") ||
        !cap["event_classes"].is_array())
      return false;
    for (const char* key :
         {"capture_id", "launch_id", "request_digest_sha256", "capability_revision", "origin"})
      if (!req.contains(key) || !req[key].is_string())
        return false;
    for (const char* key : {"frames", "warmup_frames", "event_classes", "event_filters", "limits",
                            "sink", "content_identity"})
      if (!req.contains(key))
        return false;
    capture = req["capture_id"].get<std::string>();
    if (capture.empty() || capture.size() > 96 ||
        capture.find_first_not_of(
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-") != capture.npos ||
        !Digest(req["request_digest_sha256"]) || (req["origin"] != "next_frame_boundary" && req["origin"]!="launch_first_instruction" && req["origin"]!="external_save_alignment") ||
        req["capability_revision"] != cap["revision"] || !req["content_identity"].is_object() ||
        !req["frames"].is_number_unsigned() || !req["warmup_frames"].is_number_unsigned() ||
        req["warmup_frames"] != 0 || !req["event_filters"].is_array() ||
        !req["event_filters"].empty() || !req["event_classes"].is_array())
      return false;
    frames = req["frames"];
    const auto& s = req["sink"];
    if (!Only(s, {"endpoint", "token"}) || !s.contains("endpoint") || !s["endpoint"].is_string() ||
        !s.contains("token") || !s["token"].is_string())
      return false;
    endpoint = s["endpoint"].get<std::string>();
    token = s["token"].get<std::string>();
    uint16_t port = 0;
    if (!Sink::Endpoint(endpoint, token, port))
      return false;
    const auto& l = req["limits"];
    if (!Only(l, {"max_frames", "max_events", "max_bytes", "max_line_bytes", "max_host_ms",
                  "progress_interval_ms"}))
      return false;
    for (const char* key : {"max_frames", "max_events", "max_bytes", "max_line_bytes",
                            "max_host_ms", "progress_interval_ms"})
      if (!l.contains(key) || !l[key].is_number_unsigned())
        return false;
    max_ms = l["max_host_ms"];
    max_events = l["max_events"];
    max_bytes = l["max_bytes"];
    max_line = l["max_line_bytes"];
    const uint64_t interval = l["progress_interval_ms"];
    if (!frames || frames > 16 || frames != l["max_frames"] || !max_ms || max_ms > 120000 ||
        !interval || interval >= max_ms || !max_events || max_events > 1000000 || !max_line ||
        max_line > 65536 || max_bytes < max_line || max_bytes > 3ULL * 1024 * 1024 * 1024)
      return false;
    for (const auto& c : req["event_classes"])
    {
      if (!Only(c, {"id", "contract_sha256"}) || !c.contains("id") || !c["id"].is_string() ||
          !c.contains("contract_sha256") || !Digest(c["contract_sha256"]))
        return false;
      const std::string name = c["id"];
      if ((name != "frame_boundary" && name != "frame_completed" && name != BlockClass &&
           name != FenceClass && name != LaunchFence && name != SaveFence && name != SIEvent && name != SIFence && name != ACLEvent && name != ACLFence) ||
          classes.contains(name))
        return false;
      bool match = false;
      for (const auto& v : cap["event_classes"])
        if (v.contains("id") && v["id"] == name && v.contains("contract_sha256") &&
            v["contract_sha256"] == c["contract_sha256"])
          match = true;
      if (!match)
        return false;
      classes[name] = c["contract_sha256"];
    }
    launch=req["origin"]=="launch_first_instruction";
    block = classes.contains(BlockClass);
    completed = classes.contains("frame_completed");
    saved=req["origin"]=="external_save_alignment";
    si = classes.contains(SIEvent);
    acl = classes.contains(ACLEvent);
    replay = req.contains("poll_replay");
    if ((si && acl) || acl != classes.contains(ACLFence) || si != classes.contains(SIFence) || (replay && !si && !acl) ||
        ((si || acl) && (launch || !block || !completed || classes.size()!=6 || !classes.contains("frame_boundary"))))
      return false;
    if (replay)
    {
      const auto& r=req["poll_replay"];
      if (!Only(r,{"format","entries"}) || !r.contains("format") || r["format"]!=(acl ? "wii_acl_remote1_replay_v1" : "gc_si_pad0_replay_v1") ||
          !r.contains("entries") || !r["entries"].is_array() || r["entries"].size()>1024)
        return false;
      for (const auto& e:r["entries"])
      {
        if (!Only(e,{"selector","controller_word"}) || !e.contains("selector") ||
            !e["selector"].is_number_unsigned() || (acl ? (e["selector"]<48 || (e["selector"]>55 && e["selector"]!=62 && e["selector"]!=63)) : e["selector"]>1) || !e.contains("controller_word") ||
            !e["controller_word"].is_number_unsigned() ||
            (e["controller_word"].get<uint64_t>() & ~uint64_t(acl ? 0x9f1f : 0x1f7f)) != 0)
          return false;
        plan.emplace_back(e["selector"].get<uint32_t>(), e["controller_word"].get<uint32_t>());
      }
    }
    if (saved!=classes.contains(SaveFence) || saved!=req.contains("save_start")) return false;
    if (saved)
    {
      save=req["save_start"];
      if (!Only(save,{"path","sha256","bytes","alignment_frames","alignment"}) ||
          !save.contains("sha256") || !Digest(save["sha256"]) || !save.contains("path") ||
          !save["path"].is_string() || !save.contains("bytes") || !save["bytes"].is_number_unsigned() ||
          !save.contains("alignment_frames") || save["alignment_frames"]!=0 ||
          !save.contains("alignment") || !save["alignment"].is_object())
        return false;
      const auto& m=save["alignment"];
      return (m.size()==11 + m.contains("wii_acl_queue")) && (!acl || m.contains("wii_acl_queue")) && m.contains("first_tick") && m["first_tick"].is_number_unsigned() &&
             m.contains("first_cells_le") && m["first_cells_le"].is_string() &&
             m["first_cells_le"].get_ref<const std::string&>().size()==1896 && classes.size()==((si||acl) ? 6 : 4) &&
             block && completed && classes.contains("frame_boundary");
    }
    if (launch) return block && completed && classes.contains("frame_boundary") && classes.contains(LaunchFence) && !classes.contains(FenceClass);
    return !classes.contains(LaunchFence) && classes.contains("frame_boundary") && block == classes.contains(FenceClass);
  }

  template <class Block> static bool HeaderMatches(const Block& b)
  {
    const auto& data = b.data;
    if (data.size() < 972 || data.size() > 24576 || data[0] != 'E' || data[1] != 'I' ||
        data[2] != 'B' || data[3] != '1')
      return false;
    auto little = [&](size_t offset, unsigned width)
    {
      uint64_t result = 0;
      for (unsigned i = 0; i < width; ++i)
        result |= uint64_t(data[offset + i]) << (8 * i);
      return result;
    };
    return little(4, 2) == 237 && little(6, 2) == b.rows && little(8, 8) == b.ordinal &&
           little(16, 8) == b.tick;
  }

  template <class Bytes> static std::string Hex(const Bytes& data)
  {
    constexpr char alphabet[] = "0123456789abcdef";
    std::string out(data.size() * 2, '0');
    size_t i = 0;
    for (auto v : data)
    {
      out[i++] = alphabet[v >> 4];
      out[i++] = alphabet[v & 15];
    }
    return out;
  }
  void Publish()
  {
    std::lock_guard lock(p.mutex);
    p.restored = opened;
    p.frame = pos.frame;
    p.frames = pos.frame - start.frame;
    p.events = events;
    p.bytes = bytes;
  }
  void Event(const char* name, const char* domain, uint64_t tick, const Json& payload)
  {
    if (Stopped())
      return;
    const std::string line = Json({{"sequence", events},
                                   {"class", name},
                                   {"contract_sha256", classes[name]},
                                   {"clock", {{"domain", domain}, {"tick", tick}}},
                                   {"frame", pos.frame},
                                   {"payload", payload}})
                                 .dump() +
                             "\n";
    if (events >= max_events)
    {
      Fail("event_limit_exceeded");
      return;
    }
    if (line.size() > max_line || line.size() > RemainingBytes())
    {
      Fail("byte_limit_exceeded");
      return;
    }
    const size_t n = sink.Write(line, [&] { return Stopped(); });
    physical += n;
    if (n != line.size())
    {
      Fail("sink_write_failed");
      return;
    }
    ++events;
    bytes += n;
    Publish();
  }
  void EmitACLFence(bool closing, Position at, ACLCounts counts)
  {
    Event(ACLFence,ACLDomain,at.tick,{{"epoch",at.epoch},{"next_cpu_ordinal",at.ordinal},
          {"ordinal",counts.Total()},{"immediate",counts.immediate},{"queued",counts.queued},
          {"next_source_ordinal",counts.generated},{"pending",counts.pending},
          {"dropped",counts.dropped},{"closing",closing}});
  }
  void EmitSIFence(bool closing, Position at, SICounts counts)
  {
    Event(SIFence,SIDomain,at.tick,{{"ordinal",counts.Total()},{"periodic",counts.periodic},
          {"direct",counts.direct},{"epoch",at.epoch},{"next_cpu_ordinal",at.ordinal},{"closing",closing}});
  }
  void Fence(bool closing, Position at)
  {
    Json data={{"ordinal",at.ordinal},{"epoch",at.epoch},{"closing",closing}};
    if (launch) { data["entry_pc"]=entry_pc; data["initial_partial_field"]=!closing; }
    if (saved) data["save_sha256"]=save["sha256"];
    Event(saved ? SaveFence : launch ? LaunchFence : FenceClass,Domain,at.tick,data);
  }
};
} // namespace EmuCap::Recording
