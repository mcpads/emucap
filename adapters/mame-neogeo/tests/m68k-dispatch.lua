-- Synthetic main-RAM instruction stream. Run with a local AES/MVS/CD firmware and content.
local cpu = manager.machine.devices[":maincpu"]
local screen = manager.machine.screens[":screen"]
local mem = cpu.spaces.program
local base = 0x100800
local report = assert(io.open(os.getenv("EMUCAP_M68K_TEST_RESULT"), "w"))
local phase, opening, partial_trials = 0, nil, 0
local substate = emu.item(assert(cpu.items["0/m_inst_substate"]))
local expected_next, epoch_before_reset, rom_identity
local function command(cmd, a, b)
    return cpu.debug:emucap_m68k_trace(cmd, a or 0, b or 0)
end
local function rows()
    local closing = command("finish")
    local count = assert(tonumber(closing:match(" (%d+)$")),closing)
    local result = {}
    for off=0,count-1,256 do
        local len = math.min(256,count-off)
        local hex = command("part",off,len)
        assert(#hex == len*192)
        for j=0,len-1 do
            local bytes = hex:sub(j*192+1,(j+1)*192):gsub("..",function(x) return string.char(tonumber(x,16)) end)
            local ord,tick,pc,op = string.unpack("<I8I8I4I2",bytes)
            result[#result+1]={ord,tick,pc,op}
        end
    end
    return result,closing
end
local function start(n)
    command("clear")
    opening=command("start",n,131072)
    assert(opening:match("^%d+ "),opening)
end
local function frame()
    local n = screen:frame_number()
    assert(command("fence", n) == "OK")
    report:write("callback ",tostring(n)," ",command("position"),"\n")
    if phase == 0 then
        rom_identity=command("romidentity")
        assert(rom_identity:match('^{"version":1,'),"missing ROM-region identity")
        report:write("rom_identity ",rom_identity,"\n")
        -- Pipeline the real MOVEQ, then overwrite its backing word with NOP.
        local words = {0x7000, 0x323c, 0x07cf, 0x5280, 0x51c9, 0xfffc, 0x4e72, 0x2700}
        for i, word in ipairs(words) do mem:write_u16(base + (i-1)*2, word) end
        cpu.state.SR.value = 0x2700
        cpu.state.CURPC.value = base
        mem:write_u16(base, 0x4e71)
        opening = command("start", n, 131072)
        assert(opening ~= "OFF_FENCE", opening)
        report:write("opening ", opening, "\n")
    elseif phase == 1 then
        local samples,close=rows()
        local count=#samples
        report:write("closing ",close,"\n")
        local first,last=samples[1],samples[count]
        local seen={}
        for _,row in ipairs(samples) do seen[row[3]]=(seen[row[3]] or 0)+1 end
        report:write(string.format("first %x %x last %x %x count %d\n",first[3],first[4],last[3],last[4],count))
        for pc, hits in pairs(seen) do report:write(string.format("pc %08x count %d\n",pc,hits)) end
        assert(first[3]==base and first[4]==0x7000, "first fetched word changed")
        assert(count==4003 and seen[base+6]==2000 and seen[base+8]==2000 and seen[base+12]==1, "guest dispatch count")
        command("clear")
        opening = command("start",n,8)
        assert(opening ~= "OFF_FENCE",opening)
    elseif phase == 2 then
        local close = command("finish")
        report:write("waiting ",close,"\n")
        assert(close:match(" 0$"),close)
        -- Run a long MOVEM transfer repeatedly. Select a frame that interrupts its microcode.
        mem:write_u16(base,0x48d0); mem:write_u16(base+2,0xffff); mem:write_u16(base+4,0x60fa)
        cpu.state.A0.value = base+0x100
        cpu.state.CURPC.value = base
        expected_next=base
        start(n)
    elseif phase==3 then
        local samples,close=rows()
        assert(#samples>0,close)
        for _,row in ipairs(samples) do
            assert(row[3]==expected_next,"partial handler emitted twice")
            expected_next=row[3]==base and base+4 or base
        end
        partial_trials=partial_trials+1
        if substate:read(0) ~= 0 and cpu.state.CURPC.value==base then
            report:write("partial MOVEM state ",tostring(substate:read(0))," expected next PC ",string.format("%x",expected_next),"\n")
            start(n)
        else
            assert(partial_trials<20,"did not reach a partial MOVEM")
            phase=2
            start(n)
        end
    elseif phase==4 then
        local samples=rows()
        assert(samples[1][3]==expected_next and expected_next==base+4,"resumed MOVEM was redispatched")
        -- Enter a user-mode RESET instruction, whose native privilege exception loads vector 8.
        mem:write_u16(base,0x4e70); mem:write_u16(base+2,0x60fe)
        cpu.state.SR.value=0x0700
        cpu.state.CURPC.value=base
        start(n)
    elseif phase==5 then
        local samples=rows()
        assert(samples[1][3]==base and samples[1][4]==0x4e70)
        local handler=mem:read_u32(8*4)
        assert(samples[2][3]==handler,string.format("expected privilege vector %x; observed %x",handler,samples[2][3]))
        report:write("privilege handler ",string.format("%x",handler),"\n")
        -- Lower the interrupt mask in STOP; accept a board IRQ on a subsequent frame.
        mem:write_u16(base,0x4e72); mem:write_u16(base+2,0x2000); mem:write_u16(base+4,0x60fe)
        cpu.state.SR.value=0x2700
        cpu.state.CURPC.value=base
        start(n)
    elseif phase==6 or phase==7 then
        local samples=rows()
        local index=1
        if phase==6 then
            assert(samples[1][3]==base and samples[1][4]==0x4e72)
            index=2
        end
        if not samples[index] then
            assert(phase==6,"no board interrupt")
            start(n)
        else
            local pc=samples[index][3]
            local vector
            for level=1,7 do if mem:read_u32((24+level)*4)==pc then vector=24+level end end
            assert(vector,string.format("expected interrupt vector PC, observed %x",pc))
            report:write("interrupt vector ",tostring(vector)," handler ",string.format("%x",pc),"\n")
            epoch_before_reset=tonumber(opening:match(" (%d+)$"))
            command("clear")
            manager.machine:soft_reset()
            phase=7
        end
    elseif phase==8 then
        local position=command("position")
        local epoch=tonumber(position:match(" (%d+)$"))
        assert(epoch and epoch>epoch_before_reset,"reset did not issue fresh native epoch")
        assert(command("romidentity")==rom_identity,"ROM identity changed across execution/reset")
        report:write("post-reset ",position,"\npassed\n")
        report:close()
        manager.machine:exit()
    end
    phase=phase+1
end
emucap_m68k_test_subscription=emu.add_machine_frame_notifier(function()
    local ok,message=pcall(frame)
    if not ok then report:write("failed ",tostring(message),"\n"); report:close(); manager.machine:exit() end
end)
