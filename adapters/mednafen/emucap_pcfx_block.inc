// Mednafen-only V810 block emission, compiled into its staged recorder.
bool EmucapRecording::flush_pcfx_block() {
  const auto rows = pcfx_block_.rows();
  if (!rows) return true;
  const auto& bytes = pcfx_block_.bytes();
  static constexpr char digits[] = "0123456789abcdef";
  std::string hex;
  hex.reserve(2 * bytes.size());
  for (auto byte : bytes) {
    hex.push_back(digits[byte >> 4]);
    hex.push_back(digits[byte & 15]);
  }
  std::ostringstream payload;
  payload << "{\"ordinal\":" << (next_ordinal_ - rows) << ",\"epoch\":" << epoch_
          << ",\"rows\":" << rows << ",\"block_hex\":\"" << hex << "\"}";
  if (!write_line(event_line(events_, request_.trace->opcode, request_.trace->opcode_hash,
                             last_boundary_, block_first_tick_, request_.trace->domain, payload.str()))) return false;
  ++block_events_;
  pcfx_block_.clear();
  return true;
}

void EmucapRecording::append_pcfx_block(const EmucapPcfxInstruction& op) {
  if (dispatches_ && op.position.tick < block_last_tick_) {
    stream_error_ = "V810 block dispatch clock regression";
    return;
  }
  std::array<std::uint32_t,45> cells = {op.pc, op.opcode, op.accurate ? 1U : 0U};
  std::copy_n(op.gpr, 32, cells.begin() + 3);
  static constexpr unsigned system[] = {0,1,2,3,4,5,6,7,24,25};
  for (unsigned i = 0; i < 10; ++i) cells[35+i] = op.sys[system[i]];
  if (!pcfx_block_.append(op.position.ordinal, op.position.tick, cells.data())) {
    if (!flush_pcfx_block()) return;
    if (!pcfx_block_.append(op.position.ordinal, op.position.tick, cells.data())) {
      stream_error_ = "invalid V810 block dispatch";
      return;
    }
  }
  if (pcfx_block_.rows() == 1) block_first_tick_ = op.position.tick;
  block_last_tick_ = op.position.tick;
  ++next_ordinal_;
  ++dispatches_;
}
