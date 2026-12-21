-- Direct GBA restore at the first epoch-local ARM7 dispatch. A native halt may have
-- cached the old debugger callback byte; the CPU pipeline owns the actual PC/opcode.
local M={fence="gba_save_instruction_fence", revisions={
  ["41d8c2732d15c28489dfe6802a4733fba85d5e4bdfd1c151edd124d4b61e1fee"]="553968ba0bca9c1d8758047a38578c3a05e74995189c91feeb1a363bb7e58e34",
  ["1af0286809b80c4891a75de5b2d891dc8429c08b592a4a899ccc4bfac3959919"]="bba4ffdbd31ed2891ab02ce6f765741612a0914802a38a2f37b128b4ee517510",
  ["ceda90b5a2f191c4224e97c6a7f3abd81a8f2dbefe8a5947ead54d581b20c10d"]="73a58ca77129028a321bb7c7e861dc541e6f673eb3fd3108cd7435783e1e921a",
}}
local function uint(path,max) return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff} end
local function sha(path) return {path=path,kind="sha256"} end
M.contract={clock="mesen_main_cycle",digest="94bd0f00981bd6a8adeeb9a0ecf92396c74be39ca29b06984dae60d4f6854bd0",
  payload_fields={uint("ordinal"),uint("epoch"),uint("native_count"),uint("restored_dispatch_count"),uint("native_frame",0xffffffff),
  sha("content_sha256"),sha("bios_sha256"),sha("runtime_components_sha256"),sha("save_sha256"),uint("save_bytes"),{path="closing",kind="boolean"}}}
local hash=require("emucap_front_auth").sha256_hex
local dispatch=require("emucap_dispatch")
local function digest(s) return type(s)=="string" and #s==64 and not s:find("[^0-9a-f]") end
function M.bios(api)
  local mt=api.memType.gbaBootRom
  assert(api.getMemorySize(mt)==0x4000,"GBA native BIOS length differs")
  local words={}
  for i=0,0x3fff,4 do words[#words+1]=string.pack("<I4",api.read32(i,mt)&0xffffffff) end
  local bios=table.concat(words)
  assert(bios~=string.rep("\0",#bios),"GBA native BIOS unavailable")
  return hash(bios)
end
function M.bind(api,id,save,components)
  local a=save.alignment
  assert(a.cpu=="arm7tdmi" and save.alignment_frames==0 and save.sha256==a.save_sha256
    and digest(components) and components==a.runtime_components_sha256 and type(a.registers)=="table",
    "invalid GBA save or runtime identity")
  local info=api.getRomInfo()
  assert(type(id)=="table" and digest(id.sha256) and id.sha256==a.content_sha256
    and id.sha1==info.fileSha1Hash:lower() and info.path:lower():match("%.gba$"),
    "GBA external save requires the managed raw cartridge identity")
  local size=api.getMemorySize(api.memType.gbaPrgRom)
  assert(size==id.bytes and size>=0xc0 and size<=32*1024*1024,"GBA native cartridge size differs")
  local f=assert(io.open(info.path,"rb"));local bytes=f:read(size+1);f:close()
  assert(bytes and #bytes==size and hash(bytes)==id.sha256,"GBA cartridge SHA-256 differs")
  for i=0,size-4,4 do
    assert(api.read32(i,api.memType.gbaPrgRom)&0xffffffff==string.unpack("<I4",bytes,i+1),"GBA native cartridge bytes differ")
  end
  for i=size-size%4,size-1 do assert(api.read(i,api.memType.gbaPrgRom)==bytes:byte(i+1),"GBA cartridge tail differs") end
  assert(M.bios(api)==a.bios_sha256,"GBA BIOS SHA-256 differs")
  assert(api.getControllerPolls(0,0).replay_remaining==0,"GBA controller replay is active")
end
function M.position(api)
  -- Native counter advances only after the debugger callback returns to GbaCpu::Exec.
  api.gbaIrqInterval(0,1)
  local n=api.gbaIrqInterval(1)
  n.native_frame=api.getState().frameCount
  return n
end
function M.first(api,save,expected_epoch,prefix)
  local a=save.alignment
  local n=M.position(api)
  local r=api.getGbaRegisters()
  assert(n.epoch==expected_epoch and n.fetches==0 and n.tick==a.clock_tick and n.native_frame==a.native_frame,
    "GBA restored first dispatch clock/frame/epoch/ordinal differs")
  assert(r.pc==a.pc and r.opcode==a.opcode and r.width==a.width,"GBA restored pipeline PC, opcode or width differs")
  local payload={ordinal=0,epoch=n.epoch,pc=r.pc,opcode_prefix=prefix}
  local fields=0
  for _,kind in ipairs({"u8","u32","bool"}) do
    for key in (dispatch.register_profiles.gba[kind] or ""):gmatch("%S+") do
      local name=(key:gsub("%u",function(c) return "_"..c:lower() end))
      payload[name]=r[key]
      if name~="width" and name~="opcode" then
        assert(r[key]~=nil and a.registers[name]==r[key],"GBA restored register differs: "..name)
        fields=fields+1
      end
    end
  end
  local count=0;for _ in pairs(a.registers) do count=count+1 end
  assert(count==fields,"GBA restored register set differs")
  return payload,n
end
function M.fence_fields(api,save,payload,tick)
  local n=M.position(api);local a=save.alignment
  assert(n.tick==tick and n.epoch==payload.epoch and n.fetches==payload.ordinal,"GBA restored native counter differs")
  payload.restored_dispatch_count=n.fetches;payload.native_frame=n.native_frame
  payload.content_sha256=a.content_sha256;payload.bios_sha256=a.bios_sha256
  payload.runtime_components_sha256=a.runtime_components_sha256
  payload.save_sha256=save.sha256;payload.save_bytes=save.bytes
end
return M
