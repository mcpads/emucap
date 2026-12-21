// SPDX-License-Identifier: GPL-2.0-or-later
// Included after the native frame-step implementation in the EmuCap control worker.

template<class Stop> bool VerifyStagedMedia(const Temporal::Json& content, Stop stop)
{
  const auto& identity = DolphinRecordingIdentity();
  if (!content.contains("sha1") || !content.contains("sha256") || !content.contains("bytes") ||
      content.at("sha1") != identity.at("primary_content_sha1") ||
      content.at("sha256") != identity.at("primary_content_sha256") ||
      content.at("bytes") != identity.at("primary_content_bytes"))
    return false;

  std::ifstream input(StringToPath(s_record_boot_path), std::ios::binary);
  if (!input)
    return false;
  emucap_front_auth::detail::Sha256 hash;
  std::array<char, 65536> chunk;
  u64 bytes = 0;
  while (input.read(chunk.data(), chunk.size()) || input.gcount())
  {
    if (stop())
      return false;
    const size_t n = static_cast<size_t>(input.gcount());
    hash.Update(chunk.data(), n);
    bytes += n;
  }
  return input.eof() && content.at("bytes") == bytes &&
         content.at("sha256") == fmt::format("{:02x}", fmt::join(hash.Finish(), ""));
}

std::optional<Recording::Position> ParkedField(Core::System& system, const std::optional<FieldFence>& marker=s_field_fence)
{
  // A CPU guard by itself can pause a running core temporarily. Require a
  // persistent paused state and the evidence left by its actual VI callback.
  if (!marker || Core::GetState(system) != Core::State::Paused)
    return {};
  const auto& f = *marker;
  if (f.ordinal != s_next_dispatch || f.epoch != s_clock_epoch.load() ||
      f.frame != CurrentFrame(system) || f.tick != system.GetCoreTiming().GetTicks())
    return {};
  return Recording::Position{f.frame, f.ordinal, f.epoch, f.tick};
}

#include "Core/EmuCapPPCSave.inl"

Temporal::Json FinishRecording(Recording::Window& window, bool frozen)
{
  auto result = window.Terminal(frozen, true);
  Temporal::Json summary = Temporal::Json::object();
  for (const char* name : {"capture_id", "operation_outcome", "execution_outcome", "integrity",
                           "reason", "cleanup", "final_execution_state", "final_frame"})
    summary[name] = result.at(name);
  for (const char* name : {"frames", "events", "bytes", "dropped"})
    summary["counters"][name] = result.at(name);
  {
    std::lock_guard lock(s_record_status_mutex);
    s_record_last = std::move(summary);
  }
  return result;
}

Temporal::Json RunRecordWindow(Core::System& system, const Temporal::Json& request,
                              Recording::Window& window)
{
  if (Core::GetState(system) != Core::State::Paused || !VerifyStagedMedia(request.at("content_identity"), [&]{return window.Stopped();}))
  {
    window.Fail("recording requires a frozen guest and verified staged media");
    return FinishRecording(window, Core::GetState(system) == Core::State::Paused);
  }
  {
    std::lock_guard lock(s_bp_mutex);
    if (!s_breakpoints.empty())
    {
      window.Fail("active native breakpoints can interrupt the requested VI field");
      return FinishRecording(window, true);
    }
  }

  const auto step_one = [&] {
    if (window.Stopped())
      return false;
    s_handler_error.clear();
    s_handler_error_kind.clear();
    const auto result = StepFramesUntil(system, {}, window.Deadline());
    const auto count = result.find("count");
    if (!s_handler_error.empty() || count == result.end() || !count->second.is<double>() ||
        count->second.get<double>() != 1 || Core::GetState(system) != Core::State::Paused)
      window.Fail("the requested native VI field did not reach a frozen endpoint");
    return !window.Stopped();
  };

  // The worker owns stepping; the CPU only uses this pointer until the next
  // acquired native park. Never release field storage while it is installed.
  PowerPCDispatch::Field field;
  std::optional<Recording::Position> start;
  if (window.AtSave())
  {
    const auto& s=request.at("save_start");
    PPCSave::Bytes bytes,raw;
    Temporal::Json marker;
    if (PPCSave::Read(s.at("path"),bytes) && s.at("bytes")==bytes.size() &&
        s.at("sha256")==PPCSave::Hash(bytes) && PPCSave::Parse(system,bytes,"DLPPCS01",marker,raw) &&
        marker==s.at("alignment") && !window.Stopped())
      start=RestorePPCSave(system,marker,raw);
  }
  s_step_each_vi.store(true);
  {
    SafeAccess guard(system);
    if (window.AtLaunch())
    {
      const auto& e=s_entry_position;
      if (s_entry_available && !s_next_dispatch && !CurrentFrame(system) &&
          s_clock_epoch.load()==e.epoch && system.GetPPCState().pc==s_entry_pc &&
          system.GetCoreTiming().GetTicks()==e.tick)
        start=Recording::Position{e.frame,e.ordinal,e.epoch,e.tick};
    }
    else if (!window.AtSave()) start = ParkedField(system);
  }
  if (!start && !window.AtLaunch() && !window.AtSave() && step_one())
  {
    SafeAccess guard(system);
    start = ParkedField(system);
  }
  if (!start)
    window.Fail("no exact native VI field opening");
  if (window.WithACL() && RecordingCapability(system)!=DolphinRecordingIdentity().at("wii_acl_capability"))
    window.Fail("current Wii Remote or IOS ownership cannot admit ACL capture");
  if (window.WithSI() && RecordingCapability(system)!=DolphinRecordingIdentity().at("gc_si_capability"))
    window.Fail("current topology or controller ownership cannot admit SI capture");
  if (start && window.Open(*start, s_entry_pc))
  {
    if (window.AtLaunch()) s_entry_available = false;
    for (u64 i = 0; i < window.Frames() && !window.Stopped(); ++i)
    {
      Recording::ACLField acl;
      Recording::SIField pad;
      u64 layout=0;
      {
        SafeAccess guard(system);
        if (window.Trace())
        {
          field.Begin(start->ordinal, window.RemainingBytes());
          s_record_field = &field;
          if (window.WithACL())
          {
            if (RecordingCapability(system)!=DolphinRecordingIdentity()["wii_acl_capability"])
              window.Fail("Wii ACL recording requires the managed emulated Wii Remote");
            layout=s_wii_source_generation.load();
            acl.begin=s_acl_counts;
            s_acl_field=&acl;
            s_acl_window=&window;
          }
          if (window.WithSI())
          {
            layout=s_si_layout_generation.load();
            if (s_si_ports.load()!=15 || RecordingCapability(system)!=DolphinRecordingIdentity()["gc_si_capability"])
              window.Fail("SI recording requires port zero standard pad and all others empty");
            pad.begin=s_si_counts;
            s_si_field=&pad;
            s_si_window=&window;
          }
        }
      }
      const bool stepped = !window.Stopped() && step_one();
      std::optional<Recording::Position> close;
      {
        SafeAccess guard(system);
        s_acl_field=nullptr;
        s_acl_window=nullptr;
        if (window.WithACL())
        {
          acl.end=s_acl_counts;
          if (s_wii_source_generation.load()!=layout ||
              RecordingCapability(system)!=DolphinRecordingIdentity()["wii_acl_capability"])
            field.Fail("Wii ACL recording lost Remote1 identity or ownership");
        }
        s_si_window=nullptr;
        s_si_field=nullptr;
        if (window.WithSI())
        {
          pad.end=s_si_counts;
          if (s_si_layout_generation.load()!=layout)
            field.Fail("SI topology changed in the recorded field");
        }
        s_record_field = nullptr;
        close = ParkedField(system);
        if (window.Trace())
          field.Seal();
      }
      if (!stepped || !close || RecordingCapability(system).empty())
      {
        window.Fail("native VI field, media identity or execution mode changed");
        break;
      }
      if (!window.FinishField(*close, field.Blocks(), field.Error(), window.WithSI() ? &pad : nullptr, window.WithACL() ? &acl : nullptr))
        break;
      start = close;
    }
  }
  s_step_each_vi.store(false);
  const bool frozen = !s_control_retired.load() && Core::GetState(system) == Core::State::Paused;
  return FinishRecording(window, frozen);
}
