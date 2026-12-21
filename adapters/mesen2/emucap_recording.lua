local M = {}

local FRAME_BOUNDARY_SHA256 = "498fcd52f2fa2327e0af9e9730b4314f0854a6047f57dcde16961b8a4ecb80cd"
local FRAME_COMPLETED_SHA256 = "a335a785a0c109cc7edc6ecab27ff429e386c2ad2eb34769cac4f9cc47378b91"
local OBJ_EVALUATION_SHA256 = "0d32bfc67347b3169fd77f9d30beb9c325c64db30f0081c628ba85646ebd763b"
local OBJ_HANDOFF_SHA256 = "ad23c438ee6400f5f9cab84d877f490abe24670769e50efd2bf67d932d329bbc"
local CPU_INSTRUCTION_SHA256 = "f936fa1f0509851d3394edf3e3f7d6db0e40dd4310531f2ae73ac4ba81c55af0"
local CONTENT_READ_SHA256 = "233b0c2291c335a96afcdcb2b0caa6ca8e21c9c79458c8441531a3dccee4c883"
local TRANSFER_ENABLE_SHA256 = "90678005dc54a82c200e9aef01404ca10430ee3a5a32916777cc484650bcdcc7"
local TRANSFER_ACCESS_SHA256 = "735c6cdf3c8cbddde4b754dc6eea6700888bb03e9cd3c77eda750c5f8a372e60"
local DEVICE_PORT_WRITE_SHA256 = "36ffca829da2ceb7f4b76f2d38b12331eade10014dd07ecd61f21403be8e4ca5"
local INTERRUPT_DELIVERY_SHA256 = "c00494d891e76c380bd782d897c5f5ab4b59d918d49c3a64d78d9d4255c11e38"
local OBJ_CONSUMPTION_SHA256 = "8969bf826c9b56b41a52266e8ba8453868e48b5ac3486f8b0cf499eb90cf0e2d"
local CGRAM_LOOKUP_SHA256 = "f9f507926817ef3d14de8ca4cfbfd05364afd78842cca7b04aaeffe094960795"
local BG_CHR_FETCH_SHA256 = "ee9aecc8a9aa130ee871e08785ea9f32de14172260c8993d0baa33f4f07fc68c"
local SNES_PPU_STATE_SHA256 = "21005a15437abd767cbeda5c7ede8741e2aeac4a006dafedede03a695377eaa2"
local BASE_CAPABILITY_REVISION = "20520b327e06f8ed30387f20f8609b861ceb4306ac1d955f6fb7a38b7489e885"
local SNES_STATE_CAPABILITY_REVISION = "89000c4b91750e4ad8317eb234ccc3e75a6c304978feb74daaedda8f2aa3ba7e"
local SNES_CAPABILITY_REVISION = "c7bc749b13517456b049a73a868bc662c54cc98e580cc306b873328fd842dc22"
local BASE_SNAPSHOT_CAPABILITY_REVISION = "7d673b3f299c2f5f8ba91cf12475385581ec6f18ad38efa1b25a6a3ef7cde08d"
local SNES_STATE_SNAPSHOT_CAPABILITY_REVISION = "76f79723be824e502f5be0f0188c1494b249694c340bc8112a04872845ded730"
local SNES_SNAPSHOT_CAPABILITY_REVISION = "151544f37bf2e72601429981e93fb8d45bd404a0e1501d26432b9cf29995e658"
local SNES_DEEP_CAPABILITY_REVISION = "9cb6540758c6f4a690371afc92c52803597183466ab0fc3486cbabc9e4287840"
local SNES_DEEP_SNAPSHOT_CAPABILITY_REVISION = "79af7faa13666068539eaa7749e021f2035cefca4e5f9c12548a70468abc92ee"
local SNES_REPEATABLE_CAPABILITY_REVISION = "4436231189dd28b27f252d8c1241ccdfc04ead72aca5b1f675c53ad5a6377511"
-- Core RecordingCapability::computed_revision covers the complete advertised surface.
local FRAME_ONLY_REVISIONS = {
  [SNES_STATE_CAPABILITY_REVISION] = "9d395efa47a8fd9aa233354cf843cddb26321e52d7f113124b9acacd9d17f07e",
  [SNES_CAPABILITY_REVISION] = "96dfe7c6fdc702dcb650d2e1251a20e2f9aca9a4c674a61bbaa42546d1f623c5",
  [SNES_STATE_SNAPSHOT_CAPABILITY_REVISION] = "cb17d9a46ab4f50c18090efe88841d86eec924683089b451301e4cf209400702",
  [SNES_SNAPSHOT_CAPABILITY_REVISION] = "c257a841cde44e9911d371a3e3521db1fe11e09dc5177075e76211605080fef2",
  [SNES_DEEP_CAPABILITY_REVISION] = "937dd07c8ee03de5a4e7bf5c4b0e243355bf7bc33404327b2f53180d8339a175",
  [SNES_DEEP_SNAPSHOT_CAPABILITY_REVISION] = "59e5b8f3c29fe258032eaadcca0ddea49fd47b23dd6a3d4c7e9d7311acd23787",
  [SNES_REPEATABLE_CAPABILITY_REVISION] = "d9d435fb15f480b20e84317d498a2e4011d22951d5f477613f1b6dabd28b0b5d",
}
local state_load_advertised = false
local capability_revision = BASE_CAPABILITY_REVISION
local semantic_advertised = false
local deep_advertised = false
local dispatch_advertised = false
local counter_fence_advertised = false
local spc_advertised = false
local poll_revision
local SPC_DISPATCH = "snes_spc_dispatch"
local SPC_FENCE = "snes_spc_instruction_counter_fence"
local dispatch_class, fence_class, counter_fence_class
local dispatch_system, register_class
local DISPATCH_SHA256 = "1599e36e85f59e89216ef564f12658ea92fbd8059dfe41ff1692a7d17fc73142"
local FENCE_SHA256 = "dc051ef2e96e27053a574de2cff7817e970a1e1f41c35376c538e1a13769424b"
local SPC_REVISIONS = {
  [SNES_DEEP_SNAPSHOT_CAPABILITY_REVISION] = "206b5e5cf4eef8312d693c00a0fb5b03ebc53009b9e679aab07204706d249695",
  [SNES_REPEATABLE_CAPABILITY_REVISION] = "c65d0db00a66037c59208f460b510ffda0444ed14b409c9b600cc1d26667c128",
}
local COUNTER_FENCE_REVISIONS = {
  [SNES_DEEP_SNAPSHOT_CAPABILITY_REVISION] = "482061a137b8eeb1351a0413439bbba2299174a263596ffede9c30ce4508c8b0",
  [SNES_REPEATABLE_CAPABILITY_REVISION] = "42087bc43b326f8ed19667d0cb23f71d5105cfa136b0963304f4bd809bfd9c75",
}
local DISPATCH_REVISIONS = {
  [SNES_DEEP_SNAPSHOT_CAPABILITY_REVISION] = "287273d74a621d916787c42c1bcbb06bf9f29c261cdc6abf0f04afffc10d23d5",
  [SNES_REPEATABLE_CAPABILITY_REVISION] = "2b6b192c1c59f006f9e59610eba048db554f046096d8599b734e49ff7c508630",
}
local INPUT_MOVIE_FORMAT = "frame-full-state-1"
local MAX_FRAMES = 5000
local MAX_EVENTS = 100000
local MAX_BYTES = 64 * 1024 * 1024
local MAX_LINE_BYTES = 64 * 1024
local MAX_HOST_MS = 250000
-- Longest one sink write may wait for the reader. A frame callback can send its closing fence and
-- its completion before returning; both waits and cleanup stay inside the 60-second Lua watchdog
-- that portable-settings.json configures. The operation deadline still bounds the whole capture.
local MAX_SINK_BUFFER_MS = 10000
local MAX_MOVIE_BYTES = 1024 * 1024
local MAX_BUTTONS_PER_FRAME = 32
local MAX_STATE_BYTES = 64 * 1024 * 1024
local MAX_SNAPSHOT_MEMBERS = 8
local MAX_SNAPSHOT_MEMBER_BYTES = 128 * 1024
local MAX_SNAPSHOT_TOTAL_BYTES = 1024 * 1024
local MAX_INITIAL_SNAPSHOT_MEMBERS = 1
local MAX_INITIAL_SNAPSHOT_MEMBER_BYTES = 128 * 1024
local MAX_INITIAL_SNAPSHOT_TOTAL_BYTES = 128 * 1024
local MAX_INITIAL_SNAPSHOT_CALLBACK_MS = 100
local MAX_TERMINAL_STATE_BYTES = 128 * 1024
local MAX_EVENT_FILTER_TERMS = 8
local PROGRESS_MS = 250

local OBJ_PAYLOAD_FIELDS = {
  { path = "cpu.pc", kind = "integer", min = 0, max = 0xffffff },
  { path = "cpu.a", kind = "integer", min = 0, max = 0xffff },
  { path = "cpu.x", kind = "integer", min = 0, max = 0xffff },
  { path = "cpu.y", kind = "integer", min = 0, max = 0xffff },
  { path = "cpu.sp", kind = "integer", min = 0, max = 0xffff },
  { path = "cpu.d", kind = "integer", min = 0, max = 0xffff },
  { path = "cpu.dbr", kind = "integer", min = 0, max = 0xff },
  { path = "cpu.k", kind = "integer", min = 0, max = 0xff },
  { path = "cpu.ps", kind = "integer", min = 0, max = 0xff },
  { path = "ppu.scanline", kind = "integer", min = 0, max = 0xffff },
  { path = "ppu.dot", kind = "integer", min = 0, max = 0xffff },
  { path = "ppu.hclock", kind = "integer", min = 0, max = 0xffffffff },
  { path = "forced_blank", kind = "boolean" },
}

local function int_field(path, max)
  return { path = path, kind = "integer", min = 0, max = max }
end

local CPU_INSTRUCTION_FIELDS = {
  int_field("pc", 0xffffff), int_field("opcode", 0xff), int_field("a", 0xffff),
  int_field("x", 0xffff), int_field("y", 0xffff), int_field("sp", 0xffff),
  int_field("d", 0xffff), int_field("dbr", 0xff), int_field("k", 0xff),
  int_field("ps", 0xff), { path = "emulation", kind = "boolean" },
  int_field("cpu_cycle", 0x1fffffffffffff),
}

local DISPATCH_FIELDS = { table.unpack(CPU_INSTRUCTION_FIELDS) }
DISPATCH_FIELDS[#DISPATCH_FIELDS + 1] = int_field("epoch", 0x1fffffffffffff)
DISPATCH_FIELDS[#DISPATCH_FIELDS + 1] = int_field("ordinal", 0x1fffffffffffff)
local FENCE_FIELDS = { int_field("epoch", 0x1fffffffffffff),
  int_field("ordinal", 0x1fffffffffffff), { path = "closing", kind = "boolean" } }

local COUNTER_FENCE_FIELDS = { table.unpack(FENCE_FIELDS) }
COUNTER_FENCE_FIELDS[#COUNTER_FENCE_FIELDS + 1] = int_field("native_count", 0x1fffffffffffff)

local CONTENT_READ_FIELDS = {
  int_field("bus_address", 0xffffff), int_field("content_offset", 0xffffffff),
  int_field("value", 0xff), int_field("operation", 9), int_field("pc", 0xffffff),
  int_field("cpu_cycle", 0x1fffffffffffff),
}

local TRANSFER_ENABLE_FIELDS = {
  int_field("written_mask", 0xff), int_field("channel", 7),
  { path = "hdma", kind = "boolean" }, { path = "direction_to_bus_a", kind = "boolean" },
  int_field("source", 0xffffff), int_field("destination", 0xffff), int_field("size", 0x10000),
  int_field("mode", 7), { path = "fixed", kind = "boolean" },
  { path = "decrement", kind = "boolean" }, int_field("pc", 0xffffff),
  int_field("table_address", 0xffff), int_field("hdma_bank", 0xff),
  { path = "hdma_indirect", kind = "boolean" },
  int_field("cpu_cycle", 0x1fffffffffffff),
}

local TRANSFER_ACCESS_FIELDS = {
  int_field("bus_address", 0xffffff), int_field("value", 0xff), int_field("operation", 9),
  int_field("channel", 7), { path = "hdma", kind = "boolean" },
}

local DEVICE_PORT_WRITE_FIELDS = {
  int_field("port", 0xffffff), int_field("value", 0xff), int_field("operation", 9),
  { path = "transfer_active", kind = "boolean" }, int_field("channel", 7),
  { path = "hdma", kind = "boolean" }, int_field("pc", 0xffffff),
  int_field("cpu_cycle", 0x1fffffffffffff),
}

local INTERRUPT_DELIVERY_FIELDS = {
  { path = "nmi", kind = "boolean" }, int_field("interrupted_pc", 0xffffff),
  int_field("handler_pc", 0xffffff), int_field("pc", 0xffffff), int_field("a", 0xffff),
  int_field("x", 0xffff), int_field("y", 0xffff), int_field("sp", 0xffff),
  int_field("d", 0xffff), int_field("dbr", 0xff), int_field("k", 0xff),
  int_field("ps", 0xff), { path = "emulation", kind = "boolean" },
  int_field("cpu_cycle", 0x1fffffffffffff),
}

local OBJ_CONSUMPTION_FIELDS = {
  int_field("memory_kind", 1), int_field("address", 0xffff), int_field("value", 0xff),
  int_field("scanline", 0xffff), int_field("dot", 0xffff), int_field("hclock", 0xffff),
}

local CGRAM_LOOKUP_FIELDS = {
  int_field("address", 0xff), int_field("value", 0x7fff), int_field("layer", 5),
  int_field("target", 2), int_field("pixel_x", 0xff), int_field("scanline", 0xffff),
  int_field("dot", 0xffff), int_field("hclock", 0xffff),
}

local BG_CHR_FETCH_FIELDS = {
  int_field("address", 0x7fff), int_field("value", 0xffff), int_field("layer", 3),
  int_field("scanline", 0xffff), int_field("dot", 0xffff), int_field("hclock", 0xffff),
}

local FILTERABLE_FIELDS = {
  snes_ppu_obj_consumption_read = {
    memory_kind = { min = 0, max = 1 },
    address = { min = 0, max = 0xffff },
  },
  snes_ppu_cgram_lookup = {
    address = { min = 0, max = 0xff },
    layer = { min = 0, max = 5 },
    target = { min = 0, max = 2 },
    pixel_x = { min = 0, max = 0xff },
    scanline = { min = 0, max = 0xffff },
  },
  snes_ppu_bg_chr_fetch = {
    address = { min = 0, max = 0x7fff },
    layer = { min = 0, max = 3 },
    scanline = { min = 0, max = 0xffff },
  },
}

local FILTERABLE_FIELD_ORDER = {
  snes_ppu_obj_consumption_read = { "memory_kind", "address" },
  snes_ppu_cgram_lookup = { "address", "layer", "target", "pixel_x", "scanline" },
  snes_ppu_bg_chr_fetch = { "address", "layer", "scanline" },
}

local NES_IRQ = require("emucap_nes_irq")
local SMS_SAVE = require("emucap_sms_save")
local NES_SAVE = require("emucap_nes_save")
local GB_SAVE = require("emucap_gb_save")
local GBA_SAVE = require("emucap_gba_save")
local GBA_IRQ = require("emucap_gba_irq")
local GB_IRQ = require("emucap_gb_irq")
local SMS_CART = require("emucap_sms_cartridge")
local NES_CART = require("emucap_nes_cartridge")
local GB_WRAM = require("emucap_gb_wram")
local RAM_WRITER = require("emucap_ram_writer")
M.ram_writer_profile = RAM_WRITER.selected
local WRAM = require("emucap_snes_wram")
local LINEAGE = WRAM.lineage
local Obj = require("emucap_snes_obj")
local dense_obj, lineage_revision
local JOINT = require("emucap_snes_joint")
local GB_FETCH = require("emucap_gb_fetch")
local gb_fetch_advertised
local GB_FETCH_FENCE = "gb_cartridge_fetch_fence"
local GB_FENCE_REVISIONS = {
  ["fd6a3f5496a56f16c8313a08dcc6109ea0a7f59c831fb2196254cbbb7c53e505"] = "5b6f439f2296d0f5fd0679e090020bf167248484d201b63073ec65b90decc703",
  ["91d3ffbf11b341c74ff8f51ef26a6eda22fbc9419637a188ab0f6df6fecc137b"] = "a14d298c8ca093339d8fcdba33c3c2cbb343ca84f7511bd974e1be62757d1c53",
  ["e24ecf1f363be05afe37ebcbbc2e5dd17d182c84e988eb57376c4c8ddfce64c6"] = "fb566609cd0971b25aad860da71de689d08d8df863dcca9c5bb06a014e421fa9",
 }
local GB_FETCH_REVISIONS = {
  ["ddf54ac4401b244ed0dd3bbb30a8e68bd2aac6727165322f40bbb3f8fa299521"] = "fd6a3f5496a56f16c8313a08dcc6109ea0a7f59c831fb2196254cbbb7c53e505",
  ["8ba2124596a26cdbcc62a3b836cbea4b8dd19c24adc9a28d133c58c2356a31d9"] = "91d3ffbf11b341c74ff8f51ef26a6eda22fbc9419637a188ab0f6df6fecc137b",
  ["0b62b8cfb6e9ba7dcee60f1aa686e8420b379463d9619d126731d0445f2a2d39"] = "e24ecf1f363be05afe37ebcbbc2e5dd17d182c84e988eb57376c4c8ddfce64c6",
}
local EVENT_CONTRACTS = {
  [GB_FETCH_FENCE] = {digest="d69c4e01b8be92b85fef34e483a82f66db4dbcf64d979be2650f28b9fc054533",clock=GB_FETCH.clock,
    payload_fields={int_field("epoch",0x1fffffffffffff),int_field("cpu_boundary_count",0x1fffffffffffff),
      {path="closing",kind="boolean"},int_field("opcodes",0x1fffffffffffff),int_field("operands",0x1fffffffffffff),
      {path="native_fetch_sha256",kind="sha256"}}},
  [GB_FETCH.class] = {digest="412ecc16ffab3397a56b0c80fdb7ef6dc9d331df5cf1d6e4c776e61d10b3245e", clock=GB_FETCH.clock,
    payload_fields={int_field("bus_address",0x7fff),int_field("content_offset",0x7fffff),int_field("value",255),
      {path="operand",kind="boolean"},int_field("epoch",0x1fffffffffffff),int_field("cpu_boundary_count",0x1fffffffffffff)}},
  snes_controller_poll_fence = {digest="d4034dbb50c16281b5d3e0aa4c252fc19127d7c2e8a11a2a99305298c0e707b6", clock="snes_master",
    payload_fields={int_field("epoch",9007199254740991), int_field("native_count",9007199254740991), {path="closing",kind="boolean"}, int_field("replay_count",2047)}},
  snes_controller_poll = {digest="48e8123ea0b805dc536f2b41deedc9025ad0e8942ab2204ed5d51a6b50db05cd", clock="snes_master",
    payload_fields={int_field("epoch",9007199254740991), int_field("ordinal",9007199254740991), int_field("native_frame",4294967295), int_field("port",0), int_field("selector",65535), int_field("supplied_word",4095), int_field("applied_word",4095), {path="replayed",kind="boolean"}}},
  frame_boundary = { digest = FRAME_BOUNDARY_SHA256, clock = "frame" },
  frame_completed = { digest = FRAME_COMPLETED_SHA256, clock = "frame", stoppable = true },
  snes_ppu_obj_evaluation_start = {
    digest = OBJ_EVALUATION_SHA256, clock = "snes_master", payload_fields = OBJ_PAYLOAD_FIELDS,
  },
  snes_ppu_obj_handoff = {
    digest = OBJ_HANDOFF_SHA256, clock = "snes_master", payload_fields = OBJ_PAYLOAD_FIELDS,
  },
  [SPC_DISPATCH] = {
    digest = "747c5d8282a5126b5cf418f300883928eb768d6f194deb28dbe0c862f85b7253",
    clock = "snes.spc700_cycle",
    payload_fields = {int_field("pc", 65535), int_field("opcode", 255), int_field("a", 255),
      int_field("x", 255), int_field("y", 255), int_field("sp", 255), int_field("psw", 255),
      int_field("epoch", 0x1fffffffffffff), int_field("ordinal", 0x1fffffffffffff)},
  },
  [SPC_FENCE] = {
    digest = "efe4b868a22664b4bfe9aebfdf395bbe9017c5ca8c8a3b19fbf9524416655ff4",
    clock = "snes.spc700_cycle", payload_fields = COUNTER_FENCE_FIELDS,
  },
  snes_cpu_dispatch = {
    digest = DISPATCH_SHA256, clock = "snes_master", payload_fields = DISPATCH_FIELDS,
  },
  snes_instruction_counter_fence = {
    digest = "9adb93c5780bbbf4eb3ffb45194c40b7ae62063fc230ef4a294b5ff8d14a5766", clock = "snes_master", payload_fields = COUNTER_FENCE_FIELDS,
  },
  snes_instruction_fence = {
    digest = FENCE_SHA256, clock = "snes_master", payload_fields = FENCE_FIELDS,
  },
  snes_cpu_instruction = {
    digest = CPU_INSTRUCTION_SHA256, clock = "snes_master", payload_fields = CPU_INSTRUCTION_FIELDS,
  },
  snes_content_read = {
    digest = CONTENT_READ_SHA256, clock = "snes_master", payload_fields = CONTENT_READ_FIELDS,
  },
  snes_transfer_enable = {
    digest = TRANSFER_ENABLE_SHA256, clock = "snes_master", payload_fields = TRANSFER_ENABLE_FIELDS,
  },
  snes_transfer_access = {
    digest = TRANSFER_ACCESS_SHA256, clock = "snes_master", payload_fields = TRANSFER_ACCESS_FIELDS,
  },
  snes_device_port_write = {
    digest = DEVICE_PORT_WRITE_SHA256, clock = "snes_master", payload_fields = DEVICE_PORT_WRITE_FIELDS,
  },
  snes_interrupt_delivery = {
    digest = INTERRUPT_DELIVERY_SHA256, clock = "snes_master", payload_fields = INTERRUPT_DELIVERY_FIELDS,
  },
  snes_ppu_obj_consumption_read = {
    digest = OBJ_CONSUMPTION_SHA256, clock = "snes_master", payload_fields = OBJ_CONSUMPTION_FIELDS,
    stoppable = true,
  },
  snes_ppu_cgram_lookup = {
    digest = CGRAM_LOOKUP_SHA256, clock = "snes_master", payload_fields = CGRAM_LOOKUP_FIELDS,
    stoppable = true,
  },
  snes_ppu_bg_chr_fetch = {
    digest = BG_CHR_FETCH_SHA256, clock = "snes_master", payload_fields = BG_CHR_FETCH_FIELDS,
    stoppable = true,
  },
}

EVENT_CONTRACTS[SMS_SAVE.fence]=SMS_SAVE.contract
EVENT_CONTRACTS[NES_SAVE.fence]=NES_SAVE.contract
EVENT_CONTRACTS[GB_SAVE.fence]=GB_SAVE.contract
EVENT_CONTRACTS[GBA_SAVE.fence]=GBA_SAVE.contract
for id,contract in pairs(GBA_IRQ.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(NES_IRQ.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(GB_IRQ.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(SMS_CART.program.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(SMS_CART.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(NES_CART.program.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(NES_CART.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(GB_WRAM.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(RAM_WRITER.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(WRAM.contracts) do EVENT_CONTRACTS[id]=contract end
for id,contract in pairs(JOINT.contracts) do EVENT_CONTRACTS[id]=contract end
local POLL_CONTEXT = "mesen_controller_poll_context"
local CONTEXT_REVISIONS = {
  ["8ba2124596a26cdbcc62a3b836cbea4b8dd19c24adc9a28d133c58c2356a31d9"] = "0b62b8cfb6e9ba7dcee60f1aa686e8420b379463d9619d126731d0445f2a2d39",
  ["f5bd0557434917056c3d4642f23b80438deb56da331a8ae4d5a1775a4abd1627"] = "14cb886c39f75f63064a28c2216b6cd1ced2cf23f8305e20082d697f739140ed",
  ["4538f348e739c573581f970a3a38a2f5e0946053059172f6634d9ba166fd76ca"] = "318ca65dc2564066ba71e36ad3bc4e5b667819f0419f0dac9d287122e63a1292",
  ["2e58349fa90286240c5c9dcdc2d43ab6662f5d28e6bff484d9744513a103b010"] = "3defce5b785eaa0889a0f3889c209e38f6987866b794098d5bce0cbffc837662",
  ["d0809e2fc0c83f8ead18f476db0dc3601e710b7d6b64ed4f04045dacaeb67e79"] = "f6ac50116f4ba27daffd3b0a9abf828228bf2fa06714bb1efe9fc109ba6e54a7",
  ["2d81287d4fdb5aa5689770bc0fc7b30154193837f0af540a155bd32ce72b5288"] = "7f63c71acbd4558e53a8a3a1a767d8da1e10f0bc60bb87be207fd1dc9eadbe7b",
  ["ebaf6cb112e70d73e92bff5a0241bee0d0b069a49879a9881dd9d2bc0b4a0256"] = "4b4c083b3d9c37e2bf01b12e3bfd9969718fedcd30c6d0406b115082d72a96f7",
  ["44fdc87a4f14bf8ebd46befbf812dd0b888d9fcc41929b7b6b741dd7979ecb55"] = "67996ebfe1f56f2a7037303d4d7f3138cf4758dff17e027ed991c6670d573563",
}
EVENT_CONTRACTS[POLL_CONTEXT] = {
  digest="535aee0cf34dc93916281f4fca7bd6914f2b9cbf63f657b62ef4dde2322dbb90", clock="mesen_master_clock",
  payload_fields={int_field("epoch",0x1fffffffffffff), int_field("ordinal",0x1fffffffffffff),
    int_field("debugger_generation",0x1fffffffffffff), int_field("main_cpu_boundary_count",0x1fffffffffffff),
    int_field("native_word",0xffff), int_field("replay_mask",0xffff)},
}
local JOINT_POLL = "snes_controller_poll_with_cpu"
local joint_fields = {table.unpack(EVENT_CONTRACTS.snes_controller_poll.payload_fields)}
joint_fields[#joint_fields+1] = int_field("next_cpu_ordinal", 0x1fffffffffffff)
EVENT_CONTRACTS[JOINT_POLL] = {digest="5924b3c46a0626aba883cf8fcb68ead1a21ae019693866f8b35cb56d78c40749", clock="snes_master", payload_fields=joint_fields}
local portable_input = require("emucap_portable_input")
local byte_fields = {table.unpack(joint_fields)}
for i,field in ipairs(byte_fields) do
  if field.path == "supplied_word" or field.path == "applied_word" then byte_fields[i] = int_field(field.path,255) end
end
local byte_fence_fields = {table.unpack(EVENT_CONTRACTS.snes_controller_poll_fence.payload_fields)}
byte_fence_fields[#byte_fence_fields+1] = int_field("cpu_tick",0x1fffffffffffff)
for _, profile in pairs(portable_input.profiles) do
  EVENT_CONTRACTS[profile.joint] = {digest=profile.joint_digest, clock="mesen_master_clock", payload_fields=byte_fields}
  EVENT_CONTRACTS[profile.fence] = {digest=profile.fence_digest, clock="mesen_master_clock", payload_fields=byte_fence_fields}
end
local nes_input = portable_input.profiles.nes
local function extend_byte_fields(id, fields)
  local contract = EVENT_CONTRACTS[id]
  contract.payload_fields = {table.unpack(contract.payload_fields)}
  for _, field in ipairs(fields) do
    contract.payload_fields[#contract.payload_fields+1] = int_field(field[1], field[2])
  end
end
extend_byte_fields(nes_input.joint, {{"native_word",255},{"replay_mask",255},{"debugger_generation",0x1fffffffffffff},
  {"topology_generation",0x1fffffffffffff},{"main_cpu_boundary_count",0x1fffffffffffff}})
extend_byte_fields(nes_input.fence, {{"topology_generation",0x1fffffffffffff},{"debugger_generation",0x1fffffffffffff},
  {"port0_type",2},{"port1_type",3}})




local function integer(value)
  return type(value) == "number" and value == math.floor(value)
end

local function digest(value)
  return type(value) == "string" and #value == 64 and not value:find("[^0-9a-fA-F]")
end

local function safe_id(value)
  return type(value) == "string" and #value >= 1 and #value <= 96
    and not value:find("[^A-Za-z0-9-]")
    and not value:find("^-") and not value:find("-$")
    and not value:find("--", 1, true)
end

local function copy_limits(limits)
  return {
    max_frames = limits.max_frames,
    max_events = limits.max_events,
    max_bytes = limits.max_bytes,
    max_line_bytes = limits.max_line_bytes,
    max_host_ms = limits.max_host_ms,
    progress_interval_ms = limits.progress_interval_ms,
  }
end

function M.capability(as_array, include_snes_semantic, include_terminal_snapshots, include_snes_deep,
    include_snes_state, repeatability_conditions, include_state_load, include_dispatch, system, exact_frame_park, spc_registers, cpu_registers)
  local snes_repeatable = repeatability_conditions ~= nil and (system == "snes" or system == nil)
  semantic_advertised = include_snes_semantic == true
  deep_advertised = include_snes_deep == true
  local state_advertised = include_snes_state == true
  state_load_advertised = state_advertised and include_state_load ~= false
  if deep_advertised then
    capability_revision = include_terminal_snapshots and SNES_DEEP_SNAPSHOT_CAPABILITY_REVISION
      or SNES_DEEP_CAPABILITY_REVISION
  elseif semantic_advertised then
    capability_revision = include_terminal_snapshots and SNES_SNAPSHOT_CAPABILITY_REVISION
      or SNES_CAPABILITY_REVISION
  elseif state_advertised then
    capability_revision = include_terminal_snapshots and SNES_STATE_SNAPSHOT_CAPABILITY_REVISION
      or SNES_STATE_CAPABILITY_REVISION
  else
    capability_revision = include_terminal_snapshots and BASE_SNAPSHOT_CAPABILITY_REVISION
      or BASE_CAPABILITY_REVISION
  end
  if snes_repeatable then
    assert(deep_advertised and include_terminal_snapshots and state_advertised,
      "repeatable recording requires the complete canonical SNES observation surface")
    capability_revision = SNES_REPEATABLE_CAPABILITY_REVISION
  end
  dispatch_advertised = include_dispatch == true and deep_advertised and include_terminal_snapshots
    and state_advertised and not state_load_advertised
  counter_fence_advertised = include_dispatch == true and exact_frame_park == true
  spc_advertised = dispatch_advertised and counter_fence_advertised and spc_registers == true
  if spc_advertised then
    capability_revision = SPC_REVISIONS[capability_revision]
  elseif dispatch_advertised then
    capability_revision = (counter_fence_advertised and COUNTER_FENCE_REVISIONS or DISPATCH_REVISIONS)[capability_revision]
  elseif state_advertised and not state_load_advertised then
    capability_revision = FRAME_ONLY_REVISIONS[capability_revision]
  end
  dispatch_system = include_dispatch and system ~= "snes" and system or nil
  dispatch_class, fence_class = "snes_cpu_dispatch", "snes_instruction_fence"
  if register_class then EVENT_CONTRACTS[register_class] = nil end
  register_class = nil
  if dispatch_system then
    local generic = require("emucap_dispatch")
    dispatch_class, fence_class = generic.class, generic.fence
    dispatch_advertised = true
    capability_revision = (counter_fence_advertised and generic.counter_revisions or generic.revisions)[dispatch_system == "nes" and "nes" or "launch"]
    EVENT_CONTRACTS[dispatch_class] = {digest=generic.dispatch_digest, clock=generic.clock,
      payload_fields={int_field("pc", 0xffffffff), int_field("opcode_prefix", 255),
        int_field("epoch", 0x1fffffffffffff), int_field("ordinal", 0x1fffffffffffff)}}
    local profile = generic.register_profiles[dispatch_system]
    if cpu_registers and counter_fence_advertised and profile then
      register_class = profile.class
      capability_revision = profile.revision
      EVENT_CONTRACTS[register_class] = generic.register_contract(profile)
    end
    EVENT_CONTRACTS.mesen_instruction_counter_fence = {digest="472061a15de102ae15d0e6fdf2f17d649d7b8227ced061b6cff6da7fff569cf5",
      clock=generic.clock, payload_fields=COUNTER_FENCE_FIELDS}
    EVENT_CONTRACTS[fence_class] = {digest=generic.fence_digest, clock=generic.clock, payload_fields=FENCE_FIELDS}
  end
  counter_fence_class = dispatch_system and "mesen_instruction_counter_fence" or "snes_instruction_counter_fence"
  local event_classes = {
    {
      id = "frame_boundary",
      contract_sha256 = FRAME_BOUNDARY_SHA256,
      clock_domains = as_array({ "frame" }),
      exact = true,
    },
    {
      id = "frame_completed",
      contract_sha256 = FRAME_COMPLETED_SHA256,
      clock_domains = as_array({ "frame" }),
      exact = true,
      stoppable = EVENT_CONTRACTS.frame_completed.stoppable,
    },
  }
  if semantic_advertised then
    event_classes[#event_classes + 1] = {
      id = "snes_ppu_obj_evaluation_start",
      contract_sha256 = OBJ_EVALUATION_SHA256,
      clock_domains = as_array({ "snes_master" }),
      exact = true,
    }
    event_classes[#event_classes + 1] = {
      id = "snes_ppu_obj_handoff",
      contract_sha256 = OBJ_HANDOFF_SHA256,
      clock_domains = as_array({ "snes_master" }),
      exact = true,
    }
  end
  if deep_advertised then
    for _, item in ipairs({
      { "snes_cpu_instruction", CPU_INSTRUCTION_SHA256 },
      { "snes_content_read", CONTENT_READ_SHA256 },
      { "snes_transfer_enable", TRANSFER_ENABLE_SHA256 },
      { "snes_transfer_access", TRANSFER_ACCESS_SHA256 },
      { "snes_device_port_write", DEVICE_PORT_WRITE_SHA256 },
      { "snes_interrupt_delivery", INTERRUPT_DELIVERY_SHA256 },
      { "snes_ppu_obj_consumption_read", OBJ_CONSUMPTION_SHA256, true },
      { "snes_ppu_cgram_lookup", CGRAM_LOOKUP_SHA256, true },
      { "snes_ppu_bg_chr_fetch", BG_CHR_FETCH_SHA256, true },
    }) do
      local event = {
        id = item[1], contract_sha256 = item[2],
        clock_domains = as_array({ "snes_master" }), exact = true,
        startable = item[1] == "snes_cpu_instruction" or nil,
        stoppable = EVENT_CONTRACTS[item[1]].stoppable or nil,
      }
      if item[3] then
        local fields = {}
        for _, path in ipairs(FILTERABLE_FIELD_ORDER[item[1]]) do
          local bounds = FILTERABLE_FIELDS[item[1]][path]
          fields[#fields + 1] = { path = path, kind = "u64_range", min = bounds.min, max = bounds.max }
        end
        event.filterable_fields = as_array(fields)
      end
      event_classes[#event_classes + 1] = event
    end
  end
  if dispatch_advertised then
    for _, id in ipairs({ dispatch_class, fence_class, counter_fence_advertised and counter_fence_class or nil,
        register_class or (spc_advertised and SPC_DISPATCH or nil), spc_advertised and SPC_FENCE or nil }) do
      event_classes[#event_classes + 1] = { id = id, contract_sha256 = EVENT_CONTRACTS[id].digest,
        clock_domains = as_array({ EVENT_CONTRACTS[id].clock }), exact = true }
    end
  end
  poll_revision = M.poll and M.poll.supported() and (spc_advertised or (M.poll.profile and register_class == M.poll.profile.cpu)) and M.poll.revisions[capability_revision]
  if poll_revision then
    for _, id in ipairs(M.poll.classes) do
      event_classes[#event_classes+1] = {id=id, contract_sha256=EVENT_CONTRACTS[id].digest,
        clock_domains=as_array({EVENT_CONTRACTS[id].clock}), exact=true}
    end
    capability_revision = poll_revision
  end
  local origins = { "next_frame_boundary", "reset_release" }
  if dispatch_advertised and not dispatch_system then origins[#origins+1] = "external_save_alignment" end
  if dispatch_system then
    origins = {"next_frame_boundary", "launch_first_instruction"}
    if dispatch_system == "nes" then origins[#origins+1] = "reset_release" end
  end
  if state_load_advertised then origins[#origins + 1] = "state_load" end
  local capability = {
    revision = capability_revision,
    origins = as_array(origins),
    units = as_array({ "frames" }),
    default_event_classes = as_array({ "frame_boundary" }),
    event_classes = as_array(event_classes),
    event_order = "guest_emission",
    class_accounting = true,
    warmup = {
      max_frames = MAX_FRAMES,
      transaction_event_classes = as_array({ "frame_boundary", "frame_completed" }),
      selectable_event_scopes = as_array({
        { id = "frame_boundary", scopes = as_array({ "transaction", "observation" }) },
        { id = "frame_completed", scopes = as_array({ "transaction", "observation" }) },
      }),
    },
    input_movie = {
      format = INPUT_MOVIE_FORMAT,
      port = 0,
      max_frames = MAX_FRAMES,
      max_bytes = MAX_MOVIE_BYTES,
      max_buttons_per_frame = MAX_BUTTONS_PER_FRAME,
    },
    limits = {
      max_frames = MAX_FRAMES,
      max_events = MAX_EVENTS,
      max_bytes = MAX_BYTES,
      max_line_bytes = MAX_LINE_BYTES,
      max_host_ms = MAX_HOST_MS,
      progress_interval_ms = PROGRESS_MS,
    },
  }
  if include_terminal_snapshots then
    capability.terminal_snapshots = {
      max_members = MAX_SNAPSHOT_MEMBERS,
      max_member_bytes = MAX_SNAPSHOT_MEMBER_BYTES,
      max_total_bytes = MAX_SNAPSHOT_TOTAL_BYTES,
    }
  end
  if deep_advertised then
    capability.initial_snapshots = {
      memory_types = as_array({ "snesWorkRam" }),
      start_positions = as_array({ "event_anchor" }),
      max_members = MAX_INITIAL_SNAPSHOT_MEMBERS,
      max_member_bytes = MAX_INITIAL_SNAPSHOT_MEMBER_BYTES,
      max_total_bytes = MAX_INITIAL_SNAPSHOT_TOTAL_BYTES,
      max_callback_ms = MAX_INITIAL_SNAPSHOT_CALLBACK_MS,
    }
  end
  if state_load_advertised then
    capability.state_load = {
      format = "mesen-savestate",
      max_bytes = MAX_STATE_BYTES,
      alignment = "restored_frame_boundary",
      requires_input_movie = true,
    }
  end
  if state_advertised then
    capability.terminal_state = {
      max_bytes = MAX_TERMINAL_STATE_BYTES,
      profiles = as_array({ {
        id = "snes_ppu",
        contract_sha256 = SNES_PPU_STATE_SHA256,
        groups = as_array({ "ppu" }),
      } }),
    }
  end
  if repeatability_conditions ~= nil and system == "gamegear" then
    local revisions = {
      ["4538f348e739c573581f970a3a38a2f5e0946053059172f6634d9ba166fd76ca"] = "ebaf6cb112e70d73e92bff5a0241bee0d0b069a49879a9881dd9d2bc0b4a0256",
      ["2e58349fa90286240c5c9dcdc2d43ab6662f5d28e6bff484d9744513a103b010"] = "44fdc87a4f14bf8ebd46befbf812dd0b888d9fcc41929b7b6b741dd7979ecb55",
    }
    capability_revision = assert(revisions[poll_revision], "SMS repeatability requires native CPU-bound input")
    capability.revision = capability_revision
    capability.repeatability = {profile="mesen_sms_repeatable", conditions_sha256=repeatability_conditions,
      origins=as_array({"next_frame_boundary"}), requires_input_movie=false}
  elseif snes_repeatable then
    capability.repeatability = {
      profile = "mesen_snes_repeatable",
      conditions_sha256 = repeatability_conditions,
      origins = as_array({ "reset_release" }),
      requires_input_movie = true,
    }
  end
  if poll_revision and not dispatch_system then
    capability.poll_replay = "snes_port0_poll_replay_v1"
    capability.poll_replay_origins = as_array({"reset_release", "external_save_alignment"})
  end
  if poll_revision and M.poll.context then
    capability_revision = assert(CONTEXT_REVISIONS[capability_revision], "unknown native poll context capability")
    capability.revision = capability_revision
    event_classes[#event_classes+1] = {id=POLL_CONTEXT, contract_sha256=EVENT_CONTRACTS[POLL_CONTEXT].digest,
      clock_domains=as_array({"mesen_master_clock"}), exact=true}
  end
  gb_fetch_advertised = M.gb_fetch_supported and system == "gb" and counter_fence_advertised and register_class == "gb_sm83_dispatch" and GB_FETCH_REVISIONS[capability_revision]
  if gb_fetch_advertised then
    local contract = EVENT_CONTRACTS[GB_FETCH.class]
    event_classes[#event_classes+1] = {id=GB_FETCH.class,contract_sha256=contract.digest,
      clock_domains=as_array({contract.clock}),exact=true}
    capability_revision = gb_fetch_advertised
    if M.gb_fetch_interval then
      local fence = EVENT_CONTRACTS[GB_FETCH_FENCE]
      event_classes[#event_classes+1] = {id=GB_FETCH_FENCE,contract_sha256=fence.digest,
        clock_domains=as_array({fence.clock}),exact=true}
      capability_revision = assert(GB_FENCE_REVISIONS[capability_revision])
    end
    capability.revision = capability_revision
  end
  local irq_profiles = dispatch_system == "gba" and {GBA_IRQ} or dispatch_system == "nes" and {NES_IRQ,NES_IRQ.apu,NES_IRQ.dmc} or {}
  for _,profile in ipairs(irq_profiles) do
    if profile.interval and profile.revisions[capability_revision] then
      for _,id in ipairs({profile.block,profile.fence}) do
        local contract=EVENT_CONTRACTS[id]
        event_classes[#event_classes+1]={id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
      end
      capability_revision=profile.revisions[capability_revision]
      capability.revision=capability_revision
    end
  end
  if GB_IRQ.interval and gb_fetch_advertised and GB_IRQ.revisions[capability_revision] then
    for _, id in ipairs({GB_IRQ.block,GB_IRQ.fence}) do
      local contract = EVENT_CONTRACTS[id]
      event_classes[#event_classes+1] = {id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision = GB_IRQ.revisions[capability_revision]
    capability.revision = capability_revision
  end
  if GB_IRQ.source.interval and gb_fetch_advertised and GB_IRQ.source.revisions[capability_revision] then
    for _, id in ipairs({GB_IRQ.source.block,GB_IRQ.source.fence}) do
      local contract = EVENT_CONTRACTS[id]
      event_classes[#event_classes+1] = {id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision = GB_IRQ.source.revisions[capability_revision]
    capability.revision = capability_revision
  end
  if JOINT.interval and spc_advertised and JOINT.revisions[capability_revision] then
    for _, id in ipairs({JOINT.block,JOINT.fence}) do
      local contract = EVENT_CONTRACTS[id]
      event_classes[#event_classes+1] = {id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision = JOINT.revisions[capability_revision]
    capability.revision = capability_revision
  end
  if WRAM.interval and spc_advertised and WRAM.revisions[capability_revision] then
    for _, id in ipairs({WRAM.block,WRAM.fence,WRAM.guarded.fence}) do
      local contract = EVENT_CONTRACTS[id]
      event_classes[#event_classes+1] = {id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision = WRAM.revisions[capability_revision]
    capability.revision = capability_revision
  end
  if M.sms_save and SMS_SAVE.revisions[capability_revision] then
    origins[#origins+1]="external_save_alignment"
    event_classes[#event_classes+1]={id=SMS_SAVE.fence,contract_sha256=SMS_SAVE.contract.digest,
      clock_domains=as_array({SMS_SAVE.contract.clock}),exact=true}
    capability.poll_replay="sms_z80_port_read_replay_v1"
    capability.poll_replay_origins=as_array({"external_save_alignment"})
    capability_revision=SMS_SAVE.revisions[capability_revision]
    capability.revision=capability_revision
  end
  if M.nes_save and NES_SAVE.revisions[capability_revision] then
    origins[#origins+1]="external_save_alignment"
    event_classes[#event_classes+1]={id=NES_SAVE.fence,contract_sha256=NES_SAVE.contract.digest,
      clock_domains=as_array({NES_SAVE.contract.clock}),exact=true}
    capability_revision=NES_SAVE.revisions[capability_revision]
    if poll_revision and capability_revision=="47ee57240285d4a080a3fb4efd1af9145f8d6477b4e55920c5dd20a61d1d36bf" then
      capability.poll_replay="nes_port0_poll_replay_v1"
      capability.poll_replay_origins=as_array({"external_save_alignment"})
      capability_revision="81c572691cb078a9aaf2455dc979df94c84a44ba00edbb6e92c5fa997c3e7e64"
    end
    capability.revision=capability_revision
  end
  if M.gb_save and GB_SAVE.revisions[capability_revision] then
    origins[#origins+1]="external_save_alignment"
    event_classes[#event_classes+1]={id=GB_SAVE.fence,contract_sha256=GB_SAVE.contract.digest,
      clock_domains=as_array({GB_SAVE.contract.clock}),exact=true}
    capability_revision=GB_SAVE.revisions[capability_revision]
    if M.poll and M.poll.context and capability_revision=="68f2eb6051620acde8144180b925349fbebbfc2ec13b334826a0b53f77091529" then
      capability.poll_replay="gb_p1_poll_replay_v1"
      capability.poll_replay_origins=as_array({"external_save_alignment"})
      capability_revision="9fc522eb6b99edd09cdbaa3a0bf2b273fba4b8ccb1619ae022f0253731dadf2d"
    end
    capability.revision=capability_revision
  end
  if M.gba_save and GBA_SAVE.revisions[capability_revision] then
    origins[#origins+1]="external_save_alignment"
    event_classes[#event_classes+1]={id=GBA_SAVE.fence,contract_sha256=GBA_SAVE.contract.digest,
      clock_domains=as_array({GBA_SAVE.contract.clock}),exact=true}
    capability_revision=GBA_SAVE.revisions[capability_revision]
    if M.poll and M.poll.context and capability_revision == "73a58ca77129028a321bb7c7e861dc541e6f673eb3fd3108cd7435783e1e921a" then
      capability.poll_replay = "gba_keyinput_poll_replay_v1"
      capability.poll_replay_origins = as_array({"external_save_alignment"})
      capability_revision = "1e992e5955ff9704a0e882a2c05fa45be4fd62bb575dc16c548b966366217000"
    end
    capability.revision=capability_revision
  end
  if SMS_CART.interval and SMS_CART.revisions[capability_revision] then
    for _,id in ipairs({SMS_CART.block,SMS_CART.fence}) do
      local contract = SMS_CART.contracts[id]
      event_classes[#event_classes+1]={id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision=SMS_CART.revisions[capability_revision]
    capability.revision=capability_revision
  end
  if SMS_CART.program.interval and SMS_CART.program.revisions[capability_revision] then
    for _,id in ipairs({SMS_CART.program.block,SMS_CART.program.fence}) do
      local contract = SMS_CART.program.contracts[id]
      event_classes[#event_classes+1]={id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision=SMS_CART.program.revisions[capability_revision]
    capability.revision=capability_revision
  end
  if NES_CART.interval and NES_CART.revisions[capability_revision] then
    for _,id in ipairs({NES_CART.block,NES_CART.fence}) do
      local contract = NES_CART.contracts[id]
      event_classes[#event_classes+1]={id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision=NES_CART.revisions[capability_revision]
    capability.revision=capability_revision
  end
  if NES_CART.program.interval and NES_CART.program.revisions[capability_revision] then
    for _,id in ipairs({NES_CART.program.block,NES_CART.program.fence}) do
      local contract = NES_CART.program.contracts[id]
      event_classes[#event_classes+1]={id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision=NES_CART.program.revisions[capability_revision]
    capability.revision=capability_revision
  end
  if GB_WRAM.interval and GB_WRAM.revisions[capability_revision] then
    for _,id in ipairs({GB_WRAM.block,GB_WRAM.fence}) do
      local contract=GB_WRAM.contracts[id]
      event_classes[#event_classes+1]={id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision=GB_WRAM.revisions[capability_revision]
    capability.revision=capability_revision
  end
  if system == "gb" and repeatability_conditions ~= nil then
    assert(capability_revision == "027e16fef381a1871bd6e6f56e5a034903da118769cc41c5818659efaa3cc963",
      "GB repeatability requires the qualified SM83, P1, cartridge and WRAM capture surface")
    capability.repeatability = {
      profile = "mesen_gb_repeatable", conditions_sha256 = repeatability_conditions,
      origins = as_array({"launch_first_instruction", "next_frame_boundary"}), requires_input_movie = false,
    }
    capability_revision = "8ac7317d58b6f95a3511d838eb3846165bc989439083fa1553f5de99360c5d6e"
    capability.revision = capability_revision
  end
  M.nes_cold_repeatable = system=="nes" and repeatability_conditions~=nil
  if M.nes_cold_repeatable then
    assert(poll_revision and M.poll.profile, "NES repeatability requires a real controller latch")
    capability.repeatability={profile="mesen_nes_repeatable",conditions_sha256=repeatability_conditions,
      origins=as_array({"launch_first_instruction","next_frame_boundary"}),requires_input_movie=false}
    -- NROM also carries the saved-cartridge classes; UxROM qualifies without them.
    local repeatable_revisions = {
      ["ea05525b28395f9623f2e42bd691f196416969ea65b6d4276a072a26b3c30d09"]="54b4a9054eba31cb7824a7cddd79ac46960a78b4c22afdbd4792f632dc44a05a",
      ["2fa37443683119be7ac252719e8224e0b5c374217b0abcafab1dcc3f0295bc72"]="4b64f7651cf47857d9f0567f6aa68eec74c157c5cc4f3e8c927bb7419634e356",
    }
    capability_revision = assert(repeatable_revisions[capability_revision],
      "NES repeatability requires the qualified CPU, pad and cartridge capture surface")
    capability.revision=capability_revision
  end
  capability_revision = RAM_WRITER.advertise(capability, system, as_array)
  dense_obj = Obj.revisions[capability_revision]
  if dense_obj then
    capability_revision, capability.revision = dense_obj, dense_obj
    capability.limits.max_events, capability.limits.max_bytes = Obj.max_events, Obj.max_bytes
  end
  local lineage_ids
  lineage_revision, lineage_ids = LINEAGE.catalog(capability_revision, capability.repeatability ~= nil)
  if lineage_revision then
    for _, id in ipairs(lineage_ids) do
      local contract = EVENT_CONTRACTS[id]
      event_classes[#event_classes+1] = {id=id,contract_sha256=contract.digest,clock_domains=as_array({contract.clock}),exact=true}
    end
    capability_revision = lineage_revision
    capability.revision = capability_revision
  end
  return capability
end

function M.revision()
  return capability_revision
end

local function validate_event_classes(classes)
  if type(classes) ~= "table" then return nil, "event_classes must be an array" end
  local selected, order = {}, {}
  for _, class in ipairs(classes) do
    if type(class) ~= "table" or type(class.id) ~= "string" then
      return nil, "event_classes contains an invalid entry"
    end
    local contract = EVENT_CONTRACTS[class.id]
    local semantic = class.id == "snes_ppu_obj_evaluation_start"
      or class.id == "snes_ppu_obj_handoff"
    local deep = class.id:match("^snes_") and not semantic
    local dispatch = class.id == "snes_cpu_dispatch" or class.id == "snes_instruction_fence" or class.id == "snes_instruction_counter_fence"
    local generic = class.id == "mesen_cpu_dispatch" or class.id == "mesen_instruction_fence" or class.id == "mesen_instruction_counter_fence"
    if portable_input.classes[class.id] and (not M.poll or portable_input.classes[class.id] ~= M.poll.profile) then
      return nil, "controller read class does not match the loaded console"
    end
    if ((class.id == "snes_controller_poll" or class.id == JOINT_POLL or portable_input.classes[class.id] or class.id == "snes_controller_poll_fence") and not poll_revision)
        or ((class.id == SPC_DISPATCH or class.id == SPC_FENCE) and not spc_advertised)
        or (class.id == counter_fence_class and not counter_fence_advertised) or (generic and not dispatch_system) or (dispatch and not dispatch_advertised) or not contract or (semantic and not semantic_advertised) or (deep and not deep_advertised)
        or class.contract_sha256 ~= contract.digest or selected[class.id] then
      return nil, "event_classes do not match the advertised contracts"
    end
    selected[class.id] = true
    order[#order + 1] = class.id
  end
  if not selected.frame_boundary then
    return nil, "frame_boundary must be selected"
  end
  return selected, order
end

local function only_fields(value, allowed)
  for key in pairs(value) do
    if not allowed[key] then return false end
  end
  return true
end

local function dense_array(value)
  if type(value) ~= "table" then return false end
  local count = 0
  for key in pairs(value) do
    if not integer(key) or key < 1 then return false end
    count = count + 1
  end
  return count == #value
end

local function validate_event_filters(filters, selected)
  if filters == nil then return {} end
  if not dense_array(filters) then return nil, "event_filters must be a dense array" end
  local result, previous_class = {}, nil
  for _, filter in ipairs(filters) do
    if type(filter) ~= "table" or not only_fields(filter, { event_class = true, terms = true })
        or type(filter.event_class) ~= "string" or not selected[filter.event_class]
        or result[filter.event_class] or not dense_array(filter.terms)
        or #filter.terms < 1 or #filter.terms > MAX_EVENT_FILTER_TERMS
        or (previous_class and filter.event_class <= previous_class) then
      return nil, "event_filters must be canonical, unique, and select recorded classes"
    end
    local fields = FILTERABLE_FIELDS[filter.event_class]
    if not fields then return nil, "event class does not advertise payload filtering" end
    local terms, previous_path = {}, nil
    for _, term in ipairs(filter.terms) do
      if type(term) ~= "table"
          or not only_fields(term, { kind = true, path = true, start = true, length = true })
          or term.kind ~= "u64_range" or type(term.path) ~= "string"
          or not integer(term.start) or not integer(term.length) or term.length < 1
          or (previous_path and term.path <= previous_path) then
        return nil, "event filter terms must be canonical u64_range predicates"
      end
      local bounds = fields[term.path]
      if not bounds or term.start < bounds.min or term.start > bounds.max
          or term.length > bounds.max - term.start + 1 then
        return nil, "event filter range is outside the advertised payload field"
      end
      terms[#terms + 1] = term
      previous_path = term.path
    end
    result[filter.event_class] = terms
    previous_class = filter.event_class
  end
  return result
end

local function validate_event_arming(arming, selected, selected_order, warmup_frames, start_on)
  local scoped = warmup_frames > 0 or start_on ~= nil
  if not scoped then
    if arming ~= nil and (not dense_array(arming) or #arming > 0) then
      return nil, "event_arming requires warmup_frames or start_on"
    end
    local defaults = {}
    for _, id in ipairs(selected_order) do
      defaults[id] = (id == "frame_boundary" or id == "frame_completed")
        and "transaction" or "observation"
    end
    return defaults
  end
  if not dense_array(arming) or #arming ~= #selected_order then
    return nil, "event_arming must cover every selected event class"
  end
  local result = {}
  for index, entry in ipairs(arming) do
    local id = selected_order[index]
    if type(entry) ~= "table" or not only_fields(entry, { id = true, scope = true })
        or entry.id ~= id or not selected[id] or result[id]
        or (entry.scope ~= "transaction" and entry.scope ~= "observation") then
      return nil, "event_arming must be canonical and match selected event classes"
    end
    local boundary_class = id == "frame_boundary" or id == "frame_completed"
    if (not boundary_class and entry.scope ~= "observation")
        or (boundary_class and entry.scope == "observation"
          and (warmup_frames == 0 or start_on ~= nil)) then
      return nil, "event class does not advertise the requested warmup scope"
    end
    result[id] = entry.scope
  end
  return result
end

local function validate_limits(required_events, frames, limits, selected)
  local dense = dense_obj and selected[Obj.class] and selected.frame_completed
  if type(limits) ~= "table" then
    return nil, "bad_params", "limits must be an object"
  end
  local expected = {
    max_frames = frames,
    max_events = dense and Obj.max_events or MAX_EVENTS,
    max_bytes = dense and Obj.max_bytes or MAX_BYTES,
    max_line_bytes = MAX_LINE_BYTES,
    max_host_ms = MAX_HOST_MS,
    progress_interval_ms = PROGRESS_MS,
  }
  for name, ceiling in pairs(expected) do
    local value = limits[name]
    if not integer(value) or value < 1 or value > ceiling then
      return nil, "bad_params", name .. " is outside the advertised limit"
    end
  end
  if limits.max_frames ~= frames then
    return nil, "bad_params", "max_frames must equal the requested frame count"
  end
  if limits.max_events < required_events
      or limits.max_line_bytes > limits.max_bytes then
    return nil, "bad_params", "limits cannot contain the required frame stream"
  end
  if limits.progress_interval_ms < 10 or limits.progress_interval_ms >= limits.max_host_ms then
    return nil, "bad_params", "progress_interval_ms must be in 10..max_host_ms"
  end
  return copy_limits(limits)
end

local function read_movie(params, frames)
  if params == nil then return nil end
  if type(params) ~= "table" or params.format ~= INPUT_MOVIE_FORMAT or params.port ~= 0
      or params.frames ~= frames or not integer(params.bytes) or params.bytes < 1
      or params.bytes > MAX_MOVIE_BYTES or not digest(params.sha256)
      or type(params.path) ~= "string" or params.path == "" then
    return nil, "input_movie identity is invalid"
  end
  local file, open_error = io.open(params.path, "rb")
  if not file then return nil, "input_movie open failed: " .. tostring(open_error) end
  local text = file:read(params.bytes + 1)
  local closed = file:close()
  if not closed or type(text) ~= "string" or #text ~= params.bytes or text:sub(-1) ~= "\n" then
    return nil, "input_movie size or terminal newline mismatch"
  end

  local movie = {}
  local expected = 0
  for line in text:gmatch("([^\n]+)\n") do
    local offset, names = line:match("^(%d+):(.*)$")
    offset = tonumber(offset)
    if offset ~= expected then return nil, "input_movie offsets must be dense from zero" end
    local buttons = {}
    local previous = nil
    if names ~= "" then
      for button in (names .. ","):gmatch("([^,]*),") do
        if button == "" or button:find("[^a-z0-9_+%-]")
            or (previous and button <= previous) then
          return nil, "input_movie buttons are not canonical"
        end
        buttons[#buttons + 1] = button
        previous = button
      end
    end
    if #buttons > MAX_BUTTONS_PER_FRAME then
      return nil, "input_movie button count exceeds the advertised limit"
    end
    movie[#movie + 1] = buttons
    expected = expected + 1
  end
  if expected ~= frames then return nil, "input_movie frame count mismatch" end
  return movie
end

local function valid_save_alignment(a)
  if type(a) ~= "table" or type(a.emulation) ~= "boolean" then return false end
  local bounds = {pc=0xffffff, master_clock=0x1fffffffffffff, cpu_cycle=0x1fffffffffffff,
    a=0xffff, x=0xffff, y=0xffff, d=0xffff, db=0xff, sp=0xffff, p=0xff}
  for key, limit in pairs(bounds) do
    if not integer(a[key]) or a[key] < 0 or a[key] > limit then return false end
  end
  for key in pairs(a) do if key ~= "emulation" and not bounds[key] then return false end end
  return true
end

function M.validate(params, expected_launch_id, start_frame, now_ms)
  if type(params) ~= "table" then return nil, "bad_params", "params must be an object" end
  if not safe_id(params.capture_id) then
    return nil, "bad_params", "capture_id is invalid"
  end
  if type(expected_launch_id) ~= "string" or expected_launch_id == ""
      or params.launch_id ~= expected_launch_id then
    return nil, "bad_state", "launch_id does not match the active generation"
  end
  if not digest(params.request_digest_sha256) then
    return nil, "bad_params", "request_digest_sha256 must be a SHA-256"
  end
  if params.capability_revision ~= capability_revision then
    return nil, "unsupported", "capability revision mismatch"
  end
  if params.origin == "launch_first_instruction" and not dispatch_system
      or params.origin == "reset_release" and dispatch_system and dispatch_system ~= "nes" then
    return nil, "unsupported", "origin is not advertised by this runtime"
  end
  if params.origin ~= "next_frame_boundary" and params.origin ~= "launch_first_instruction" and params.origin ~= "reset_release"
      and params.origin ~= "external_save_alignment" and params.origin ~= "state_load"
      or params.origin == "state_load" and not state_load_advertised
      or params.origin == "external_save_alignment" and (not dispatch_advertised or dispatch_system and not (M.sms_save or M.gba_save or M.gb_save or M.nes_save)) then
    return nil, "unsupported", "origin is not advertised by this runtime"
  end
  if not integer(params.frames) or params.frames < 1 or params.frames > MAX_FRAMES then
    return nil, "bad_params", "frames must be an integer in 1.." .. MAX_FRAMES
  end
  local warmup_frames = params.warmup_frames or 0
  if not integer(warmup_frames) or warmup_frames < 0
      or warmup_frames + params.frames > MAX_FRAMES then
    return nil, "bad_params", "warmup_frames + frames must be in 1.." .. MAX_FRAMES
  end
  local total_frames = warmup_frames + params.frames
  if not integer(start_frame) or start_frame < 0 then
    return nil, "bad_state", "start frame must be a non-negative integer"
  end
  if type(now_ms) ~= "number" then return nil, "bad_state", "host time is unavailable" end

  local selected, selected_order = validate_event_classes(params.event_classes)
  local event_error = selected_order
  if not selected then return nil, "unsupported", event_error end
  if not RAM_WRITER.valid(params, selected, #selected_order) then
    return nil, "unsupported", "RAM writer capture requires its four unfiltered classes at launch or a native frame boundary"
  end
  if selected[GBA_IRQ.block] or selected[GBA_IRQ.fence] then
    if not (GBA_IRQ.interval and selected[GBA_IRQ.block] and selected[GBA_IRQ.fence]
        and selected.gba_arm7tdmi_dispatch and selected.mesen_instruction_counter_fence
        and selected.frame_boundary and selected.frame_completed and #selected_order == 6)
        or (params.origin ~= "next_frame_boundary" and params.origin ~= "launch_first_instruction")
        or warmup_frames ~= 0 or params.start_on or params.stop_on or params.input_movie or params.poll_replay
        or (params.event_filters and #params.event_filters > 0) then
      return nil,"unsupported","GBA IRQ capture requires a complete CPU and IRQ frame window"
    end
  end
  local nes_profile = NES_IRQ.selected(selected)
  if nes_profile then
    if not (nes_profile.interval and selected[nes_profile.block] and selected[nes_profile.fence] and selected.frame_completed)
        or #selected_order ~= 4 or (params.origin ~= "next_frame_boundary" and params.origin ~= "launch_first_instruction") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","NES IRQ recording requires a complete native frame or initial launch window"
    end
  end
  if selected[GB_IRQ.block] or selected[GB_IRQ.fence] then
    if not (GB_IRQ.interval and selected[GB_IRQ.block] and selected[GB_IRQ.fence] and selected.frame_completed)
        or #selected_order ~= 4 or (params.origin ~= "next_frame_boundary" and params.origin ~= "launch_first_instruction") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","GB IRQ recording requires a complete native frame or initial launch window"
    end
  end
  if selected[GB_IRQ.source.block] or selected[GB_IRQ.source.fence] then
    if not (GB_IRQ.source.interval and selected[GB_IRQ.source.block] and selected[GB_IRQ.source.fence] and selected.frame_completed)
        or #selected_order ~= 4 or (params.origin ~= "next_frame_boundary" and params.origin ~= "launch_first_instruction") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","GB IRQ recording requires a complete native frame or initial launch window"
    end
  end
  if selected[JOINT.block] or selected[JOINT.fence] then
    if not (JOINT.interval and selected[JOINT.block] and selected[JOINT.fence] and selected.frame_completed)
        or #selected_order ~= 4 or (params.origin ~= "next_frame_boundary" and params.origin ~= "reset_release") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","SNES joint recording requires its four classes at a reset or native frame boundary"
    end
  end
  if selected[SMS_CART.block] or selected[SMS_CART.fence] then
    if not (SMS_CART.interval and selected[SMS_CART.block] and selected[SMS_CART.fence] and selected.frame_completed)
        or params.input_movie or params.poll_replay or params.initial_state or params.save_start or #selected_order ~= 4
        or params.origin ~= "next_frame_boundary" or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","SMS cartridge capture requires four classes and an unfiltered frame boundary"
    end
  end
  if selected[SMS_CART.program.block] or selected[SMS_CART.program.fence] then
    if not (SMS_CART.program.interval and selected[SMS_CART.program.block] and selected[SMS_CART.program.fence] and selected.frame_completed)
        or params.input_movie or params.poll_replay or params.initial_state or params.save_start or #selected_order ~= 4
        or params.origin ~= "next_frame_boundary" or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","SMS cartridge capture requires four classes and an unfiltered frame boundary"
    end
  end
  if selected[NES_CART.block] or selected[NES_CART.fence] then
    if not (NES_CART.interval and selected[NES_CART.block] and selected[NES_CART.fence] and selected.frame_completed)
        or params.input_movie or params.poll_replay or params.initial_state or params.save_start or #selected_order ~= 4
        or (params.origin ~= "next_frame_boundary" and params.origin ~= "reset_release") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","NES cartridge capture requires four classes and an unfiltered reset or frame boundary"
    end
  end
  if selected[NES_CART.program.block] or selected[NES_CART.program.fence] then
    if not (NES_CART.program.interval and selected[NES_CART.program.block] and selected[NES_CART.program.fence] and selected.frame_completed)
        or params.input_movie or params.poll_replay or params.initial_state or params.save_start or #selected_order ~= 4
        or (params.origin ~= "next_frame_boundary" and params.origin ~= "reset_release") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","NES cartridge capture requires four classes and an unfiltered reset or frame boundary"
    end
  end
  if selected[GB_WRAM.block] or selected[GB_WRAM.fence] then
    if not (GB_WRAM.interval and selected[GB_WRAM.block] and selected[GB_WRAM.fence] and selected.frame_completed)
        or params.input_movie or params.poll_replay or params.initial_state or params.save_start or #selected_order ~= 4 or (params.origin ~= "next_frame_boundary" and params.origin ~= "launch_first_instruction") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","GB WRAM recording requires its four classes at a launch or native frame boundary"
    end
  end
  if LINEAGE.requested(selected) then
    local profile = LINEAGE.selected(selected)
    if not (lineage_revision and profile and LINEAGE.can_arm(profile) and selected[profile.fence] and selected.frame_completed)
        or (profile.output and not selected[profile.output]) or #selected_order ~= (profile.output and 5 or 4)
        or params.poll_replay or params.initial_state or params.save_start
        or (params.origin ~= "next_frame_boundary" and params.origin ~= "reset_release") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","SNES PPU lineage requires its complete unfiltered class set at a reset or native frame boundary"
    end
  end
  if selected[WRAM.block] or selected[WRAM.fence] or selected[WRAM.guarded.fence] then
    if not (WRAM.interval and selected[WRAM.block] and (selected[WRAM.fence] or selected[WRAM.guarded.fence]) and not (selected[WRAM.fence] and selected[WRAM.guarded.fence]) and selected.frame_completed)
        or params.input_movie or params.poll_replay or params.initial_state or params.save_start or #selected_order ~= 4 or (params.origin ~= "next_frame_boundary" and params.origin ~= "reset_release") or warmup_frames ~= 0
        or params.start_on or params.stop_on or params.event_filters and #params.event_filters > 0 then
      return nil,"unsupported","SNES WRAM recording requires its four classes at a reset or native frame boundary"
    end
  end
  local gb_fence = selected[GB_FETCH_FENCE]
  if gb_fence and not (selected[GB_FETCH.class] and M.gb_fetch_interval) then
    return nil, "bad_params", "native GB fetch fences require the cartridge fetch stream"
  end
  if selected[GB_FETCH.class] and not (gb_fetch_advertised and #selected_order == (gb_fence and 6 or 5)
      and selected.gb_sm83_dispatch and selected.mesen_instruction_counter_fence and selected.frame_completed
      and params.origin == "next_frame_boundary" and warmup_frames == 0
      and not params.start_on and not params.stop_on and not params.input_movie
      and not (params.event_filters and #params.event_filters > 0)) then
    return nil, "bad_params", "GB PRG fetch requires a complete joined SM83 next-frame interval"
  end
  local context = selected[POLL_CONTEXT]
  if context and not (poll_revision and M.poll and M.poll.context and selected[M.poll.joint]) then
    return nil, "bad_params", "native poll context requires this console's joint CPU and input interval"
  end
  local joint_class_count = context and 7 or 6
  local sms_poll = M.sms_save and M.poll and selected[SMS_SAVE.fence] and selected[M.poll.joint]
    and selected[M.poll.fence] and context and params.origin == "external_save_alignment"
  local nes_poll = selected[NES_SAVE.fence] and selected.nes_controller_latch_with_cpu
    and selected.nes_controller_latch_fence and not context and params.origin == "external_save_alignment"
  local gb_poll = selected[GB_SAVE.fence] and selected.gb_p1_read_with_cpu
    and selected.gb_p1_read_fence and context and params.origin == "external_save_alignment"
  local gba_poll = selected[GBA_SAVE.fence] and selected.gba_keyinput_read_with_cpu
    and selected.gba_keyinput_read_fence and context and params.origin == "external_save_alignment"
  if params.poll_replay then
    local plan = params.poll_replay
    local snes_poll = selected[JOINT_POLL] and (params.origin == "reset_release" or params.origin == "external_save_alignment")
    local format = sms_poll and "sms_z80_port_read_replay_v1" or nes_poll and "nes_port0_poll_replay_v1" or gb_poll and "gb_p1_poll_replay_v1" or gba_poll and "gba_keyinput_poll_replay_v1" or snes_poll and "snes_port0_poll_replay_v1"
    if not format or type(plan) ~= "table" or plan.format ~= format or type(plan.entries) ~= "table" or #plan.entries > 1024 then
      return nil, "bad_params", "invalid controller replay plan for the selected CPU and origin"
    end
    for _, row in ipairs(plan.entries) do
      if type(row) ~= "table" or not integer(row.controller_word) or row.controller_word < 0
          or (sms_poll and (row.controller_word>255 or not integer(row.selector) or row.selector<0 or row.selector>255 or
              (M.poll.joint=="gg_controller_read_with_cpu" and row.selector~=0 and row.selector~=0xc0 and row.selector~=0xdc) or
              (M.poll.joint=="sms_controller_read_with_cpu" and (row.selector&0xc1)~=0xc0)))
          or (nes_poll and (row.selector ~= 0x4016 or row.controller_word > 255))
          or (gb_poll and (row.controller_word > 255 or row.selector ~= (0xff00 | (row.controller_word & 0x30))))
          or (gba_poll and (row.selector ~= 0x130 and row.selector ~= 0x131 or row.controller_word > 255))
          or (snes_poll and (row.selector ~= 0x4016 or row.controller_word > 4095)) then
        return nil, "bad_params", "invalid selector or controller word"
      end
    end
  end
  if selected.snes_controller_poll or selected[JOINT_POLL] or selected.snes_controller_poll_fence then
    local joined = selected[JOINT_POLL] and selected.snes_cpu_dispatch and selected.snes_instruction_counter_fence
      and #selected_order == joint_class_count
    local standalone = selected.snes_controller_poll and #selected_order == 4
    if not ((standalone or joined) and selected.snes_controller_poll_fence and selected.frame_completed) or (params.origin ~= "next_frame_boundary" and not (joined and params.poll_replay and (params.origin == "reset_release" or params.origin == "external_save_alignment"))) or warmup_frames ~= 0
        or params.input_movie or params.start_on or params.stop_on or (params.event_filters and #params.event_filters > 0) then
      return nil, "bad_params", "controller latch capture needs both poll and frame classes on a full next-frame interval"
    end
  end
  local profile = M.poll and M.poll.profile
  if profile and (selected[profile.joint] or selected[profile.fence]) then
    if register_class ~= profile.cpu or not (selected[profile.joint] and selected[profile.fence] and selected[register_class]
        and (selected[counter_fence_class] or sms_poll or nes_poll or gba_poll or gb_poll) and selected.frame_completed and #selected_order == joint_class_count)
        or (params.origin ~= "next_frame_boundary" and not (sms_poll or nes_poll or gb_poll or gba_poll) and not (M.nes_cold_repeatable and params.origin=="launch_first_instruction")) or warmup_frames ~= 0 or params.input_movie or params.start_on
        or params.stop_on or (params.event_filters and #params.event_filters > 0) then
      return nil, "bad_params", "controller reads need their native read and CPU fences on a full native frame interval"
    end
  end
  local selected_fence = selected[SMS_SAVE.fence] and SMS_SAVE.fence or selected[NES_SAVE.fence] and NES_SAVE.fence or selected[GB_SAVE.fence] and GB_SAVE.fence or selected[GBA_SAVE.fence] and GBA_SAVE.fence or selected[counter_fence_class] and counter_fence_class or fence_class
  local selected_dispatch = register_class and selected[register_class] and register_class or dispatch_class
  if selected[SMS_SAVE.fence] or selected[NES_SAVE.fence] or selected[GB_SAVE.fence] or selected[GBA_SAVE.fence] then
    local save_cpu = (M.sms_save and selected[SMS_SAVE.fence] and selected.sms_z80_dispatch)
      or (M.nes_save and selected[NES_SAVE.fence] and selected.nes_rp2a03_dispatch)
      or (M.gb_save and selected[GB_SAVE.fence] and selected.gb_sm83_dispatch)
      or (M.gba_save and selected[GBA_SAVE.fence] and selected.gba_arm7tdmi_dispatch)
    local input = (#selected_order==4 and params.input_movie and not params.poll_replay)
      or (#selected_order==6 and nes_poll and params.poll_replay and not params.input_movie)
      or (#selected_order==7 and (sms_poll or gb_poll or gba_poll) and params.poll_replay and not params.input_movie)
    if not (save_cpu and input and params.origin=="external_save_alignment" and selected.frame_completed
        and selected.frame_boundary and warmup_frames==0 and not params.start_on and not params.stop_on
        and not (params.event_filters and #params.event_filters>0)) then
      return nil,"unsupported","external save requires a full restored CPU window with explicit input"
    end
  elseif selected[SPC_DISPATCH] or selected[SPC_FENCE] then
    if not (selected[SPC_DISPATCH] and selected[SPC_FENCE]) or selected.snes_cpu_instruction or selected[dispatch_class]
        or selected[fence_class] or selected[counter_fence_class]
        or (params.origin ~= "reset_release" and params.origin ~= "next_frame_boundary")
        or warmup_frames ~= 0 or params.start_on or params.stop_on then
      return nil, "unsupported", "SPC recording requires its own dispatch and counter-fence pair over a complete frame window"
    end
    selected_dispatch, selected_fence = SPC_DISPATCH, SPC_FENCE
  elseif selected[selected_dispatch] or selected[selected_fence] then
    if (selected_dispatch ~= dispatch_class and selected[dispatch_class]) or not (selected[selected_dispatch] and selected[selected_fence]) or (selected[counter_fence_class] and selected[fence_class])
        or (params.origin ~= "reset_release" and params.origin ~= "launch_first_instruction" and params.origin ~= "external_save_alignment" and not (params.origin == "next_frame_boundary" and selected[counter_fence_class])) or warmup_frames ~= 0
        or params.start_on or params.stop_on then
      return nil, "unsupported", "dispatch recording requires both classes and a full origin window"
    end
  end
  local event_filters, filter_error = validate_event_filters(params.event_filters, selected)
  if not event_filters then return nil, "bad_params", filter_error end

  local start_on = params.start_on
  if start_on ~= nil then
    if type(start_on) ~= "table" or start_on.event_class ~= "snes_cpu_instruction"
        or not selected.snes_cpu_instruction then
      return nil, "bad_params",
        "start_on must select the advertised startable snes_cpu_instruction class"
    end
  end
  local event_scopes, arming_error = validate_event_arming(
    params.event_arming, selected, selected_order, warmup_frames, start_on)
  if not event_scopes then return nil, "bad_params", arming_error end
  local required_events = selected[selected_fence] and 2 or 0
  if selected[GBA_IRQ.fence] then required_events = required_events + 2 * total_frames end
  if selected.snes_controller_poll_fence or (profile and selected[profile.fence]) then required_events = required_events + 2 end
  for _, id in ipairs({ "frame_boundary", "frame_completed" }) do
    if selected[id] then
      required_events = required_events
        + (event_scopes[id] == "observation" and params.frames or total_frames)
    end
  end
  local limits, kind, message = validate_limits(required_events, total_frames, params.limits, selected)
  if not limits then return nil, kind, message end

  local obj_runs
  if type(params.sink) == "table" then obj_runs = params.sink.obj_runs end
  if obj_runs ~= nil and (obj_runs ~= Obj.format or not selected[Obj.class] or limits.max_line_bytes < 2048) then
    return nil, "bad_params", "unsupported OBJ sink encoding or scope"
  end
  local stop_on = params.stop_on
  if stop_on ~= nil then
    local contract = type(stop_on) == "table" and EVENT_CONTRACTS[stop_on.event_class] or nil
    if not contract or not contract.stoppable or not selected[stop_on.event_class]
        or not integer(stop_on.occurrence) or stop_on.occurrence < 1
        or (stop_on.event_class == "frame_completed" and stop_on.occurrence > params.frames) then
      return nil, "bad_params", "stop_on must select a positive occurrence of a stoppable class"
    end
  end
  local initial_snapshots = params.initial_snapshots or {}
  if type(initial_snapshots) ~= "table" then
    return nil, "bad_params", "initial_snapshots must be an array"
  end
  if #initial_snapshots > 0 and start_on == nil then
    return nil, "bad_params", "initial_snapshots require start_on"
  end
  if #initial_snapshots > MAX_INITIAL_SNAPSHOT_MEMBERS then
    return nil, "bad_params", "initial snapshot count exceeds the advertised limit"
  end
  local initial_total, initial_labels = 0, {}
  for _, snapshot in ipairs(initial_snapshots) do
    if type(snapshot) ~= "table" or not safe_id(snapshot.label)
        or initial_labels[snapshot.label] or snapshot.memory_type ~= "snesWorkRam"
        or not integer(snapshot.address) or not integer(snapshot.length)
        or snapshot.address < 0 or snapshot.length < 1
        or snapshot.length > MAX_INITIAL_SNAPSHOT_MEMBER_BYTES
        or snapshot.address > 0x20000 or snapshot.length > 0x20000 - snapshot.address then
      return nil, "bad_params", "initial snapshot identity or WRAM range is invalid"
    end
    initial_labels[snapshot.label] = true
    initial_total = initial_total + snapshot.length
  end
  if initial_total > MAX_INITIAL_SNAPSHOT_TOTAL_BYTES then
    return nil, "bad_params", "initial snapshot bytes exceed the advertised limit"
  end
  local movie, movie_error = read_movie(params.input_movie, total_frames)
  if movie_error then return nil, "bad_params", movie_error end
  if params.origin == "external_save_alignment" then
    local save = params.save_start
    if type(save) ~= "table" or type(save.path) ~= "string" or save.path == "" or not digest(save.sha256)
        or not integer(save.bytes) or save.bytes < 1 or save.bytes > MAX_STATE_BYTES
        or not ((selected[SMS_SAVE.fence] and save.alignment_frames==0 and type(save.alignment)=="table" and type(save.alignment.saved_z80)=="table" and (movie or sms_poll and params.poll_replay)) or (selected[NES_SAVE.fence] and save.alignment_frames==0 and type(save.alignment)=="table" and save.alignment.cpu=="rp2a03" and (movie or nes_poll and params.poll_replay)) or (selected[GB_SAVE.fence] and save.alignment_frames==0 and type(save.alignment)=="table" and save.alignment.cpu=="sm83" and (movie or gb_poll and params.poll_replay)) or (selected[GBA_SAVE.fence] and save.alignment_frames==0 and type(save.alignment)=="table"
          and save.alignment.cpu=="arm7tdmi" and (movie or gba_poll and params.poll_replay)) or (not dispatch_system and save.alignment_frames==1
          and valid_save_alignment(save.alignment) and (movie or params.poll_replay) and selected.snes_cpu_dispatch and selected[selected_fence])) then
      return nil, "bad_params", "external save alignment requires checked bytes, boundary, explicit input and fenced CPU events"
    end
  elseif params.save_start then
    return nil, "bad_params", "save_start requires external_save_alignment"
  end
  local initial_state = params.initial_state
  if params.origin == "state_load" then
    if type(initial_state) ~= "table" or type(initial_state.path) ~= "string"
        or initial_state.path == "" or initial_state.format ~= "mesen-savestate"
        or not integer(initial_state.bytes) or initial_state.bytes < 1
        or initial_state.bytes > MAX_STATE_BYTES or not digest(initial_state.sha256)
        or not integer(initial_state.frame) or initial_state.frame < 0
        or initial_state.boundary ~= "frame_boundary" then
      return nil, "bad_params", "state_load requires one bounded mesen-savestate input"
    end
    if movie == nil then
      return nil, "bad_params", "state_load requires an explicit dense input movie"
    end
    if warmup_frames > 0 or start_on ~= nil or #initial_snapshots > 0 then
      return nil, "bad_params",
        "state_load cannot be combined with warmup_frames, start_on, or initial_snapshots"
    end
  elseif initial_state ~= nil then
    return nil, "bad_params", "initial_state requires the state_load origin"
  end

  return {
    capture_id = params.capture_id,
    launch_id = params.launch_id,
    request_digest_sha256 = params.request_digest_sha256,
    limits = limits,
    selected = selected,
    obj_runs = obj_runs,
    dispatch_class = selected_dispatch,
    fence_class = selected_fence,
    selected_order = selected_order,
    event_scopes = event_scopes,
    event_filters = event_filters,
    stop_on = stop_on,
    start_on = start_on,
    initial_snapshots = initial_snapshots,
    movie = movie,
    initial_state = initial_state,
    origin = params.origin,
    warmup_frames = warmup_frames,
    total_frames = total_frames,
  }
end

local function close_sink(state)
  if state.sink_closed then return true end
  if state.sink_close_attempted then return nil, state.sink_close_error or "sink close failed" end
  state.sink_close_attempted = true
  local ok, result, err = pcall(state.sink.close)
  if not ok then
    state.sink_close_error = tostring(result)
    return nil, state.sink_close_error
  end
  if result == nil or result == false then
    state.sink_close_error = tostring(err or "sink close failed")
    return nil, state.sink_close_error
  end
  state.sink_closed = true
  return true
end

local function close_member_sink(state)
  if not state.member_sink then return true end
  if state.member_sink_closed then return true end
  if state.member_sink_close_attempted then
    return nil, state.member_sink_close_error or "member sink close failed"
  end
  state.member_sink_close_attempted = true
  local ok, result, err = pcall(state.member_sink.close)
  if not ok then
    state.member_sink_close_error = tostring(result)
    return nil, state.member_sink_close_error
  end
  if result == nil or result == false then
    state.member_sink_close_error = tostring(err or "member sink close failed")
    return nil, state.member_sink_close_error
  end
  state.member_sink_closed = true
  return true
end

local function frame_profile(selected)
  if selected[GBA_IRQ.fence] then return GBA_IRQ end
  if NES_IRQ.selected(selected) then return NES_IRQ end
  if selected[GB_IRQ.fence] or selected[GB_IRQ.source.fence] then return GB_IRQ end
  if selected[SMS_CART.program.fence] then return SMS_CART.program end
  if selected[SMS_CART.fence] then return SMS_CART end
  if selected[NES_CART.program.fence] then return NES_CART.program end
  if selected[NES_CART.fence] then return NES_CART end
  local writer = RAM_WRITER.selected(selected)
  if writer then return writer end
  if selected[GB_WRAM.fence] then return GB_WRAM end
  if LINEAGE.requested(selected) then return LINEAGE.selected(selected) end
  if selected[WRAM.guarded.fence] then return WRAM.guarded end
  if selected[WRAM.fence] then return WRAM end
  if selected[JOINT.fence] then return JOINT end
end

local function mark_terminal(state, operation, execution, integrity, boundary, reason, status)
  state.active = false
  local flushed, failure = Obj.flush(state)
  if not flushed then
    operation, execution, integrity, reason, status = "failed", "adapter_error", "unverifiable", failure, "failed"
    state.stop_event = nil
  end
  state.operation_outcome = operation
  state.execution_outcome = execution
  state.integrity = integrity
  state.final_frame = boundary
  state.actual_end = math.max(state.origin_frame, math.min(boundary, state.maximum_end))
  state.scope_end = math.min(
    state.maximum_end, math.max(state.actual_end, state.event_scope_end))
  state.advanced_frames = math.max(state.advanced_frames, state.actual_end - state.origin_frame)
  state.completed_frames = math.max(0, state.actual_end - state.start_frame)
  state.reason = reason
  state.status = status or (operation == "completed" and "completed" or "failed")

  if state.irq_start then (state.selected[GBA_IRQ.fence] and GBA_IRQ or NES_IRQ.selected(state.selected) or state.selected[GB_IRQ.source.fence] and GB_IRQ.source or GB_IRQ).interval(2); state.irq_start=nil end
  if state.joint_start then frame_profile(state.selected).interval(2); state.joint_start=nil end
  if state.gb_fetch_active then
    local released = pcall(M.gb_fetch_interval, 2)
    state.gb_fetch_active = false
    if not released then
      state.status, state.operation_outcome, state.execution_outcome = "failed", "failed", "adapter_error"
      state.integrity, state.reason = "unverifiable", "native GB fetch interval cleanup failed"
    end
  end

  if state.hooks_owned and not state.hooks_released then
    local release_ok, released, release_error = pcall(state.release_hooks)
    if release_ok and released ~= nil and released ~= false then
      state.hooks_owned = false
      state.hooks_released = true
    else
      state.status = "failed"
      state.operation_outcome = "failed"
      state.execution_outcome = "adapter_error"
      state.integrity = "unverifiable"
      local detail = release_ok and release_error or released
      state.reason = "hook_release_failed: " .. tostring(detail or "release failed")
    end
  end

  if state.input_owned and not state.input_released then
    local release_ok, released, release_error = pcall(state.release_input)
    if release_ok and released ~= nil and released ~= false then
      state.input_owned = false
      state.input_released = true
    else
      state.status = "failed"
      state.operation_outcome = "failed"
      state.execution_outcome = "adapter_error"
      state.integrity = "unverifiable"
      local detail = release_ok and release_error or released
      state.reason = "input_release_failed: " .. tostring(detail or "release failed")
    end
  end

  local ok, err = close_sink(state)
  if not ok then
    state.status = "failed"
    state.operation_outcome = "failed"
    state.execution_outcome = "adapter_error"
    state.integrity = "unverifiable"
    state.reason = "sink_close_failed: " .. tostring(err)
  end
  local member_ok, member_err = close_member_sink(state)
  if not member_ok then
    state.status = "failed"
    state.operation_outcome = "failed"
    state.execution_outcome = "adapter_error"
    state.integrity = "unverifiable"
    state.reason = "member_sink_close_failed: " .. tostring(member_err)
  end
  return { kind = "terminal" }
end

local function json_escape(value)
  return (value:gsub('[%z\1-\31\\"]', function(char)
    local escapes = { ['\\'] = '\\\\', ['"'] = '\\"', ['\b'] = '\\b', ['\f'] = '\\f',
      ['\n'] = '\\n', ['\r'] = '\\r', ['\t'] = '\\t' }
    return escapes[char] or string.format('\\u%04x', char:byte())
  end))
end

local function json_value(value)
  local kind = type(value)
  if kind == "nil" then return "null" end
  if kind == "boolean" then return value and "true" or "false" end
  if kind == "number" then
    if value ~= math.floor(value) or value < 0 then return nil, "payload numbers must be non-negative integers" end
    return string.format("%.0f", value)
  end
  if kind == "string" then return '"' .. json_escape(value) .. '"' end
  if kind ~= "table" then return nil, "unsupported payload value" end
  local keys = {}
  for key in pairs(value) do
    if type(key) ~= "string" then return nil, "payload objects require string keys" end
    keys[#keys + 1] = key
  end
  table.sort(keys)
  local fields = {}
  for _, key in ipairs(keys) do
    local encoded, err = json_value(value[key])
    if not encoded then return nil, err end
    fields[#fields + 1] = '"' .. json_escape(key) .. '":' .. encoded
  end
  return "{" .. table.concat(fields, ",") .. "}"
end

local function payload_value(payload, path)
  local value = payload
  for part in path:gmatch("[^.]+") do
    if type(value) ~= "table" then return nil end
    value = value[part]
  end
  return value
end

local function payload_leaf_paths(value, prefix, paths)
  if type(value) ~= "table" then return nil end
  for key, child in pairs(value) do
    if type(key) ~= "string" then return nil end
    local path = prefix == "" and key or (prefix .. "." .. key)
    if type(child) == "table" then
      if not payload_leaf_paths(child, path, paths) then return nil end
    else
      paths[path] = true
    end
  end
  return true
end

local function validate_payload(contract, payload)
  if not contract.payload_fields then
    return type(payload) == "table" and next(payload) == nil
  end
  if contract.payload_fields == OBJ_CONSUMPTION_FIELDS then
    -- A dense frame contains ~100k flat, numeric reads. Verify the same
    -- closed field set without allocating leaf paths for every callback.
    if type(payload) ~= "table" then return nil end
    local count = 0
    for _ in next, payload do count = count + 1 end
    if count ~= #OBJ_CONSUMPTION_FIELDS then return nil end
    for _, field in ipairs(OBJ_CONSUMPTION_FIELDS) do
      local value = rawget(payload, field.path)
      if not integer(value) or value < field.min or value > field.max then return nil end
    end
    return true
  end
  local actual = {}
  if not payload_leaf_paths(payload, "", actual) then return nil end
  local expected_count = 0
  for _, field in ipairs(contract.payload_fields) do
    expected_count = expected_count + 1
    if not actual[field.path] then return nil end
    actual[field.path] = nil
    local value = payload_value(payload, field.path)
    if field.kind == "bytes" then
      if type(value) ~= "string" or #value % 2 ~= 0 or #value < field.min*2 or #value > field.max*2 or value:find("[^0-9a-f]") then return nil end
    elseif field.kind == "sha256" then
      if not digest(value) then return nil end
    elseif field.kind == "boolean" then
      if type(value) ~= "boolean" then return nil end
    elseif not integer(value) or value < field.min or value > field.max then
      return nil
    end
  end
  return next(actual) == nil and expected_count == #contract.payload_fields
end

local function matches_event_filter(terms, payload)
  if not terms then return true end
  for _, term in ipairs(terms) do
    local value = payload_value(payload, term.path)
    if not integer(value) then return nil end
    if value < term.start or value >= term.start + term.length then return false end
  end
  return true
end

local function event_line(sequence, class, contract, frame, clock_domain, tick, payload, packed)
  local encoded, err
  if packed then encoded = Obj.payload(payload) else encoded, err = json_value(payload or {}) end
  if not encoded then return nil, err end
  return string.format(
    '{"sequence":%d,"class":"%s","contract_sha256":"%s","clock":{"domain":"%s","tick":%d},"frame":%d,"payload":%s}\n',
    sequence, class, contract, clock_domain, tick, frame, encoded)
end

local function write_event(state, class, frame, tick, terminal_frame, payload, payload_checked)
  local contract = EVENT_CONTRACTS[class]
  if not contract or not state.selected[class] then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "unselected_event_class")
  end
  local scope_start = state.class_start[class]
  if scope_start ~= nil and frame < scope_start then return nil, nil end
  state.class_armed[class] = true
  payload = payload or {}
  if not payload_checked and not validate_payload(contract, payload) then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "event_payload_contract_failed")
  end
  if class == "frame_boundary" then
    if frame ~= state.class_start.frame_boundary + state.boundary_records then
      return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
        "frame_boundary_gap_or_regression")
    end
  elseif class == "frame_completed"
      and frame ~= state.class_start.frame_completed + state.completed_records then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "frame_completed_gap_or_regression")
  end

  local packed = state.obj_runs and class == Obj.class
  if state.obj_run and (not packed or not Obj.matches(state.obj_run, frame, tick, payload)) then
    local flushed, failure = Obj.flush(state)
    if not flushed then
      return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame, failure)
    end
  end
  local sequence = state.events + (state.obj_run and #state.obj_run.rows or 0)
  local line, encode_error = event_line(sequence, class, contract.digest, frame, contract.clock, tick, payload, packed)
  if not line then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "event_payload_encode_failed: " .. tostring(encode_error))
  end
  if #line > state.limits.max_line_bytes then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "event_line_limit_exceeded")
  end
  if sequence + 1 > state.limits.max_events then
    state.dropped = state.dropped + 1
    state.class_dropped[class] = (state.class_dropped[class] or 0) + 1
    return mark_terminal(state, "failed", "loss_detected", "lossy", terminal_frame,
      "event_limit_exceeded")
  end
  if state.physical_bytes + (state.obj_run and state.obj_run.bytes or 0) + #line > state.limits.max_bytes then
    state.dropped = state.dropped + 1
    state.class_dropped[class] = (state.class_dropped[class] or 0) + 1
    return mark_terminal(state, "failed", "loss_detected", "lossy", terminal_frame,
      "byte_limit_exceeded")
  end

  if packed then
    local pending = Obj.append(state, frame, tick, payload, #line)
    return nil, { sequence=sequence, event_class=class, clock_domain=contract.clock, clock_tick=tick,
      frame=frame, occurrence=(state.class_counts[class] or 0) + pending, contract_sha256=contract.digest }
  end
  local ok, result, err, partial = pcall(state.sink.write, line)
  if not ok then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "sink_write_failed: " .. tostring(result))
  end
  if result == true then result = #line end
  if type(result) == "number" and result == #line then
    state.events = state.events + 1
    state.event_scope_end = math.max(state.event_scope_end, frame + 1)
    state.class_counts[class] = (state.class_counts[class] or 0) + 1
    state.complete_bytes = state.complete_bytes + #line
    state.physical_bytes = state.physical_bytes + #line
    if class == "frame_boundary" then
      state.boundary_records = state.boundary_records + 1
      state.last_frame = frame
    elseif class == "frame_completed" then
      state.completed_records = state.completed_records + 1
    end
    return nil, {
      sequence = sequence,
      event_class = class,
      clock_domain = contract.clock,
      clock_tick = tick,
      frame = frame,
      occurrence = state.class_counts[class],
      contract_sha256 = contract.digest,
    }
  end

  local sent = tonumber(partial)
  if sent == nil and type(result) == "number" then sent = result end
  sent = math.max(0, math.min(sent or 0, #line))
  state.physical_bytes = state.physical_bytes + sent
  if sent > 0 then state.truncated = true end
  return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
    "sink_write_failed: " .. tostring(err or "partial write"))
end

-- The persisted envelope owns the event-contract identity.  Terminal stop facts intentionally
-- repeat only the coordinates needed to prove that the producer and Core selected the same final
-- record; keep that wire shape independent from the richer internal write result.
local function terminal_stop_facts(facts)
  return {
    sequence = facts.sequence,
    event_class = facts.event_class,
    clock_domain = facts.clock_domain,
    clock_tick = facts.clock_tick,
    frame = facts.frame,
    occurrence = facts.occurrence,
  }
end

local function drain_polls(state, frame, boundary, final, dispatch_tick)
  local capture = state.poll_capture
  local joined = state.selected[M.poll.joint]
  local function read()
    if dispatch_tick and not M.poll.pending(capture) then return end
    return M.poll.drain(capture, final, function(tick, payload, row)
      if joined then
        if dispatch_tick and tick > dispatch_tick then error("latch clock exceeds next CPU dispatch", 0) end
        payload.next_cpu_ordinal = state.dispatch_base + (state.class_counts[state.dispatch_class] or 0)
        if capture.debugger_generation and payload.next_cpu_ordinal ~= row.main_cpu_boundary_count then
          error("poll CPU boundary count differs from recorded dispatch count", 0)
        end
      end
      if state.selected[POLL_CONTEXT] then
        local effect = write_event(state, POLL_CONTEXT, frame, tick, boundary, {
          ordinal=row.sequence, epoch=row.clock_epoch, native_word=row.native_word, replay_mask=row.replay_mask,
          debugger_generation=row.debugger_generation, main_cpu_boundary_count=row.main_cpu_boundary_count,
        })
        if effect then return effect end
      end
      return write_event(state, joined and M.poll.joint or M.poll.sample, frame, tick, boundary, payload)
    end)
  end
  local ok, effect = pcall(read)
  if not ok then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", boundary, tostring(effect))
  end
  return effect
end

function M.semantic_event(state, class, frame, tick, payload)
  if not state or not state.active or not state.observation_armed
      or frame < state.start_frame or not state.selected[class] then return state, nil end
  payload = payload or {}
  if not validate_payload(EVENT_CONTRACTS[class], payload) then
    return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", frame,
      "event_payload_contract_failed")
  end
  if class == state.dispatch_class and (payload.epoch ~= state.dispatch_epoch
      or payload.ordinal ~= (state.class_counts[class] or 0)) then
    return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", frame,
      "native_dispatch_discontinuity")
  end
  if state.fence_class==SMS_SAVE.fence and class==state.dispatch_class then
    state.sms_last_pc,state.sms_last_tick=payload.pc,tick
  end
  if state.nes_prg_base and class == state.dispatch_class then
    if state.nes_pending_read then
      return state,mark_terminal(state,"failed","adapter_error","unverifiable",frame,"NES dispatch overtook a pending opcode read")
    end
    state.nes_pending_read, state.nes_last_pc, state.nes_last_dispatch_tick = true, payload.pc, tick
  end
  if class == state.dispatch_class and M.poll and state.selected[M.poll.joint] then
    local effect = drain_polls(state, frame, frame, false, tick)
    if effect then return state, effect end
  end
  local matches = matches_event_filter(state.event_filters[class], payload)
  if matches == nil then
    return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", frame,
      "event_filter_evaluation_failed")
  end
  if not matches then return state, nil end
  if state.start_on and not state.observation_started then
    if class ~= state.start_on.event_class then return state, nil end
    if #state.initial_snapshots > 0 then
      local started = state.wall_ms()
      local ok, captured, capture_error = pcall(state.capture_initial, state, started + MAX_INITIAL_SNAPSHOT_CALLBACK_MS)
      local elapsed = state.wall_ms() - started
      if not ok or captured == nil or captured == false
          or elapsed < 0 or elapsed > MAX_INITIAL_SNAPSHOT_CALLBACK_MS then
        return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", frame,
          "initial_snapshot_failed: " .. tostring(ok and capture_error or captured))
      end
    end
    local closed, close_error = close_member_sink(state)
    if not closed then
      return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", frame,
        "initial_snapshot_sink_close_failed: " .. tostring(close_error))
    end
    state.observation_started = true
    for _, id in ipairs(state.selected_order) do
      if id ~= "frame_boundary" and id ~= "frame_completed" then
        state.class_armed[id] = true
        state.class_start[id] = state.start_frame
      end
    end
  elseif not state.observation_started then
    return state, nil
  end
  -- semantic_event validates the whole payload before evaluating filters.
  local effect, facts = write_event(state, class, frame, tick, frame, payload, true)
  if not effect and not facts then return state, nil end -- class is not armed yet
  if not effect and state.start_on and not state.observation_start then
    -- Event occurrence is local stop-condition bookkeeping. The public observation anchor has a
    -- closed shape and identifies the exact stream record directly by sequence and clock.
    state.observation_start = {
      sequence = facts.sequence,
      event_class = facts.event_class,
      contract_sha256 = facts.contract_sha256,
      frame = facts.frame,
      clock_domain = facts.clock_domain,
      clock_tick = facts.clock_tick,
    }
  end
  if not effect and state.stop_on and facts.event_class == state.stop_on.event_class
      and facts.occurrence == state.stop_on.occurrence then
    state.stop_event = terminal_stop_facts(facts)
    return state, mark_terminal(state, "completed", "event_stop", "complete", frame, nil)
  end
  -- Dense observation streams can occupy one guest frame beyond the host's idle timeout.
  if not effect and state.wall_ms and (facts.sequence + 1) % 64 == 0 then
    local now = state.wall_ms()
    if now < state.started_ms or now - state.started_ms > state.limits.max_host_ms then
      return state, mark_terminal(state, "aborted", "adapter_error", "unverifiable", frame,
        "host_deadline_exceeded", "interrupted")
    end
    if now - state.last_progress_ms >= state.limits.progress_interval_ms then
      state.last_progress_ms = now
      return state, { kind = "working" }
    end
  end
  return state, effect
end

local function decode_movie(movie, decode_buttons)
  if not movie then return nil end
  if type(decode_buttons) ~= "function" then return nil, "input decoder is unavailable" end
  local decoded = {}
  for index, buttons in ipairs(movie) do
    local state, err = decode_buttons(buttons)
    if not state then return nil, "input_movie frame " .. (index - 1) .. ": " .. tostring(err) end
    decoded[index] = state
  end
  return decoded
end

-- Validate and decode every caller-controlled movie token before a reset is queued. The prepared
-- value owns no input, hook, sink, or guest time and can therefore be held until the native reset
-- callback establishes the first post-reset boundary.
function M.prepare(params, expected_launch_id, start_frame, now_ms, decode_buttons, prevalidated)
  local validated, kind, message = prevalidated, nil, nil
  if not validated then
    validated, kind, message = M.validate(params, expected_launch_id, start_frame, now_ms)
  end
  if not validated then return nil, kind, message end
  local movie, movie_error = decode_movie(validated.movie, decode_buttons)
  if movie_error then return nil, "bad_params", movie_error end
  return { validated = validated, movie = movie }
end

local function install_movie_input(state, index, boundary)
  if not state.movie then return nil end
  local ok, installed, err = pcall(state.install_input, state.movie[index], 0)
  if not ok or installed == nil or installed == false then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", boundary,
      "input_apply_failed: " .. tostring(ok and err or installed))
  end
  state.input_owned = true
  state.input_released = false
  return nil
end

-- LuaSocket reports the absolute last byte index, including on timeout. Keep one
-- cursor for this buffer across retries so admitted bytes are never sent twice.
function M.sink_writer(sock, operation_deadline_ms, now_ms)
  return function(bytes, callback_deadline_ms)
    local sent = 0
    local now = now_ms()
    local write_deadline = math.min(operation_deadline_ms, callback_deadline_ms or operation_deadline_ms, now + MAX_SINK_BUFFER_MS)
    while sent < #bytes do
      local remaining = write_deadline - now
      if remaining <= 0 then return nil, "sink write deadline exceeded", sent end
      sock:settimeout(remaining / 1000, "t")
      local last, err, partial = sock:send(bytes, sent + 1)
      sent = last or partial or sent
      if err and err ~= "timeout" then return nil, err, sent end
      if sent == #bytes then return sent end
      now = now_ms()
    end
    return sent
  end
end

local function joint_frame(state, frame, endpoint, closing)
  local ok, effect = pcall(frame_profile(state.selected).frame,state,frame,endpoint,closing,write_event,mark_terminal)
  if not ok then return mark_terminal(state,"failed","adapter_error","unverifiable",endpoint,tostring(effect)) end
  return effect
end

local function cartridge_fetch_fence(state, frame, terminal_frame, closing)
  if not closing then state.gb_fetch_active = true end
  local ok, payload, clock = pcall(function()
    local native = M.gb_fetch_interval(closing and 1 or 0, math.min(100000, state.limits.max_events))
    local count, epoch, tick = state.read_dispatch_boundary(state.dispatch_class, state.origin, closing)
    local n = native.opcodes + native.operands
    assert(epoch == state.dispatch_epoch and native.epoch == epoch and n == (state.class_counts[GB_FETCH.class] or 0)
      and #native.rows == n * 16, "native cartridge fetch count or epoch differs from delivered rows")
    return {epoch=epoch,cpu_boundary_count=count,closing=closing,opcodes=native.opcodes,operands=native.operands,
      native_fetch_sha256=require("emucap_front_auth").sha256_hex(native.rows)}, tick
  end)
  if not ok then return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame, tostring(payload)) end
  if closing then state.gb_fetch_active = false end
  return write_event(state, GB_FETCH_FENCE, frame, clock, terminal_frame, payload)
end

local function dispatch_fence(state, frame, terminal_frame, closing)
  local ok, count, epoch, clock = pcall(state.read_dispatch_boundary, state.dispatch_class, state.origin, closing)
  if not ok or not integer(count) or not integer(epoch) or not integer(clock) then
    return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
      "native_dispatch_boundary_unavailable")
  end
  if closing then
    if epoch ~= state.dispatch_epoch or count - state.dispatch_base ~= (state.class_counts[state.dispatch_class] or 0) then
      return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame,
        "native_dispatch_closing_count_mismatch")
    end
  else
    -- At a controlled cold launch the core is already parked inside ProcessInstruction:
    -- its independent counter includes dispatch #1, whose exec callback will fire on resume.
    if state.origin == "external_save_alignment" then
      -- The native pre-op callback that established alignment is counted already.
      count = count - 1
    elseif state.origin == "launch_first_instruction" then
      if count ~= 1 or epoch ~= 1 then
        return mark_terminal(state, "failed", "adapter_error", "unverifiable", terminal_frame, "launch_dispatch_missed")
      end
      count = 0
    end
    state.dispatch_base, state.dispatch_epoch = count, epoch
  end
  local payload = { ordinal = count - state.dispatch_base, epoch = epoch, closing = closing }
  if state.fence_class == counter_fence_class or state.fence_class == SPC_FENCE then payload.native_count = count end
  if state.fence_class==SMS_SAVE.fence then
    payload.native_count=count
    local ok,reason=pcall(SMS_SAVE.fence_fields,emu,state,payload,clock)
    if not ok then return mark_terminal(state,"failed","adapter_error","unverifiable",terminal_frame,tostring(reason)) end
  end
  if state.fence_class==NES_SAVE.fence then
    payload.native_count=count
    local ok,reason=pcall(NES_SAVE.fence_fields,emu,state,payload,clock)
    if not ok then return mark_terminal(state,"failed","adapter_error","unverifiable",terminal_frame,tostring(reason)) end
  elseif state.fence_class==GB_SAVE.fence then
    payload.native_count=count
    local ok,reason=pcall(GB_SAVE.fence_fields,emu,state,payload,clock)
    if not ok then return mark_terminal(state,"failed","adapter_error","unverifiable",terminal_frame,tostring(reason)) end
  elseif state.fence_class==GBA_SAVE.fence then
    payload.native_count=count
    local success,reason=pcall(GBA_SAVE.fence_fields,emu,state.save_start,payload,clock)
    if not success then return mark_terminal(state,"failed","adapter_error","unverifiable",terminal_frame,tostring(reason)) end
  end
  return write_event(state, state.fence_class, frame, clock, terminal_frame, payload)
end

function M.start(params, request_id, expected_launch_id, start_frame, now_ms, sink,
    decode_buttons, install_input, release_input, prepared, release_hooks,
    member_sink, capture_initial, wall_ms, read_dispatch_boundary)
  local kind, message
  if not prepared then
    prepared, kind, message = M.prepare(
      params, expected_launch_id, start_frame, now_ms, decode_buttons)
  end
  if not prepared then return nil, nil, kind, message end
  local validated = prepared.validated
  if type(sink) ~= "table" or type(sink.write) ~= "function" or type(sink.close) ~= "function" then
    return nil, nil, "bad_sink", "sink must provide write and close"
  end
  if #validated.initial_snapshots > 0
      and (type(member_sink) ~= "table" or type(member_sink.write) ~= "function"
        or type(member_sink.close) ~= "function" or type(capture_initial) ~= "function"
        or type(wall_ms) ~= "function") then
    return nil, nil, "bad_sink", "initial snapshot sink callbacks are unavailable"
  end
  local movie = prepared.movie
  if movie and (type(install_input) ~= "function" or type(release_input) ~= "function") then
    return nil, nil, "bad_state", "input movie callbacks are unavailable"
  end

  local state = {
    active = true,
    gb_image = validated.gb_image,
    nes_prg_base = validated.nes_image and validated.nes_image.base,
    save_start = params.save_start,
    request_id = request_id,
    capture_id = validated.capture_id,
    launch_id = validated.launch_id,
    request_digest_sha256 = validated.request_digest_sha256,
    origin_frame = start_frame,
    start_frame = start_frame + validated.warmup_frames,
    maximum_end = start_frame + validated.total_frames,
    actual_end = start_frame,
    event_scope_end = start_frame,
    scope_end = start_frame,
    final_frame = nil,
    last_frame = start_frame - 1,
    frames_requested = params.frames,
    warmup_frames = validated.warmup_frames,
    total_frames = validated.total_frames,
    advanced_frames = 0,
    completed_frames = 0,
    boundary_records = 0,
    completed_records = 0,
    events = 0,
    complete_bytes = 0,
    physical_bytes = 0,
    dropped = 0,
    truncated = false,
    first_sequence_gap = nil,
    limits = validated.limits,
    selected = validated.selected,
    obj_runs = validated.obj_runs,
    selected_order = validated.selected_order,
    event_filters = validated.event_filters,
    class_armed = {},
    class_start = {},
    class_counts = {},
    class_dropped = {},
    stop_on = validated.stop_on,
    start_on = validated.start_on,
    initial_snapshots = validated.initial_snapshots,
    observation_start = nil,
    stop_event = nil,
    movie = movie,
    install_input = install_input,
    release_input = release_input,
    input_owned = false,
    input_released = false,
    hooks_owned = false,
    hooks_released = false,
    observation_armed = false,
    observation_started = validated.start_on == nil,
    release_hooks = release_hooks,
    started_ms = now_ms,
    last_progress_ms = now_ms,
    progress_sequence = 0,
    sink = sink,
    sink_closed = false,
    sink_close_attempted = false,
    sink_close_error = nil,
    member_sink = member_sink,
    member_sink_closed = member_sink == nil,
    member_sink_close_attempted = false,
    member_sink_close_error = nil,
    capture_initial = capture_initial,
    wall_ms = wall_ms,
    read_dispatch_boundary = read_dispatch_boundary,
    dispatch_class = validated.dispatch_class, fence_class = validated.fence_class,
    origin = params.origin,
  }
  for _, id in ipairs(state.selected_order) do
    local scope = validated.event_scopes[id]
    state.class_armed[id] = scope == "transaction"
    state.class_start[id] = scope == "transaction" and state.origin_frame or state.start_frame
  end
  local effect = install_movie_input(state, 1, start_frame)
  if effect then return state, effect end
  effect = select(1, write_event(state, "frame_boundary", start_frame, start_frame, start_frame))
  if not effect and state.selected[state.fence_class] then
    effect = dispatch_fence(state, start_frame, start_frame, false)
  end
  if not effect and frame_profile(state.selected) then effect = joint_frame(state,start_frame,start_frame,false) end
  if not effect and state.selected[GB_FETCH_FENCE] then
    effect = cartridge_fetch_fence(state, start_frame, start_frame, false)
  end
  if not effect and (state.selected.snes_controller_poll or state.selected[JOINT_POLL] or (M.poll and state.selected[M.poll.joint])) then
    local ok, capture = pcall(M.poll.open, params.poll_replay, prepared.prior_poll_epoch, prepared.prior_poll_sequence)
    if not ok then
      return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", start_frame, tostring(capture))
    end
    state.poll_capture = capture
    if capture.plan then
      state.input_owned = true
      state.release_input = function() M.poll.release(); return true end
    end
    effect = write_event(state, M.poll.fence, start_frame, capture.tick, start_frame,
      M.poll.fence_payload(capture, false))
  end
  if not effect then
    effect = { kind = validated.warmup_frames == 0 and "arm_observation" or "working" }
  end
  return state, effect
end

function M.attach_hooks(state, hooks_owned)
  if hooks_owned == nil then hooks_owned = true end
  if not state or not state.active
      or (hooks_owned and type(state.release_hooks) ~= "function") then
    return nil, "hook cleanup callback is unavailable"
  end
  state.hooks_owned = hooks_owned == true
  state.observation_armed = true
  for _, id in ipairs(state.selected_order) do
    if id ~= "frame_boundary" and id ~= "frame_completed" then
      state.class_armed[id] = state.start_on == nil
      state.class_start[id] = state.start_on == nil and state.start_frame or nil
    end
  end
  return true
end

function M.tick(state, boundary, now_ms)
  if not state or not state.active then return state, nil end
  if now_ms < state.started_ms or now_ms - state.started_ms > state.limits.max_host_ms then
    return state, mark_terminal(state, "aborted", "adapter_error", "unverifiable", boundary,
      "host_deadline_exceeded", "interrupted")
  end
  local expected = state.origin_frame + state.advanced_frames + 1
  if boundary ~= expected or boundary > state.maximum_end then
    return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", boundary,
      "end_boundary_missed_or_regressed")
  end

  if state.poll_capture then
    local capture = state.poll_capture
    local final = boundary == state.maximum_end
    local result = drain_polls(state, boundary - 1, boundary, final)
    if result then return state, result end
    if final then
      local effect = write_event(state, M.poll.fence, boundary - 1, capture.tick, boundary,
        M.poll.fence_payload(capture, true))
      if effect then return state, effect end
    end
  end
  if frame_profile(state.selected) then
    local effect = joint_frame(state,boundary-1,boundary,true)
    if effect then return state,effect end
  end
  if boundary == state.maximum_end and state.selected[GB_FETCH_FENCE] then
    local effect = cartridge_fetch_fence(state, boundary - 1, boundary, true)
    if effect then return state, effect end
  end
  if boundary == state.maximum_end and state.selected[state.fence_class] then
    local effect = dispatch_fence(state, boundary - 1, boundary, true)
    if effect then return state, effect end
  end
  local completion
  if state.selected.frame_completed then
    local effect
    effect, completion = write_event(state, "frame_completed", boundary - 1, boundary, boundary)
    if effect then return state, effect end
  end
  state.advanced_frames = state.advanced_frames + 1
  state.actual_end = boundary
  state.completed_frames = math.max(0, boundary - state.start_frame)

  if boundary > state.start_frame and completion then
    state.observation_completed_records = (state.observation_completed_records or 0) + 1
    completion.occurrence = state.observation_completed_records
  end
  if state.stop_on and state.stop_on.event_class == "frame_completed" and completion
      and boundary > state.start_frame
      and completion.occurrence == state.stop_on.occurrence then
    state.stop_event = terminal_stop_facts(completion)
    return state, mark_terminal(state, "completed", "event_stop", "complete", boundary, nil)
  end
  if boundary == state.maximum_end then
    if state.start_on and not state.observation_started then
      return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", boundary,
        "event_aligned_start_not_observed")
    end
    return state, mark_terminal(state, "completed", "target_reached", "complete", boundary, nil)
  end

  local effect = install_movie_input(state, state.advanced_frames + 1, boundary)
  if effect then return state, effect end
  effect = select(1, write_event(state, "frame_boundary", boundary, boundary, boundary))
  if effect then return state, effect end
  if frame_profile(state.selected) then
    effect = joint_frame(state,boundary,boundary,false)
    if effect then return state,effect end
  end
  if boundary == state.start_frame and not state.observation_armed then
    return state, { kind = "arm_observation" }
  end
  effect = { kind = "none" }
  if now_ms - state.last_progress_ms >= state.limits.progress_interval_ms then
    state.last_progress_ms = now_ms
    effect.kind = "working"
  end
  return state, effect
end

function M.cancel(state, boundary, reason)
  if not state or not state.active then return state, nil end
  return state, mark_terminal(state, "aborted", "adapter_error", "unverifiable", boundary,
    reason or "cancelled", "interrupted")
end

function M.fail_input(state, boundary, reason)
  if not state or not state.active then return state, nil end
  return state, mark_terminal(state, "failed", "adapter_error", "unverifiable", boundary,
    "input_apply_failed: " .. tostring(reason))
end

function M.progress(state)
  local progress = {
    status = "working",
    capture_id = state.capture_id,
    sequence = state.progress_sequence,
    frame = state.actual_end,
    frames = state.advanced_frames,
    events = state.events,
    bytes = state.complete_bytes,
    phase = state.warmup_frames > state.advanced_frames and "warming"
      or (state.start_on and not state.observation_started and "aligning" or "recording"),
  }
  state.progress_sequence = state.progress_sequence + 1
  return progress
end

function M.result(state, now_ms)
  local input_cleanup = "not_acquired"
  if state.input_released then
    input_cleanup = "released"
  elseif state.input_owned then
    input_cleanup = "unverifiable"
  end
  local class_facts = {}
  local scope_end = state.scope_end or math.max(state.actual_end, state.event_scope_end)
  for _, id in ipairs(state.selected_order) do
    local interval = nil
    if (state.warmup_frames > 0 or state.start_on ~= nil) and state.class_armed[id] then
      interval = { f_start = state.class_start[id], f_end = scope_end }
    end
    class_facts[#class_facts + 1] = {
      id = id,
      armed = state.class_armed[id] == true,
      armed_interval = interval,
      observed = state.class_counts[id] or 0,
      dropped = state.class_dropped[id] or 0,
    }
  end
  return {
    status = state.status,
    capture_id = state.capture_id,
    operation_outcome = state.operation_outcome,
    execution_outcome = state.execution_outcome,
    integrity = state.integrity,
    reason = state.reason,
    f_origin = (state.warmup_frames > 0 or state.start_on ~= nil) and state.origin_frame or nil,
    f_start = state.start_frame,
    f_end = scope_end,
    final_frame = state.final_frame,
    frames = math.max(0, scope_end - state.start_frame),
    events = state.events,
    bytes = state.complete_bytes,
    physical_bytes = state.physical_bytes,
    dropped = state.dropped,
    truncated = state.truncated,
    first_sequence_gap = state.first_sequence_gap,
    stop_event = state.stop_event,
    observation_start = state.observation_start,
    event_classes = class_facts,
    wall_ms = math.floor(math.max(0, now_ms - state.started_ms)),
    final_execution_state = "frozen",
    cleanup = {
      hooks = state.hooks_released and "released" or (state.hooks_owned and "unverifiable" or "not_acquired"),
      transient_input = input_cleanup,
      sink = state.sink_closed and state.member_sink_closed and "released" or "unverifiable",
    },
  }
end

return M
