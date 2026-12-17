// SPDX-License-Identifier: GPL-2.0-or-later
// The CPU thread saves the parked VI state. A separate managed generation
// calibrates its first instruction through the ordinary interpreter fetch hook.
namespace PPCSave
{
using Json = Temporal::Json;
using Bytes = std::vector<u8>;
constexpr size_t Limit = 64u << 20;
// Process lifetime is the managed generation. The pending file is caller-owned,
// so the independent-calibration check must also use native process state.
std::atomic<bool> issued_pending{false};
struct Scratch
{
  std::string dir = File::CreateTempDir();
  std::string raw = dir + "/ppc.sav";
  ~Scratch()
  {
    if (!dir.empty())
      File::DeleteDirRecursively(dir);
  }
};
std::string Hash(const Bytes &bytes, size_t offset = 0)
{
  emucap_front_auth::detail::Sha256 hash;
  hash.Update(bytes.data() + offset, bytes.size() - offset);
  return fmt::format("{:02x}", fmt::join(hash.Finish(), ""));
}
bool Read(const std::string &path, Bytes &bytes)
{
  std::ifstream in(StringToPath(path), std::ios::binary | std::ios::ate);
  const auto n = in.tellg();
  if (n <= 0 || n > static_cast<std::streamoff>(Limit))
    return false;
  bytes.resize(static_cast<size_t>(n));
  in.seekg(0);
  return bool(in.read(reinterpret_cast<char *>(bytes.data()), bytes.size())) && in.peek() == EOF;
}
bool Write(const std::filesystem::path &path, const Bytes &bytes)
{
  std::ofstream out(path, std::ios::binary);
  out.write(reinterpret_cast<const char *>(bytes.data()), bytes.size());
  out.close();
  return bool(out);
}
Json Identity(Core::System &system)
{
  const auto &id = DolphinRecordingIdentity();
  return {{"system", system.IsWii() ? "wii" : "gamecube"},
          {"content_sha256", id.at("primary_content_sha256")},
          {"firmware_manifest_sha256", id.at("firmware_manifest_sha256")},
          {"runtime_components_sha256", id.at("runtime_components_sha256")},
          {"emulator_build", id.at("host_binary_sha256")},
          {"emulator_patchset_sha256", id.at("host_patchset_sha256")}};
}
bool Publish(const std::string &path, const char *magic, const Json &marker, const Bytes &raw)
{
  const auto s = marker.dump();
  if (s.size() > (magic[7] == '2' ? 16384u : 8192u) || 12 + s.size() + raw.size() > Limit || !File::CreateFullPath(path))
    return false;
  const auto target = StringToPath(path);
  const auto dir = StringToPath(File::GetTempFilenameForAtomicWrite(path) + ".markdir");
  std::error_code ec;
  if (!std::filesystem::create_directory(dir, ec))
    return false;
  const auto temp = dir / "envelope";
  std::ofstream out(temp, std::ios::binary);
  out.write(magic, 8);
  for (unsigned i = 0; i != 4; ++i)
    out.put(static_cast<char>(s.size() >> (8 * i)));
  out.write(s.data(), s.size());
  out.write(reinterpret_cast<const char *>(raw.data()), raw.size());
  out.close();
  if (out)
    std::filesystem::create_hard_link(temp, target, ec);
  const bool published = out && !ec;
  std::filesystem::remove_all(dir, ec);
  return published;
}
bool Parse(Core::System &system, const Bytes &bytes, const char *magic, Json &marker, Bytes &raw)
{
  if (bytes.size() < 13 || std::memcmp(bytes.data(), magic, 7) ||
      (bytes[7] != '1' && !(system.IsWii() && bytes[7] == '2')))
    return false;
  size_t n = 0;
  for (unsigned i = 0; i != 4; ++i)
    n |= size_t(bytes[8 + i]) << (8 * i);
  if (!n || n > (bytes[7] == '2' ? 16384u : 8192u) || n + 12 >= bytes.size())
    return false;
  marker = Json::parse(bytes.begin() + 12, bytes.begin() + 12 + n, nullptr, false);
  const auto id = Identity(system);
  if (!marker.is_object() || marker.contains("wii_acl_queue") != (bytes[7] == '2') || !marker.contains("saved_frame") ||
      !marker["saved_frame"].is_number_unsigned() || !marker.contains("opening_tick") ||
      !marker["opening_tick"].is_number_unsigned() || !marker.contains("state_sha256") ||
      marker["state_sha256"] != Hash(bytes, n + 12))
    return false;
  for (auto it = id.begin(); it != id.end(); ++it)
    if (!marker.contains(it.key()) || marker[it.key()] != it.value())
      return false;
  raw.assign(bytes.begin() + 12 + n, bytes.end());
  return true;
}
} // namespace PPCSave

bool LoadRecordingRaw(Core::System &system, const std::string &path);

std::optional<Recording::Position>
RestorePPCSave(Core::System &system, const Temporal::Json &marker, const PPCSave::Bytes &raw)
{
  PPCSave::Scratch scratch;
  const auto old_epoch = s_clock_epoch.load();
  if (scratch.dir.empty() || !PPCSave::Write(StringToPath(scratch.raw), raw))
    return {};
  const bool with_acl = marker.contains("wii_acl_queue");
  s_wii_queue_restored=false;
  if (with_acl) s_wii_restore_queue=marker["wii_acl_queue"];
  const bool loaded=LoadRecordingRaw(system, scratch.raw);
  s_wii_restore_queue=nullptr;
  if (!loaded || (with_acl && !s_wii_queue_restored))
    return {};
  SafeAccess guard(system);
  const auto frame = CurrentFrame(system), tick = system.GetCoreTiming().GetTicks();
  if (marker["saved_frame"] != frame || marker["opening_tick"] != tick || s_next_dispatch ||
      s_clock_epoch.load() <= old_epoch)
    return {};
  if (with_acl)
  {
    s_wii_next_source=marker["wii_acl_queue"].at("next_source_ordinal").get<u64>();
    s_acl_counts.pending=s_wii_restored_pending;
  }
  return Recording::Position{frame, 0, s_clock_epoch.load(), tick};
}

bool VerifiedPPCSaveMedia(Core::System &system)
{
  if (RecordingCapability(system).empty())
    return false;
  const auto &id = DolphinRecordingIdentity();
  return VerifyStagedMedia({{"sha1", id.at("primary_content_sha1")},
                            {"sha256", id.at("primary_content_sha256")},
                            {"bytes", id.at("primary_content_bytes")}},
                           [] { return s_request_cancelled.load() || s_stop.load(); });
}
picojson::object SaveMarked(Core::System &system, const picojson::object &params)
{
  const auto p = params.find("path");
  const auto generation = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (p == params.end() || !p->second.is<std::string>() || p->second.get<std::string>().empty() ||
      generation.empty() || !VerifiedPPCSaveMedia(system))
    return Fail("bad_params", "marked save needs an output path and verified managed media");
  const auto at = ParkedField(system, s_save_field_fence);
  if (!at)
    return Fail("bad_state", "marked save requires an untouched native VI field pause");
  PPCSave::Scratch scratch;
  PPCSave::Bytes raw;
  const bool with_acl = system.IsWii() && DolphinRecordingIdentity().contains("wii_acl_capability") &&
      RecordingCapability(system) == DolphinRecordingIdentity().at("wii_acl_capability");
  s_wii_save_queue = nullptr;
  s_wii_save_capture.store(with_acl);
  const bool saved = !scratch.dir.empty() && State::SaveAsSynchronous(system, scratch.raw);
  s_wii_save_capture.store(false);
  if (!saved || (with_acl && !s_wii_save_queue.is_object()) ||
      ParkedField(system, s_save_field_fence) != at || !PPCSave::Read(scratch.raw, raw))
    return Fail("emulator_error", "could not serialize the exact VI field");
  auto marker = PPCSave::Identity(system);
  if (with_acl) marker["wii_acl_queue"]=std::move(s_wii_save_queue);
  marker["source_launch_id"] = generation;
  marker["state_sha256"] = PPCSave::Hash(raw);
  marker["saved_frame"] = at->frame;
  marker["opening_tick"] = at->tick;
  const auto path = p->second.get<std::string>();
  if (!PPCSave::Publish(path, with_acl ? "DLPPCP02" : "DLPPCP01", marker, raw))
    return Fail("io_error", "cannot publish pending marked state to a new path");
  PPCSave::issued_pending.store(true);
  return RecordingValue({{"status", "saved"},
                         {"path", path},
                         {"bytes", File::GetSize(path)},
                         {"generation", generation},
                         {"state", "frozen"},
                         {"saved_frame", at->frame},
                         {"opening_tick", at->tick}})
      .get<picojson::object>();
}

picojson::object CalibrateSaved(Core::System &system, const picojson::object &params)
{
  if (PPCSave::issued_pending.load())
    return Fail("bad_state", "calibrate in a generation that has not issued a pending mark");
  const auto p = params.find("path"), q = params.find("output_path");
  if (p == params.end() || q == params.end() || !p->second.is<std::string>() ||
      !q->second.is<std::string>() || !VerifiedPPCSaveMedia(system) ||
      Core::GetState(system) != Core::State::Paused)
    return Fail("bad_params", "calibration requires a frozen managed guest and two paths");
  const auto output = q->second.get<std::string>();
  std::error_code ec;
  if (output.empty() || std::filesystem::exists(StringToPath(output), ec) || ec)
    return Fail("bad_params", "calibrated output must be a new file");
  {
    std::lock_guard lock(s_bp_mutex);
    if (!s_breakpoints.empty())
      return Fail("bad_state", "calibration requires no breakpoints");
  }
  PPCSave::Bytes bytes, raw;
  Temporal::Json m;
  const auto generation = EnvOr("EMUCAP_LAUNCH_ID", "");
  if (!PPCSave::Read(p->second.get<std::string>(), bytes) ||
      !PPCSave::Parse(system, bytes, "DLPPCP01", m, raw) || m.size() != 10 + m.contains("wii_acl_queue") ||
      !m.contains("source_launch_id") || !m["source_launch_id"].is_string() ||
      m["source_launch_id"] == "" || generation.empty() || m["source_launch_id"] == generation)
    return Fail("bad_params", "pending state requires an independent matching managed generation");
  const auto at = RestorePPCSave(system, m, raw);
  if (!at)
    return Fail("bad_state", "state did not restore its marked VI coordinate");
  FirstFetch first{};
  {
    SafeAccess guard(system);
    s_calibration = &first;
    s_step_each_vi.store(true);
  }
  StepFramesUntil(system, {}, Recording::Clock::now() + std::chrono::seconds(30));
  std::optional<Recording::Position> end;
  {
    SafeAccess guard(system);
    s_calibration = nullptr;
    s_step_each_vi.store(false);
    end = ParkedField(system, s_field_fence);
  }
  if (!s_handler_error.empty() || !end || end->frame != at->frame + 1 || end->epoch != at->epoch ||
      !first.seen || first.invalid || first.tick < at->tick || first.tick > end->tick)
    return Fail("bad_state", "calibration did not observe the first real interpreter fetch");
  std::string hex;
  for (const auto v : first.cells)
    for (unsigned i = 0; i < 4; ++i)
      hex += fmt::format("{:02x}", (v >> (8 * i)) & 255);
  m.erase("source_launch_id");
  m["first_tick"] = first.tick;
  m["first_cells_le"] = hex;
  if (!PPCSave::Publish(output, m.contains("wii_acl_queue") ? "DLPPCS02" : "DLPPCS01", m, raw))
    return Fail("io_error", "cannot publish calibrated state to a new path");
  return RecordingValue({{"status", "calibrated"},
                         {"path", output},
                         {"bytes", File::GetSize(output)},
                         {"state", "frozen"},
                         {"saved_frame", at->frame},
                         {"opening_tick", at->tick},
                         {"first_tick", first.tick},
                         {"final_frame", end->frame}})
      .get<picojson::object>();
}
