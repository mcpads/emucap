// TLCS data operands count once when their bus range includes controller register $B0.
struct NgpPadHistory {
  struct Sample {
    uint64 ordinal, tick;
    uint32 pc, address;
    uint8 opcode, width, native, applied;
    bool replayed;
  };
  std::array<Sample, 1024> ring{};
  std::vector<uint8> plan;
  uint64 count = 0;
  size_t used = 0;
  bool valid = true;
  sha256_digest chain{};

  uint8 read(Sample sample) {
    if (count == UINT64_MAX) {
      valid = false;
      return sample.native;
    }
    if (g_recording && g_recording->observes_ngp_port()) {
      sample.replayed=g_recording->direct_pad_replay();
      sample.applied=g_recording->ngp_port_read(count,sample.ordinal,sample.tick,sample.pc,sample.opcode,
          sample.address,sample.width,sample.native,g_native_control.Generation());
    } else if (!plan.empty()) {
      sample.applied = plan[used++];
      sample.replayed = true;
      if (used == plan.size()) { plan.clear(); used = 0; }
    }
    sha256_hasher h;
    h.process(chain.data(),chain.size());
    h.process_scalar(count); h.process_scalar(sample.ordinal); h.process_scalar(sample.tick);
    h.process_scalar(sample.pc); h.process_scalar(sample.address); h.process_scalar(sample.opcode);
    h.process_scalar(sample.width); h.process_scalar(sample.native); h.process_scalar(sample.applied);
    h.process_scalar(sample.replayed);
    chain=h.digest();
    ring[count % ring.size()] = sample;
    ++count;
    return sample.applied;
  }

  EmucapControl::Json page(uint64 after, unsigned limit) const {
    using Json = EmucapControl::Json;
    const auto dropped = count > ring.size() ? count - ring.size() : 0;
    auto entries = Json::array();
    uint64 next = after;
    for (uint64 i = std::max(after, dropped); i < count && entries.size() < limit; ++i) {
      const auto& e = ring[i % ring.size()];
      entries.push_back({{"sequence", i+1}, {"clock", e.tick}, {"cpu_ordinal", e.ordinal},
          {"pc", e.pc}, {"opcode", e.opcode}, {"operand_address", e.address}, {"width", e.width},
          {"selector", 0xb0}, {"native_word", e.native}, {"controller_word", e.applied}, {"replayed", e.replayed}});
      next = i+1;
    }
    return {{"generation", getenv("EMUCAP_LAUNCH_ID")}, {"clock_epoch", g_native_control.Generation()},
            {"port", 0}, {"domain", "ngp_controller_port"}, {"valid", valid}, {"last_sequence", count},
            {"first_available", dropped+1}, {"next_sequence", next}, {"dropped_before_cursor", after < dropped ? dropped-after : 0},
            {"replay_remaining", plan.size()-used}, {"entries", std::move(entries)}};
  }
} ngp_pad;

std::pair<uint64,std::string> ngp_port_position() {
  static constexpr char hex[]="0123456789abcdef";
  std::string out;
  for (const uint8 b:ngp_pad.chain) {out+=hex[b>>4]; out+=hex[b&15];}
  return {ngp_pad.valid ? ngp_pad.count : UINT64_MAX,out};
}

bool ngp_pad_available() { return is_ngp() && owned_control_discovery_available(); }
bool ngp_pad_plan_active() { return !ngp_pad.plan.empty(); }

void append_ngp_pad_capability(std::string& response) {
  if (!ngp_pad_available()) return;
  response.pop_back();
  response += R"(,"input_poll_capability":{"domain":"ngp_controller_port","port":0,"selector":176,"clock_domain":"ngp.scheduler_tick","boundary":"tlcs_data_operand_read_b0","encoding":"active_high_seven_buttons","trace_method":"read_input_polls","replay_method":"queue_input_poll_replay","trace_capacity":1024,"max_replay":1024}})";
}

void handle_ngp_pad(long id, const std::string& method, const std::string& line) {
  if (!ngp_pad_available() || !native_parked()) {
    reply_err(id, "bad_state", "pad cursor requires a parked managed NGP session"); return;
  }
  using Json = EmucapControl::Json;
  try {
    const auto p = Json::parse(line).at("params");
    const auto& after = p.at("after_sequence");
    if (!after.is_number_unsigned() || after > ngp_pad.count) throw std::runtime_error("invalid NGP pad cursor");
    if (method == "read_input_polls") {
      const auto limit = p.value("limit", Json(128u));
      if (!limit.is_number_unsigned() || limit < 1 || limit > ngp_pad.ring.size()) throw std::runtime_error("invalid NGP pad page limit");
      reply_ok(id, ngp_pad.page(after.get<uint64>(), limit.get<unsigned>()).dump());
      return;
    }
    const auto& rows = p.at("entries");
    if (!ngp_pad.valid || p.size() != 4 || p.at("generation") != getenv("EMUCAP_LAUNCH_ID") ||
        p.at("clock_epoch") != g_native_control.Generation() || after != ngp_pad.count ||
        !rows.is_array() || rows.size() > ngp_pad.ring.size())
      throw std::runtime_error("invalid NGP pad replay cursor or plan");
    if (ngp_pad_plan_active() && !rows.empty()) throw std::runtime_error("NGP pad replay already active");
    std::vector<uint8> plan;
    for (const auto& row : rows) {
      const auto& word = row.at("controller_word");
      if (row.size() != 2 || !row.at("selector").is_number_unsigned() || row.at("selector") != 0xb0 ||
          !word.is_number_unsigned() || word > 0x7f) throw std::runtime_error("invalid NGP pad register or buttons");
      plan.push_back(word.get<uint8>());
    }
    ngp_pad.plan = std::move(plan);
    ngp_pad.used = 0;
    reply_ok(id, ngp_pad.page(ngp_pad.count, 1).dump());
  } catch (const std::exception& e) { reply_err(id, "bad_params", e.what()); }
}
