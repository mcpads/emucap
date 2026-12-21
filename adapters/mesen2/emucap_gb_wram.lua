-- Resolve one SM83 execution PC using an independently counted native interval.
-- Start a fresh ledger at every arm, including the first arm following a state load.
local M = {}
function M.open(api, limit)
  assert(api(3), "standalone GB/GBC without active cheats required")
  return api(0, limit or 100000)
end

local function mapped(bus, offset, model)
  if bus >= 0xc000 and bus < 0xfe00 then
    if (bus & 0x1000) == 0 then return offset == (bus & 0xfff) end
    return offset >= 0x1000 and offset < (model == 1 and 0x8000 or 0x2000)
        and (offset & 0xfff) == (bus & 0xfff)
  end
  return offset == 0xffff
end

function M.lookup(open, close, address)
  assert(math.type(address) == "integer" and address >= 0xc000 and address < 0xfe00, "WRAM execution PC required")
  assert(open.epoch == close.epoch and open.model == close.model, "GB WRAM model or restore epoch changed")
  local count = close.cpu-open.cpu + close.writes-open.writes
  assert(close.cpu >= open.cpu and close.writes >= open.writes and count <= 100000
      and #close.rows == count*32, "incomplete native GB WRAM interval")
  local cpu,writes,tick = open.cpu,open.writes,open.master
  local memory,matches,owner = {},{},nil
  local known,unknown = 0,0
  for pos=1,#close.rows,32 do
    local seq,frontier,now,requested,bus,offset,kind,value =
        string.unpack("<I8I8I8I2I2I2BB",close.rows,pos)
    assert(seq == cpu+writes and frontier == cpu and now >= tick and now <= close.master, "GB WRAM bus order differs")
    assert(mapped(bus,offset,open.model), "GB WRAM physical address differs")
    tick = now
    if kind == 0 then
      owner = {pc=requested, bus_address=bus, opcode=value, ordinal=cpu, tick=now}
      cpu = cpu+1
      if offset ~= 0xffff then
        local last = memory[offset]
        assert(not last or last.value == value, "GB WRAM fetch differs from last committed byte")
        if requested == address then
          if last then known=known+1 else unknown=unknown+1 end
          if #matches < 512 then
            matches[#matches+1] = {fetch=owner, offset=offset, last_write=last}
          end
        end
      end
    else
      assert(kind <= 3 and bus == requested and offset ~= 0xffff, "invalid committed GB WRAM write")
      writes = writes+1
      memory[offset] = {sequence=seq, tick=now, address=bus, value=value,
          actor=({"cpu_instruction","cpu_other","dma"})[kind], dispatch=kind==1 and owner or nil}
    end
  end
  assert(cpu==close.cpu and writes==close.writes and tick<=close.master, "GB WRAM closing counters differ")
  local function position(fence)
    return {fetches=fence.cpu, writes=fence.writes, tick=fence.master, epoch=fence.epoch}
  end
  return {matches=matches, known=known, unknown=unknown, omitted=known+unknown-#matches,
      opening=position(open), closing=position(close), model=open.model,
      fetches=cpu-open.cpu, writes=writes-open.writes, epoch=open.epoch}
end
-- Only a host supplying a native row digest may advertise the archive.
M.block="gb_wram_bus_block"
M.fence="gb_wram_writer_fence"
M.revisions={["9fc522eb6b99edd09cdbaa3a0bf2b273fba4b8ccb1619ae022f0253731dadf2d"]="027e16fef381a1871bd6e6f56e5a034903da118769cc41c5818659efaa3cc963"}
local clock="mesen.gb_wram_order"
local function n(path,max) return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff} end
M.contracts={
  [M.block]={digest="1a6da3fd5a911f24a8b988e8a53cd3d45303c72735b3e504c1dc5a7d39172996",clock=clock,payload_fields={n("ordinal"),n("rows",256),{path="data",kind="bytes",min=32,max=8192}}},
  [M.fence]={digest="393ca72fa9d4a1439e5a66d53d37a9d8db067d64a30d01cf0628912871f02b3f",clock=clock,payload_fields={n("cpu"),n("writes"),n("master"),n("epoch"),
    {path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"},n("host_write_generation"),n("model",1)}}
}
function M.frame(...)
  return require("emucap_snes_joint").buffered_frame(M,32,function(p) return p.cpu+p.writes end,...)
end
return M
