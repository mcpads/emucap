// This adapter-owned state is cleared on every native load or reset.
// The one-shot observer is invoked by the real 68000 only after ReadOp succeeds.
std::string hex_bytes(const uint8* data, size_t len);

struct FrameSaveIdentity {
  std::string sha, cartridge, md5;
  EmucapSnapshot::BoundaryOrigin origin;
  uint64 bytes = 0, epoch = 0;
};
FrameSaveIdentity restored_frame_save;
EmucapControl::Json restored_first_dispatch;

// The master clock is re-anchored by StateAction. Compare dispatch latency
// from the parked frame, while retaining each epoch's actual clock and ordinal.
const std::array<uint8,32>* saturn_cue_graph() {
  static const auto graph = [] {
    std::array<uint8,32> value{};
    const char* text = std::getenv("EMUCAP_MEDNAFEN_CUE_GRAPH_SHA256");
    if (!text || std::strlen(text) != 64) return std::make_pair(false, value);
    for (unsigned i = 0; i < 64; ++i) {
      const char c = text[i];
      if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f'))) return std::make_pair(false, value);
      value[i / 2] = (value[i / 2] << 4) | (c <= '9' ? c - '0' : c - 'a' + 10);
    }
    return std::make_pair(true, value);
  }();
  return graph.first && MDFN_IEN_SS::emucap_ss_inserted_bios() ? &graph.second : nullptr;
}

struct SaturnSaveProbe {
  FrameSaveIdentity save;
  EmucapTracePosition opening{};
} saturn_saved, saturn_restored;
EmucapControl::Json saturn_source_first;

void record_saturn_first(const SaturnSaveProbe& probe, const MDFN_IEN_SS::EmucapSaturnInstruction& op,
                         EmucapControl::Json& result) {
  const auto& source = probe.save;
  const auto& opening = probe.opening;
  if (source.epoch != g_native_control.Generation() || !op.position.valid || !opening.valid ||
      op.position.ordinal != opening.ordinal || op.position.tick < opening.tick) return;
  const auto* bios = MDFN_IEN_SS::emucap_ss_inserted_bios();
  if (!bios || !saturn_cue_graph()) return;
  std::array<uint32,16> regs;
  std::copy_n(op.r, regs.size(), regs.begin());
  EmucapControl::Json alignment = {{"cpu","sh2_master"}, {"save_sha256",source.sha}, {"save_bytes",source.bytes},
      {"disc_game_md5",source.md5}, {"media_graph_sha256",source.cartridge}, {"bios_sha256",hex_bytes(bios,32)}, {"source_frame",source.origin.frame},
      {"source_clock_tick",source.origin.tick}, {"clock_delta",op.position.tick-opening.tick},
      {"pc",op.pc}, {"opcode",op.opcode}, {"delay_slot",op.delay_slot}, {"r",regs}, {"sr",op.sr},
      {"gbr",op.gbr}, {"vbr",op.vbr}, {"mach",op.mach}, {"macl",op.macl}, {"pr",op.pr}};
  result = {{"epoch",source.epoch}, {"ordinal",op.position.ordinal}, {"clock_tick",op.position.tick},
            {"opening_tick",opening.tick}, {"alignment",std::move(alignment)}};
}

void remember_saturn_master(const MDFN_IEN_SS::EmucapSaturnInstruction& op) {
  record_saturn_first(saturn_saved, op, saturn_source_first);
  record_saturn_first(saturn_restored, op, restored_first_dispatch);
  saturn_saved = {};
  saturn_restored = {};
}

// A graph digest is set by the managed launcher after staging each optical member.
bool pcfx_cue_graph(EmucapSnapshot::Identity& graph) {
  const char* text = std::getenv("EMUCAP_MEDNAFEN_CUE_GRAPH_SHA256");
  if (!recording_identity_available() || !text || std::strlen(text) != 64) return false;
  for (unsigned i = 0; i < 64; ++i) {
    const char c = text[i];
    if (!(c >= '0' && c <= '9') && !(c >= 'a' && c <= 'f')) return false;
    const unsigned digit = c <= '9' ? c - '0' : c - 'a' + 10;
    if ((i & 1) == 0) graph[i / 2] = digit << 4;
    else graph[i / 2] |= digit;
  }
  return true;
}

struct PcfxSaveProbe {
  FrameSaveIdentity save;
  EmucapTracePosition opening{};
  EmucapSnapshot::Identity graph{};
  uint64 local_tick = 0;
} pcfx_saved, pcfx_restored;
EmucapControl::Json pcfx_source_first;

void pcfx_first(const EmucapPcfxInstruction& op) {
  auto record = [&](const PcfxSaveProbe& p, EmucapControl::Json& result) {
    const auto& source = p.save;
    if (source.sha.empty() || source.epoch != g_native_control.Generation() || !p.opening.valid ||
        !op.position.valid || op.position.ordinal != p.opening.ordinal || op.position.tick < p.opening.tick) return;
    std::array<uint32,32> gpr;
    std::copy_n(op.gpr, gpr.size(), gpr.begin());
    EmucapControl::Json alignment = {{"cpu","v810"},{"bios_sha256",source.cartridge},
      {"media_graph_sha256",hex_bytes(p.graph.data(),32)},{"disc_game_md5",source.md5},{"save_bytes",source.bytes},
      {"save_sha256",source.sha},{"source_frame",source.origin.frame},{"source_clock_tick",source.origin.tick},
      {"restored_opening_tick",p.local_tick},{"host_sha256",getenv("EMUCAP_MEDNAFEN_BINARY_SHA256")},{"patchset_sha256",EMUCAP_MEDNAFEN_PATCHSET_SHA256},{"clock_delta",op.position.tick-p.opening.tick},{"pc",op.pc},{"opcode",op.opcode},{"accurate",op.accurate},
      {"r",gpr},{"eipc",op.sys[0]},{"eipsw",op.sys[1]},{"fepc",op.sys[2]},{"fepsw",op.sys[3]},
      {"ecr",op.sys[4]},{"psw",op.sys[5]},{"pir",op.sys[6]},{"tkcw",op.sys[7]},{"chcw",op.sys[24]},{"addtre",op.sys[25]}};
    result = {{"epoch",source.epoch},{"ordinal",op.position.ordinal},{"clock_tick",op.position.tick},
              {"opening_tick",p.opening.tick},{"alignment",std::move(alignment)}};
  };
  record(pcfx_saved, pcfx_source_first);
  record(pcfx_restored, restored_first_dispatch);
  pcfx_saved = {};
  pcfx_restored = {};
}

// Source and calibration packets carry the identical raw snapshot, with only
// the observed first dispatch and the two independent launch ids in the prefix.
struct PcfxPacket {
  size_t prefix = 0;
  bool final = false;
  EmucapControl::Json marker;
  PcfxPacket(const uint8* data, size_t size) {
    if (size < 12 || (std::memcmp(data,"FXV8SRC1",8) && std::memcmp(data,"FXV8CAL1",8))) return;
    final = !std::memcmp(data,"FXV8CAL1",8);
    const uint32 n = uint32(data[8]) | uint32(data[9])<<8 | uint32(data[10])<<16 | uint32(data[11])<<24;
    if (!n || n>8192 || 12+n>=size) throw std::runtime_error("invalid V810 calibration header");
    prefix = 12+n;
    marker = EmucapControl::Json::parse(data+12,data+prefix);
    const auto raw_hash = Mednafen::sha256(data+prefix,size-prefix);
    if (marker.at("first").at("save_sha256")!=hex_bytes(raw_hash.data(),32) ||
        marker.at("first").at("save_bytes")!=size-prefix ||
        !marker.at("source_launch").is_string() || marker.at("source_launch")=="")
      throw std::runtime_error("PC-FX source snapshot hash or launch differs");
    if(final && (!marker.at("calibration_launch").is_string() || marker.at("calibration_launch")=="" ||
                 marker.at("source_launch")==marker.at("calibration_launch")))
      throw std::runtime_error("PC-FX calibration requires an independent launch");
  }
};
struct MdContinuation {
  bool held = false;
  uint64 epoch = 0, frame = 0;
  EmucapMdTracePosition position{};
} md_continuation;

EmucapControl::Json md_alignment(const FrameSaveIdentity& source, const EmucapMdInstruction& op) {
  return {{"cpu", "m68000"}, {"content_md5", source.md5}, {"content_sha256", source.cartridge},
          {"save_sha256", source.sha}, {"clock_tick", op.position.tick}, {"pc", op.pc},
          {"opcode", op.opcode}, {"sr", op.sr}, {"usp", op.usp}, {"ssp", op.ssp},
          {"d", op.d}, {"a", op.a}};
}

void remember_md_first(const EmucapMdInstruction& op) {
  if (op.position.valid && !op.position.ordinal && restored_frame_save.epoch == g_native_control.Generation())
    restored_first_dispatch = {{"epoch", restored_frame_save.epoch}, {"ordinal", 0},
                         {"alignment", md_alignment(restored_frame_save, op)}};
}

EmucapControl::Json pce_alignment(const FrameSaveIdentity& source, const EmucapPceInstruction& op) {
  std::array<uint8,8> mpr;
  std::copy(op.mpr, op.mpr + mpr.size(), mpr.begin());
  return {{"cpu", "huc6280"}, {"content_md5", source.md5}, {"content_sha256", source.cartridge},
          {"save_sha256", source.sha}, {"clock_tick", op.position.tick}, {"pc", op.pc},
          {"physical", op.physical}, {"opcode", op.opcode}, {"a", op.a}, {"x", op.x},
          {"y", op.y}, {"s", op.s}, {"p", op.p}, {"speed", op.speed}, {"mpr", mpr}};
}

void remember_pce_first(const EmucapPceInstruction& op) {
  if (op.position.valid && !op.position.ordinal && restored_frame_save.epoch == g_native_control.Generation())
    restored_first_dispatch = {{"epoch", restored_frame_save.epoch}, {"ordinal", 0},
                         {"alignment", pce_alignment(restored_frame_save, op)}};
}

void remember_ws_first(const MDFN_IEN_WSWAN::EmucapWsInstruction& op) {
  const auto& source = restored_frame_save;
  if (!op.position.valid || op.position.ordinal || source.epoch != g_native_control.Generation()) return;
  std::array<uint16,8> regs;
  std::array<uint16,4> segments;
  std::array<uint8,4> banks;
  std::copy_n(op.regs, regs.size(), regs.begin());
  std::copy_n(op.segments, segments.size(), segments.begin());
  std::copy_n(op.banks, banks.size(), banks.begin());
  EmucapControl::Json alignment = {{"cpu","v30mz"}, {"save_sha256", source.sha}, {"save_bytes", source.bytes},
      {"content_md5", source.md5}, {"content_sha256", source.cartridge}, {"source_frame", source.origin.frame},
      {"source_clock_tick", source.origin.tick}, {"source_phase", source.origin.phase == EmucapSnapshot::BoundaryOrigin::Phase::Cpu ? "cpu" : "frame"},
      {"clock_tick", op.position.tick}, {"pc", op.pc}, {"ip", op.ip}, {"flags", op.flags},
      {"regs", regs}, {"segments", segments}, {"banks", banks}, {"rep_refetch", op.rep_refetch},
      {"opcode", op.opcode}, {"content_offset", nullptr}};
  if (op.fetch.kind == 1) alignment["content_offset"] = op.fetch.file_offset;
  restored_first_dispatch = {{"epoch", source.epoch}, {"ordinal", 0}, {"alignment", std::move(alignment)}};
}

void remember_psx_first(const EmucapPsxInstruction& op) {
  const auto& source = restored_frame_save;
  if (!op.position.valid || op.position.ordinal != 0 || source.epoch != g_native_control.Generation() ||
      !emucap_psx_transitions().valid) return;
  const auto& firmware = MDFN_IEN_PSX::emucap_psx_bios_digest();
  std::array<uint32,32> regs;
  std::copy_n(op.gpr, regs.size(), regs.begin());
  EmucapControl::Json alignment = {{"cpu","r3000a"}, {"bios_sha256",hex_bytes(firmware.data(),firmware.size())}, {"save_sha256",source.sha}, {"save_bytes",source.bytes},
      {"clock_tick",op.position.tick}, {"pc",op.pc}, {"opcode",op.opcode}, {"next_pc",op.next_pc},
      {"branch_delay",op.branch_delay}, {"hi",op.hi}, {"lo",op.lo}, {"gpr",regs},
      {"load_target",op.load_target}, {"load_value",op.load_value}, {"sr",op.sr}, {"cause",op.cause},
      {"epc",op.epc}, {"preceding_transitions",emucap_psx_transitions().count}};
  if (source.origin.phase != EmucapSnapshot::BoundaryOrigin::Phase::None) {
    alignment["direct_ports"] = psx_direct_ports();
    alignment["content_sha256"] = source.cartridge;
    alignment["content_md5"] = source.md5;
    alignment["source_clock_tick"] = source.origin.tick;
    alignment["source_frame"] = source.origin.frame;
    alignment["source_phase"] = source.origin.phase == EmucapSnapshot::BoundaryOrigin::Phase::Cpu ? "cpu" : "frame";
  }
  restored_first_dispatch = {{"epoch",source.epoch}, {"ordinal",0}, {"alignment",std::move(alignment)}};
}

void remember_ngp_first(const TLCS900H::EmucapNgpInstruction& op) {
  const auto& source = restored_frame_save;
  if (!op.position.valid || op.position.ordinal || source.epoch != g_native_control.Generation()) return;
  std::array<std::array<uint32,4>,4> banks;
  std::array<uint32,4> index;
  for (unsigned b = 0; b < banks.size(); ++b) std::copy_n(op.banks[b], 4, banks[b].begin());
  std::copy_n(op.index, index.size(), index.begin());
  const auto input = MDFN_IEN_NGP::emucap_ngp_frame_state();
  EmucapControl::Json alignment = {{"cpu","tlcs900h"}, {"save_sha256",source.sha}, {"save_bytes",source.bytes},
      {"content_md5",source.md5}, {"content_sha256",source.cartridge}, {"source_frame",source.origin.frame},
      {"source_clock_tick",source.origin.tick}, {"source_phase",source.origin.phase == EmucapSnapshot::BoundaryOrigin::Phase::Cpu ? "cpu" : "frame"},
      {"clock_tick",op.position.tick}, {"pc",op.pc}, {"opcode",op.opcode}, {"sr",op.sr}, {"f_dash",op.f_dash},
      {"banks",banks}, {"index",index}, {"pad",input.pad}, {"input_ram",input.shadow}};
  restored_first_dispatch = {{"epoch",source.epoch}, {"ordinal",0}, {"alignment",std::move(alignment)}};
}

bool md_continuation_matches() {
  if (!md_continuation.held || md_continuation.epoch != g_native_control.Generation() ||
      md_continuation.frame != g_frame) return false;
  const auto p = emucap_md_trace_position();
  return p.valid && p.ordinal == md_continuation.position.ordinal && p.tick == md_continuation.position.tick;
}

bool restore_state_transaction(long id, const std::string& path, bool& output_history,
                               const EmucapControl::Json* declaration = nullptr);
