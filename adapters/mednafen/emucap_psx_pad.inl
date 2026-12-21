// Only a complete 0x42 command on a directly selected digital pad consumes a word.
bool psx_pad_available() {
  return is_psx() && owned_control_discovery_available() && MDFN_IEN_PSX::emucap_psx_direct_pad(0);
}
bool psx_pad_plan_active() { return !psx_serial.plan.empty(); }

void append_psx_pad_capability(std::string& response) {
  if (!psx_pad_available()) return;
  response.pop_back();
  response += R"(,"input_poll_capability":{"domain":"psx_direct_pad_poll","port":0,"selector":66,"boundary":"sio_final_bit_of_command_42","clock_domain":"psx.cpu_clock","encoding":"active_low_buttons_low_byte_first","trace_method":"read_input_polls","replay_method":"queue_input_poll_replay","trace_capacity":64,"max_replay":1024}})";
}

EmucapControl::Json psx_poll_page(uint64 after, unsigned limit) {
  using Json = EmucapControl::Json;
  const auto& h = psx_serial;
  const auto first = h.port0_count > h.port0.size() ? h.port0_count - h.port0.size() : 0;
  auto entries = Json::array();
  auto next = after;
  for (auto i = std::max(after, first); i < h.port0_count && entries.size() < limit; ++i) {
    const auto& row = h.port0[i % h.port0.size()];
    const auto& b = row.byte;
    entries.push_back({{"sequence",i+1}, {"selector",0x42}, {"native_word",uint16(~b.buttons)},
        {"controller_word",b.reply}, {"replayed",b.replayed}, {"clock",row.edge.tick},
        {"service_tick",row.service_tick}, {"next_cpu_ordinal_at_service",row.edge.ordinal}});
    next = i + 1;
  }
  return {{"generation",getenv("EMUCAP_LAUNCH_ID")}, {"clock_epoch",g_native_control.Generation()},
      {"port",0}, {"domain","psx_direct_pad_poll"}, {"valid",h.valid}, {"last_sequence",h.port0_count},
      {"first_available",first+1}, {"next_sequence",next}, {"dropped_before_cursor",after < first ? first-after : 0},
      {"replay_remaining",h.plan.size()-h.consumed}, {"entries",std::move(entries)}};
}

void handle_psx_pad(long id, const std::string& method, const std::string& line) {
  if (!psx_pad_available()) { reply_err(id,"unsupported","requires a direct digital pad on physical port 0"); return; }
  if (!native_parked()) { reply_err(id,"bad_state","pad cursor requires a frozen session"); return; }
  try {
    using Json = EmucapControl::Json;
    const auto p = Json::parse(line).at("params");
    const auto& after = p.at("after_sequence");
    if (!after.is_number_unsigned() || after > psx_serial.port0_count) throw std::runtime_error("invalid PSX pad cursor");
    if (method == "read_input_polls") {
      const auto limit = p.value("limit",Json(64u));
      if (!limit.is_number_unsigned() || limit < 1 || limit > 64) throw std::runtime_error("invalid PSX poll page limit");
      reply_ok(id,psx_poll_page(after.get<uint64>(),limit.get<unsigned>()).dump()); return;
    }
    const auto& entries = p.at("entries");
    if (p.size() != 4 || p.at("generation") != getenv("EMUCAP_LAUNCH_ID") ||
        p.at("clock_epoch") != g_native_control.Generation() || after != psx_serial.port0_count ||
        !psx_serial.valid || !entries.is_array() || entries.size() > 1024)
      throw std::runtime_error("invalid PSX replay cursor or plan");
    if (psx_pad_plan_active() && !entries.empty()) throw std::runtime_error("PSX replay already active");
    std::vector<uint16> words;
    for (const auto& row : entries) {
      const auto& value = row.at("controller_word");
      if (row.size() != 2 || row.at("selector") != 0x42 || !value.is_number_unsigned() || value > 65535 ||
          (value.get<uint16>() & 6) != 6)
        throw std::runtime_error("invalid digital pad command or active-low response");
      words.push_back(uint16(~value.get<uint16>()));
    }
    psx_serial.plan = std::move(words);
    psx_serial.consumed = 0;
    reply_ok(id,psx_poll_page(psx_serial.port0_count,1).dump());
  } catch (const std::exception& e) { reply_err(id,"bad_params",e.what()); }
}
