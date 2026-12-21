-- A restored debugger exec callback can retain its old address and byte.
-- The opcodeFetch callback supplies the address and value actually serviced.
local M = {fence="gb_save_instruction_fence", revisions={
  ["90801cd0666649be7cba1a4446680956b431b5e92a4003c5598f7eebc2042c84"]="9deeae6abefa3171cc2b3beaa24f993bbb2e7601625e919db34f2ecf63c7a1b6",
  ["aed6213b52b3ca31f55083b036499826fd206e4a3cc431b4896aa5f1b4e01852"]="2329abdb1489059d203c37d19d40c8ce953d0e803929830c8c675c15e3684ab1",
  ["9edba21405130338497de42628ceab0aacc7d5f3b820b1aec93c4654d72eccbe"]="68f2eb6051620acde8144180b925349fbebbfc2ec13b334826a0b53f77091529",
}}
local function uint(path,max) return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff} end
local function sha(path) return {path=path,kind="sha256"} end
M.contract={clock="mesen_main_cycle",digest="29de36301328d5a3285b506834d8ef4e984d7fc2b5bd1db6b7b3d6b0bc42b6d6",payload_fields={
  uint("ordinal"),uint("epoch"),uint("native_count"),uint("native_fetch_count"),uint("native_frame",0xffffffff),
  uint("content_offset",0x7fffff),uint("opcode",255),uint("key1",255),sha("content_sha256"),sha("bios_sha256"),
  sha("runtime_components_sha256"),sha("save_sha256"),uint("save_bytes"),{path="closing",kind="boolean"},
}}
local hash=require("emucap_front_auth").sha256_hex
local register_profile=require("emucap_dispatch").register_profiles.gb
function M.bios(api)
  local mem=api.memType.gbBootRom
  local size=api.getMemorySize(mem)
  assert(size==256 or size==2304,"unexpected Game Boy boot ROM size")
  local words={}
  for i=0,size-4,4 do words[#words+1]=string.pack("<I4",api.read32(i,mem)&0xffffffff) end
  return hash(table.concat(words))
end
function M.bind(api,identity,save,components,bios)
  local a=save.alignment
  assert(a.cpu=="sm83" and save.alignment_frames==0 and save.sha256==a.save_sha256
    and components==a.runtime_components_sha256 and bios==a.bios_sha256 and a.content_sha256==identity.sha256,
    "SM83 external save cartridge, firmware or runtime identity differs")
  assert(api.getControllerPolls(0,0).replay_remaining==0,"Game Boy input replay is active")
  return require("emucap_gb_fetch").bind(api,identity,hash)
end
function M.position(api)
  local n=api.gbIrqInterval(0,1);api.gbIrqInterval(1)
  n.frame=api.getState().frameCount
  return n
end
function M.first(api,save,image,restored,address,byte,width)
  local a=save.alignment
  local n=M.position(api)
  local r=api.getCpuState(api.cpuType.gameboy)
  local loc=api.convertAddress(address,api.memType.gameboyMemory,api.cpuType.gameboy)
  assert(address==r.pc and address==a.pc and width==1 and byte==a.opcode and loc
    and loc.memType==api.memType.gbPrgRom and loc.address==a.content_offset
    and image:byte(loc.address+1)==byte,"first serviced SM83 opcode or cartridge mapping differs")
  assert(n.epoch==restored.epoch and n.fetches==restored.fetches and n.tick==a.clock_tick and n.frame==a.native_frame
    and api.read(0xff4d,api.memType.gameboyMemory)==a.key1,"restored SM83 fetch clock, frame, KEY1 or ordinal differs")
  local first={ordinal=0,epoch=n.epoch,pc=address,opcode_prefix=byte}
  for _,kind in ipairs({"u8","u16","bool"}) do
    for key in register_profile[kind]:gmatch("%S+") do
      local name=key:gsub("%u",function(c) return "_"..c:lower() end)
      assert(r[key]~=nil and r[key]==a.registers[name],"restored SM83 register differs: "..name)
      first[name]=r[key]
    end
  end
  return first,n
end
function M.fence_fields(api,state,payload,tick)
  local n=M.position(api)
  if not payload.closing then state.first_gb_fetch_count=n.fetches end
  assert(n.epoch==payload.epoch and tick==n.tick and n.fetches-state.first_gb_fetch_count==payload.ordinal,
    "SM83 opcode fetch counter disagrees with debugger dispatch count")
  local save=state.save_start
  local a=save.alignment
  payload.native_frame=n.frame;payload.native_fetch_count=n.fetches
  for _,k in ipairs({"content_offset","opcode","key1","content_sha256","bios_sha256","runtime_components_sha256","save_sha256"}) do
    payload[k]=a[k]
  end
  payload.save_bytes=save.bytes
end
return M
