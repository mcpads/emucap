local ledger = dofile(assert(os.getenv("GB_WRAM_READER")))
local dir = assert(os.getenv("GB_WRAM_OUT"))
local api, open = emu.gbWramInterval, nil
local function cb(pc, f)
  emu.addMemoryCallback(f,emu.callbackType.exec,pc,pc,emu.cpuType.gameboy,emu.memType.gameboyMemory)
end
local function write(name,data)
  local file=assert(io.open(dir.."/"..name,"wb"))
  file:write(data)
  file:close()
end
local function read(name)
  local file=assert(io.open(dir.."/"..name,"rb"))
  local bytes=file:read("*a")
  file:close()
  return bytes
end
local phase = os.getenv("GB_WRAM_PHASE")
cb(0x150,function()
  if phase=="origin" then open=ledger.open(api,2048)
  elseif phase=="restore" then
    phase="restored"
    assert(emu.loadSavestate(read("origin.mst")))
    open=ledger.open(api,2048)
  end
end)
cb(0x220,function()
  if phase=="origin" then
    local close=api(1)
    local a=ledger.lookup(open,close,0xc100)
    assert(a.known==2 and a.unknown==0)
    local first,last=a.matches[1].last_write,a.matches[2].last_write
    assert(first.value==0x3c and last.value==0x3c and first.sequence<last.sequence)
    assert(first.address==0xc100 and last.address==0xe100 and first.dispatch.pc==0x156 and last.dispatch.pc==0x163)
    if open.model==1 then
      local banks=ledger.lookup(open,close,0xd100)
      assert(banks.known==3 and banks.unknown==0)
      local expected_offsets={0x2100,0x3100,0x2100}
      local expected_values={4,12,4}
      for i,match in ipairs(banks.matches) do
        assert(match.offset==expected_offsets[i] and match.last_write.value==expected_values[i])
      end
      assert(banks.matches[1].last_write.sequence==banks.matches[3].last_write.sequence)
    end
    local forged={}; for k,v in pairs(close) do forged[k]=v end
    forged.rows=close.rows:sub(33)
    assert(not pcall(ledger.lookup,open,forged,0xc100))
    write("result",table.concat({a.known,a.fetches,a.writes,first.dispatch.pc,last.dispatch.pc,first.sequence,last.sequence,open.epoch}," "))
    write("origin.mst",assert(emu.createSavestate()))
    emu.stop(0)
  end
end)
cb(0x230,function()
  if phase=="restored" then
    local close=api(1)
    local a=ledger.lookup(open,close,0xc100)
    assert(a.unknown==1 and a.known==0 and a.matches[1].fetch.opcode==0x3c)
    write("restore-result",table.concat({a.unknown,a.fetches,a.writes,open.epoch}," "))
    emu.stop(0)
  end
end)
