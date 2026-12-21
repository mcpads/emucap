-- Load the assembled i386sx-dispatch.asm and inspect actual MAME decoder rows.
if emucap_i386_test_subscription then return end -- autoboot also fires after soft reset
local cpu = manager.machine.devices[":maincpu"]
local screen = manager.machine.screens[":screen"]
local mem = cpu.spaces.program
local source = assert(io.open(os.getenv("EMUCAP_I386_TEST_CODE"),"rb"))
local code = source:read("*a"); source:close()
local report = assert(io.open(os.getenv("EMUCAP_I386_TEST_RESULT"),"w"))
local stage, spans = 0, 0
local checks = {repeats=0, halts=0, faults=0, yields=0}
local identity, original_epoch
local irq_seen, irq_halt = false, false
local function cmd(name,a,b) return cpu.debug:emucap_i386_trace(name,a or 0,b or 0) end
local function start(frame)
    cmd("clear")
    assert(cmd("start",frame,131072):match("^%d+ "))
end
local function frame()
    local n=screen:frame_number()
    assert(cmd("fence",n)=="OK")
    if stage==0 then
        identity=cmd("romidentity")
        assert(identity:find('"driver":"pc9801rs"',1,true))
        assert(cpu.state.CR0.value & 1 == 0, "initial real mode required")
        for i=1,#code do mem:write_u8(0xc000+i-1,code:byte(i)) end
        cpu.state.CS.value=0
        cpu.state.EIP.value=0xc000
        start(n)
        original_epoch=tonumber(cmd("position"):match(" (%d+)$"))
        stage=1
    elseif stage==1 then
        local closing=cmd("finish")
        local count=assert(tonumber(closing:match(" (%d+)$")),closing)
        local ordinal=tonumber(closing:match("^%d+ (%d+)"))-count
        local lasttick
        for off=0,count-1,64 do
            local len=math.min(64,count-off)
            local hex=cmd("part",off,len)
            assert(#hex==len*400)
            for j=0,len-1 do
                local b=hex:sub(j*400+1,(j+1)*400):gsub("..",function(x) return string.char(tonumber(x,16)) end)
                local ord,tick,eip,pc=string.unpack("<I8I8I4I4",b)
                assert(ord==ordinal+off+j and (not lasttick or tick>=lasttick))
                lasttick=tick
                local function field(index) return string.unpack("<I4",b,17+4*index) end
                local length,mask=field(34),field(39)
                assert(length>=1 and length<=24 and mask>>length==0)
                local bytes=b:sub(177,176+length)
                if pc>=0xc000 and pc<0xc000+#code then
                    for k=1,length do
                        if (mask>>(k-1))&1~=0 then assert(bytes:byte(k)==code:byte(pc-0xc000+k)) end
                    end
                end
                if bytes:sub(-4)==string.char(0x12,0x34,0x56,0x78) then
                    assert(field(27)==16 and field(29)==32 and field(30)==32)
                    checks.immediate=true
                    report:write(string.format("SIB immediate ordinal=%d tick=%d PC=0x%x width=%d/%d mask=0x%x bytes=%s\n",
                        ord,tick,pc,field(29),field(30),mask,hex:sub(j*400+353,j*400+352+length*2)))
                end
                if bytes==string.char(0xf3,0xaa) then
                    assert(field(32)==0xf3 and field(33)==1)
                    checks.repeats=checks.repeats+field(37)
                    if field(35)==1 then checks.yields=checks.yields+1 end
                end
                if pc==0x1ffe then
                    assert(field(27)==32 and field(29)==32 and bytes==string.char(0xb8,0x42))
                    assert(mask==3 and field(35)==2 and field(36)==14)
                    checks.faults=checks.faults+1
                    report:write(string.format("partial #PF vector=%d ordinal=%d tick=%d EIP=0x%x bytes=b842 mask=0x%x\n",
                        field(36),ord,tick,eip,mask))
                end
                if bytes==string.char(0xf4) then checks.halts=checks.halts+1 end
            end
        end
        spans=spans+1
        report:write("fence ",closing,"\n")
        if count==0 then
            assert(checks.immediate and checks.repeats==65535 and checks.yields>0 and checks.faults==1 and checks.halts==1)
            report:write(string.format("frames=%d REP_iterations=%d yields=%d partial_page_faults=%d HLT=%d wait=0\n",
                spans,checks.repeats,checks.yields,checks.faults,checks.halts))
            cmd("clear"); manager.machine:soft_reset(); stage=2
        else assert(spans<30); start(n) end
    elseif stage==2 then
        local epoch=tonumber(cmd("position"):match(" (%d+)$"))
        if epoch and epoch>original_epoch then
            assert(identity==cmd("romidentity"))
            report:write("reset_epoch ",epoch,"\n")
            for i=1,#code do mem:write_u8(0xc000+i-1,code:byte(i)) end
            cpu.state.CS.value=0; cpu.state.EIP.value=0xc200
            start(n); stage=3
        end
    elseif stage==3 then
        local closing=cmd("finish")
        local count=assert(tonumber(closing:match(" (%d+)$")),closing)
        for off=0,count-1,64 do
            local len=math.min(64,count-off)
            local hex=cmd("part",off,len)
            for j=0,len-1 do
                local b=hex:sub(j*400+1,(j+1)*400):gsub("..",function(x) return string.char(tonumber(x,16)) end)
                local pc=string.unpack("<I4",b,21)
                if pc==0xc250 then
                    assert(not irq_seen and b:byte(177)==0xfe)
                    assert(string.unpack("<I4",b,17+11*4)==0x9ffa)
                    irq_seen=true
                end
                if irq_seen and b:byte(177)==0xf4 then irq_halt=true end
            end
        end
        if irq_halt then
            report:write("hardware IRQ vector 0x30 handler 0xc250 ESP 0x9ffa\n")
            original_epoch=tonumber(cmd("position"):match(" (%d+)$"))
            cmd("clear"); manager.machine:soft_reset(); stage=4
        else start(n)
        end
    elseif stage==4 then
        local epoch=tonumber(cmd("position"):match(" (%d+)$"))
        if epoch and epoch>original_epoch then
            for i=1,#code do mem:write_u8(0xc000+i-1,code:byte(i)) end
            cpu.state.CS.value=0; cpu.state.EIP.value=0xc280
            start(n);stage=5
        end
    elseif stage==5 then
        assert(cmd("finish")=="TRACE_LOST","changing REP subdecoder bytes must fail closed")
        cmd("clear");report:write("self-modifying REP rejected\npassed\n")
        report:close(); manager.machine:exit()
    end
end
emucap_i386_test_subscription=emu.add_machine_frame_notifier(function()
    local ok,msg=pcall(frame)
    if not ok then report:write("failed ",tostring(msg),"\n"); report:close(); manager.machine:exit() end
end)
