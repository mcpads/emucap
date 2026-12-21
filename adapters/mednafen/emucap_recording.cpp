#include "emucap_recording.h"
#include "emucap_saturn_sound.h"

#include <algorithm>
#include <cctype>
#include <cstdlib>
#include <cstdio>
#include <cstring>
#include <limits>
#include <sstream>
#include <fstream>

namespace {

std::string digest_hex(const std::array<std::uint8_t,32>& bytes) {
  static const char digits[] = "0123456789abcdef";
  std::string result;
  result.reserve(64);
  for (const auto b : bytes) { result += digits[b >> 4]; result += digits[b & 15]; }
  return result;
}

std::string event_line(
    std::uint64_t sequence,
    const char* event_class,
    const char* contract_sha256,
    std::uint64_t frame,
    std::uint64_t tick,
    const char* domain = "frame", const std::string& payload = "{}") {
  std::ostringstream out;
  out << "{\"sequence\":" << sequence
      << ",\"class\":\"" << event_class << "\",\"contract_sha256\":\""
      << contract_sha256
      << "\",\"clock\":{\"domain\":\"" << domain << "\",\"tick\":" << tick
      << "},\"frame\":" << frame << ",\"payload\":" << payload << "}\n";
  return out.str();
}

bool normalized_event_array(const std::string& line, std::string& normalized) {
  const std::string key = "\"event_classes\"";
  const std::size_t key_pos = line.find(key);
  if (key_pos == std::string::npos ||
      line.find(key, key_pos + key.size()) != std::string::npos) return false;
  const std::size_t colon = line.find(':', key_pos + key.size());
  if (colon == std::string::npos) return false;
  std::size_t begin = colon + 1;
  while (begin < line.size() && std::isspace(static_cast<unsigned char>(line[begin]))) begin++;
  if (begin >= line.size() || line[begin] != '[') return false;

  bool quoted = false;
  bool escaped = false;
  unsigned depth = 0;
  std::size_t end = std::string::npos;
  for (std::size_t pos = begin; pos < line.size(); pos++) {
    const char value = line[pos];
    if (quoted) {
      if (escaped) escaped = false;
      else if (value == '\\') escaped = true;
      else if (value == '"') quoted = false;
      continue;
    }
    if (value == '"') quoted = true;
    else if (value == '[') depth++;
    else if (value == ']') {
      if (depth == 0) return false;
      depth--;
      if (depth == 0) {
        end = pos;
        break;
      }
    }
  }
  if (end == std::string::npos || quoted) return false;

  normalized.clear();
  quoted = false;
  escaped = false;
  for (std::size_t pos = begin; pos <= end; pos++) {
    const char value = line[pos];
    if (quoted) {
      normalized += value;
      if (escaped) escaped = false;
      else if (value == '\\') escaped = true;
      else if (value == '"') quoted = false;
    } else if (value == '"') {
      quoted = true;
      normalized += value;
    } else if (!std::isspace(static_cast<unsigned char>(value))) {
      normalized += value;
    }
  }
  return true;
}

bool parse_event_object(
    const std::string& object,
    const char* id,
    const char* digest) {
  const std::string id_first =
      "{\"id\":\"" + std::string(id) + "\",\"contract_sha256\":\"" + digest + "\"}";
  const std::string digest_first =
      "{\"contract_sha256\":\"" + std::string(digest) + "\",\"id\":\"" + id + "\"}";
  return object == id_first || object == digest_first;
}

}  // namespace

const EmucapTraceContracts EMUCAP_MD_TRACE = {
    "md", "md_cpu_instruction", EMUCAP_MD_INSTRUCTION_CONTRACT, "md_instruction_fence",
    EMUCAP_MD_FENCE_CONTRACT, "md.m68k_clock"};
const EmucapTraceContracts EMUCAP_MD_FETCH_TRACE = {
    "md", "md_cartridge_instruction", "69b27c5c9642da39be33648d814ef6e40e6efef15d8aa6796685c4499cc6483b", "md_cartridge_instruction_fence",
    "0c634464a645e3df3a65082527e363c27ffa6347add6b4b4af30f1cd760e91c7", "md.m68k_clock"};
const EmucapTraceContracts EMUCAP_MD_STREAM_TRACE = {
    "md", "md_stream_instruction", "bec343206b39f3ad79ccc20b7e93d25972b02ac02e280ddecc824c9f53ea80a5", "md_stream_instruction_fence",
    "599c725ade2859a6b0715e2ff4ea77a49ee61cfad4661fa50d8fe682f71c1e3a", "md.m68k_clock"};
const EmucapTraceContracts EMUCAP_MD_SAVE_TRACE = {
    "md", "md_cpu_instruction", EMUCAP_MD_INSTRUCTION_CONTRACT, "md_save_instruction_fence",
    "20dd0bd8969e0ac1e19db35477334d233745afd81fcb239818daba8b0affd0e7", "md.m68k_clock"};
const EmucapTraceContracts EMUCAP_MD_JOINT_TRACE = {
    "md", "md_scheduler_instruction", "9a3310b035d692e01aa81d59077f3811345f80b43d73c063fb84cce8aed8fa2c",
    "md_scheduler_instruction_fence", "461b27e28dbf875bfb18b9f75fc86ea123d2f764f3baedde718ca62cad6fbcaa", "md.scheduler_master_frontier"};
const EmucapTraceContracts EMUCAP_MD_Z80_TRACE = {
    "md", "md_z80_instruction", "1bf13e6bf8eb74c77ab68d7cee26a12c8d192009200df931339c02cc76a7c32e",
    "md_z80_instruction_fence", "cbc6dc0ea3dfc25935ce391a33a0c1a341beec3ddae1fe60fe09705e8a9721e8", "md.z80_tstates"};
const EmucapTraceContracts EMUCAP_PSX_PAD_TRACE = {"psx", "psx_direct_pad_byte", "f706389f0158853f63628ebaa174405c453f321c51e29fda530c48c879b9bcd1",
    "psx_direct_pad_fence", "9190eb78acfff411fd1df20b1875736103bf825c8ea344d81ba791059861874e", "psx.sio_edge"};
const EmucapTraceContracts EMUCAP_PSX_COP0_TRACE = {
    "psx", "psx_cop0_transition", "0b6e793b808ba3d3849f7271503edad2cb0122465f073ed1e2cc22f3f132b84a",
    "psx_cop0_transition_fence", "295acaa35400069a91515cf4d70794360594fbe26cfe00a52e83d87d15ae7914", "psx.cpu_clock"};
const EmucapTraceContracts EMUCAP_PSX_TRACE = {
    "psx", "psx_cpu_instruction", "5c6f16df5856a903905bbaa6e72c10a6f1d054c55275a8f4c779212f9bedf3d0",
    "psx_instruction_fence", "b5c953b97f31156613016f3d29ebd542701c7e0dd1cf8bd7cd8429cc12e20567",
    "psx.cpu_clock"};

const EmucapTraceContracts EMUCAP_PCE_PAD_TRACE = {
    "pce", "pce_pad_read", "caa09b696ca3610944f40459dd7fdfa004211f2c8f560749cd8a1f06d13a29ef",
    "pce_pad_read_fence", "8d66eda2059aaa32f51b2f878a8cf7d8ca9d57ba7fff8c2dd60777a7af64db52", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_PCE_TRACE = {
    "pce", "pce_cpu_instruction", "d21dae6aba9acb8e15f9ac4b8fff3a1bacc4aac0c2703e3308d7252383665520",
    "pce_instruction_fence", "01250da72a092cae9f44f44973c2ff871aa18d48e7787126d8273667bf379abb",
    "pce.master_clock"};

const EmucapTraceContracts EMUCAP_PCE_DIRECT_PROFILE = EMUCAP_PCE_TRACE;
const EmucapTraceContracts EMUCAP_PCE_CARD_PROFILE = EMUCAP_PCE_TRACE;
const EmucapTraceContracts EMUCAP_PCE_CARD_DIRECT_PROFILE = EMUCAP_PCE_TRACE;
const EmucapTraceContracts EMUCAP_PCE_PROGRAM_TRACE = {
    "pce", "pce_hucard_program_instruction", "b2aa8f4d4324563e6b1399af5f2c6398d0e9ea7c85b7ee94f6273480485ef7a0",
    "pce_hucard_program_fence", "539c4ab4a4e2a15315a9c60655989a2364475712e715f9563fb6b0f52d6fea2c", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_PCE_FETCH_TRACE = {
    "pce", "pce_hucard_instruction", "75983e1c8c0b6a6ae5a4a0dccc5fc35375d1f3ccc5cea3540a121806832a5db9",
    "pce_hucard_instruction_fence", "b5874f2bc4096e190529c886a534a2ad30d43b03c2f28cdb681a7b6398b4f203", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_SATURN_TRACE = {
    "ss", "saturn_master_instruction", "8f880b7bce96412c79a1269a51a53ffd1581aa66131ebe0c53606acede74a4b2",
    "saturn_master_instruction_fence", "0f15b0ab8bf149e957a5ee914cd12e4226d1436f4574159c28595354ff868c6d", "saturn.master_sh2_cycle"};

const EmucapTraceContracts EMUCAP_SATURN_PAD_TRACE = {
    "ss","saturn_smpc_pad_event","bbf444310d1165adf14dc88b8dd15e545fdf7cd683e79592907d1123531bb935",
    "saturn_smpc_pad_fence","63d19c4fdb8f2f81e62afea14fc2b859ee3d3c37aab22713f7c254148a4548c7","saturn.smpc_bus_cycle"};
const EmucapTraceContracts EMUCAP_SATURN_PAD_PROFILE = EMUCAP_SATURN_TRACE;
const EmucapTraceContracts EMUCAP_SATURN_OPTICAL_PROFILE = EMUCAP_SATURN_TRACE;
const EmucapTraceContracts EMUCAP_SATURN_SAVE_TRACE = {
  "ss", EMUCAP_SATURN_TRACE.opcode, EMUCAP_SATURN_TRACE.opcode_hash,
  "saturn_master_save_fence", "8a458fc988cca8f5d602d43728ba318de335fe6258b65003cef8ced7d28dcc45", EMUCAP_SATURN_TRACE.domain};

const EmucapTraceContracts EMUCAP_SATURN_SOUND_TRACE = {
  "ss", "saturn_sound_m68k_instruction", "0c82ec24f42e3d08ebb2606df0807a08dd65fdba59184681f7d9e9f05ba1d7b1",
  "saturn_sound_m68k_instruction_fence", "5479d6c4ae66d509147aca71cebb2dc523ae1e3a98a6ce4ceae2cb6d33c79171", "saturn.sound_m68k_cycle"};
const EmucapTraceContracts EMUCAP_SATURN_SCU_TRACE = {"ss","saturn_scu_dma_transfer","a9b9e9c8d679e9973b5391ddc4e73e0e8fdf847f180bc12fa8f3ae0c7582595d","saturn_scu_dma_fence","0ea84ef14def808f3e38d264d4209e98cc888879e6f9fea324ec80f2306155ef","saturn.scu_word_service"};
const EmucapTraceContracts EMUCAP_SATURN_JOINT_TRACE = {"ss","saturn_scheduler_instruction","3438465cd8168fbc42f20d4d6cddb8684454a7d58b1067d085df459848a8f1b5","saturn_scheduler_instruction_fence","a2b1b2afc031badb645c1ecab3cbd213070a8fa07508f14babfec7e6deee3d8d","saturn.dispatch_order"};
const EmucapTraceContracts EMUCAP_SATURN_BUS_TRACE = {"ss","saturn_shared_ram_access","e2133b61a939b28527a1566a7c67575a60db769d5d0534dc441b926efa9859fe","saturn_shared_ram_fence","47683999b8e071c2aefe8eadf09317aa5061749b0e22a862642ecc2d73f269ed","saturn.shared_longword_order"};
const EmucapTraceContracts EMUCAP_SATURN_SLAVE_TRACE = {
    "ss", "saturn_slave_instruction", "7fb5ed05dce0fbc8151939749033d8e07d4437c198288fc9a86c41a5de6ff2fd",
    "saturn_slave_instruction_fence", "edd7e00a08e4c27d2cf2010ea58e2f79663fddc9f9bd8a8be3763451a3aea72b", "saturn.slave_active_cycle"};

const EmucapTraceContracts EMUCAP_PCFX_TRACE = {
    "pcfx", "pcfx_cpu_instruction", "87b189d736438e097437f8d60642d6024e5983ac2a0a61bc3a9151e4886e0194",
    "pcfx_instruction_fence", "a04cf11d28461a28a0e5e8c1901aa8e1823a898d0ab1cdd28f341b3f0e1cad6a", "pcfx.v810_clock"};

const EmucapTraceContracts EMUCAP_PCFX_PAD_TRACE = {
    "pcfx", "pcfx_pad_transfer", "8d82c547103b3f0234fd864749ad6c4e0b91f7e9d8944932bd6846a7fc5b9bb2",
    "pcfx_pad_fence", "bd50eb1d9c32ce152cbb9675644c2c739a55440b5ba3f324c35ea1200a5e0465", "pcfx.pad_transfer_clock"};
const EmucapTraceContracts EMUCAP_PCFX_PROGRAM_TRACE = {
    "pcfx", "pcfx_v810_program_instruction", "04bf1fb6ccede020ff53acf9bc104818805635de008bf973ae74549a5bb8e6e1",
    "pcfx_v810_program_fence", "5931a873bfbf4c4e65b0717ffb6921b62f0543eeb91c8a2e30fe1d8ed4ebd807", EMUCAP_PCFX_TRACE.domain};
const EmucapTraceContracts EMUCAP_PCFX_BLOCK_TRACE = {
    "pcfx", "pcfx_v810_instruction_block", "c46278792ff8ac2d3160ee2b59e579e19ce22c255052b2d6ceffc2adb16a334a",
    EMUCAP_PCFX_TRACE.fence, EMUCAP_PCFX_TRACE.fence_hash, EMUCAP_PCFX_TRACE.domain};
const EmucapTraceContracts EMUCAP_PCFX_PAD_PROFILE = EMUCAP_PCFX_TRACE;
const EmucapTraceContracts EMUCAP_PCFX_OPTICAL_PROFILE = EMUCAP_PCFX_TRACE;
const EmucapTraceContracts EMUCAP_PCFX_SAVE_TRACE = {
    "pcfx", EMUCAP_PCFX_TRACE.opcode, EMUCAP_PCFX_TRACE.opcode_hash,
    "pcfx_v810_save_fence", "12ec58e2daeec26b8dc9c1d1bdefcca51c309bff61d6a51f10d3ca2932fc97ab", EMUCAP_PCFX_TRACE.domain};

const EmucapTraceContracts EMUCAP_NGP_PROGRAM_TRACE = {
    "ngp", "ngp_tlcs_program_instruction", "6ac0d2419ecb77bbc75fe9a5957c0c2b1e2bf844d710292abd13df0ab6bd1717",
    "ngp_tlcs_program_fence", "b8e5c99aa9c6dc53f7df164915f6553790368913d07b20fa0ca419eaae44eb1a", "ngp.scheduler_tick"};
const EmucapTraceContracts EMUCAP_NGP_TRACE = {
    "ngp", "ngp_cpu_instruction", "22ccf1b15220f1ab8f4d81af55698675bc559fc5542efac352ec024ccf4f7f74",
    "ngp_instruction_fence", "6de40a53a3c0d8c5296e0b793671eac1b2d4537796c16a7f810aa36d40391353", "ngp.scheduler_tick"};

const EmucapTraceContracts EMUCAP_NGP_SAVE_TRACE = {
    EMUCAP_NGP_TRACE.system, EMUCAP_NGP_TRACE.opcode, EMUCAP_NGP_TRACE.opcode_hash,
    "ngp_save_instruction_fence", "6b7d95634a3af91c4964ece8621bf3ea525ab3b22831f7c115cf31a21d7981ec", EMUCAP_NGP_TRACE.domain};

const EmucapTraceContracts EMUCAP_NGP_PORT_TRACE = {"ngp","ngp_controller_port_read","b41861a5b4141ab5bfc637609e692d02074e908afe1f3d97ccdf7cbda08cec04","ngp_controller_port_fence","9c0991f3cf17f713f5c14bde7d62d42e93428d5488380693f62fddd81b0235f3","ngp.scheduler_tick"};
const EmucapTraceContracts EMUCAP_NGP_INPUT_TRACE = {
    "ngp", "ngp_input_shadow", "91926bc1b2beec43f37396432629f38ab499782b48141219a4ae3db84b414ada",
    "ngp_input_shadow_fence", "751a0fcd22132916c7e8df210efe20d7d64654e9bb194bbddbe3f978ae930d37", "ngp.scheduler_tick"};
const EmucapTraceContracts EMUCAP_NGP_Z80_TRACE = {
    "ngp", "ngp_z80_instruction", "72bd7b2578ebe3d9d343219e6d353ad402a53325e61fd845f049ab9e0acc951a",
    "ngp_z80_instruction_fence", "1b134c49c577f96d3225a977a70314680c743f40490312d6d7fa47b0d3178123", "ngp.z80_tstates"};

const EmucapTraceContracts EMUCAP_WS_TRACE = {
    "wswan", "wswan_cpu_instruction", "3955d10d4df4459aee5bf654bbaadf6861e1d0230e70427b4fe2de1116927b0b",
    "wswan_instruction_fence", "b068bf11545d2df38b4d9adcecbd0012bd88df47b72489fbccf0f0943a16cc72", "wswan.cpu_cycle"};

const EmucapTraceContracts EMUCAP_PCE_SAVE_TRACE = {
    "pce", EMUCAP_PCE_TRACE.opcode, EMUCAP_PCE_TRACE.opcode_hash, "pce_save_instruction_fence",
    "fa9bd16ede532aba7e5b31c65980d1c8a728b901e97da9b6575595a2973dabc6", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_MD_SERVICE_TRACE = {
    "md", "md_interrupt_accepted", "67e3b296e0c8d583b8f0363d851b5ae0b0a461cf4d65ee3760fdd7946197eb51",
    "md_interrupt_service_fence", "6fe96d8977ba3323da3154e45493bc535d0dbf0bb8270b402262721762c62ae6", "md.m68k_clock"};
const char *const EMUCAP_MD_RTE_CLASS = "md_rte_return";
const char *const EMUCAP_MD_RTE_CONTRACT = "c749cbc8a48531ed122e825b9d4afacc8e37d153c3b7e560f5c2e9cd48059ee7";
const EmucapTraceContracts EMUCAP_PCE_RTI_TRACE = {
    "pce", "pce_rti_return", "7ba25b6ea59899a50eba98d02719ec7091c3db809c1c4fbe385c5692c6ce1eeb",
    "pce_rti_return_fence", "4b2ab8d816c71456ec6b60b1b44745ba4c2c83c82370a235e2ba29978be56cab", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_PCE_IRQ_TRACE = {
    "pce", "pce_accepted_irq", "515504c871345e034b36556dbc43d43425e47ca023d1449d75cef840369be8b5",
    "pce_accepted_irq_fence", "3d06bb2408485ba370344cb345490a435054376d14e9a685b99577001ccf0d70", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_PCE_CONTROLLER_TRACE = {
    "pce", "pce_controller_poll_with_cpu", "b5f2406e3ff43d48434817144bd176ac380d4a5e0218ee0956b0d81fedc55a2d",
    "pce_controller_poll_fence", "fc6fefc6273b603694f7a86a93a5d59a509997fa79899fbf79fa117e80d25603", "pce.master_clock"};
const EmucapTraceContracts EMUCAP_PSX_EXE_PROFILE = EMUCAP_PSX_TRACE;
const EmucapTraceContracts EMUCAP_PSX_SAVE_TRACE = {
    "psx", EMUCAP_PSX_TRACE.opcode, EMUCAP_PSX_TRACE.opcode_hash,
    "psx_save_instruction_fence", "55f3ac62a7a1267170177da173419a080f23fda4bdb1e5fdcee18c0e7aaab197", EMUCAP_PSX_TRACE.domain};
const EmucapTraceContracts EMUCAP_PSX_DIRECT_PROFILE = EMUCAP_PSX_TRACE;
const EmucapTraceContracts EMUCAP_MD_DIRECT_PROFILE = EMUCAP_MD_TRACE;
const EmucapTraceContracts EMUCAP_WS_DMA_TRACE = {"wswan","wswan_sound_dma_transfer","3f287ef33517a9927816f26fea4fab9b71060780d17de0da2216fa46f6a842bb","wswan_sound_dma_transfer_fence","175d69f21ce1b6dbf07f4c8ac6fbfdc534877ec6ea97212aad28f64ba389d4c9","wswan.cpu_cycle"};
const EmucapTraceContracts EMUCAP_MD_FM_TRACE = {
    "md", "md_z80_ym2612_write", "7f5ad5f0f53965d5c81ec2c24957e75acf1023c52ae2411abd75da42f4a0c156",
    "md_z80_ym2612_write_fence", "bbc907250519da82ccc24f6d5e273b7a44dca113a9351bede8c9bac1633282a1", "md.scheduler_master_frontier"};
const EmucapTraceContracts EMUCAP_MD_BUS_TRACE = {
    "md", "md_z80_bus_control", "9c41beb7565feb342195eda94a22922e9db6ea9dd98fec8c2f7ac7140dc361c6",
    "md_z80_bus_control_fence", "377e07f6f878d2d24f32aadb4a539c0ca6595f6d7862f66b1de70ea3ee0655cc", "md.scheduler_master_frontier"};
const EmucapTraceContracts EMUCAP_MD_PAD_TRACE = {
    "md", "md_port0_transaction", "58bf3da5707efc6497915cd3f9d9e1105fa80c749948073493b3d593bcf36390",
    "md_port0_transaction_fence", "ee4aa8d59c91655eb93702419204b3ff1cd69e79f1d6454a8a9aeb68fa2e97a4", "md.io_master_clock"};
const EmucapTraceContracts EMUCAP_WS_KEYPAD_TRACE = {
    "wswan", "wswan_keypad_latch_with_cpu", "0edb82d75640df4b7e72d742f1c0f3174ca0f98b1863baf7a74d8899df675461",
    "wswan_keypad_latch_fence", "1e4ab7d4166210415c511227f1601484553bc6634a547711b92bc888b9f5edd1", "wswan.cpu_cycle"};
const EmucapTraceContracts EMUCAP_WS_CARD_PROFILE = EMUCAP_WS_TRACE;
const EmucapTraceContracts EMUCAP_WS_FETCH_TRACE = {
    "wswan", "wswan_cartridge_instruction", "81f5cc7c7d3fd38807cd2c8bce84bbf9a302c029851473f27cef74df73bc5bf1",
    "wswan_cartridge_instruction_fence", "7dbba205ec6a8c6a051d0ab24e52bce00173b9682cd8d7a828a6ea5c393ff166", "wswan.cpu_cycle"};

const EmucapTraceContracts EMUCAP_WS_STREAM_TRACE = {
    "wswan", "wswan_stream_instruction", "6631e27373b189816b6591f70d63f0b91b61539c9f688a17dc39469eaa829d27", "wswan_stream_instruction_fence",
    "c8cb01dd7cf8d852137b998a0f28d1b615224bf4e00ab9454da08b2188bde5ec", "wswan.cpu_cycle"};
const EmucapTraceContracts EMUCAP_WS_SAVE_TRACE = {
    "wswan", EMUCAP_WS_FETCH_TRACE.opcode, EMUCAP_WS_FETCH_TRACE.opcode_hash,
    "wswan_save_instruction_fence", "81998868b2011e4949aa1e07e647e6d6820939adab408950b2e6d883927c7466", "wswan.cpu_cycle"};

const char* emucap_recording_capability_revision(
    bool reset_release, bool repeatable, const EmucapTraceContracts* trace) {
  if (reset_release && trace == &EMUCAP_PCE_DIRECT_PROFILE) return "6e85feb694786c272a482fde086d19c4300cf0c8c120e94f4839222106d666f2";
  if (reset_release && trace == &EMUCAP_PCE_CARD_DIRECT_PROFILE) return "68f1f180ed2cbc79d86ad6ab711f721bb993b120fa97183bad3c922d577b6264";
  if (trace == &EMUCAP_MD_TRACE) {
    if (!reset_release) return "0996f7c1e2a0b75414901ea6a85ff135a3bfc0b4f306239565f80202abbfdb93";
    return repeatable ? "fa7f16b57883b9a8af044a0b8ddb8db7124d218bf432222bedaaf49accc19a29" : "d87d327fb3698a9b14508758c59c2cb3b17b536bb186ba672a2ef59be11cc314";
  }
  if (trace == &EMUCAP_MD_DIRECT_PROFILE) {
    if (!reset_release) return "6e5c2b7f3fe160e4567174b0857ef5819c1254aa8413b2b54a12173c3183b56c";
    return repeatable ? "4a5e362170622476f2e7ab62adce9e576564d0262fcdca8f7387c8a98ab3006d" : "fd577d03e1bd3ab92526b4886c2e2f632de3e9ff5231a631235ae18de76d6624";
  }
  if (trace == &EMUCAP_PCFX_PAD_PROFILE) return reset_release ? "25d086e1b0c4562a199ed9373d5c3ebd800cd143cd2ef0fb3b26e10ad7cfe16c" : "3f054b8131f5ec6da5f8c3dd97e150e0afe7250223de3161d6d8223ab0b9ded5";
  if (trace == &EMUCAP_PCFX_OPTICAL_PROFILE) return reset_release ? "cf7ddb1b5c6881b503804284e5e7619120bcc0d02281d0ad6895e6e095b5b63f" : "2f73b9ae13442ee48774d6868ce71d216967e34ac72a386b43eae57fc2e9f3c2";
  if (trace == &EMUCAP_SATURN_PAD_PROFILE) return "9d16e33d354d9612afae4f72def3160170c47f4fd9c07fd2915dee4bf421ffa0";
  if (trace == &EMUCAP_SATURN_OPTICAL_PROFILE) return "c0411ec8f83984795c600e90f86f9c7ede3f9045b26deabbb676bdfe311227e0";
  if (trace == &EMUCAP_SATURN_TRACE) return "a4c37c32cd58b1299a445f9e5610c9b1d25b6a8b4652f8e8a70bbce6909433f7";
  if (trace == &EMUCAP_PCFX_TRACE)
    return reset_release ? "4606125dc00c0b8f439307282442ea0b93c4e5d7aa6ed039a39a1b8f85120d73" : "624c3aba7c5d6cc51cbded6f8b0413f31fc3a1c61338c41300c171dbfa285623";
  if (trace == &EMUCAP_NGP_TRACE)
    return reset_release ? "252c33126e92b1c8cc048433383aaeb992e3cc12526edc7989a44d103bda626a" : "d0a8df88bb637649e6dd1afee95b24c45848b041f72d44bc24e8119bc482a2e1";
  if (trace == &EMUCAP_WS_CARD_PROFILE) return reset_release ? "09b710c1ad98ad7ecd60e214b85f1c9764f557d05e92a2e00f6a1286a29c1470" : "318ece40c833b2ff9e58713e6a223593bd561775231bf6af60b66a2fd917e7b0";
  if (trace == &EMUCAP_WS_TRACE)
    return reset_release ? "2dad9c12adb92054b8855e50b9f7326587a96e939c3c45a2474834d77b4d394f" : "e971b725b7f5e8eb98b2458d8e8869730fb023ca9352a549caf4dc4310ac3291";
  if (trace == &EMUCAP_PCE_CARD_PROFILE) return reset_release ? "120df60ad82dd74388529c51da0fc6e17413b391b5d9ec89fb422cddc4023be6" : "f8fc5e2fc890ecfa9f56fe4e233349a6948978e0c52fef5787fd8005f884e3c8";
  if (trace == &EMUCAP_PCE_CARD_DIRECT_PROFILE) return reset_release ? "73d80c0bcaeb002c21235f9e393a143eecab9b4e39aee62d3a09749e57221b70" : "dc21e4e6206601237198bada425b87ba9a275b9c8e849fa806bfa4d5c2fc3169";
  if (trace == &EMUCAP_PCE_DIRECT_PROFILE) return reset_release ? "3503877ca17ccd0d44d2bdfc59dd7dd1818ab02060a9443fec939baf56a6506d" : "6e6044a1a23065147dcb5f912fcfdf8fd49f620711541ae07386837e07672983";
  if (trace == &EMUCAP_PCE_TRACE)
    return reset_release ? "36d599187a8b9e076712e7c5544c93bda83a201782e4046e0ec38e540cdfbb3e" : "3ae48c9c65157ac5a4c98cdc4743890226638e1345a235c610627fbbea5bf221";
  if (trace == &EMUCAP_PSX_EXE_PROFILE && reset_release) return "ccc539608d62a8b13e6e5671b2e53d5c9a40723f10d8ea6159fd6cb1135b1d37";
  if (trace == &EMUCAP_PSX_EXE_PROFILE) trace = &EMUCAP_PSX_DIRECT_PROFILE;
  if (trace == &EMUCAP_PSX_DIRECT_PROFILE && reset_release) return "57c06bfbb7e300febd8ba1547ab7558ef9717825d3e4dcd2a1851acbc71d3d82";
  if (trace == &EMUCAP_PSX_TRACE || trace == &EMUCAP_PSX_DIRECT_PROFILE)
    return reset_release ? "d360d4553ddd5447c3f7f5587b83d123e44a7e88bdbf0b33b118296e9ffbf470" : "b65310485826d3c3882ab2c4d578d8e8278c00bd2abbb26c56af8499aa31267e";
  if (trace) {
    if (!reset_release) return "5372ad2a9853e84df95edc33baa5f33a909a872ab67e3f628a0b61c84a380287";
    return repeatable ? "054e92b6963c5b4c3dd95bdf71c86a41db7bf3f535ce9bc3fe61bf4e5171e79d" : "8111a5e681536b37c915124314cc76a3f99a1a10d04949300373af8387eb8f12";
  }
  if (reset_release && repeatable)
    return EMUCAP_RECORDING_MD_REPEATABLE_CAPABILITY_REVISION;
  return reset_release
      ? EMUCAP_RECORDING_RESET_CAPABILITY_REVISION
      : EMUCAP_RECORDING_CAPABILITY_REVISION;
}

std::string emucap_recording_capability_json(
    bool reset_release,
    const char* repeatability_conditions, const EmucapTraceContracts* trace) {
  const bool repeatable = reset_release && repeatability_conditions
      && repeatability_conditions[0];
  const bool pce_direct = reset_release && (trace == &EMUCAP_PCE_DIRECT_PROFILE || trace == &EMUCAP_PCE_CARD_DIRECT_PROFILE);
  const bool pce_save = reset_release && trace == &EMUCAP_PCE_CARD_DIRECT_PROFILE;
  const bool ngp_save = reset_release && trace == &EMUCAP_NGP_TRACE;
  const bool ws_keys = reset_release && trace == &EMUCAP_WS_CARD_PROFILE;
  const bool fx_pad = trace == &EMUCAP_PCFX_PAD_PROFILE;
  const bool fx_save = fx_pad || trace == &EMUCAP_PCFX_OPTICAL_PROFILE;
  const bool ss_pad = trace == &EMUCAP_SATURN_PAD_PROFILE;
  const bool ss_save = ss_pad || trace == &EMUCAP_SATURN_OPTICAL_PROFILE;
  const bool psx_save = reset_release && trace == &EMUCAP_PSX_EXE_PROFILE;
  const bool md_direct = trace == &EMUCAP_MD_DIRECT_PROFILE;
  const auto revision = emucap_recording_capability_revision(reset_release, repeatable, trace);
  if (trace == &EMUCAP_PSX_EXE_PROFILE) trace = &EMUCAP_PSX_DIRECT_PROFILE;
  if (fx_save) trace = &EMUCAP_PCFX_TRACE;
  if (ss_save) trace = &EMUCAP_SATURN_TRACE;
  if (md_direct) trace = &EMUCAP_MD_TRACE;
  const bool md_save = repeatable && trace == &EMUCAP_MD_TRACE;
  const std::string origins = (ss_save || (fx_save && !reset_release)) ? "[\"next_frame_boundary\",\"external_save_alignment\"]" : (fx_save || md_save || pce_save || ws_keys || ngp_save || psx_save) ? "[\"next_frame_boundary\",\"reset_release\",\"external_save_alignment\"]" : reset_release
      ? "[\"next_frame_boundary\",\"reset_release\"]"
      : "[\"next_frame_boundary\"]";
  std::string result = std::string("{\"revision\":\"") +
      revision +
      "\",\"origins\":" + origins + ",\"units\":[\"frames\"],"
      "\"default_event_classes\":[\"frame_boundary\"],\"event_classes\":[{\"id\":"
      "\"frame_boundary\",\"contract_sha256\":\"" +
      EMUCAP_RECORDING_FRAME_CONTRACT_SHA256 +
      "\",\"clock_domains\":[\"frame\"],\"exact\":true},{\"id\":"
      "\"frame_completed\",\"contract_sha256\":\"" +
      EMUCAP_RECORDING_COMPLETED_CONTRACT_SHA256 +
      "\",\"clock_domains\":[\"frame\"],\"exact\":true,\"stoppable\":true}";
  if (trace) {
    const auto append_class = [&](const char* id, const char* digest, const char* domain) {
      result += ",{\"id\":\"" + std::string(id) + "\",\"contract_sha256\":\"" +
          digest + "\",\"clock_domains\":[\"" + domain + "\"],\"exact\":true}";
    };
    append_class(trace->opcode, trace->opcode_hash, trace->domain);
    append_class(trace->fence, trace->fence_hash, trace->domain);
    if (trace == &EMUCAP_PCFX_TRACE) {
      append_class(EMUCAP_PCFX_BLOCK_TRACE.opcode, EMUCAP_PCFX_BLOCK_TRACE.opcode_hash, trace->domain);
      append_class(EMUCAP_PCFX_PROGRAM_TRACE.opcode, EMUCAP_PCFX_PROGRAM_TRACE.opcode_hash, trace->domain);
      append_class(EMUCAP_PCFX_PROGRAM_TRACE.fence, EMUCAP_PCFX_PROGRAM_TRACE.fence_hash, trace->domain);
    }
    if (trace == &EMUCAP_NGP_TRACE) {
      append_class(EMUCAP_NGP_PROGRAM_TRACE.opcode, EMUCAP_NGP_PROGRAM_TRACE.opcode_hash, trace->domain);
      append_class(EMUCAP_NGP_PROGRAM_TRACE.fence, EMUCAP_NGP_PROGRAM_TRACE.fence_hash, trace->domain);
      if (ngp_save) {
        append_class(EMUCAP_NGP_PORT_TRACE.opcode, EMUCAP_NGP_PORT_TRACE.opcode_hash, EMUCAP_NGP_PORT_TRACE.domain);
        append_class(EMUCAP_NGP_PORT_TRACE.fence, EMUCAP_NGP_PORT_TRACE.fence_hash, EMUCAP_NGP_PORT_TRACE.domain);
      }
      if (ngp_save) append_class(EMUCAP_NGP_SAVE_TRACE.fence, EMUCAP_NGP_SAVE_TRACE.fence_hash, EMUCAP_NGP_SAVE_TRACE.domain);
      append_class(EMUCAP_NGP_INPUT_TRACE.opcode, EMUCAP_NGP_INPUT_TRACE.opcode_hash, EMUCAP_NGP_INPUT_TRACE.domain);
      append_class(EMUCAP_NGP_INPUT_TRACE.fence, EMUCAP_NGP_INPUT_TRACE.fence_hash, EMUCAP_NGP_INPUT_TRACE.domain);
    }
    if (trace == &EMUCAP_PSX_DIRECT_PROFILE && reset_release) {
      if (psx_save) append_class(EMUCAP_PSX_SAVE_TRACE.fence, EMUCAP_PSX_SAVE_TRACE.fence_hash, EMUCAP_PSX_SAVE_TRACE.domain);
      append_class(EMUCAP_PSX_PAD_TRACE.opcode, EMUCAP_PSX_PAD_TRACE.opcode_hash, EMUCAP_PSX_PAD_TRACE.domain);
      append_class(EMUCAP_PSX_PAD_TRACE.fence, EMUCAP_PSX_PAD_TRACE.fence_hash, EMUCAP_PSX_PAD_TRACE.domain);
    }
    if (trace == &EMUCAP_PSX_TRACE || trace == &EMUCAP_PSX_DIRECT_PROFILE) {
      append_class(EMUCAP_PSX_COP0_TRACE.opcode, EMUCAP_PSX_COP0_TRACE.opcode_hash, EMUCAP_PSX_COP0_TRACE.domain);
      append_class(EMUCAP_PSX_COP0_TRACE.fence, EMUCAP_PSX_COP0_TRACE.fence_hash, EMUCAP_PSX_COP0_TRACE.domain);
    }
    if (pce_direct) {
      append_class(EMUCAP_PCE_CONTROLLER_TRACE.opcode, EMUCAP_PCE_CONTROLLER_TRACE.opcode_hash, EMUCAP_PCE_CONTROLLER_TRACE.domain);
      append_class(EMUCAP_PCE_CONTROLLER_TRACE.fence, EMUCAP_PCE_CONTROLLER_TRACE.fence_hash, EMUCAP_PCE_CONTROLLER_TRACE.domain);
    }
    if (md_direct) {
      append_class(EMUCAP_MD_PAD_TRACE.opcode, EMUCAP_MD_PAD_TRACE.opcode_hash, EMUCAP_MD_PAD_TRACE.domain);
      append_class(EMUCAP_MD_PAD_TRACE.fence, EMUCAP_MD_PAD_TRACE.fence_hash, EMUCAP_MD_PAD_TRACE.domain);
    }
    if (pce_save) append_class(EMUCAP_PCE_SAVE_TRACE.fence, EMUCAP_PCE_SAVE_TRACE.fence_hash, EMUCAP_PCE_SAVE_TRACE.domain);
    if (md_save) append_class(EMUCAP_MD_SAVE_TRACE.fence, EMUCAP_MD_SAVE_TRACE.fence_hash, EMUCAP_MD_SAVE_TRACE.domain);
    if (ws_keys) {
      append_class(EMUCAP_WS_SAVE_TRACE.fence, EMUCAP_WS_SAVE_TRACE.fence_hash, EMUCAP_WS_SAVE_TRACE.domain);
      append_class(EMUCAP_WS_KEYPAD_TRACE.opcode, EMUCAP_WS_KEYPAD_TRACE.opcode_hash, EMUCAP_WS_KEYPAD_TRACE.domain);
      append_class(EMUCAP_WS_KEYPAD_TRACE.fence, EMUCAP_WS_KEYPAD_TRACE.fence_hash, EMUCAP_WS_KEYPAD_TRACE.domain);
    }
    if (trace == &EMUCAP_WS_CARD_PROFILE) {
      append_class(EMUCAP_WS_DMA_TRACE.opcode, EMUCAP_WS_DMA_TRACE.opcode_hash, EMUCAP_WS_DMA_TRACE.domain);
      append_class(EMUCAP_WS_DMA_TRACE.fence, EMUCAP_WS_DMA_TRACE.fence_hash, EMUCAP_WS_DMA_TRACE.domain);
      append_class(EMUCAP_WS_FETCH_TRACE.opcode, EMUCAP_WS_FETCH_TRACE.opcode_hash, EMUCAP_WS_FETCH_TRACE.domain);
      append_class(EMUCAP_WS_STREAM_TRACE.opcode, EMUCAP_WS_STREAM_TRACE.opcode_hash, EMUCAP_WS_STREAM_TRACE.domain);
      append_class(EMUCAP_WS_STREAM_TRACE.fence, EMUCAP_WS_STREAM_TRACE.fence_hash, EMUCAP_WS_STREAM_TRACE.domain);
      append_class(EMUCAP_WS_FETCH_TRACE.fence, EMUCAP_WS_FETCH_TRACE.fence_hash, EMUCAP_WS_FETCH_TRACE.domain);
    }
    if (trace == &EMUCAP_PCE_CARD_PROFILE || trace == &EMUCAP_PCE_CARD_DIRECT_PROFILE) {
      append_class(EMUCAP_PCE_RTI_TRACE.opcode, EMUCAP_PCE_RTI_TRACE.opcode_hash, EMUCAP_PCE_RTI_TRACE.domain);
      append_class(EMUCAP_PCE_RTI_TRACE.fence, EMUCAP_PCE_RTI_TRACE.fence_hash, EMUCAP_PCE_RTI_TRACE.domain);
      append_class(EMUCAP_PCE_IRQ_TRACE.opcode, EMUCAP_PCE_IRQ_TRACE.opcode_hash, EMUCAP_PCE_IRQ_TRACE.domain);
      append_class(EMUCAP_PCE_IRQ_TRACE.fence, EMUCAP_PCE_IRQ_TRACE.fence_hash, EMUCAP_PCE_IRQ_TRACE.domain);
      append_class(EMUCAP_PCE_FETCH_TRACE.opcode, EMUCAP_PCE_FETCH_TRACE.opcode_hash, EMUCAP_PCE_FETCH_TRACE.domain);
      append_class(EMUCAP_PCE_PROGRAM_TRACE.opcode, EMUCAP_PCE_PROGRAM_TRACE.opcode_hash, EMUCAP_PCE_PROGRAM_TRACE.domain);
      append_class(EMUCAP_PCE_FETCH_TRACE.fence, EMUCAP_PCE_FETCH_TRACE.fence_hash, EMUCAP_PCE_FETCH_TRACE.domain);
      append_class(EMUCAP_PCE_PROGRAM_TRACE.fence, EMUCAP_PCE_PROGRAM_TRACE.fence_hash, EMUCAP_PCE_PROGRAM_TRACE.domain);
    }
    if (trace == &EMUCAP_PCE_DIRECT_PROFILE || trace == &EMUCAP_PCE_CARD_DIRECT_PROFILE) {
      append_class(EMUCAP_PCE_PAD_TRACE.opcode, EMUCAP_PCE_PAD_TRACE.opcode_hash, EMUCAP_PCE_PAD_TRACE.domain);
      append_class(EMUCAP_PCE_PAD_TRACE.fence, EMUCAP_PCE_PAD_TRACE.fence_hash, EMUCAP_PCE_PAD_TRACE.domain);
    }
    if (trace == &EMUCAP_MD_TRACE) {
      append_class(EMUCAP_MD_SERVICE_TRACE.opcode, EMUCAP_MD_SERVICE_TRACE.opcode_hash, EMUCAP_MD_SERVICE_TRACE.domain);
      append_class(EMUCAP_MD_RTE_CLASS, EMUCAP_MD_RTE_CONTRACT, EMUCAP_MD_SERVICE_TRACE.domain);
      append_class(EMUCAP_MD_SERVICE_TRACE.fence, EMUCAP_MD_SERVICE_TRACE.fence_hash, EMUCAP_MD_SERVICE_TRACE.domain);
      append_class(EMUCAP_MD_FETCH_TRACE.opcode, EMUCAP_MD_FETCH_TRACE.opcode_hash, EMUCAP_MD_FETCH_TRACE.domain);
      append_class(EMUCAP_MD_STREAM_TRACE.opcode, EMUCAP_MD_STREAM_TRACE.opcode_hash, EMUCAP_MD_STREAM_TRACE.domain);
      append_class(EMUCAP_MD_STREAM_TRACE.fence, EMUCAP_MD_STREAM_TRACE.fence_hash, EMUCAP_MD_STREAM_TRACE.domain);
      append_class(EMUCAP_MD_FETCH_TRACE.fence, EMUCAP_MD_FETCH_TRACE.fence_hash, EMUCAP_MD_FETCH_TRACE.domain);
      append_class(EMUCAP_MD_FM_TRACE.opcode, EMUCAP_MD_FM_TRACE.opcode_hash, EMUCAP_MD_FM_TRACE.domain);
      append_class(EMUCAP_MD_FM_TRACE.fence, EMUCAP_MD_FM_TRACE.fence_hash, EMUCAP_MD_FM_TRACE.domain);
      append_class(EMUCAP_MD_BUS_TRACE.opcode, EMUCAP_MD_BUS_TRACE.opcode_hash, EMUCAP_MD_BUS_TRACE.domain);
      append_class(EMUCAP_MD_BUS_TRACE.fence, EMUCAP_MD_BUS_TRACE.fence_hash, EMUCAP_MD_BUS_TRACE.domain);
      append_class(EMUCAP_MD_JOINT_TRACE.opcode, EMUCAP_MD_JOINT_TRACE.opcode_hash, EMUCAP_MD_JOINT_TRACE.domain);
      append_class(EMUCAP_MD_JOINT_TRACE.fence, EMUCAP_MD_JOINT_TRACE.fence_hash, EMUCAP_MD_JOINT_TRACE.domain);
    }
    if (fx_pad) {
      append_class(EMUCAP_PCFX_PAD_TRACE.opcode, EMUCAP_PCFX_PAD_TRACE.opcode_hash, EMUCAP_PCFX_PAD_TRACE.domain);
      append_class(EMUCAP_PCFX_PAD_TRACE.fence, EMUCAP_PCFX_PAD_TRACE.fence_hash, EMUCAP_PCFX_PAD_TRACE.domain);
    }
    if (fx_save) append_class(EMUCAP_PCFX_SAVE_TRACE.fence, EMUCAP_PCFX_SAVE_TRACE.fence_hash, EMUCAP_PCFX_SAVE_TRACE.domain);
    if (trace == &EMUCAP_SATURN_TRACE) {
      for (const auto* c : {&EMUCAP_SATURN_JOINT_TRACE, &EMUCAP_SATURN_BUS_TRACE, &EMUCAP_SATURN_SCU_TRACE, &EMUCAP_SATURN_SOUND_TRACE}) {
        append_class(c->opcode, c->opcode_hash, c->domain);
        append_class(c->fence, c->fence_hash, c->domain);
      }
      if (ss_pad) {
        append_class(EMUCAP_SATURN_PAD_TRACE.opcode, EMUCAP_SATURN_PAD_TRACE.opcode_hash, EMUCAP_SATURN_PAD_TRACE.domain);
        append_class(EMUCAP_SATURN_PAD_TRACE.fence, EMUCAP_SATURN_PAD_TRACE.fence_hash, EMUCAP_SATURN_PAD_TRACE.domain);
      }
      if (ss_save) append_class(EMUCAP_SATURN_SAVE_TRACE.fence, EMUCAP_SATURN_SAVE_TRACE.fence_hash, EMUCAP_SATURN_SAVE_TRACE.domain);
      append_class(EMUCAP_SATURN_SLAVE_TRACE.opcode, EMUCAP_SATURN_SLAVE_TRACE.opcode_hash, EMUCAP_SATURN_SLAVE_TRACE.domain);
      append_class(EMUCAP_SATURN_SLAVE_TRACE.fence, EMUCAP_SATURN_SLAVE_TRACE.fence_hash, EMUCAP_SATURN_SLAVE_TRACE.domain);
    }
    if (trace == &EMUCAP_MD_TRACE || trace == &EMUCAP_NGP_TRACE) {
      const auto& sound = trace == &EMUCAP_MD_TRACE ? EMUCAP_MD_Z80_TRACE : EMUCAP_NGP_Z80_TRACE;
      append_class(sound.opcode, sound.opcode_hash, sound.domain);
      append_class(sound.fence, sound.fence_hash, sound.domain);
    }
  }
  result += "]";
  if (trace) result += ",\"event_order\":\"guest_emission\"";
  result += ","
      "\"input_movie\":{\"format\":\"" + std::string(EMUCAP_RECORDING_INPUT_MOVIE_FORMAT) +
      "\",\"port\":0,\"max_frames\":300,\"max_bytes\":1048576,"
      "\"max_buttons_per_frame\":32}";
  if (pce_direct) {
    result += ",\"poll_replay\":\"pce_port0_poll_replay_v1\",\"poll_replay_origins\":[\"reset_release\",\"next_frame_boundary\"";
    if (pce_save) result += ",\"external_save_alignment\"";
    result += "]";
  }
  if (reset_release && trace == &EMUCAP_PSX_DIRECT_PROFILE) {
    result += R"(,"poll_replay":"psx_direct_pad_replay_v1","poll_replay_origins":["reset_release","next_frame_boundary")";
    if (psx_save) result += R"(,"external_save_alignment")";
    result += "]";
  }
  if (ngp_save) result += R"(,"poll_replay":"ngp_controller_port_replay_v1","poll_replay_origins":["next_frame_boundary","external_save_alignment"])";
  if (fx_pad) result += R"(,"poll_replay":"pcfx_pad0_transfer_replay_v1","poll_replay_origins":["next_frame_boundary","external_save_alignment"])";
  if (ss_pad) result += R"(,"poll_replay":"saturn_intback_pad0_replay_v1","poll_replay_origins":["next_frame_boundary","external_save_alignment"])";
  if (ws_keys) result += ",\"poll_replay\":\"wswan_keypad_latch_replay_v1\",\"poll_replay_origins\":[\"reset_release\",\"next_frame_boundary\",\"external_save_alignment\"]";
  if (md_direct) result += ",\"poll_replay\":\"md_port0_poll_replay_v1\",\"poll_replay_origins\":[\"external_save_alignment\",\"next_frame_boundary\"]";
  if (repeatable) {
    result += ",\"repeatability\":{\"profile\":\"" +
        std::string(EMUCAP_RECORDING_MD_REPEATABLE_PROFILE) +
        "\",\"conditions_sha256\":\"" + repeatability_conditions +
        "\",\"origins\":" + (md_save ? "[\"reset_release\",\"external_save_alignment\"]" : "[\"reset_release\"]") + ",\"requires_input_movie\":true}";
  }
  result += ",\"limits\":{"
      "\"max_frames\":300,\"max_events\":" + std::to_string(emucap_recording_event_bound(psx_save ? &EMUCAP_PSX_EXE_PROFILE : ss_pad ? &EMUCAP_SATURN_PAD_PROFILE : trace))
      + ",\"max_bytes\":" + std::to_string(emucap_recording_byte_bound(psx_save ? &EMUCAP_PSX_EXE_PROFILE : trace)) + ","
      "\"max_line_bytes\":65536,\"max_host_ms\":30000,"
      "\"progress_interval_ms\":250}}";
  return result;
}

bool emucap_recording_exact_event_classes(
    const std::string& line,
    bool& include_frame_completed, const EmucapTraceContracts** selection,
    const EmucapTraceContracts* available) {
  if (available == &EMUCAP_NGP_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_NGP_PROGRAM_TRACE) && *selection)
    return include_frame_completed;
  if (available == &EMUCAP_PCFX_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_PCFX_PROGRAM_TRACE) && *selection)
    return include_frame_completed;
  if (available == &EMUCAP_PCFX_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_PCFX_BLOCK_TRACE) && *selection)
    return include_frame_completed;
  if (available == &EMUCAP_WS_CARD_PROFILE) {
    if (selection && emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_WS_FETCH_TRACE) && *selection) return true;
    if (selection && emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_WS_STREAM_TRACE) && *selection) return true;
    available = &EMUCAP_WS_TRACE;
  }
  if (available == &EMUCAP_PCE_CARD_PROFILE || available == &EMUCAP_PCE_CARD_DIRECT_PROFILE) {
    if (selection && emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_PCE_FETCH_TRACE) && *selection) return true;
    if (selection && emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_PCE_PROGRAM_TRACE) && *selection) return true;
    available = available == &EMUCAP_PCE_CARD_PROFILE ? &EMUCAP_PCE_TRACE : &EMUCAP_PCE_DIRECT_PROFILE;
  }
  if (available == &EMUCAP_PCE_DIRECT_PROFILE) {
    if (selection && emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_PCE_PAD_TRACE) && *selection) return true;
    return emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_PCE_TRACE);
  }
  if (available == &EMUCAP_MD_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_MD_FETCH_TRACE) && *selection) return true;
  if (available == &EMUCAP_MD_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_MD_STREAM_TRACE) && *selection) return true;
  if (available == &EMUCAP_MD_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_MD_JOINT_TRACE) && *selection)
    return true;
  if (available == &EMUCAP_SATURN_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_SATURN_JOINT_TRACE) && *selection)
    return true;
  if (available == &EMUCAP_SATURN_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_SATURN_SOUND_TRACE) && *selection)
    return include_frame_completed;
  if (available == &EMUCAP_SATURN_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_SATURN_SLAVE_TRACE) && *selection)
    return true;
  if (available == &EMUCAP_MD_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_MD_Z80_TRACE) && *selection)
    return true;
  if (available == &EMUCAP_NGP_TRACE && selection &&
      emucap_recording_exact_event_classes(line, include_frame_completed, selection, &EMUCAP_NGP_Z80_TRACE) && *selection)
    return true;
  std::string normalized;
  if (!normalized_event_array(line, normalized) || normalized.size() < 4) return false;
  const std::string contents = normalized.substr(1, normalized.size() - 2);
  std::vector<std::string> objects;
  unsigned depth = 0;
  std::size_t begin = 0;
  for (std::size_t pos = 0; pos < contents.size(); pos++) {
    if (contents[pos] == '{') {
      if (depth++ == 0) begin = pos;
    } else if (contents[pos] == '}') {
      if (depth == 0) return false;
      if (--depth == 0) objects.push_back(contents.substr(begin, pos - begin + 1));
    } else if (depth == 0 && contents[pos] != ',') {
      return false;
    }
  }
  if (depth != 0 || objects.empty() || objects.size() > 4) return false;

  bool boundary = false, instruction = false, fence = false;
  include_frame_completed = false;
  for (const std::string& object : objects) {
    if (parse_event_object(
            object, "frame_boundary", EMUCAP_RECORDING_FRAME_CONTRACT_SHA256)) {
      if (boundary) return false;
      boundary = true;
    } else if (parse_event_object(
                   object, "frame_completed",
                   EMUCAP_RECORDING_COMPLETED_CONTRACT_SHA256)) {
      if (include_frame_completed) return false;
      include_frame_completed = true;
    } else if (selection && available && parse_event_object(object, available->opcode, available->opcode_hash)) {
      if (instruction) return false;
      instruction = true;
    } else if (selection && available && parse_event_object(object, available->fence, available->fence_hash)) {
      if (fence) return false;
      fence = true;
    } else {
      return false;
    }
  }
  if (selection) *selection = instruction && fence ? available : nullptr;
  return boundary && instruction == fence;
}

bool emucap_parse_recording_input_movie(
    const std::string& text,
    std::uint64_t frames,
    const EmucapRecordingButtonLookup& lookup,
    std::vector<std::uint16_t>& masks,
    std::string& error) {
  if (!lookup || frames < 1 || text.empty() || text.back() != '\n') {
    error = "input_movie parser arguments are invalid";
    return false;
  }
  masks.clear();
  masks.reserve(static_cast<std::size_t>(frames));
  std::size_t cursor = 0;
  for (std::uint64_t expected = 0; expected < frames; expected++) {
    const std::size_t newline = text.find('\n', cursor);
    if (newline == std::string::npos) {
      error = "input_movie frame count mismatch";
      return false;
    }
    const std::string row = text.substr(cursor, newline - cursor);
    const std::string prefix = std::to_string(expected) + ":";
    if (row.compare(0, prefix.size(), prefix) != 0) {
      error = "input_movie offsets must be dense from zero";
      return false;
    }
    const std::string names = row.substr(prefix.size());
    std::uint16_t mask = 0;
    std::string previous;
    std::size_t button_count = 0;
    std::size_t begin = 0;
    while (begin < names.size()) {
      const std::size_t comma = names.find(',', begin);
      const std::size_t end = comma == std::string::npos ? names.size() : comma;
      const std::string button = names.substr(begin, end - begin);
      if (button.empty() || (!previous.empty() && button <= previous)) {
        error = "input_movie buttons are not canonical";
        return false;
      }
      for (const unsigned char value : button) {
        if (!((value >= 'a' && value <= 'z') || (value >= '0' && value <= '9')
              || value == '_' || value == '+' || value == '-')) {
          error = "input_movie buttons are not canonical";
          return false;
        }
      }
      std::uint16_t bit = 0;
      if (!lookup(button, bit) || bit == 0) {
        error = "input_movie contains an unsupported button: " + button;
        return false;
      }
      if ((mask & bit) != 0) {
        error = "input_movie contains aliases for the same button";
        return false;
      }
      mask = static_cast<std::uint16_t>(mask | bit);
      previous = button;
      if (++button_count > 32) {
        error = "input_movie button count exceeds the advertised limit";
        return false;
      }
      if (comma == std::string::npos) break;
      begin = comma + 1;
      if (begin == names.size()) {
        error = "input_movie buttons are not canonical";
        return false;
      }
    }
    masks.push_back(mask);
    cursor = newline + 1;
  }
  if (cursor != text.size()) {
    error = "input_movie frame count mismatch";
    return false;
  }
  return true;
}

EmucapRecording::EmucapRecording(
    const EmucapRecordingRequest& request,
    std::uint64_t current_boundary,
    std::uint64_t now_ms,
    std::unique_ptr<EmucapRecordingSink> sink,
    EmucapRecordingInputHandler input_handler)
    : request_(request),
      sink_(std::move(sink)),
      input_handler_(input_handler),
      started_ms_(now_ms),
      last_progress_ms_(now_ms),
      last_boundary_(current_boundary),
      f_start_(current_boundary),
      f_end_(current_boundary),
      final_frame_(current_boundary) {}

EmucapRecording::~EmucapRecording() { close_sink(); }

bool EmucapRecording::close_sink() {
  if (sink_released_) return true;
  if (sink_close_attempted_) return false;
  sink_close_attempted_ = true;
  std::string error;
  if (!sink_ || !sink_->close(error)) {
    status_ = "failed";
    operation_outcome_ = "failed";
    execution_outcome_ = "adapter_error";
    integrity_ = "unverifiable";
    reason_ = "sink_close_failed: " + error;
    return false;
  }
  sink_released_ = true;
  return true;
}

EmucapRecordingEffect EmucapRecording::terminal(
    const char* status,
    const char* operation,
    const char* execution,
    const char* integrity,
    std::uint64_t boundary,
    const std::string& reason,
    const char* final_execution_state) {
  active_ = false;
  status_ = status;
  operation_outcome_ = operation;
  execution_outcome_ = execution;
  integrity_ = integrity;
  final_frame_ = boundary;
  reason_ = reason;
  final_execution_state_ = final_execution_state;
  std::string input_error;
  if (!release_input(input_error)) {
    status_ = "failed";
    operation_outcome_ = "failed";
    execution_outcome_ = "adapter_error";
    integrity_ = "unverifiable";
    reason_ = reason_.empty()
        ? "input_release_failed: " + input_error
        : reason_ + "; input_release_failed: " + input_error;
  }
  close_sink();
  return EmucapRecordingEffect::terminal;
}

bool EmucapRecording::release_input(std::string& error) {
  if (!input_acquired_ || input_released_) return true;
  if (!input_handler_ || !input_handler_(false, 0, error)) return false;
  input_released_ = true;
  return true;
}

EmucapRecordingEffect EmucapRecording::apply_movie_frame(
    std::uint64_t offset,
    std::uint64_t boundary) {
  if (request_.input_masks.empty()) return EmucapRecordingEffect::none;
  if (offset >= request_.input_masks.size() || !input_handler_) {
    return terminal(
        "failed", "failed", "adapter_error", "unverifiable", boundary,
        "input_movie_state_unavailable", "frozen");
  }
  std::string error;
  if (!input_handler_(true, request_.input_masks[static_cast<std::size_t>(offset)], error)) {
    return terminal(
        "failed", "failed", "adapter_error", "unverifiable", boundary,
        "input_apply_failed: " + error, "frozen");
  }
  input_acquired_ = true;
  input_released_ = false;
  return EmucapRecordingEffect::none;
}

EmucapRecordingEffect EmucapRecording::write_event(
    const char* event_class,
    const char* contract_sha256,
    std::uint64_t frame,
    std::uint64_t tick) {
  const bool is_boundary = std::strcmp(event_class, "frame_boundary") == 0;
  const std::uint64_t expected = f_start_ +
      (is_boundary ? boundary_records_ : completed_records_);
  if (frame != expected) {
    return terminal(
        "failed", "failed", "adapter_error", "unverifiable", tick,
        is_boundary ? "frame_boundary_gap_or_regression"
                    : "frame_completed_gap_or_regression",
        "frozen");
  }
  const std::string line = event_line(events_, event_class, contract_sha256, frame, tick);
  if (!write_line(line)) return fail_stream(tick);
  if (is_boundary) {
    ++boundary_records_;
    last_boundary_ = frame;
  } else {
    ++completed_records_;
  }
  return EmucapRecordingEffect::none;
}

// All terminal cleanup is performed at a real frame park. Mid-instruction
// failures latch the first error and suppress further sink writes until then.
bool EmucapRecording::write_line(const std::string& line) {
  if (!stream_error_.empty()) return false;
  if (line.size() > request_.limits.max_line_bytes) {
    stream_error_ = "event_line_limit_exceeded";
  } else if (events_ >= request_.limits.max_events) {
    ++dropped_;
    stream_error_ = "event_limit_exceeded";
  } else if (line.size() > request_.limits.max_bytes ||
             physical_bytes_ > request_.limits.max_bytes - line.size()) {
    ++dropped_;
    stream_error_ = "byte_limit_exceeded";
  } else {
    std::string error;
    const std::int64_t sent = sink_->write(line.data(), line.size(), error);
    if (sent == static_cast<std::int64_t>(line.size())) {
      ++events_;
      bytes_ += line.size();
      physical_bytes_ += line.size();
      return true;
    }
    if (sent > 0) {
      physical_bytes_ += static_cast<std::uint64_t>(sent);
      truncated_ = true;
    }
    stream_error_ = "sink_write_failed: " + error;
  }
  return false;
}

EmucapRecordingEffect EmucapRecording::fail_stream(std::uint64_t boundary) {
  return terminal("failed", "failed", dropped_ ? "loss_detected" : "adapter_error",
                  dropped_ ? "lossy" : "unverifiable", boundary, stream_error_, "frozen");
}

bool EmucapRecording::write_fence(const EmucapTracePosition* position,
                                  std::uint64_t epoch, bool closing, const EmucapMdZ80Status* z80, const MDFN_IEN_NGP::EmucapNgpZ80Status* ngp,
    const MDFN_IEN_SS::EmucapSaturnSlaveStatus* slave, const EmucapMdSchedulerPosition* joint, const EmucapCartridgeFetchFence* fetch) {
  if (!position || !position->valid || (closing &&
      (epoch != epoch_ || position->ordinal != next_ordinal_)) ||
      (!closing && request_.reset_release && position->ordinal != 0)) {
    stream_error_ = std::string(request_.trace->system) + "_dispatch_fence_mismatch";
    return false;
  }
  epoch_ = epoch;
  next_ordinal_ = position->ordinal;
  std::string payload = "{\"ordinal\":" + std::to_string(position->ordinal) +
      ",\"epoch\":" + std::to_string(epoch) + ",\"closing\":" +
      (closing ? "true" : "false");
  if (request_.matches_first_after_load || request_.trace == &EMUCAP_MD_SAVE_TRACE || request_.trace == &EMUCAP_PCE_SAVE_TRACE) {
    if (!(request_.matches_save_boundary || request_.matches_pce_save || request_.matches_first_after_load) || (!closing && position->ordinal != 0) || (closing && !dispatches_)) {
      stream_error_ = "missing first native dispatch after state restoration";
      return false;
    }
    payload += ",\"save_sha256\":\"" + request_.save_sha256 + "\",\"save_bytes\":" + std::to_string(request_.save_bytes)
            + ((request_.trace == &EMUCAP_PCFX_SAVE_TRACE || request_.trace == &EMUCAP_SATURN_SAVE_TRACE) ? ",\"disc_game_md5\":\"" : ",\"content_md5\":\"") + request_.content_md5
            + ((request_.trace == &EMUCAP_PCFX_SAVE_TRACE || request_.trace == &EMUCAP_SATURN_SAVE_TRACE) ? "\",\"media_graph_sha256\":\"" : "\",\"content_sha256\":\"") + request_.content_sha256 + "\"";
    if (request_.trace == &EMUCAP_PCFX_SAVE_TRACE || request_.trace == &EMUCAP_SATURN_SAVE_TRACE) payload += ",\"bios_sha256\":\"" + request_.ss_bios_sha256 + "\"";
  }
  if (request_.trace == &EMUCAP_PSX_SAVE_TRACE) {
    payload += ",\"bios_sha256\":\"" + request_.psx_bios_sha256 +
        "\",\"preceding_transitions\":" + std::to_string(request_.psx_preceding_transitions);
  }
  if (request_.trace == &EMUCAP_NGP_SAVE_TRACE) {
    payload += ",\"first_pad\":" + std::to_string(request_.ngp_first_pad) +
               ",\"first_input_ram\":" + std::to_string(request_.ngp_first_input_ram);
  }
  if (request_.trace == &EMUCAP_MD_STREAM_TRACE || request_.trace == &EMUCAP_MD_FETCH_TRACE || request_.trace == &EMUCAP_PCE_PROGRAM_TRACE || request_.trace == &EMUCAP_PCE_FETCH_TRACE || emucap_ws_fetch_profile(request_.trace)) {
    if (!fetch || !fetch->image_bytes || fetch->rows != dispatches_) {
      stream_error_ = "invalid native cartridge fetch fence"; return false;
    }
    if (request_.trace == &EMUCAP_MD_STREAM_TRACE || request_.trace == &EMUCAP_PCE_PROGRAM_TRACE || request_.trace == &EMUCAP_WS_STREAM_TRACE) payload += ",\"stream_reads\":" + std::to_string(fetch->stream_reads);
    payload += ",\"fetch_rows\":" + std::to_string(fetch->rows)
        + ",\"native_fetch_sha256\":\"" + digest_hex(fetch->digest) + "\""
        + ",\"image_bytes\":" + std::to_string(fetch->image_bytes)
        + ",\"image_sha256\":\"" + digest_hex(fetch->image_digest) + "\"";
  }
  if (request_.saturn_shared) {
    const auto master = MDFN_IEN_SS::emucap_ss_master_position();
    const auto slave_pos = MDFN_IEN_SS::emucap_ss_slave_status().position;
    if (!master.valid || !slave_pos.valid || master.ordinal > UINT64_MAX - slave_pos.ordinal ||
        position->ordinal != master.ordinal + slave_pos.ordinal) {
      stream_error_ = "inconsistent SH-2 dispatch counters";
      return false;
    }
    if (!closing) { saturn_first_owner[0] = master.ordinal; saturn_first_owner[1] = slave_pos.ordinal; }
    payload += ",\"master_ordinal\":" + std::to_string(master.ordinal) +
        ",\"master_tick\":" + std::to_string(master.tick) +
        ",\"slave_ordinal\":" + std::to_string(slave_pos.ordinal) +
        ",\"slave_tick\":" + std::to_string(slave_pos.tick);
  }
  if (request_.trace == &EMUCAP_NGP_PROGRAM_TRACE) {
    if (!request_.ngp_program_position) { stream_error_ = "missing TLCS program fence"; return false; }
    const auto f = request_.ngp_program_position();
    if (f.rows != dispatches_) { stream_error_ = "TLCS program count differs"; return false; }
    payload += ",\"program_rows\":" + std::to_string(f.rows) + ",\"program_byte_count\":" + std::to_string(f.bytes)
            + ",\"native_program_sha256\":\"" + digest_hex(f.digest) + "\"";
  }
  if (request_.trace == &EMUCAP_PCFX_PROGRAM_TRACE) {
    if (!request_.pcfx_program_position) { stream_error_ = "missing V810 program fence"; return false; }
    const auto native = request_.pcfx_program_position();
    if (native.rows != dispatches_) { stream_error_ = "V810 program count differs"; return false; }
    payload += ",\"program_rows\":" + std::to_string(native.rows)
            + ",\"program_halfwords\":" + std::to_string(native.halfwords)
            + ",\"native_program_sha256\":\"" + digest_hex(native.digest) + "\"";
  }
  if (request_.trace == &EMUCAP_MD_JOINT_TRACE) {
    if (!joint) { stream_error_ = "missing native MD scheduler fence"; return false; }
    payload += ",\"m68k_ordinal\":" + std::to_string(joint->m68k.ordinal)
        + ",\"m68k_tick\":" + std::to_string(joint->m68k.tick)
        + ",\"z80_ordinal\":" + std::to_string(joint->z80.position.ordinal)
        + ",\"z80_tick\":" + std::to_string(joint->z80.position.tick);
    z80 = &joint->z80;
  }
  if (request_.trace == &EMUCAP_MD_Z80_TRACE || request_.trace == &EMUCAP_MD_JOINT_TRACE) {
    if (!z80) { stream_error_ = "missing native MD Z80 fence"; return false; }
    payload += ",\"halt_refreshes\":" + std::to_string(z80->halt_refreshes)
        + ",\"irq_entries\":" + std::to_string(z80->irq_entries)
        + ",\"reset_asserted\":" + (z80->reset_asserted ? "true" : "false")
        + ",\"bus_requested\":" + (z80->bus_requested ? "true" : "false")
        + ",\"halted\":" + (z80->halted ? "true" : "false");
  }
  if (request_.trace == &EMUCAP_SATURN_SOUND_TRACE) {
    const auto& sound = MDFN_IEN_SS::emucap_ss_sound_history();
    payload += ",\"enabled\":" + std::string(MDFN_IEN_SS::emucap_ss_sound_enabled() ? "true" : "false")
        + ",\"stopped\":" + (MDFN_IEN_SS::emucap_ss_sound_stopped() ? "true" : "false")
        + ",\"reset_pending\":" + (MDFN_IEN_SS::emucap_ss_sound_reset_pending() ? "true" : "false")
        + ",\"resets\":" + std::to_string(sound.resets) + ",\"enables\":" + std::to_string(sound.enables)
        + ",\"disables\":" + std::to_string(sound.disables);
  }
  if (request_.trace == &EMUCAP_SATURN_SLAVE_TRACE) {
    if (!slave) { stream_error_ = "missing Saturn slave fence"; return false; }
    payload += ",\"enabled\":" + std::string(slave->enabled ? "true" : "false")
        + ",\"enables\":" + std::to_string(slave->enables) + ",\"disables\":" + std::to_string(slave->disables);
  }
  if (request_.trace == &EMUCAP_NGP_Z80_TRACE) {
    if (!ngp) { stream_error_ = "missing native NGP Z80 fence"; return false; }
    payload += ",\"halt_refreshes\":" + std::to_string(ngp->halt_refreshes)
        + ",\"irq_entries\":" + std::to_string(ngp->irq_entries)
        + ",\"nmi_entries\":" + std::to_string(ngp->nmi_entries)
        + ",\"chip_resets\":" + std::to_string(ngp->chip_resets)
        + ",\"enabled\":" + (ngp->enabled ? "true" : "false")
        + ",\"halted\":" + (ngp->halted ? "true" : "false");
  }
  payload += "}";
  return write_line(event_line(events_, request_.trace->fence, request_.trace->fence_hash,
                               last_boundary_, position->tick, request_.trace->domain, payload));
}

bool EmucapRecording::accept_dispatch(const EmucapTracePosition& position, std::uint64_t epoch,
                                     std::uint64_t now_ms) {
  if (!active_ || !request_.trace || !stream_error_.empty()) return false;
  if (now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "host_deadline_exceeded";
    return false;
  }
  if (!initial_boundary_written_ || !position.valid || position.ordinal != next_ordinal_ ||
      epoch != epoch_ || next_ordinal_ == std::numeric_limits<std::uint64_t>::max()) {
    stream_error_ = std::string(request_.trace->system) + "_dispatch_sequence_mismatch";
    return false;
  }
  return true;
}

void EmucapRecording::md_joint_instruction(const EmucapMdJointInstruction& observation,
                                           std::uint64_t epoch, std::uint64_t now_ms) {
  auto position = emucap_trace_position(observation.scheduler.frontier);
  const auto& local = observation.main ? observation.main->position : observation.sound->position;
  position.valid = position.valid && local.valid && position.ordinal != 0;
  if (position.ordinal) --position.ordinal; // both counters already advanced at dispatch
  if (!accept_dispatch(position, epoch, now_ms)) return;
  std::string state;
  auto append = [&](std::uint32_t word, unsigned bytes) {
    static const char digits[] = "0123456789abcdef";
    for (unsigned i = 0; i < bytes; ++i, word >>= 8) {
      state += digits[(word >> 4) & 15];
      state += digits[word & 15];
    }
  };
  unsigned pc, opcode;
  if (observation.main) {
    const auto& op = *observation.main;
    pc = op.pc; opcode = op.opcode;
    append(op.sr, 2); append(op.usp, 4); append(op.ssp, 4);
    for (auto d : op.d) append(d, 4);
    for (auto a : op.a) append(a, 4);
  } else {
    const auto& op = *observation.sound;
    pc = op.pc; opcode = op.opcode;
    for (auto value : {op.af, op.bc, op.de, op.hl, op.af2, op.bc2, op.de2,
                       op.hl2, op.ix, op.iy, op.sp}) append(value, 2);
    append(op.i, 1); append(op.r, 1); append(op.im, 1);
    append(op.iff1, 1); append(op.iff2, 1); append(op.bank, 4);
  }
  std::ostringstream payload;
  payload << "{\"ordinal\":" << position.ordinal << ",\"epoch\":" << epoch
          << ",\"cpu_id\":" << (observation.main ? 0 : 1)
          << ",\"local_ordinal\":" << local.ordinal << ",\"cpu_tick\":" << local.tick
          << ",\"pc\":" << pc << ",\"opcode\":" << opcode << ",\"state_le\":\"" << state << "\"}";
  write_dispatch(position, payload.str());
}

void EmucapRecording::sound_z80_instruction(const EmucapMdZ80Instruction& op, std::uint64_t epoch,
                                         std::uint64_t now_ms) {
  const auto position = emucap_trace_position(op.position);
  if (!accept_dispatch(position, epoch, now_ms)) return;
  std::ostringstream payload;
  payload << std::boolalpha << "{\"ordinal\":" << position.ordinal << ",\"epoch\":" << epoch
          << ",\"pc\":" << op.pc
          << ",\"opcode\":" << unsigned(op.opcode)
          << ",\"af\":" << op.af
          << ",\"bc\":" << op.bc
          << ",\"de\":" << op.de
          << ",\"hl\":" << op.hl
          << ",\"af2\":" << op.af2
          << ",\"bc2\":" << op.bc2
          << ",\"de2\":" << op.de2
          << ",\"hl2\":" << op.hl2
          << ",\"ix\":" << op.ix
          << ",\"iy\":" << op.iy
          << ",\"sp\":" << op.sp
          << ",\"i\":" << unsigned(op.i)
          << ",\"r\":" << unsigned(op.r)
          << ",\"im\":" << unsigned(op.im)
          << ",\"iff1\":" << op.iff1
          << ",\"iff2\":" << op.iff2;
  if (request_.trace == &EMUCAP_MD_Z80_TRACE) payload << ",\"bank\":" << op.bank;
  payload << '}';
  write_dispatch(position, payload.str());
}



bool EmucapRecording::md_service_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  if (!request_.md_service_history) return true;
  if (!closing) {
    const auto& h = request_.md_service_history();
    if (!h.valid || !cpu || !cpu->valid || (request_.reset_release && (h.accepted || h.returns))) {
      stream_error_ = "invalid opening MD interrupt service cursor";
      return false;
    }
    md_accepted_ = h.accepted;
    md_returns_ = h.returns;
  } else {
    const auto& h = request_.md_service_history();
    if (!h.valid || !cpu || !cpu->valid || epoch != epoch_ || cpu->ordinal != next_ordinal_ ||
        h.accepted != md_accepted_ || h.returns != md_returns_) {
      stream_error_ = "MD interrupt service native count or epoch differs from captured interval";
      return false;
    }
    if (md_resume_.armed) {
      stream_error_ = "MD interrupt service has not reached its next actual opcode";
      return false;
    }
  }
  const auto& c = EMUCAP_MD_SERVICE_TRACE;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"accepted\":" << md_accepted_ << ",\"returns\":" << md_returns_
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing << "}";
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
}

// A service leaves the PC, SR and, in supervisor state, the stack that the next dispatch or accepted
// interrupt must show.
bool EmucapRecording::md_service_resume(std::uint32_t pc, std::uint16_t sr, const std::uint32_t* stack) {
  if (!md_resume_.armed) return true;
  md_resume_.armed = false;
  return pc == md_resume_.pc && sr == md_resume_.sr &&
      (!stack || !md_resume_.stack_known || *stack == md_resume_.stack);
}

void EmucapRecording::md_service(const EmucapMdServiceEvent& event, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  if (!active_ || !initial_boundary_written_ || !request_.md_service_history || epoch != epoch_ ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "MD interrupt service lost its recording epoch";
    return;
  }
  // Each frame streams its full bounded list in guest emission order. Never page the 16-row diagnostic ring.
  if (md_service_frame_ != last_boundary_) {
    md_service_frame_ = last_boundary_;
    md_frame_services_ = 0;
  }
  if (md_frame_services_ >= 8192) {
    stream_error_ = "MD interrupt service per-frame event limit exceeded";
    ++dropped_;
    return;
  }
  const auto& c = EMUCAP_MD_SERVICE_TRACE;
  std::ostringstream p;
  std::uint64_t tick;
  if (event.accepted) {
    const auto& e = *event.accepted;
    const std::uint32_t stack = e.frame + 6;
    if (event.index != md_accepted_ || e.before.ordinal != next_ordinal_ || e.after.ordinal != next_ordinal_ ||
        !md_service_resume(e.interrupted_pc, e.saved_sr, (e.saved_sr & 0x2000) ? &stack : nullptr)) {
      stream_error_ = "MD accepted interrupt differs from its CPU cursor or interrupted state";
      return;
    }
    tick = e.after.tick;
    p << "{\"epoch\":" << epoch << ",\"index\":" << event.index << ",\"next_cpu_ordinal\":" << e.before.ordinal
      << ",\"start_tick\":" << e.before.tick << ",\"end_tick\":" << e.after.tick << ",\"level\":" << unsigned(e.level)
      << ",\"vector\":" << unsigned(e.vector) << ",\"pc\":" << e.interrupted_pc << ",\"saved_sr\":" << e.saved_sr
      << ",\"frame\":" << e.frame << ",\"handler_pc\":" << e.handler_pc << ",\"handler_sr\":" << e.handler_sr << "}";
    if (!write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, tick, c.domain, p.str()))) return;
    ++md_accepted_;
    md_resume_ = {true, true, e.handler_pc, e.frame, e.handler_sr};
  } else {
    const auto& e = *event.rte;
    if (event.index != md_returns_ || md_resume_.armed || !md_last_.valid || e.position.ordinal + 1 != next_ordinal_ ||
        md_last_.ordinal != e.position.ordinal || md_last_.opcode != 0x4e73 || md_last_.sr != e.sr_before ||
        md_last_.stack != e.frame || !(e.sr_before & 0x2000)) {
      stream_error_ = "MD RTE completion differs from its dispatched opcode";
      return;
    }
    tick = e.position.tick;
    p << "{\"epoch\":" << epoch << ",\"index\":" << event.index << ",\"cpu_ordinal\":" << e.position.ordinal
      << ",\"end_tick\":" << tick << ",\"frame\":" << e.frame << ",\"sr\":" << e.sr_before
      << ",\"restored_sr\":" << e.restored_sr << ",\"return_pc\":" << e.return_pc << "}";
    if (!write_line(event_line(events_, EMUCAP_MD_RTE_CLASS, EMUCAP_MD_RTE_CONTRACT, last_boundary_, tick, c.domain, p.str()))) return;
    ++md_returns_;
    md_resume_ = {true, (e.restored_sr & 0x2000) != 0, e.return_pc, e.frame + 6, e.restored_sr};
  }
  ++md_service_events_;
  ++md_frame_services_;
}

bool EmucapRecording::irq_frame_complete(const EmucapTracePosition* cpu, std::uint64_t epoch) {
  const auto counter = request_.pce_irq_position();
  if (!counter.valid || !cpu || !cpu->valid || epoch != epoch_ || cpu->ordinal != next_ordinal_ ||
      counter.tick != cpu->tick || counter.ordinal != expected_irq_) {
    stream_error_ = "PCE IRQ native frame count or epoch differs from captured interval";
    return false;
  }
  if (request_.pce_rti_position) {
    const auto rti = request_.pce_rti_position();
    if (!rti.valid || rti.tick != cpu->tick || rti.ordinal != expected_rti_ || pending_rti_) {
      stream_error_ = "PCE RTI native frame count or completion differs";
      return false;
    }
    frame_rti_start_ = rti.ordinal;
  }
  frame_irq_start_ = counter.ordinal;
  return true;
}

bool EmucapRecording::rti_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  if (!request_.pce_rti_position) return true;
  if (!closing) {
    const auto counter = request_.pce_rti_position();
    if (!counter.valid || !cpu || !cpu->valid || counter.tick != cpu->tick ||
        (request_.reset_release && counter.ordinal != 0)) {
      stream_error_ = "invalid opening PCE RTI cursor";
      return false;
    }
    frame_rti_start_ = expected_rti_ = counter.ordinal;
  }
  const auto& c = EMUCAP_PCE_RTI_TRACE;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"completed\":" << expected_rti_
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing << "}";
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
}

void EmucapRecording::pce_rti(const EmucapPceRtiEvent& event, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  const auto& e = event.result;
  if (!active_ || !initial_boundary_written_ || !request_.pce_rti_position || !pending_rti_ ||
      epoch != epoch_ || event.index != expected_rti_ || event.index == UINT64_MAX ||
      !e.before.valid || !e.after.valid || e.before.ordinal != rti_owner_.before.ordinal ||
      e.before.tick != rti_owner_.before.tick || e.pc != rti_owner_.pc || e.p != rti_owner_.p ||
      e.sp != rti_owner_.sp || e.stack_bank != rti_owner_.stack_bank || e.speed != rti_owner_.speed ||
      e.after.ordinal != next_ordinal_ || e.after.ordinal - e.before.ordinal != 1 ||
      e.after.tick < e.before.tick || e.restored_sp != std::uint8_t(e.sp + 3) ||
      e.restored_p != e.popped_p || e.restored_pc != (e.popped_lo | (e.popped_hi << 8)) ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "PCE RTI completion lost its opcode, pop result or native cursor";
    return;
  }
  if (expected_rti_ - frame_rti_start_ >= 32768) {
    stream_error_ = "PCE RTI per-frame event limit exceeded";
    ++dropped_;
    return;
  }
  std::ostringstream p;
  p << "{\"epoch\":" << epoch << ",\"index\":" << event.index << ",\"cpu_ordinal\":" << e.before.ordinal
    << ",\"next_cpu_ordinal\":" << e.after.ordinal << ",\"start_tick\":" << e.before.tick
    << ",\"end_tick\":" << e.after.tick << ",\"pc\":" << e.pc << ",\"restored_pc\":" << e.restored_pc
    << ",\"sp\":" << unsigned(e.sp) << ",\"restored_sp\":" << unsigned(e.restored_sp)
    << ",\"p\":" << unsigned(e.p) << ",\"restored_p\":" << unsigned(e.restored_p)
    << ",\"popped_p\":" << unsigned(e.popped_p) << ",\"popped_lo\":" << unsigned(e.popped_lo)
    << ",\"popped_hi\":" << unsigned(e.popped_hi) << ",\"stack_mpr\":" << unsigned(e.stack_bank)
    << ",\"speed\":" << unsigned(e.speed) << "}";
  const auto& c = EMUCAP_PCE_RTI_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.after.tick, c.domain, p.str()))) {
    ++expected_rti_;
    ++rti_events_;
    pending_rti_ = false;
  }
}

bool EmucapRecording::irq_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  if (!request_.pce_irq_position) return true;
  if (!closing) {
    const auto counter = request_.pce_irq_position();
    if (!counter.valid || !cpu || !cpu->valid || counter.tick != cpu->tick ||
        (request_.reset_release && counter.ordinal != 0)) {
      stream_error_ = "invalid opening PCE IRQ cursor";
      return false;
    }
    frame_irq_start_ = expected_irq_ = counter.ordinal;
  } else if (pending_irq_) {
    stream_error_ = "PCE IRQ handler has not reached its first actual opcode";
    return false;
  }
  const auto& c = EMUCAP_PCE_IRQ_TRACE;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"accepted\":" << expected_irq_
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing << "}";
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
}

void EmucapRecording::pce_irq(const EmucapPceIrqEvent& event, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  const auto& e = event.service;
  if (!active_ || !initial_boundary_written_ || !request_.pce_irq_position || epoch != epoch_ ||
      event.index != expected_irq_ || event.index == UINT64_MAX || pending_irq_ ||
      !e.before.valid || !e.after.valid || e.before.ordinal != next_ordinal_ ||
      e.after.ordinal != next_ordinal_ || e.after.tick < e.before.tick ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "PCE IRQ acceptance lost its CPU cursor or recording epoch";
    return;
  }
  // Each frame streams its full bounded list in guest emission order. Never page the 16-row diagnostic ring.
  if (expected_irq_ - frame_irq_start_ >= 8192) {
    stream_error_ = "PCE IRQ per-frame event limit exceeded";
    ++dropped_;
    return;
  }
  std::ostringstream p;
  p << "{\"epoch\":" << epoch << ",\"index\":" << event.index << ",\"next_cpu_ordinal\":" << e.before.ordinal
    << ",\"start_tick\":" << e.before.tick << ",\"end_tick\":" << e.after.tick << ",\"pc\":" << e.interrupted_pc
    << ",\"vector\":" << e.vector << ",\"handler_pc\":" << e.handler_pc << ",\"sp\":" << unsigned(e.sp)
    << ",\"pushed_p\":" << unsigned(e.pushed_p) << ",\"handler_sp\":" << unsigned(e.handler_sp)
    << ",\"handler_p\":" << unsigned(e.handler_p) << ",\"stack_mpr\":" << unsigned(e.stack_bank)
    << ",\"vector_mpr\":" << unsigned(e.vector_bank) << ",\"speed\":" << unsigned(e.speed) << "}";
  const auto& c = EMUCAP_PCE_IRQ_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.after.tick, c.domain, p.str()))) {
    ++expected_irq_;
    ++irq_events_;
    pending_service_ = e;
    pending_irq_ = true;
  }
}

bool EmucapRecording::controller_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  if (request_.saturn_shared) {
    const auto& w = MDFN_IEN_SS::emucap_ss_shared_window();
    if (!cpu || !cpu->valid || !w.valid || w.unknown || w.next != w.total[0][0]+w.total[0][1]+w.total[1][0]+w.total[1][1] ||
        (closing && (saturn_bus_next != w.next || epoch_ != epoch))) {
      stream_error_ = "incomplete Saturn work RAM observation"; return false;
    }
    saturn_bus_next = w.next;
    std::ostringstream p;
    p << std::boolalpha << "{\"ordinal\":" << w.next << ",\"epoch\":" << epoch << ",\"closing\":" << closing
      << ",\"next_dispatch\":" << cpu->ordinal << ",\"master_reads\":" << w.total[0][0] << ",\"master_writes\":" << w.total[0][1]
      << ",\"slave_reads\":" << w.total[1][0] << ",\"slave_writes\":" << w.total[1][1] << ",\"native_sha256\":\"" << digest_hex(MDFN_IEN_SS::emucap_ss_shared_digest()) << "\"}";
    const auto& c = EMUCAP_SATURN_BUS_TRACE;
    return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, w.next, c.domain, p.str()));
  }
  if (request_.ws_dma) {
    const auto& h = MDFN_IEN_WSWAN::emucap_ws_dma_history();
    if (!cpu || !cpu->valid || !h.valid || (closing && (fm_next_ != h.count || epoch != epoch_))) {
      stream_error_ = "WonderSwan sound DMA counter mismatch"; return false;
    }
    fm_next_ = h.count;
    std::ostringstream p;
    p << std::boolalpha << "{\"epoch\":" << epoch << ",\"ordinal\":" << h.count
      << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing
      << ",\"native_sha256\":\"" << digest_hex(h.digest) << "\"}";
    const auto& c = EMUCAP_WS_DMA_TRACE;
    return write_line(event_line(events_,c.fence,c.fence_hash,last_boundary_,cpu->tick,c.domain,p.str()));
  }
  if (request_.md_fm) {
    const auto f = emucap_md_fm_fence();
    if (!cpu || !cpu->valid || !f.valid || (closing && (fm_next_ != f.ordinal || epoch != epoch_))) {
      stream_error_ = "MD YM2612 write count differs at scheduler fence"; return false;
    }
    fm_next_ = f.ordinal;
    std::ostringstream p;
    p << std::boolalpha << "{\"epoch\":" << epoch << ",\"ordinal\":" << f.ordinal
      << ",\"next_scheduler_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing
      << ",\"native_sha256\":\"" << digest_hex(f.digest) << "\"}";
    const auto& c = EMUCAP_MD_FM_TRACE;
    return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
  }
  if (request_.md_bus) {
    const auto f = request_.md_bus();
    if (!cpu || !cpu->valid || !f.valid || (closing &&
        (expected_bus_.ordinal != f.ordinal || expected_bus_.state != f.state || epoch != epoch_))) {
      stream_error_ = "MD bus callback count or state differs at scheduler fence";
      return false;
    }
    expected_bus_ = f;
    std::ostringstream p;
    p << std::boolalpha << "{\"epoch\":" << epoch << ",\"ordinal\":" << f.ordinal
      << ",\"next_scheduler_ordinal\":" << cpu->ordinal << ",\"state\":" << unsigned(f.state)
      << ",\"closing\":" << closing << ",\"native_sha256\":\"" << digest_hex(f.digest) << "\"}";
    const auto& c = EMUCAP_MD_BUS_TRACE;
    return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
  }
  if (request_.ngp_port_position) {
    const auto pos=request_.ngp_port_position();
    if (!cpu || !cpu->valid || pos.first==UINT64_MAX || pos.second.size()!=64 ||
        (closing && (pos.first!=ngp_next_port_ || epoch!=epoch_ || replay_index_!=request_.poll_plan.size()))) {
      stream_error_="NGP controller port counter or replay differs at CPU fence"; return false;
    }
    ngp_next_port_=pos.first;
    std::ostringstream p;
    p << std::boolalpha << "{\"epoch\":" << epoch << ",\"ordinal\":" << pos.first << ",\"next_cpu_ordinal\":" << cpu->ordinal
      << ",\"closing\":" << closing << ",\"native_sha256\":\"" << pos.second << "\"}";
    const auto& c=EMUCAP_NGP_PORT_TRACE;
    return write_line(event_line(events_,c.fence,c.fence_hash,last_boundary_,cpu->tick,c.domain,p.str()));
  }
  if (request_.ngp_input_fence) {
    const auto seal = request_.ngp_input_fence();
    const auto counts = seal.counts;
    if (!cpu || !cpu->valid || counts.samples == UINT64_MAX || counts.reads == UINT64_MAX ||
        (closing && (counts.samples != expected_ngp_.samples || counts.reads != expected_ngp_.reads ||
                     epoch != epoch_ || ngp_frames_with_input_ != completed_frames_))) {
      stream_error_ = "NGP shadow publication or operand counts differ at CPU fence";
      return false;
    }
    if (!closing && request_.ngp_partial_frame) {
      // BeginFrame already published the pad before this save. The partial frame has no new sample.
      ngp_frames_with_input_ = 1;
    }
    expected_ngp_ = counts;
    std::ostringstream p;
    p << std::boolalpha << "{\"epoch\":" << epoch << ",\"samples\":" << counts.samples << ",\"reads\":" << counts.reads
      << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing << ",\"native_sha256\":\"" << digest_hex(seal.digest) << "\"}";
    const auto& c = EMUCAP_NGP_INPUT_TRACE;
    return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
  }
  if (request_.pcfx_pad_position) return pcfx_pad_fence(cpu,epoch,closing);
  if (request_.ss_pad_position) return ss_pad_fence(cpu,epoch,closing);
  if (request_.psx_pad_counts) return psx_pad_fence(cpu, epoch, closing);
  if (request_.ws_latch_count) {
    const auto count = request_.ws_latch_count();
    if (!cpu || !cpu->valid || (closing && (epoch != epoch_ || count != expected_ws_latches_ ||
        replay_index_ != request_.poll_plan.size()))) {
      stream_error_ = "WonderSwan keypad counters or supplied plan differ at the interval boundary";
      return false;
    }
    expected_ws_latches_ = count;
    std::ostringstream p;
    p << std::boolalpha << "{\"epoch\":" << epoch << ",\"latches\":" << count
      << ",\"closing\":" << closing << ",\"next_cpu_ordinal\":" << cpu->ordinal
      << ",\"replay_count\":" << replay_index_ << "}";
    const auto& c = EMUCAP_WS_KEYPAD_TRACE;
    return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
  }
  if (!md_service_fence(cpu, epoch, closing)) return false;
  if (request_.md_pad) return md_pad_fence(cpu, epoch, closing);
  if (!request_.pce_pad) return true;
  const auto port = request_.pce_port_position();
  if (!port.valid || !port.direct || !cpu || !cpu->valid ||
      (closing && (epoch != epoch_ || expected_pce_.reads != port.reads ||
       expected_pce_.topology != port.topology || expected_pce_.cd_attached != port.cd_attached ||
       replay_index_ != request_.poll_plan.size()))) {
    stream_error_ = "PCE controller topology, coverage or plan changed";
    return false;
  }
  expected_pce_ = port;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"reads\":" << port.reads
    << ",\"topology\":" << port.topology << ",\"cd_attached\":" << port.cd_attached
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing
    << ",\"replay_count\":" << replay_index_ << "}";
  const auto& c = EMUCAP_PCE_CONTROLLER_TRACE;
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
}

void EmucapRecording::pce_controller_read(const EmucapPceControllerRead& t, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  const auto& r = t.read;
  if (!active_ || !initial_boundary_written_ || !request_.pce_pad || epoch != epoch_ ||
      !t.owned || !t.sampled || !r.owner.valid || !r.position.valid || !next_ordinal_ ||
      r.owner.ordinal != next_ordinal_ - 1 || r.owner.tick > r.position.tick ||
      !t.port.direct || !t.port.valid || t.port.topology != expected_pce_.topology ||
      t.port.cd_attached != expected_pce_.cd_attached || t.port.reads != expected_pce_.reads ||
      r.position.ordinal != t.port.reads || now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "PCE peripheral service lacks an exact active CPU data-read owner or native ordinal";
    return;
  }
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"reads\":" << t.port.reads
    << ",\"topology\":" << t.port.topology << ",\"cd_attached\":" << t.port.cd_attached
    << ",\"owner_ordinal\":" << r.owner.ordinal << ",\"owner_tick\":" << r.owner.tick
    << ",\"pc\":" << r.pc << ",\"opcode\":" << unsigned(r.opcode)
    << ",\"logical\":" << r.logical << ",\"physical\":" << r.physical
    << ",\"selector\":" << (unsigned(r.sel) | (unsigned(r.clr) << 1))
    << ",\"native_word\":" << unsigned(t.native_word) << ",\"applied_word\":" << unsigned(t.applied_word)
    << ",\"value\":" << unsigned(r.value) << ",\"replayed\":" << request_.direct_pad_replay << "}";
  const auto& c = EMUCAP_PCE_CONTROLLER_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, r.position.tick, c.domain, p.str()))) {
    ++expected_pce_.reads;
    ++pad_events_;
  }
}
bool EmucapRecording::md_pad_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  const auto pad = request_.pad_position();
  if (!pad.valid || !pad.direct || !cpu || !cpu->valid || cpu->tick > UINT64_MAX / 7 ||
      (closing && (epoch != epoch_ || pad.transactions != expected_pad_.transactions ||
       pad.reads != expected_pad_.reads || pad.topology != expected_pad_.topology ||
       replay_index_ != request_.poll_plan.size()))) {
    stream_error_ = "MD port A counters, topology or declared replay do not cover the interval";
    return false;
  }
  expected_pad_ = pad;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"transactions\":" << pad.transactions
    << ",\"reads\":" << pad.reads << ",\"topology\":" << pad.topology
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing
    << ",\"replay_count\":" << replay_index_ << "}";
  const auto& c = EMUCAP_MD_PAD_TRACE;
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick * 7, c.domain, p.str()));
}

std::uint16_t EmucapRecording::direct_pad_supply(std::uint16_t selector, std::uint16_t native_word) {
  if (!request_.direct_pad_replay || !stream_error_.empty()) return native_word;
  if (!initial_boundary_written_ || replay_index_ == request_.poll_plan.size() ||
      request_.poll_plan[replay_index_].first != selector) {
    stream_error_ = "direct pad replay selector or length differs from actual poll";
    return native_word;
  }
  return request_.poll_plan[replay_index_++].second;
}

bool EmucapRecording::scu_fence(const EmucapTracePosition* cpu, uint64_t epoch, bool closing) {
  if (!request_.saturn_scu) return true;
  const auto f = MDFN_IEN_SS::emucap_scu_word_fence();
  if (!cpu || !cpu->valid || !f.valid || !f.idle || f.reads > UINT64_MAX - f.writes ||
      (closing && (scu_next != f.reads + f.writes || f.reads < scu_open_reads || f.writes < scu_open_writes ||
                   f.reads - scu_open_reads != f.writes - scu_open_writes))) {
    stream_error_ = "SCU DMA interval requires idle channels and complete native word services"; return false;
  }
  const uint64_t ordinal = f.reads + f.writes;
  if (!closing) { scu_first = scu_next = ordinal; scu_open_reads = f.reads; scu_open_writes = f.writes; }
  std::ostringstream p;
  p << std::boolalpha << "{\"ordinal\":" << ordinal << ",\"epoch\":" << epoch << ",\"closing\":" << closing
    << ",\"next_dispatch\":" << cpu->ordinal << ",\"next_shared\":" << MDFN_IEN_SS::emucap_ss_shared_window().next
    << ",\"reads\":" << f.reads << ",\"writes\":" << f.writes << ",\"native_sha256\":\"" << digest_hex(f.digest) << "\"}";
  const auto& c = EMUCAP_SATURN_SCU_TRACE;
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, ordinal, c.domain, p.str()));
}
void EmucapRecording::saturn_scu(const MDFN_IEN_SS::ScuWordService& e, uint64_t epoch, uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  if (!active_ || !initial_boundary_written_ || !request_.saturn_scu || epoch != epoch_ ||
      e.ordinal != scu_next || e.next_dispatch != next_ordinal_ || e.next_shared != saturn_bus_next ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "SCU DMA service disagrees with scheduler or shared access counters"; return;
  }
  std::ostringstream p;
  p << std::boolalpha << "{\"ordinal\":" << e.ordinal << ",\"epoch\":" << epoch << ",\"write\":" << e.write
    << ",\"level\":" << e.level << ",\"source_ordinal\":" << e.source_ordinal << ",\"source\":" << e.source
    << ",\"destination\":" << e.destination << ",\"word\":" << e.word << ",\"next_dispatch\":" << e.next_dispatch
    << ",\"next_shared\":" << e.next_shared << "}";
  const auto& c = EMUCAP_SATURN_SCU_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.ordinal, c.domain, p.str()))) ++scu_next;
}

void EmucapRecording::saturn_bus(const MDFN_IEN_SS::SaturnSharedRow& r, uint64_t epoch, uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  const auto pos = MDFN_IEN_SS::emucap_ss_joint_position();
  if (!active_ || !initial_boundary_written_ || !request_.saturn_shared || !pos.valid ||
      epoch != epoch_ || r.cpu > 1 || r.dispatch < saturn_first_owner[r.cpu] || r.sequence != saturn_bus_next || pos.ordinal != next_ordinal_ ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "Saturn work RAM service differs from the native dispatch frontier"; return;
  }
  std::ostringstream p;
  p << std::boolalpha << "{\"ordinal\":" << r.sequence << ",\"epoch\":" << epoch << ",\"cpu\":" << unsigned(r.cpu)
    << ",\"owner_ordinal\":" << r.dispatch << ",\"owner_tick\":" << r.dispatch_tick << ",\"next_dispatch\":" << pos.ordinal
    << ",\"pc\":" << r.pc << ",\"opcode\":" << r.opcode << ",\"address\":" << r.address << ",\"value\":" << r.value
    << ",\"write\":" << r.write << "}";
  const auto& c = EMUCAP_SATURN_BUS_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, r.sequence, c.domain, p.str()))) {
    ++saturn_bus_next; ++pad_events_;
  }
}

void EmucapRecording::ws_dma_access(const MDFN_IEN_WSWAN::EmucapWsDmaRow& row, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  auto read = [&](unsigned offset) {
    std::uint64_t n = 0;
    for(unsigned i = 0; i < 8; ++i) n |= std::uint64_t(row[offset+i]) << (i*8);
    return n;
  };
  if (!active_ || !initial_boundary_written_ || !request_.ws_dma || epoch != epoch_ ||
      read(0) != fm_next_ || read(16) != next_ordinal_ ||
      now_ms < started_ms_ || now_ms-started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "WonderSwan sound DMA lacks matching CPU/device counters"; return;
  }
  std::string bytes;
  const char hex[] = "0123456789abcdef";
  for(auto b : row) { bytes += hex[b >> 4]; bytes += hex[b & 15]; }
  const auto& c = EMUCAP_WS_DMA_TRACE;
  const auto payload = "{\"epoch\":" + std::to_string(epoch) + ",\"row_le\":\"" + bytes + "\"}";
  if(write_line(event_line(events_,c.opcode,c.opcode_hash,last_boundary_,read(8),c.domain,payload))) {
    ++fm_next_; ++pad_events_;
  }
}
void EmucapRecording::md_fm_access(const EmucapMdFmWrite& e, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  const auto position = emucap_md_scheduler_position();
  if (!active_ || !initial_boundary_written_ || !request_.md_fm || !e.owner_valid || epoch != epoch_ ||
      !position.frontier.valid || fm_next_ != e.ordinal || !next_ordinal_ ||
      e.scheduler_ordinal != next_ordinal_ - 1 || position.frontier.ordinal != next_ordinal_ ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "MD YM2612 write lacks a consecutive Z80 owner or counter"; return;
  }
  std::ostringstream p;
  p << "{\"epoch\":" << epoch << ",\"ordinal\":" << e.ordinal << ",\"owner_ordinal\":" << e.owner_ordinal
    << ",\"scheduler_ordinal\":" << e.scheduler_ordinal << ",\"owner_tick\":" << e.owner_tick
    << ",\"master_tick\":" << e.master_tick << ",\"frame_tick\":" << e.frame_tick << ",\"samples_run\":" << e.samples_run
    << ",\"next_sample\":" << (e.next_sample_in < 0 ? 0 : e.next_sample_in) << ",\"pc\":" << e.pc
    << ",\"address\":" << e.address << ",\"latch\":" << e.latch << ",\"opcode\":" << unsigned(e.opcode)
    << ",\"data\":" << unsigned(e.data) << ",\"kind\":" << unsigned(e.kind)
    << ",\"stored\":" << (e.stored < 0 ? 256 : e.stored) << "}";
  const auto& c = EMUCAP_MD_FM_TRACE;
  if(write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, position.frontier.tick, c.domain, p.str()))) {
    ++fm_next_; ++pad_events_;
  }
}
void EmucapRecording::md_bus_access(const EmucapMdBusEvent& e, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  if (!active_ || !initial_boundary_written_ || !request_.md_bus || !e.valid || epoch != epoch_ ||
      expected_bus_.ordinal != e.ordinal || expected_bus_.state != e.before ||
      e.next_scheduler_ordinal != next_ordinal_ || now_ms < started_ms_ ||
      now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "MD bus callback lacks the active 68000 owner or consecutive scheduler position";
    return;
  }
  std::ostringstream p;
  p << "{\"epoch\":" << epoch
    << ",\"ordinal\":" << e.ordinal
    << ",\"next_scheduler_ordinal\":" << e.next_scheduler_ordinal
    << ",\"owner_ordinal\":" << e.owner_ordinal
    << ",\"m68k_tick\":" << e.m68k_tick
    << ",\"pc\":" << e.pc
    << ",\"address\":" << e.address
    << ",\"opcode\":" << e.opcode
    << ",\"data\":" << e.data
    << ",\"kind\":" << unsigned(e.kind)
    << ",\"width\":" << unsigned(e.width)
    << ",\"before\":" << unsigned(e.before)
    << ",\"after\":" << unsigned(e.after) << "}";
  const auto& c = EMUCAP_MD_BUS_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.m68k_tick * 7, c.domain, p.str()))) {
    ++expected_bus_.ordinal;
    expected_bus_.state = e.after;
    ++pad_events_;
  }
}
void EmucapRecording::md_pad_transaction(const EmucapMdPadTransaction& t, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  if (!active_ || !initial_boundary_written_ || !request_.md_pad || !t.owner_valid || epoch != epoch_ ||
      t.position.transactions != expected_pad_.transactions || t.position.reads != expected_pad_.reads ||
      t.position.topology != expected_pad_.topology || !t.position.direct || !t.position.valid ||
      !next_ordinal_ || t.owner.ordinal != next_ordinal_ - 1 || t.owner.tick > t.master_tick / 7 ||
      t.after.previous_master_timestamp < t.before.previous_master_timestamp ||
      t.kind > 2 || t.response_seen != (t.kind == 0) || t.before.buttons > 4095 || t.applied > 4095 ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "MD port A transaction lacks an exact instruction owner or native ordinal";
    return;
  }
  const auto phase = (unsigned(t.after.compat) << 4) | (unsigned(t.after.count) << 1) | t.after.th;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"transactions\":" << t.position.transactions
    << ",\"reads\":" << t.position.reads << ",\"topology\":" << t.position.topology
    << ",\"owner_ordinal\":" << t.owner.ordinal << ",\"owner_tick\":" << t.owner.tick
    << ",\"pc\":" << t.pc << ",\"opcode\":" << t.opcode << ",\"kind\":" << unsigned(t.kind)
    << ",\"address\":" << t.address << ",\"width\":" << unsigned(t.width)
    << ",\"value\":" << unsigned(t.value) << ",\"bus\":" << unsigned(t.bus)
    << ",\"data\":" << unsigned(t.data) << ",\"control\":" << unsigned(t.control)
    << ",\"native_word\":" << t.before.buttons << ",\"applied_word\":" << t.applied
    << ",\"before_count\":" << unsigned(t.before.count) << ",\"before_th\":" << t.before.th
    << ",\"before_timeout\":" << t.before.timeout << ",\"before_compat\":" << t.before.compat
    << ",\"count\":" << unsigned(t.after.count) << ",\"th\":" << t.after.th
    << ",\"timeout\":" << t.after.timeout << ",\"compat\":" << t.after.compat
    << ",\"elapsed\":" << (int64_t(t.after.previous_master_timestamp) - t.before.previous_master_timestamp)
    << ",\"selector\":" << phase << ",\"replayed\":" << (!t.kind && request_.direct_pad_replay) << "}";
  const auto& c = EMUCAP_MD_PAD_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, t.master_tick, c.domain, p.str()))) {
    ++expected_pad_.transactions;
    ++pad_events_;
    if (!t.kind) ++expected_pad_.reads;
  }
}

void EmucapRecording::md_instruction(const EmucapMdInstruction& op, std::uint64_t epoch,
                                     std::uint64_t now_ms) {
  const EmucapTracePosition position = emucap_trace_position(op.position);
  if (!accept_dispatch(position, epoch, now_ms)) return;
  if (request_.md_service_history) {
    if (!md_service_resume(op.pc, op.sr, &op.a[7])) {
      stream_error_ = "MD dispatch differs from the state its interrupt service left";
      return;
    }
    md_last_ = {op.position.ordinal, op.a[7], op.opcode, op.sr, true};
  }
  if (request_.matches_save_boundary && !dispatches_ && !request_.matches_save_boundary(op)) {
    stream_error_ = "first native 68000 dispatch differs from the declared save boundary";
    return;
  }
  std::ostringstream payload;
  payload << "{\"ordinal\":" << op.position.ordinal << ",\"epoch\":" << epoch
          << ",\"pc\":" << op.pc << ",\"opcode\":" << op.opcode << ",\"sr\":" << op.sr
          << ",\"usp\":" << op.usp << ",\"ssp\":" << op.ssp;
  for (unsigned i = 0; i < 8; ++i) payload << ",\"d" << i << "\":" << op.d[i];
  for (unsigned i = 0; i < 8; ++i) payload << ",\"a" << i << "\":" << op.a[i];
  if (request_.trace == &EMUCAP_MD_STREAM_TRACE) {
    const char digits[] = "0123456789abcdef";
    payload << ",\"stream_le\":\"";
    for(unsigned i = 0; i < op.stream_size; ++i) {
      const auto b = op.stream_bytes[i];
      payload << digits[b >> 4] << digits[b & 15];
    }
    payload << '"';
  }
  if (request_.trace == &EMUCAP_MD_FETCH_TRACE || request_.trace == &EMUCAP_MD_STREAM_TRACE) {
    payload << ",\"bus_address\":" << op.fetch.bus << ",\"fetch_source\":" << unsigned(op.fetch.kind)
            << ",\"source_offset\":" << op.fetch.offset << ",\"bank\":" << unsigned(op.fetch.bank);
  }
  payload << '}';
  write_dispatch(position, payload.str());
}

void EmucapRecording::saturn_instruction(const MDFN_IEN_SS::EmucapSaturnInstruction& op,
                                         std::uint64_t epoch, std::uint64_t now_ms) {
  if (!dispatches_ && request_.matches_first_after_load && !request_.matches_first_after_load()) {
    stream_error_ = "first Saturn master dispatch after restore differs from declaration";
    return;
  }
  auto wire = op.position;
  if (request_.saturn_shared) wire = MDFN_IEN_SS::emucap_ss_joint_position();
  if (!accept_dispatch(wire, epoch, now_ms)) return;
  std::ostringstream payload;
  payload << "{\"ordinal\":" << wire.ordinal << ",\"epoch\":" << epoch;
  if (request_.saturn_shared) payload << ",\"cpu\":" << saturn_lane << ",\"local_ordinal\":" << op.position.ordinal
                                      << ",\"cpu_tick\":" << op.position.tick;
  payload << ",\"pc\":" << op.pc << ",\"opcode\":" << op.opcode << ",\"delay_slot\":" << (op.delay_slot ? "true" : "false");
  for (unsigned i = 0; i < 16; ++i) payload << ",\"r" << i << "\":" << op.r[i];
  payload << ",\"sr\":" << op.sr << ",\"gbr\":" << op.gbr << ",\"vbr\":" << op.vbr
          << ",\"mach\":" << op.mach << ",\"macl\":" << op.macl << ",\"pr\":" << op.pr << '}';
  write_dispatch(wire, payload.str());
}

#include "emucap_pcfx_block.inc"

void EmucapRecording::pcfx_instruction(const EmucapPcfxInstruction& op,
                                       std::uint64_t epoch, std::uint64_t now_ms) {
  if (!accept_dispatch(op.position, epoch, now_ms)) return;
  if (!dispatches_ && request_.matches_first_after_load && !request_.matches_first_after_load()) {
    stream_error_ = "first restored V810 dispatch differs from the calibrated source";
    return;
  }
  static const struct { const char* name; unsigned index; } registers[] = {
    {"eipc", 0}, {"eipsw", 1}, {"fepc", 2}, {"fepsw", 3}, {"ecr", 4}, {"psw", 5},
    {"pir", 6}, {"tkcw", 7}, {"chcw", 24}, {"addtre", 25}
  };
  if (request_.trace == &EMUCAP_PCFX_PROGRAM_TRACE &&
      (op.program_bytes != 2 && op.program_bytes != 4)) {
    stream_error_ = "invalid V810 native program width"; return;
  }
  if (request_.trace == &EMUCAP_PCFX_BLOCK_TRACE) {
    append_pcfx_block(op);
    return;
  }
  std::ostringstream payload;
  payload << "{\"ordinal\":" << op.position.ordinal << ",\"epoch\":" << epoch << ",\"pc\":" << op.pc
          << ",\"opcode\":" << op.opcode << ",\"accurate\":" << (op.accurate ? "true" : "false");
  for (unsigned i = 0; i < 32; ++i) payload << ",\"r" << i << "\":" << op.gpr[i];
  for (const auto& reg : registers) payload << ",\"" << reg.name << "\":" << op.sys[reg.index];
  if (request_.trace == &EMUCAP_PCFX_PROGRAM_TRACE) payload << ",\"program_bytes\":" << op.program_bytes << ",\"extension\":" << op.extension;
  payload << '}';
  write_dispatch(op.position, payload.str());
}

uint8_t EmucapRecording::ngp_port_read(uint64_t seq, uint64_t owner, uint64_t tick,
  uint32_t pc, uint8_t opcode, uint32_t address, uint8_t width, uint8_t native, uint64_t epoch) {
  if (!stream_error_.empty()) return native;
  if (!active_ || !initial_boundary_written_ || !next_ordinal_ || owner != next_ordinal_-1 ||
      epoch!=epoch_ || seq!=ngp_next_port_ || native>127) {
    stream_error_="NGP controller read lost its CPU owner or native counter"; return native;
  }
  const bool replay=request_.direct_pad_replay;
  const uint8_t applied=replay ? direct_pad_supply(0xb0,native) : native;
  if (!stream_error_.empty()) return native;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"ordinal\":" << seq << ",\"owner_ordinal\":" << owner
    << ",\"pc\":" << pc << ",\"opcode\":" << unsigned(opcode) << ",\"operand_address\":" << address
    << ",\"width\":" << unsigned(width) << ",\"native_word\":" << unsigned(native) << ",\"controller_word\":" << unsigned(applied)
    << ",\"replayed\":" << replay << '}';
  const auto& c=EMUCAP_NGP_PORT_TRACE;
  if (write_line(event_line(events_,c.opcode,c.opcode_hash,last_boundary_,tick,c.domain,p.str()))) {++ngp_next_port_; ++pad_events_;}
  return applied;
}

void EmucapRecording::ngp_input(const TLCS900H::EmucapNgpInputEvent& e,
                                std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  if (!active_ || !initial_boundary_written_ || !e.next.valid || epoch != epoch_ || e.next.ordinal != next_ordinal_ ||
      e.before.samples != expected_ngp_.samples || e.before.reads != expected_ngp_.reads ||
      now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "NGP input event differs from native execution frontier";
    return;
  }
  if (e.frame_sample) {
    if (ngp_frames_with_input_ != completed_frames_ || e.value > 255 ||
        (!request_.input_masks.empty() && e.value != request_.input_masks.at(completed_frames_))) {
      stream_error_ = "NGP frame input differs from the supplied movie or frame boundary";
      return;
    }
    ++ngp_frames_with_input_;
    ++expected_ngp_.samples;
  } else {
    if (!next_ordinal_ || ngp_frames_with_input_ != completed_frames_ + 1) {
      stream_error_ = "NGP input operand lacks a frame sample or CPU dispatch";
      return;
    }
    ++expected_ngp_.reads;
  }
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"samples\":" << e.before.samples << ",\"reads\":" << e.before.reads
    << ",\"next_cpu_ordinal\":" << e.next.ordinal << ",\"frame_sample\":" << e.frame_sample
    << ",\"address\":" << e.address << ",\"width\":" << unsigned(e.width) << ",\"value\":" << e.value
    << ",\"pc\":" << e.pc << ",\"opcode\":" << unsigned(e.opcode) << "}";
  const auto& c = EMUCAP_NGP_INPUT_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.next.tick, c.domain, p.str()))) ++pad_events_;
}

void EmucapRecording::ngp_instruction(const TLCS900H::EmucapNgpInstruction& op,
                                      std::uint64_t epoch, std::uint64_t now_ms) {
  if (!accept_dispatch(op.position, epoch, now_ms)) return;
  if (request_.matches_first_after_load && !dispatches_ && !request_.matches_first_after_load()) {
    stream_error_ = "first restored NGP opcode or input differs from declared save alignment";
    return;
  }
  if (request_.trace == &EMUCAP_NGP_PROGRAM_TRACE && (!op.count || op.count > 16 || op.bytes[0] != op.opcode)) {
    stream_error_ = "noncontiguous or oversized TLCS program reads"; return;
  }
  static const char* const bank_regs[] = {"xwa", "xbc", "xde", "xhl"};
  static const char* const index_regs[] = {"xix", "xiy", "xiz", "xsp"};
  std::ostringstream payload;
  payload << "{\"ordinal\":" << op.position.ordinal << ",\"epoch\":" << epoch << ",\"pc\":" << op.pc
          << ",\"opcode\":" << unsigned(op.opcode) << ",\"sr\":" << op.sr << ",\"f_dash\":" << unsigned(op.f_dash);
  if (request_.trace == &EMUCAP_NGP_PROGRAM_TRACE) {
    static const char hex[] = "0123456789abcdef";
    for (unsigned part = 0; part < 2; ++part) {
      const auto* data = part ? op.sources : op.bytes;
      payload << (part ? ",\"program_sources\":\"" : ",\"program_bytes\":\"");
      for (unsigned i = 0; i < op.count; ++i) payload << hex[data[i] >> 4] << hex[data[i] & 15];
      payload << '"';
    }
  }
  for (unsigned bank = 0; bank < 4; ++bank)
    for (unsigned reg = 0; reg < 4; ++reg)
      payload << ",\"" << bank_regs[reg] << bank << "\":" << op.banks[bank][reg];
  for (unsigned reg = 0; reg < 4; ++reg)
    payload << ",\"" << index_regs[reg] << "\":" << op.index[reg];
  payload << '}';
  write_dispatch(op.position, payload.str());
}

void EmucapRecording::ws_instruction(const MDFN_IEN_WSWAN::EmucapWsInstruction& op,
                                     std::uint64_t epoch, std::uint64_t now_ms) {
  if (!accept_dispatch(op.position, epoch, now_ms)) return;
  if (request_.matches_first_after_load && !dispatches_ && !request_.matches_first_after_load()) {
    stream_error_ = "first restored WonderSwan opcode differs from declared save alignment";
    return;
  }
  ws_owner_tick_ = op.position.tick;
  static const char* const regs[] = {"ax", "cx", "dx", "bx", "sp", "bp", "si", "di"};
  static const char* const segments[] = {"es", "cs", "ss", "ds"};
  std::ostringstream payload;
  payload << "{\"ordinal\":" << op.position.ordinal << ",\"epoch\":" << epoch << ",\"pc\":" << op.pc
          << ",\"ip\":" << op.ip << ",\"flags\":" << op.flags << ",\"opcode\":" << unsigned(op.opcode)
          << ",\"rep_refetch\":" << (op.rep_refetch ? "true" : "false");
  if (request_.trace == &EMUCAP_WS_STREAM_TRACE) {
    const char digits[] = "0123456789abcdef";
    payload << ",\"stream_le\":\"";
    for(unsigned i = 0; i < op.stream_size; ++i) {
      const auto byte = op.stream[i];
      payload << digits[byte >> 4] << digits[byte & 15];
    }
    payload << '"';
  }
  if (emucap_ws_fetch_profile(request_.trace)) {
    payload << ",\"source_kind\":" << unsigned(op.fetch.kind) << ",\"file_offset\":" << op.fetch.file_offset
            << ",\"raw_byte\":" << unsigned(op.fetch.raw_byte);
  }
  for (unsigned i = 0; i < 8; ++i) payload << ",\"" << regs[i] << "\":" << op.regs[i];
  for (unsigned i = 0; i < 4; ++i) {
    payload << ",\"" << segments[i] << "\":" << op.segments[i] << ",\"bank" << i << "\":" << unsigned(op.banks[i]);
  }
  payload << '}';
  write_dispatch(op.position, payload.str());
}

void EmucapRecording::ws_latch(const MDFN_IEN_WSWAN::EmucapWsLatch& e, std::uint64_t count,
                               std::uint8_t value, std::uint64_t epoch) {
  if (!stream_error_.empty()) return;
  if (!active_ || !initial_boundary_written_ || epoch != epoch_ || count != expected_ws_latches_ ||
      !next_ordinal_ || next_ordinal_ - 1 != e.ordinal || ws_owner_tick_ > e.tick) {
    stream_error_ = "WonderSwan keypad latch has no matching V30MZ dispatch or counter";
    return;
  }
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"latches\":" << count
    << ",\"owner_ordinal\":" << e.ordinal << ",\"owner_tick\":" << ws_owner_tick_
    << ",\"pc\":" << e.pc << ",\"opcode\":" << unsigned(e.opcode)
    << ",\"selector\":" << unsigned(e.selector) << ",\"native_buttons\":" << e.buttons
    << ",\"native_word\":" << ((e.selector << 4) | e.native_latch)
    << ",\"applied_word\":" << unsigned(value) << ",\"replayed\":" << request_.direct_pad_replay << "}";
  const auto& c = EMUCAP_WS_KEYPAD_TRACE;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.tick, c.domain, p.str()))) {
    ++expected_ws_latches_;
    ++pad_events_;
  }
}

void EmucapRecording::pce_pad_read(const EmucapPcePadRead& read, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!accept_dispatch(read.position, epoch, now_ms)) return;
  if (!read.owner.valid || read.owner.tick > read.position.tick) {
    stream_error_ = "pce_pad_read_missing_owner";
    return;
  }
  std::ostringstream payload;
  payload << std::boolalpha << "{\"ordinal\":" << read.position.ordinal << ",\"epoch\":" << epoch
          << ",\"owner_ordinal\":" << read.owner.ordinal << ",\"owner_tick\":" << read.owner.tick
          << ",\"pc\":" << read.pc << ",\"opcode\":" << unsigned(read.opcode)
          << ",\"logical\":" << read.logical << ",\"physical\":" << read.physical
          << ",\"value\":" << unsigned(read.value) << ",\"nibble\":" << (read.value & 15)
          << ",\"sel\":" << read.sel << ",\"clr\":" << read.clr << '}';
  write_dispatch(read.position, payload.str());
}

void EmucapRecording::pce_instruction(const EmucapPceInstruction& op, std::uint64_t epoch,
                                      std::uint64_t now_ms) {
  if (!accept_dispatch(op.position, epoch, now_ms)) return;
  if (request_.pce_rti_position) {
    if (pending_rti_) {
      stream_error_ = "PCE RTI opcode has no matching native completion";
      return;
    }
    if (op.opcode == 0x40) {
      pending_rti_ = true;
      rti_owner_.before = op.position;
      rti_owner_.pc = op.pc;
      rti_owner_.p = op.p;
      rti_owner_.sp = op.s;
      rti_owner_.speed = op.speed;
      rti_owner_.stack_bank = op.mpr[1];
    }
  }
  if (pending_irq_) {
    const auto& e = pending_service_;
    if (op.position.ordinal != e.after.ordinal || op.position.tick != e.after.tick || op.pc != e.handler_pc ||
        op.s != e.handler_sp || op.p != e.handler_p || op.speed != e.speed ||
        op.mpr[1] != e.stack_bank || op.mpr[7] != e.vector_bank) {
      stream_error_ = "PCE IRQ handler M1 differs from actual accepted service";
      return;
    }
    pending_irq_ = false;
  }
  if (request_.matches_pce_save && !dispatches_ && !request_.matches_pce_save(op)) {
    stream_error_ = "first native HuC6280 dispatch differs from the declared save boundary";
    return;
  }
  std::ostringstream payload;
  payload << "{\"ordinal\":" << op.position.ordinal << ",\"epoch\":" << epoch
          << ",\"pc\":" << op.pc << ",\"physical\":" << op.physical << ",\"opcode\":" << unsigned(op.opcode)
          << ",\"a\":" << unsigned(op.a) << ",\"x\":" << unsigned(op.x) << ",\"y\":" << unsigned(op.y)
          << ",\"s\":" << unsigned(op.s) << ",\"p\":" << unsigned(op.p) << ",\"speed\":" << unsigned(op.speed);
  if (request_.trace == &EMUCAP_PCE_PROGRAM_TRACE) {
    static constexpr char digits[] = "0123456789abcdef";
    payload << ",\"program_le\":\"";
    for(unsigned i=0; i<op.program_size; ++i) payload << digits[op.program[i]>>4] << digits[op.program[i]&15];
    payload << '"';
  }
  if (request_.trace == &EMUCAP_PCE_FETCH_TRACE || request_.trace == &EMUCAP_PCE_PROGRAM_TRACE) {
    payload << ",\"source_kind\":" << unsigned(op.fetch.kind) << ",\"file_offset\":" << op.fetch.file_offset
            << ",\"raw_byte\":" << unsigned(op.fetch.raw_byte);
  }
  for (unsigned i = 0; i < 8; ++i) payload << ",\"mpr" << i << "\":" << unsigned(op.mpr[i]);
  payload << '}';
  write_dispatch(op.position, payload.str());
}

static bool same_pcfx_pad(const EmucapPcfxPadState& a, const EmucapPcfxPadState& b) {
  return a.publications == b.publications && a.reads == b.reads &&
         a.latch == b.latch && a.ready == b.ready;
}

bool EmucapRecording::pcfx_pad_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  const auto state = request_.pcfx_pad_position();
  if (!cpu || !cpu->valid || cpu->ordinal != next_ordinal_ || !state.valid ||
      state.reads > UINT64_MAX - state.publications || epoch != epoch_ ||
      (closing && (!same_pcfx_pad(pcfx_expected_, state) || replay_index_ != request_.poll_plan.size()))) {
    stream_error_ = "PC-FX direct pad topology, latch, counts or replay consumption differs at V810 fence";
    return false;
  }
  pcfx_expected_ = state;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"ordinal\":" << state.publications + state.reads
    << ",\"publications\":" << state.publications << ",\"reads\":" << state.reads
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"latch_word\":" << state.latch
    << ",\"ready\":" << state.ready << ",\"closing\":" << closing << '}';
  const auto& t = EMUCAP_PCFX_PAD_TRACE;
  return write_line(event_line(events_,t.fence,t.fence_hash,last_boundary_,cpu->tick,t.domain,p.str()));
}

std::uint32_t EmucapRecording::pcfx_pad_event(const EmucapTracePosition& cpu, const EmucapPcfxPadState& state,
    unsigned width, std::uint32_t address, std::uint32_t word, std::uint16_t value, std::uint64_t epoch) {
  if (!stream_error_.empty()) return word;
  if (!active_ || !initial_boundary_written_ || !cpu.valid || !state.valid || epoch != epoch_ ||
      !same_pcfx_pad(pcfx_expected_, state) || cpu.ordinal != next_ordinal_) {
    stream_error_ = "PC-FX transfer or read differs from native V810 and input counters";
    return word;
  }
  const bool replay = !width && request_.direct_pad_replay;
  const auto supplied = replay ? direct_pad_supply(0, word & 0xfff) : 0;
  if (!stream_error_.empty()) return word;
  const auto applied = replay ? (word & ~0xfffu) | supplied : word;
  if (width) {
    if ((width != 1 && width != 2) || address >= 128 || !(address & 0x42) || word != state.latch) {
      stream_error_ = "PC-FX data read differs from its direct port latch";
      return word;
    }
    ++pcfx_expected_.reads;
    if (!(address & 2)) pcfx_expected_.ready = false;
  } else {
    if ((word >> 28) != 15 || address || value) {
      stream_error_ = "PC-FX publication lacks the standard gamepad signature";
      return word;
    }
    ++pcfx_expected_.publications;
    pcfx_expected_.latch = applied;
    pcfx_expected_.ready = true;
  }
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"index\":" << state.publications + state.reads
    << ",\"kind\":" << (width ? 1 : 0) << ",\"next_cpu_ordinal\":" << cpu.ordinal
    << ",\"width\":" << width << ",\"address\":" << address << ",\"native_word\":" << word
    << ",\"applied_word\":" << applied << ",\"supplied_word\":" << supplied << ",\"value\":" << value
    << ",\"ready_before\":" << state.ready << ",\"replayed\":" << replay << '}';
  const auto& t = EMUCAP_PCFX_PAD_TRACE;
  if (write_line(event_line(events_,t.opcode,t.opcode_hash,last_boundary_,cpu.tick,t.domain,p.str()))) ++pad_events_;
  return applied;
}

bool EmucapRecording::ss_pad_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  const auto c=request_.ss_pad_position();
  if(!cpu || !cpu->valid || !c.valid || c.stage>4 || (closing && (c.samples!=ss_expected_.samples || c.reports!=ss_expected_.reports || c.aborts!=ss_expected_.aborts))) return false;
  ss_expected_=c;
  const auto& t=EMUCAP_SATURN_PAD_TRACE;
  std::ostringstream p;
  p<<std::boolalpha<<"{\"epoch\":"<<epoch<<",\"ordinal\":"<<c.samples+c.reports+c.aborts<<",\"samples\":"<<c.samples
   <<",\"reports\":"<<c.reports<<",\"aborts\":"<<c.aborts<<",\"next_cpu_ordinal\":"<<cpu->ordinal
   <<",\"stage\":"<<unsigned(c.stage)<<",\"packed\":"<<c.packed<<",\"closing\":"<<closing<<"}";
  return write_line(event_line(events_,t.fence,t.fence_hash,last_boundary_,cpu->tick,t.domain,p.str()));
}

void EmucapRecording::ss_pad_event(unsigned kind,const EmucapTracePosition& cpu,std::uint64_t index,std::uint64_t epoch,
              unsigned selector,unsigned bus,unsigned applied,bool replayed,unsigned high,unsigned low,unsigned last) {
  if (!stream_error_.empty()) return;
  if (!initial_boundary_written_ || !cpu.valid || epoch!=epoch_ || cpu.ordinal!=next_ordinal_ ||
      index!=ss_expected_.samples+ss_expected_.reports+ss_expected_.aborts ||
      (kind==0 && replayed!=request_.direct_pad_replay)) {
    stream_error_="Saturn INTBACK sample lacks its native CPU frontier or replay word"; return;
  }
  const auto& t=EMUCAP_SATURN_PAD_TRACE;
  std::ostringstream p;
  p<<std::boolalpha<<"{\"epoch\":"<<epoch<<",\"index\":"<<index<<",\"kind\":"<<kind
   <<",\"next_cpu_ordinal\":"<<cpu.ordinal<<",\"selector\":"<<selector<<",\"native_bus\":"<<bus
   <<",\"applied_bus\":"<<applied<<",\"supplied_word\":"<<(replayed?(applied&15):0)<<",\"replayed\":"<<replayed
   <<",\"report_high\":"<<high<<",\"report_low\":"<<low<<",\"last_oreg\":"<<last<<"}";
  if(write_line(event_line(events_,t.opcode,t.opcode_hash,last_boundary_,cpu.tick,t.domain,p.str()))) {
    ++pad_events_;
    if(kind==0) ++ss_expected_.samples;
    else if(kind==1) ++ss_expected_.reports;
    else ++ss_expected_.aborts;
  }
}

bool EmucapRecording::psx_pad_fence(const EmucapTracePosition* cpu, std::uint64_t epoch, bool closing) {
  const auto c = request_.psx_pad_counts();
  if (!cpu || !cpu->valid || !c.valid || !(c.direct_ports & 1) || epoch != epoch_ ||
      cpu->ordinal != next_ordinal_ || (closing && (c.bytes != serial_expected_.bytes ||
      c.polls != serial_expected_.polls || c.port0 != serial_expected_.port0 ||
      c.replies != serial_expected_.replies || c.direct_ports != serial_expected_.direct_ports ||
      replay_index_ != request_.poll_plan.size()))) {
    stream_error_ = "PSX serial counters, topology or replay length differ at CPU fence";
    return false;
  }
  if (!closing) serial_expected_ = c;
  const auto& contract = EMUCAP_PSX_PAD_TRACE;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"next_cpu_ordinal\":" << cpu->ordinal
    << ",\"bytes\":" << c.bytes << ",\"polls\":" << c.polls << ",\"port0_polls\":" << c.port0
    << ",\"reply0\":" << c.replies[0] << ",\"reply1\":" << c.replies[1]
    << ",\"direct_ports\":" << c.direct_ports << ",\"closing\":" << closing << "}";
  return write_line(event_line(events_,contract.fence,contract.fence_hash,last_boundary_,cpu->tick,contract.domain,p.str()));
}

void EmucapRecording::psx_pad_byte(const EmucapPsxPadByte& b, EmucapTracePosition edge,
                                   std::uint64_t service, std::uint64_t index, std::uint64_t epoch) {
  if (!stream_error_.empty()) return;
  if (!initial_boundary_written_ || !edge.valid || edge.tick > service || epoch != epoch_ ||
      edge.ordinal != next_ordinal_ || serial_expected_.bytes != index || b.port > 1 ||
      !(serial_expected_.direct_ports & (1u << b.port)) || b.phase < -1 || b.phase > 2 ||
      b.replayed != (!b.port && b.poll && request_.direct_pad_replay)) {
    stream_error_ = "PSX serial byte lost its port, native index or CPU frontier";
    return;
  }
  if (b.poll) {
    ++serial_expected_.polls;
    if (!b.port) ++serial_expected_.port0;
    serial_expected_.replies[b.port] = b.reply;
  }
  const auto& c = EMUCAP_PSX_PAD_TRACE;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"index\":" << index << ",\"next_cpu_ordinal\":" << edge.ordinal
    << ",\"service_tick\":" << service << ",\"port\":" << b.port << ",\"phase_plus_one\":" << b.phase + 1
    << ",\"pad_rx\":" << unsigned(b.received) << ",\"pad_tx\":" << unsigned(b.transmitted)
    << ",\"queued_before\":" << b.queued_before << ",\"queued_after\":" << b.queued_after
    << ",\"buttons\":" << b.buttons << ",\"reply\":" << b.reply << ",\"replayed\":" << b.replayed << "}";
  if (write_line(event_line(events_,c.opcode,c.opcode_hash,last_boundary_,edge.tick,c.domain,p.str()))) {
    ++serial_expected_.bytes;
    ++pad_events_;
  }
}

bool EmucapRecording::psx_transition_boundary(const EmucapTracePosition* cpu, std::uint64_t epoch, bool opening, bool closing) {
  if (!request_.psx_transition_position) return true;
  const auto counter = request_.psx_transition_position();
  if (!counter.valid || !cpu || !cpu->valid || epoch != epoch_ || counter.tick != cpu->tick ||
      cpu->ordinal != next_ordinal_ || (opening ? request_.reset_release && counter.ordinal != 0 :
      counter.ordinal != expected_transition_)) {
    stream_error_ = "PSX COP0 native transition count or CPU fence differs";
    return false;
  }
  if (opening) first_transition_ = expected_transition_ = counter.ordinal;
  frame_transition_start_ = counter.ordinal;
  if (!opening && !closing) return true;
  const auto& c = EMUCAP_PSX_COP0_TRACE;
  std::ostringstream p;
  p << std::boolalpha << "{\"epoch\":" << epoch << ",\"count\":" << counter.ordinal
    << ",\"next_cpu_ordinal\":" << cpu->ordinal << ",\"closing\":" << closing << "}";
  return write_line(event_line(events_, c.fence, c.fence_hash, last_boundary_, cpu->tick, c.domain, p.str()));
}

void EmucapRecording::psx_transition(const EmucapPsxTransitionEvent& event, std::uint64_t epoch, std::uint64_t now_ms) {
  if (!stream_error_.empty()) return;
  using Kind = EmucapPsxTransitionKind;
  const auto& e = event.transition;
  const bool owned = e.kind == Kind::instruction_exception || e.kind == Kind::rfe;
  const bool fetched = e.kind != Kind::fetch_address_error;
  if (!active_ || !initial_boundary_written_ || !request_.psx_transition_position || epoch != epoch_ ||
      event.index != expected_transition_ || event.index == UINT64_MAX || !e.cursor.valid ||
      e.cursor.ordinal != next_ordinal_ || (fetched && e.fetch_tick > e.cursor.tick) ||
      (owned && (!psx_owner_valid_ || psx_owner_.position.ordinal + 1 != e.cursor.ordinal ||
       psx_owner_.position.tick != e.fetch_tick || psx_owner_.pc != e.pc || psx_owner_.opcode != e.opcode ||
       psx_owner_.next_pc != e.next_pc || psx_owner_.branch_delay != e.branch_delay ||
       psx_owner_.sr != e.sr_before)) || now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    stream_error_ = "PSX COP0 admission lost its source opcode, transition count, or execution epoch";
    return;
  }
  if (expected_transition_ - frame_transition_start_ >= 32768) {
    stream_error_ = "PSX COP0 per-frame transition limit exceeded";
    ++dropped_;
    return;
  }
  const auto& c = EMUCAP_PSX_COP0_TRACE;
  std::ostringstream p;
  p << "{\"epoch\":" << epoch << ",\"index\":" << event.index << ",\"kind\":" << unsigned(e.kind)
    << ",\"next_cpu_ordinal\":" << e.cursor.ordinal << ",\"fetch_tick\":" << (fetched ? e.fetch_tick : 0)
    << ",\"tick\":" << e.cursor.tick << ",\"pc\":" << e.pc << ",\"next_pc\":" << e.next_pc
    << ",\"opcode\":" << (fetched ? e.opcode : 0) << ",\"branch_delay\":" << e.branch_delay
    << ",\"sr_before\":" << e.sr_before << ",\"sr_after\":" << e.sr_after << ",\"cause\":" << e.cause
    << ",\"epc\":" << e.epc << ",\"tar\":" << e.tar << ",\"bad_address\":" << e.bad_address
    << ",\"code\":" << e.code << ",\"handler\":" << e.handler << "}";
  psx_owner_valid_ = false;
  if (write_line(event_line(events_, c.opcode, c.opcode_hash, last_boundary_, e.cursor.tick, c.domain, p.str())))
    ++expected_transition_;
}

void EmucapRecording::psx_instruction(const EmucapPsxInstruction& op, std::uint64_t epoch,
                                      std::uint64_t now_ms) {
  const auto& position = op.position;
  if (!accept_dispatch(position, epoch, now_ms)) return;
  if (!dispatches_ && request_.matches_first_after_load && !request_.matches_first_after_load()) {
    stream_error_ = "first restored PSX dispatch differs from declared pipeline or preceding COP0 transitions";
    return;
  }
  if (request_.psx_transition_position) {
    psx_owner_ = op;
    psx_owner_.gpr = nullptr;  // never retain the live register file
    psx_owner_valid_ = true;
  }
  std::ostringstream payload;
  payload << "{\"ordinal\":" << position.ordinal << ",\"epoch\":" << epoch
          << ",\"pc\":" << op.pc << ",\"opcode\":" << op.opcode
          << ",\"next_pc\":" << op.next_pc << ",\"branch_delay\":" << op.branch_delay
          << ",\"hi\":" << op.hi << ",\"lo\":" << op.lo
          << ",\"load_target\":" << op.load_target << ",\"load_value\":" << op.load_value
          << ",\"sr\":" << op.sr << ",\"cause\":" << op.cause << ",\"epc\":" << op.epc;
  for (unsigned i = 0; i < 32; ++i) payload << ",\"gpr" << i << "\":" << op.gpr[i];
  payload << '}';
  write_dispatch(position, payload.str());
}

void EmucapRecording::write_dispatch(const EmucapTracePosition& position, const std::string& payload) {
  if (write_line(event_line(events_, request_.trace->opcode, request_.trace->opcode_hash,
                            last_boundary_, position.tick, request_.trace->domain, payload))) {
    ++dispatches_;
    ++next_ordinal_;
  }
}

EmucapRecordingEffect EmucapRecording::tick(
    std::uint64_t boundary,
    std::uint64_t now_ms, const EmucapTracePosition* position, std::uint64_t epoch, const EmucapMdZ80Status* z80, const MDFN_IEN_NGP::EmucapNgpZ80Status* ngp,
    const MDFN_IEN_SS::EmucapSaturnSlaveStatus* slave, const EmucapMdSchedulerPosition* joint, const EmucapCartridgeFetchFence* fetch) {
  if (!active_) return EmucapRecordingEffect::none;
  if (now_ms < started_ms_ || now_ms - started_ms_ > request_.limits.max_host_ms) {
    return terminal(
        "interrupted", "aborted", "adapter_error", "unverifiable", boundary,
        "host_deadline_exceeded", "frozen");
  }

  if (!initial_boundary_written_) {
    if (boundary != f_start_) {
      return terminal(
          "failed", "failed", "adapter_error", "unverifiable", boundary,
          "initial_boundary_mismatch", "frozen");
    }
    const EmucapRecordingEffect input = apply_movie_frame(0, boundary);
    if (input == EmucapRecordingEffect::terminal) return input;
    const EmucapRecordingEffect event = write_event(
        "frame_boundary", EMUCAP_RECORDING_FRAME_CONTRACT_SHA256, boundary, boundary);
    if (event == EmucapRecordingEffect::terminal) return event;
    if (request_.trace && !write_fence(position, epoch, false, z80, ngp, slave, joint, fetch)) return fail_stream(boundary);
    if (!psx_transition_boundary(position, epoch, true, false)) return fail_stream(boundary);
    if (!irq_fence(position, epoch, false) || !rti_fence(position, epoch, false) || !controller_fence(position, epoch, false) || !scu_fence(position, epoch, false)) return fail_stream(boundary);
    initial_boundary_written_ = true;
    return EmucapRecordingEffect::none;
  }

  const std::uint64_t expected = f_start_ + completed_frames_ + 1;
  if (boundary != expected || completed_frames_ >= request_.frames) {
    return terminal(
        "failed", "failed", "adapter_error", "unverifiable", boundary,
        "end_boundary_missed_or_regressed", "frozen");
  }

  // Reaching this callback proves the preceding guest interval completed, even if writing its
  // completion event fails. Preserve that execution fact separately from stream integrity.
  ++completed_frames_;
  f_end_ = boundary;
  final_frame_ = boundary;

  if (!stream_error_.empty()) return fail_stream(boundary);
  if (request_.trace == &EMUCAP_PCFX_BLOCK_TRACE) {
    if (!position || !position->valid || position->ordinal != next_ordinal_ || epoch != epoch_ ||
        (dispatches_ && position->tick < block_last_tick_)) {
      stream_error_ = "V810 block frame fence mismatch";
      return fail_stream(boundary);
    }
    if (!flush_pcfx_block()) return fail_stream(boundary);
  }
  const bool ending = completed_frames_ == request_.frames ||
      (request_.stop_on_frame_completed && completed_frames_ == request_.stop_occurrence);
  if (!psx_transition_boundary(position, epoch, false, ending)) return fail_stream(boundary);
  if (request_.pce_irq_position && !irq_frame_complete(position, epoch)) return fail_stream(boundary);
  if (ending && (!scu_fence(position, epoch, true) || !rti_fence(position, epoch, true) || !irq_fence(position, epoch, true) || !controller_fence(position, epoch, true))) return fail_stream(boundary);
  if (request_.trace && (ending || request_.trace == &EMUCAP_SATURN_SOUND_TRACE) && !write_fence(position, epoch, true, z80, ngp, slave, joint, fetch))
    return fail_stream(boundary);

  if (request_.include_frame_completed) {
    const std::uint64_t sequence = events_;
    const EmucapRecordingEffect completion = write_event(
        "frame_completed", EMUCAP_RECORDING_COMPLETED_CONTRACT_SHA256,
        boundary - 1, boundary);
    if (completion == EmucapRecordingEffect::terminal) return completion;
    if (request_.stop_on_frame_completed &&
        completed_records_ == request_.stop_occurrence) {
      has_stop_event_ = true;
      stop_sequence_ = sequence;
      stop_clock_tick_ = boundary;
      stop_frame_ = boundary - 1;
      stop_occurrence_ = completed_records_;
    }
  }

  if (has_stop_event_) {
    return terminal(
        "completed", "completed", "event_stop", "complete", boundary, "", "frozen");
  }
  if (completed_frames_ == request_.frames) {
    const std::uint64_t expected_events = request_.frames *
        (request_.include_frame_completed ? 2 : 1) + (request_.trace == &EMUCAP_PCFX_BLOCK_TRACE ? block_events_ + 2 : request_.trace ? dispatches_ + 2 : 0)
        + ((request_.saturn_shared || request_.ws_dma || request_.md_fm || request_.md_bus || request_.md_pad || request_.pce_pad || request_.ws_latch_count || request_.pcfx_pad_position || request_.ss_pad_position || request_.psx_pad_counts || request_.ngp_input_fence || request_.ngp_port_position) ? pad_events_ + 2 : 0)
        + (request_.trace == &EMUCAP_SATURN_SOUND_TRACE ? 2 * (request_.frames - 1) : 0)
        + (request_.saturn_scu ? scu_next - scu_first + 2 : 0)
        + (request_.pce_irq_position ? irq_events_ + 2 : 0)
        + (request_.md_service_history ? md_service_events_ + 2 : 0)
        + (request_.pce_rti_position ? rti_events_ + 2 : 0)
        + (request_.psx_transition_position ? expected_transition_ - first_transition_ + 2 : 0);
    if (events_ != expected_events || boundary_records_ != request_.frames ||
        (request_.include_frame_completed && completed_records_ != request_.frames)) {
      return terminal(
          "failed", "failed", "loss_detected", "lossy", boundary,
          "incomplete_interval", "frozen");
    }
    return terminal(
        "completed", "completed", "target_reached", "complete", boundary, "", "frozen");
  }

  const EmucapRecordingEffect input = apply_movie_frame(completed_frames_, boundary);
  if (input == EmucapRecordingEffect::terminal) return input;
  const EmucapRecordingEffect next_boundary = write_event(
      "frame_boundary", EMUCAP_RECORDING_FRAME_CONTRACT_SHA256, boundary, boundary);
  if (next_boundary == EmucapRecordingEffect::terminal) return next_boundary;
  if (request_.trace == &EMUCAP_SATURN_SOUND_TRACE && !write_fence(position, epoch, false, z80, ngp, slave, joint, fetch)) return fail_stream(boundary);
  return progress_due(now_ms) ? EmucapRecordingEffect::working : EmucapRecordingEffect::none;
}

bool EmucapRecording::progress_due(std::uint64_t now_ms) {
  if (now_ms >= last_progress_ms_ && now_ms - last_progress_ms_ < request_.limits.progress_interval_ms)
    return false;
  last_progress_ms_ = now_ms;
  return true;
}

EmucapRecordingEffect EmucapRecording::cancel(
    std::uint64_t boundary,
    std::uint64_t now_ms,
    const std::string& reason,
    const std::string& final_execution_state) {
  (void)now_ms;
  if (!active_) return EmucapRecordingEffect::none;
  return terminal(
      "interrupted", "aborted", "adapter_error", "unverifiable", boundary, reason,
      final_execution_state.c_str());
}

std::string EmucapRecording::progress_json() {
  std::ostringstream out;
  out << "{\"status\":\"working\",\"capture_id\":\"" << request_.capture_id
      << "\",\"sequence\":" << progress_sequence_++ << ",\"frame\":" << last_boundary_
      << ",\"frames\":" << completed_frames_
      << ",\"events\":" << events_ << ",\"bytes\":" << bytes_ << "}";
  return out.str();
}

EmucapRecordingResult EmucapRecording::result(std::uint64_t now_ms) const {
  EmucapRecordingResult result;
  result.status = status_;
  result.operation_outcome = operation_outcome_;
  result.execution_outcome = execution_outcome_;
  result.integrity = integrity_;
  result.reason = reason_;
  result.final_execution_state = final_execution_state_;
  result.f_start = f_start_;
  result.f_end = f_end_;
  result.final_frame = final_frame_;
  result.frames = completed_frames_;
  result.events = events_;
  result.bytes = bytes_;
  result.physical_bytes = physical_bytes_;
  result.dropped = dropped_;
  result.truncated = truncated_;
  result.wall_ms = now_ms >= started_ms_ ? now_ms - started_ms_ : 0;
  result.input_acquired = input_acquired_;
  result.input_released = input_released_;
  result.sink_released = sink_released_;
  result.has_stop_event = has_stop_event_;
  result.stop_sequence = stop_sequence_;
  result.stop_clock_tick = stop_clock_tick_;
  result.stop_frame = stop_frame_;
  result.stop_occurrence = stop_occurrence_;
  return result;
}

bool emucap_read_recording_input_movie(const std::string& path,
    std::uint64_t expected_bytes, std::string& text, std::string& error) {
  text.clear();
  if (expected_bytes < 1 || expected_bytes > 1024 * 1024) {
    error = "input_movie identity is invalid";
    return false;
  }
  std::ifstream input(path.c_str(), std::ios::in | std::ios::binary);
  if (!input) {
    error = "input_movie open failed";
    return false;
  }
  input.seekg(0, std::ios::end);
  if (!input || input.tellg() != static_cast<std::streamoff>(expected_bytes)) {
    error = "input_movie size or terminal newline mismatch";
    return false;
  }
  input.seekg(0, std::ios::beg);
  std::string bytes(static_cast<std::size_t>(expected_bytes) + 1, '\0');
  input.read(&bytes[0], static_cast<std::streamsize>(bytes.size()));
  if (input.bad() || input.gcount() != static_cast<std::streamsize>(expected_bytes)
      || bytes[static_cast<std::size_t>(expected_bytes) - 1] != '\n') {
    error = "input_movie size or terminal newline mismatch";
    return false;
  }
  bytes.resize(static_cast<std::size_t>(expected_bytes));
  text.swap(bytes);
  return true;
}
