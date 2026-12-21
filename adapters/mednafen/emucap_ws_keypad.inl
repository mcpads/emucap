// $B5 samples keys on a selector write. Subsequent reads return this latch.
struct WsKeypadHistory {
  struct Sample {
    MDFN_IEN_WSWAN::EmucapWsLatch event;
    uint8 applied;
    bool replayed;
  };
  struct Word { uint8 selector, response; };
  static constexpr unsigned capacity = 1024;
  std::array<Sample, capacity> ring{};
  std::vector<Word> plan;
  size_t consumed = 0;
  uint64 count = 0, mismatch_sequence = 0;

  static uint8 mask(uint8 selector) {
    return MDFN_IEN_WSWAN::emucap_ws_latch_mask(selector);
  }
  void clear_plan() { plan.clear(); consumed = 0; }
  void new_epoch() { clear_plan(); count = mismatch_sequence = 0; }
  uint8 latch(const MDFN_IEN_WSWAN::EmucapWsLatch& e) {
    uint8 applied = e.native_latch;
    bool replayed = false;
    if (g_recording && g_recording->ws_keypad_active()) {
      const auto before = g_recording->consumed_poll_words();
      const auto value = g_recording->direct_pad_supply(e.selector, (e.selector << 4) | e.native_latch);
      g_recording->ws_latch(e, count, value, g_native_control.Generation());
      applied = value & 15;
      replayed = g_recording->consumed_poll_words() != before;
    } else if (!plan.empty()) {
      const auto word = plan[consumed];
      if (word.selector == e.selector) {
        applied = word.response & 15;
        replayed = true;
        if (++consumed == plan.size()) clear_plan();
      } else {
        mismatch_sequence = count + 1;
        clear_plan();
      }
    }
    ring[count % capacity] = {e, applied, replayed};
    ++count;
    return applied;
  }
  EmucapControl::Json page(uint64 after, unsigned limit, const char* launch) const {
    auto rows = EmucapControl::Json::array();
    const uint64 dropped = count > capacity ? count - capacity : 0;
    uint64 next = after;
    for (uint64 n = std::max(after, dropped); n < count && rows.size() < limit; ++n) {
      const auto& sample = ring[n % capacity];
      const auto& e = sample.event;
      const uint8 selector_bits = e.selector << 4;
      rows.push_back({{"sequence", n + 1}, {"cpu_ordinal", e.ordinal}, {"clock", e.tick},
          {"pc", e.pc}, {"opcode", e.opcode}, {"selector", e.selector}, {"native_buttons", e.buttons},
          {"native_word", selector_bits | e.native_latch}, {"controller_word", selector_bits | sample.applied},
          {"replay_mask", mask(e.selector)}, {"replayed", sample.replayed}});
      next = n + 1;
    }
    return {{"generation", launch}, {"clock_epoch", g_native_control.Generation()},
            {"port", 0}, {"domain", "wswan_keypad_latch"}, {"last_sequence", count},
            {"first_available", dropped + 1}, {"next_sequence", next},
            {"dropped_before_cursor", after < dropped ? dropped - after : 0},
            {"replay_remaining", plan.size() - consumed}, {"mismatch_sequence", mismatch_sequence},
            {"entries", std::move(rows)}};
  }
} ws_keypad;

uint64 ws_latch_count() { return ws_keypad.count; }
bool ws_interactive_plan_active() { return !ws_keypad.plan.empty(); }

bool ws_keypad_available() {
  return is_ws() && owned_control_discovery_available() && MDFN_IEN_WSWAN::emucap_ws_has_cartridge();
}
void append_ws_keypad_capability(std::string& response) {
  if (ws_keypad_available()) {
    response.pop_back();
    response += R"(,"input_poll_capability":{"domain":"wswan_keypad_latch","port":0,"clock_domain":"wswan.cpu_cycle","boundary":"guest_write_port_b5","selector_encoding":"selector_high_nibble_shifted_right_four","encoding":"complete_latched_port_byte","trace_method":"read_input_polls","replay_method":"queue_input_poll_replay","trace_capacity":1024,"max_replay":1024}})";
  }
}
void handle_ws_keypad(long id, const std::string& method, const std::string& line) {
  if (!ws_keypad_available()) { reply_err(id, "unsupported", "requires a WonderSwan cartridge"); return; }
  if (!native_parked()) { reply_err(id, "bad_state", "keypad cursor requires a frozen session"); return; }
  try {
    const auto p = EmucapControl::Json::parse(line).at("params");
    const auto launch = getenv("EMUCAP_LAUNCH_ID");
    const auto& after = p.at("after_sequence");
    if (!after.is_number_unsigned() || after > ws_keypad.count) throw std::runtime_error("invalid keypad cursor");
    if (method == "read_input_polls") {
      const auto limit = p.value("limit", EmucapControl::Json(128u));
      if (!limit.is_number_unsigned() || limit < 1 || limit > 1024) throw std::runtime_error("invalid keypad page limit");
      reply_ok(id, ws_keypad.page(after.get<uint64>(), limit.get<unsigned>(), launch).dump());
      return;
    }
    const auto& entries = p.at("entries");
    if (p.size() != 4 || p.at("generation") != launch || p.at("clock_epoch") != g_native_control.Generation()
        || after != ws_keypad.count || !entries.is_array() || entries.size() > WsKeypadHistory::capacity)
      throw std::runtime_error("invalid keypad replay cursor or plan");
    if (!ws_keypad.plan.empty() && !entries.empty()) throw std::runtime_error("keypad replay already active");
    std::vector<WsKeypadHistory::Word> plan;
    for (const auto& entry : entries) {
      const auto& sel = entry.at("selector");
      const auto& response = entry.at("controller_word");
      if (entry.size() != 2 || !sel.is_number_unsigned() || sel > 15 || !response.is_number_unsigned() || response > 255)
        throw std::runtime_error("invalid keypad selector or response");
      const auto s = sel.get<uint8>(), value = response.get<uint8>();
      if ((value & ~WsKeypadHistory::mask(s)) != (s << 4)) throw std::runtime_error("invalid fixed keypad response bits");
      plan.push_back({s, value});
    }
    ws_keypad.plan = std::move(plan);
    ws_keypad.consumed = 0;
    ws_keypad.mismatch_sequence = 0;
    reply_ok(id, ws_keypad.page(ws_keypad.count, 1, launch).dump());
  } catch (const std::exception& e) { reply_err(id, "bad_params", e.what()); }
}
