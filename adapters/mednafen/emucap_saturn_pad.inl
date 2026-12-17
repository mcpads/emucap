// Saturn INTBACK samples the physical bus, including the two device ID reads.
struct SaturnPadSample {
  uint64 tick, next_master;
  unsigned selector, native_bus, applied_bus;
  bool replayed;
};
struct SaturnPadCommand {
  unsigned selector, nibble;
};
struct SaturnPadReport {
  uint64 tick, sequence;
  unsigned last_oreg, high, low;
};
struct SaturnPadHistory {
  SaturnPadReport report{};
  uint64 reports = 0, aborts = 0;
  std::array<SaturnPadSample, 64> recent{};
  uint64 count = 0;
  bool valid = true;
  std::vector<SaturnPadCommand> plan;
  size_t used = 0;
  bool mismatch = false;
} saturn_pad;

EmucapSsPadPosition recording_ss_pad_position() {
  const auto& h=saturn_pad;
  EmucapSsPadPosition c{h.count,h.reports,h.aborts};
  MDFN_IEN_SS::emucap_ss_pad_stage(c.stage,c.packed);
  c.valid=h.valid && h.count<=UINT64_MAX-h.reports && h.count+h.reports<=UINT64_MAX-h.aborts
      && MDFN_IEN_SS::emucap_ss_direct_digital_pad0();
  return c;
}

bool ss_pad_available() {
  return is_ss() && owned_control_discovery_available() &&
         MDFN_IEN_SS::emucap_ss_direct_digital_pad0();
}
bool ss_pad_plan_active() { return !saturn_pad.plan.empty(); }

void append_ss_pad_capability(std::string &response) {
  if (!ss_pad_available())
    return;
  response.pop_back();
  response +=
      R"(,"input_poll_capability":{"domain":"saturn_smpc_intback_pad0","port":0,"selectors":[3,1,2,0],"boundary":"intback_sampled_standard_pad_bus","clock_domain":"saturn.smpc_bus_cycle","encoding":"active_low_bus_nibble","trace_method":"read_input_polls","replay_method":"queue_input_poll_replay","trace_capacity":64,"max_replay":1024}})";
}

EmucapControl::Json ss_pad_page(uint64 after, unsigned limit) {
  using Json = EmucapControl::Json;
  const auto &h = saturn_pad;
  const auto first = h.count > h.recent.size() ? h.count - h.recent.size() : 0;
  auto entries = Json::array();
  uint64 next = std::max(first, after);
  for (; next < h.count && entries.size() < limit; ++next) {
    const auto &r = h.recent[next % h.recent.size()];
    entries.push_back({{"sequence", next + 1},
                       {"selector", r.selector},
                       {"native_bus", r.native_bus},
                       {"applied_bus", r.applied_bus},
                       {"native_word", r.native_bus & 15},
                       {"controller_word", r.applied_bus & 15},
                       {"replayed", r.replayed},
                       {"clock", r.tick},
                       {"next_cpu_ordinal", r.next_master}});
  }
  return {{"report_count", h.reports},
          {"last_report", h.reports
                              ? Json{{"clock", h.report.tick},
                                     {"after_sequence", h.report.sequence},
                                     {"last_oreg", h.report.last_oreg},
                                     {"high", h.report.high},
                                     {"low", h.report.low}}
                              : Json(nullptr)},
          {"generation", getenv("EMUCAP_LAUNCH_ID")},
          {"clock_epoch", g_native_control.Generation()},
          {"domain", "saturn_smpc_intback_pad0"},
          {"port", 0},
          {"valid", h.valid},
          {"last_sequence", h.count},
          {"first_available", first + 1},
          {"next_sequence", next},
          {"dropped_before_cursor", after < first ? first - after : 0},
          {"replay_remaining", h.plan.size() - h.used},
          {"replay_selector_mismatch", h.mismatch},
          {"entries", std::move(entries)}};
}

void handle_ss_pad(long id, const std::string &method,
                   const std::string &line) {
  using Json = EmucapControl::Json;
  if (!ss_pad_available() || !native_parked()) {
    reply_err(id, "bad_state",
              "requires a frozen Saturn session with a standard pad directly "
              "on port A");
    return;
  }
  try {
    const auto p = Json::parse(line).at("params");
    const auto &after = p.at("after_sequence");
    if (!after.is_number_unsigned() || after > saturn_pad.count)
      throw std::runtime_error("invalid Saturn pad cursor");
    if (method == "read_input_polls") {
      const auto limit = p.value("limit", Json(64u));
      if (!limit.is_number_unsigned() || limit < 1 || limit > 64)
        throw std::runtime_error("invalid Saturn pad page");
      reply_ok(id,
               ss_pad_page(after.get<uint64>(), limit.get<unsigned>()).dump());
      return;
    }
    const auto &entries = p.at("entries");
    if (p.size() != 4 || p.at("generation") != getenv("EMUCAP_LAUNCH_ID") ||
        p.at("clock_epoch") != g_native_control.Generation() ||
        after != saturn_pad.count || !saturn_pad.valid || !entries.is_array() ||
        entries.size() > 1024 || (ss_pad_plan_active() && !entries.empty()))
      throw std::runtime_error(
          "invalid Saturn replay generation, cursor or plan");
    std::vector<SaturnPadCommand> words;
    for (const auto &row : entries) {
      const auto &s = row.at("selector");
      const auto &n = row.at("controller_word");
      if (row.size() != 2 || !s.is_number_unsigned() || s > 3 ||
          !n.is_number_unsigned() || n > 15)
        throw std::runtime_error("invalid Saturn TH/TR selector or pad nibble");
      const auto sel = s.get<unsigned>(), nib = n.get<unsigned>();
      // Preserve the ID pins and the two mechanically exclusive direction
      // pairs.
      if ((sel == 3 && (nib & 7) != 4) ||
          (sel == 1 && (!(nib & 3) || !(nib & 12))))
        throw std::runtime_error(
            "Saturn nibble changes the standard digital pad identification");
      words.push_back({sel, nib});
    }
    saturn_pad.plan = std::move(words);
    saturn_pad.used = 0;
    saturn_pad.mismatch = false;
    reply_ok(id, ss_pad_page(saturn_pad.count, 1).dump());
  } catch (const std::exception &e) {
    reply_err(id, "bad_params", e.what());
  }
}
