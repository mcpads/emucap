-- Bounded committed WRAM writes and actual main-CPU opcode fetches.
local joint = require("emucap_snes_joint")
local M = {block="snes_wram_bus_block", fence="snes_wram_bus_fence", revisions={
  ["174f28e29c5dc9190ba5e31ba971cd01011d3eb5f3f338280ed04fa2d71f90cc"]="59a54fc2a350090a340d9a03ae109271fa361b0e71ce49e67ba48cc7b08c5310",
  ["7140a8c480fbecd1dab1ab57c2c32e7ddf9bad3c34af0ad6861c261939652c5d"]="1062b2ceb9afdafe4246812f125c7c7e046e43cc26bd961940ceba2c000d9311",
  ["0c644303d63c7d1f65085fdbfa724b75de65041ffd57521bdbb05361750207e4"]="32f8b78a92ffe54ec662e333b044de74f07089e259e3e8000231c8bce795a727",
  ["3a811a937e16024a3902a5bca3187fe637bd946af56a84149974fab6005e3332"]="8d36362afef61bbda7a9f5ce9ae38099d0a54f0776d32297211a4e030c7f5673",
}}
M.guarded = {block=M.block, fence="snes_wram_writer_fence"}
local host_write_generation = 0
function M.before_host_write()
  host_write_generation = host_write_generation + 1
end
function M.guarded.interval(action, limit)
  local result = M.interval(action, limit)
  if action == 0 or action == 1 then result.host_write_generation = host_write_generation end
  return result
end
local function n(path, max)
  return {path=path, kind="integer", min=0, max=max or 0x1fffffffffffff}
end
M.contracts = {
  [M.block]={digest="d50ad9ecc51fd9e7281c3dc2229a01436bad93663a4b75009a7d9002c9146b46",clock="mesen.snes_wram_order",payload_fields={
    n("ordinal"),n("rows",256),{path="data",kind="bytes", min=48,max=12288}}},
  [M.fence]={digest="6382804996b5dfe1bd2dc53c55cb0bebc3a4178a8f91f90f548c52e43c89cdf6",clock="mesen.snes_wram_order",payload_fields={
    n("cpu"),n("writes"),n("master"),n("epoch"),{path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"}}}
}
local fields = {table.unpack(M.contracts[M.fence].payload_fields)}
fields[#fields+1] = n("host_write_generation")
M.contracts[M.guarded.fence] = {digest="27bc799f92d3e722e7516a40389834c55bc022a5211937d24f14ccc4369e08c7",clock=M.contracts[M.fence].clock,payload_fields=fields}
local function position(n) return n.cpu+n.writes end
function M.frame(...) return joint.buffered_frame(M,48,position,...) end
function M.guarded.frame(...) return joint.buffered_frame(M.guarded,48,position,...) end

-- Keep PPU provenance separate from the older decoder-fetch profile. Both
-- see the same host-write generation, including same-value debug edits.
local lineage = {block="snes_ppu_lineage_block", fence="snes_ppu_lineage_fence", revisions={
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "0102aea212fbfa00d8599ac821d17e9b8f2f789385d19781696dcf574d964e67",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "e70ba34415d99afd354085ed21a521a8b00fe85f1dff705fa08974de83ec7ef9",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "2a1369fbf54b13c6744756af2b65c01c4d03622efcd4735674342e2d1ea6ca8b",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "c49cd75966d0ca478a44b429958eaa229708069d855f770bc13e9ff4eeb87b36",
}}
M.lineage = lineage
local function ordinal(p) return p.ordinal end
local function extended(block, action, fence)
  local profile = {block=block, fence=fence or lineage.fence}
  function profile.interval(op, limit)
    return lineage.interval(op == 0 and action or op, limit)
  end
  function profile.frame(...) return joint.buffered_frame(profile,32,ordinal,...) end
  return profile
end
local accumulator = extended("snes_ppu_lineage_cpu_block",4)
local stack = extended("snes_ppu_lineage_stack_block",5)
local index = extended("snes_ppu_lineage_index_block",6)
local immediate = extended("snes_ppu_lineage_immediate_block",7)
local sram = extended("snes_ppu_lineage_sram_block",8,"snes_ppu_lineage_sram_fence")
local alu = extended("snes_ppu_lineage_alu_block",9,"snes_ppu_lineage_alu_fence")
local indexed_alu = extended("snes_ppu_lineage_indexed_alu_block",10,alu.fence)
local power = extended("snes_ppu_lineage_power_block",11,"snes_ppu_lineage_power_fence")
local pixel = extended("snes_ppu_lineage_pixel_block",12,"snes_ppu_lineage_pixel_fence")
pixel.output = "snes_ppu_output_block"
local display = extended("snes_ppu_lineage_display_block",13,"snes_ppu_lineage_display_fence")
display.output = "snes_ppu_display_output_block"
display.display_writers = true
local field = extended("snes_ppu_lineage_field_block",14,"snes_ppu_lineage_field_fence")
field.output = "snes_ppu_field_output_block"
field.display_writers = true
lineage.pixel, lineage.display, lineage.field = pixel, display, field
lineage.sram, lineage.alu, lineage.indexed_alu, lineage.power = sram, alu, indexed_alu, power
lineage.accumulator, lineage.stack, lineage.index, lineage.immediate = accumulator, stack, index, immediate
-- Native revision 2 introduced the current basic block. Each later host
-- adds one opt-in profile without changing the older block contracts.
local profiles = {[2]=lineage, [3]=accumulator, [4]=stack, [5]=index, [6]=immediate, [7]=sram, [8]=alu, [9]=indexed_alu, [10]=power, [11]=pixel, [12]=display, [13]=field}
local native_version, version
function lineage.bind(native)
  local v = native(3)
  native_version = profiles[v] and v or nil
  version = nil
  lineage.native = native_version and native or nil
end
function lineage.catalog(base, repeatable)
  version = native_version
  if version and version >= 10 and not repeatable then version = 9 end
  local revision = version and profiles[version].revisions[base]
  if not revision then return end
  local ids = {lineage.block, lineage.fence}
  for v=3,version do ids[#ids+1]=profiles[v].block end
  if version >= 7 then ids[#ids+1]=sram.fence end
  if version >= 8 then ids[#ids+1]=alu.fence end
  if version >= 10 then ids[#ids+1]=power.fence end
  for v=11,version do
    ids[#ids+1]=profiles[v].fence
    ids[#ids+1]=profiles[v].output
  end
  return revision, ids
end
function lineage.can_arm(profile)
  return (profile ~= power and not profile.output) or host_write_generation == 0
end
function lineage.requested(ids)
  for _,p in pairs(profiles) do
    if ids[p.block] or ids[p.fence] or (p.output and ids[p.output]) then return true end
  end
  return false
end
function lineage.selected(ids)
  local chosen
  for v,p in pairs(profiles) do
    if ids[p.block] then
      if chosen or not version or v > version then return nil end
      chosen = p
    end
  end
  return chosen
end
function lineage.interval(action, limit)
  local result = lineage.native(action, limit)
  if result then result.host_write_generation = host_write_generation end
  return result
end
M.contracts[lineage.block] = {digest="abde21105d7cfe3f200bf626d5a172385389f55acb74eab0653354a9d66698c2",clock="mesen.snes_ppu_lineage",payload_fields={
  n("ordinal"), n("rows",256), {path="data",kind="bytes",min=32,max=8192}}}
M.contracts[lineage.fence] = {digest="4347341cb9a00797ffb37eacb227d319879c4b0886416212820ca7bd17b3042e",clock="mesen.snes_ppu_lineage",payload_fields={
  n("ordinal"), n("cpu"), n("writes"), n("commits"), n("samples"), n("master"), n("epoch"),
  {path="closing",kind="boolean"}, {path="rows_sha256",kind="sha256"}, n("host_write_generation")}}
M.contracts[accumulator.block] = {digest="06c9c0755debc76e6ee888e92d587fe5a5ef0dd32039c3933109413e019feeeb",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
accumulator.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "3eeb365f67104c55e80a07a9ab32d5a4b98449dc4b3c83fa6573aae2e7f806fe",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "4df574b5bdc20a84c3e49b2c9474849f4efa486f03afa80dd10cbf17d29b8074",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "8541ac4493aca88267757da41ecb95585f209143fe716767882f5df5a9d02be4",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "c0ca8d27caeea108820f7401333925e8b58baec7fc35da8e578a6e3b72c830d4",
}
M.contracts[stack.block] = {digest="429a7a39580f34bc80d4c046316a97b5b7b8834535398121f6d1f30226f6c5a4",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
stack.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "bc9da1d615dbf5a52b39b9e2221b726bc36496a99099ab05141786024963d429",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "9b7f23f11d9b6e74cfae7536329f31222a007623d9b1c1ac3f284cb2b8174fd4",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "c3abc39510f2e43e52cee184b152f76f10792609c7311b36a4159c4d2d4d2217",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "e26f6a609e5446f835d112c5c74f37ccbe5765f4f3361c5c6fc4f3abcd532290",
}
M.contracts[index.block] = {digest="39fdf0c981000af75b49743cd9d749ed4e2e1707a3a8781b6726142e6e70d1ec",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
index.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "63e88a0f2bfe323f2fb151c58dab97a54e92717519df6da5eb428283070fbfd6",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "115b0827f727743823a1010e525cc3e9db83e1c5e3b3b9c07b3a8a6ba92d5420",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "d19c103a696f915ad9f5a9521f8ef2853135b19840ca4aaf0dd394f12442a0ad",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "08c8a631916e162607b9d8444c2ee77df2789234993466074e1e776f43202ec5",
}
M.contracts[immediate.block] = {digest="53375837eabdb020afa1aeb49dcf8bc6b3177d7154265d80015a996f39543b81",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
immediate.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "7bbcf2ea0b23d725f6c50b6bedce820ed11fc12bbb8ef6e045523409544ce1ab",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "25a75702483cdee57ed509c345e079c7e7b8e0b076407e2df8fec038caba53f4",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "3380c71d5b1f91d588a03c0fb1042c57eae4378f816a1b93bf7028cb683c5cad",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "495661f067450924b8e03411bc227386438d07520483000be4e6f1fbc38a5311",
}
M.contracts[sram.block] = {digest="e09b99fb01868204582528c578bf0c34721d92ba496957ea7f13f459b2ece534",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
local sram_fields = {table.unpack(M.contracts[lineage.fence].payload_fields)}
for _,field in ipairs({n("sram_reads"), n("sram_writes"), n("sram_size",0x40000), n("sram_header",0xffffff),
    {path="sram_pages_sha256",kind="sha256"}}) do
  sram_fields[#sram_fields+1]=field
end
M.contracts[sram.fence] = {digest="34c2434a569274fc0e571453110596c0afa7211cd9dec117219227c3666e5af7",clock=M.contracts[lineage.fence].clock,
  payload_fields=sram_fields}
sram.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "1dc296d69b1e2fb772c5c1758c5ceb73d9cf9cb9c92184cd602ff3106ad27894",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "885e4fc0f241670a07c5f11d477ffea125a087325d412817ab251d376be04404",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "c03652f910b44b0c19053885cbb0cf04f24f4ae92468e16b57645af5805d09f4",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "1a533fbd2118868909b8af31c57afebb3dc6066c042d530e478e9fab3a601b84",
}
M.contracts[alu.block] = {digest="de50d825f1bf3893942106d24a6a1d687f8d1598c889dcb07655fdc100332452",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
local alu_fields = {table.unpack(sram_fields)}
for _,name in ipairs({"alu_begins", "alu_ends", "alu_reads"}) do alu_fields[#alu_fields+1]=n(name) end
M.contracts[alu.fence] = {digest="a0095316d197bf45852fc0636d45379d298fb5ba7c32d7829f03d2efcb688375",clock=M.contracts[lineage.fence].clock,
  payload_fields=alu_fields}
alu.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "0c969abc3f2fcf33f4cd9f830a152ab426dcca9a1078b225dc427ee41dafd4ac",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "6e0d4e4d25e16cf017e8b614e0794a085b2f21cbfce9e6a06aaabf9aaf449055",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "d5340c0bb046fbd4173ac6bbc87feee9668c238680ad2337e671a45144113e7f",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "41dc34adde13ba6d373685bf349faa8afd643d16820c59bd077955e254c68a28",
}
M.contracts[indexed_alu.block] = {digest="cbfaf1f751d79c86d82f670e7a5fadd0589c672366db787507c5bcbfb6063d71",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
indexed_alu.revisions = {
  ["eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f"] = "941be73bf119b566ca74522a0ea4cbd468c8ea8d12788c8cf802e0118cc4395c",
  ["2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7"] = "dd669c707d75c7dd27f5379e06807a2244ef4a8226e1cfc9448b314e8a36b535",
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "10d6fed60c5af0e205eb995781222829c3f709e76d921dac15be8220eaadf22f",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "de24369f2e9f3bc641d63e3702eeef28037ebcafb117e39d29f175db8716c373",
}
M.contracts[power.block] = {digest="98c1e72779fa4792ee82ed2825ba19acf1b392bd49fb93b48350de7176c6fbab",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
local power_fields = {table.unpack(alu_fields)}
-- Last possible cursor after save RAM, SPC RAM, DSP registers and WRAM.
local max_start = (0x40000 + 0x10000 + 128 + 0x20000) // 4
for _,field in ipairs({n("power_seed",0xffffffff),n("power_draw_start",max_start),
    n("power_draw_vram_end",max_start + 65536 // 4),n("power_draw_cgram_end",max_start + (65536 + 512) // 4),
    {path="power_vram_sha256",kind="sha256"},
    {path="power_cgram_raw_sha256",kind="sha256"},{path="power_cgram_sha256",kind="sha256"},
    n("power_commits"),n("power_resets"),n("power_host_writes")}) do
  power_fields[#power_fields+1]=field
end
M.contracts[power.fence] = {digest="b54ffc6dbed71520e576112dac97730f11c374eaa3a0115fabf0b0b1e8acf865",clock=M.contracts[lineage.fence].clock,
  payload_fields=power_fields}
power.revisions = {
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "43b58546581ff4be25f0db6086e630b1fa50ed304a39b3a2835dcd6a295ce1fd",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "f356fb868f690e2e18d91cc2a2818ed37a40c4ab9ce3957df9760b6c5a3689c3",
}
M.contracts[pixel.block] = {digest="c3039f98006c240f4159c497d4793ce7e3eed2d8ad1a78fd0ab8b3ee2731a120",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
M.contracts[pixel.output] = {digest="fa16d8d1ad088c151ac768e8e6adc6e33f8cefed0aba7ae72b7e5c2bd084486a",clock=M.contracts[lineage.block].clock,
  payload_fields={n("offset",5242879),{path="data",kind="bytes",min=1,max=8192}}}
local pixel_fields = {table.unpack(power_fields)}
for _,field in ipairs({n("output_frame",0xffffffff),n("output_width",512),n("output_overscan",1),n("pixel_bytes",5242880),
    {path="pixels_sha256",kind="sha256"},{path="output_sha256",kind="sha256"}}) do
  pixel_fields[#pixel_fields+1]=field
end
M.contracts[pixel.fence] = {digest="84dbea94e958e6fcb29b411d9d646a697cbbf9a77ff902769c3e02b1d8f0418c",clock=M.contracts[lineage.fence].clock,
  payload_fields=pixel_fields}
pixel.revisions = {
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "1ab20c734854dfcc21c5d820ca36b0bfa9e569b7808de3cc0a1c065edde7b058",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "5d3760174f9da351d25b729179b997d58c1c8a46bcf85e04faf77ca5d624593c",
}
M.contracts[display.block] = {digest="e7586b38c11ab38235f63753ba42c436aee12e30ce9880e8729c51bfababde5c",clock=M.contracts[lineage.block].clock,
  payload_fields=M.contracts[lineage.block].payload_fields}
M.contracts[display.output] = {digest="6e7cd0e1cd64ec4e1cadc2b1318daf1f35c0e91a1bcecc28cf7f6595a20f64e7",clock=M.contracts[lineage.block].clock,
  payload_fields={n("offset",10485759),{path="data",kind="bytes",min=1,max=8192}}}
local display_fields = {table.unpack(pixel_fields)}
for _,field in ipairs({n("display_bytes",5242880),n("display_rows",100000),n("display_links",239*512),
    n("display_startup_rows",100000),n("display_writes"),n("oam_commits"),
    n("power_draw_oam_end",max_start + (65536 + 512 + 544) // 4),
    {path="display_sha256",kind="sha256"},{path="oam_sha256",kind="sha256"}}) do
  display_fields[#display_fields+1]=field
end
M.contracts[display.fence] = {digest="6f530413d74f399e98c1d4d8da4ed3fabd128e62aeb6b2fa5be6853c6e265c20",clock=M.contracts[lineage.fence].clock,
  payload_fields=display_fields}
display.revisions = {
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "14b0436722f4565f6112986120af15ee6c181e32a3196e7d2a9f6d429206ea70",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "8282c64e97ecadf00f655e50aaecaadf3c9486645a19ef02285bf290854bf4c3",
}
M.contracts[field.block] = {digest="b9c2d9dbaeb45fe3756dfb0c763705bf3c2eb751b572f9478108bea0a459d5c1",clock=M.contracts[display.block].clock,
  payload_fields=M.contracts[display.block].payload_fields}
M.contracts[field.output] = {digest="9f6c8f1e35d3366a38d4545b31a1dff1be59c9cf93befd156303aa8c82b6f25d",clock=M.contracts[display.output].clock,
  payload_fields=M.contracts[display.output].payload_fields}
local field_fence = {table.unpack(display_fields)}
for _,item in ipairs({n("field_odd",1),n("field_copy",1),n("field_start",1),n("field_latch_rows",100000),
    {path="field_base_sha256",kind="sha256"}}) do
  field_fence[#field_fence+1]=item
end
M.contracts[field.fence] = {digest="14e17852aea1a26f73ff07406c586b3ecca7bb0c32e0a5b8a4868a5af6a552c1",clock=M.contracts[display.fence].clock,
  payload_fields=field_fence}
field.revisions = {
  ["b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c"] = "82678c78fbb331e33404c099ebd9ce234d6af17a994d3e181097ebaaae70e83f",
  ["0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a"] = "bf4128fe51e317cc2e96a101cd9054335819ebe5926a96d1d4f37a3bf72d8680",
}
function lineage.frame(...) return joint.buffered_frame(lineage,32,ordinal,...) end
return M
