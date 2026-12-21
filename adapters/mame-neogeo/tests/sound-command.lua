-- Two native screen intervals with a 68000 RAM writer and a Z80 RAM reader.
-- Use a local MVS/AES cartridge or a CDZ disc with -debug -debugger none.
local machine = manager.machine
local main = machine.devices[":maincpu"]
local sound = machine.devices[":audiocpu"]
local screen = machine.screens[":screen"]
local report = assert(io.open(assert(os.getenv("EMUCAP_NEO_COMMAND_RESULT")), "w"))
local bases = {0x100800, 0xf800}
local phase, prior, begin = 0, -1, {}
local strong = os.getenv("EMUCAP_NEO_COMMAND_TRANSFER") == "1"
local masked_dispatch
local function trace(op, latch, a, b)
    if latch and strong then return main.debug:emucap_neo_transfer_trace(op,a or 0,b or 0) end
    return main.debug:emucap_neojoint_trace(op, latch, a or 0, b or 0)
end
local function numbers(text)
    local out = {}
    for s in text:gmatch("%d+") do out[#out+1] = tonumber(s) end
    return out
end
local function install(device, start, bytes, wide)
    for i,v in ipairs(bytes) do
        if wide then device.spaces.program:write_u16(start+(i-1)*2,v)
        else device.spaces.program:write_u8(start+i-1,v) end
    end
end
local function arm(frame)
    for i,l in ipairs({false,true}) do
        begin[i] = numbers(trace("start", l, frame, l and 128 or 262144))
        assert(#begin[i] == 4)
    end
end
local function rows(latch, width, opening, fn)
    local stop = numbers(trace("finish",latch))
    assert(#stop == 5 and stop[2]-opening[2] == stop[5] and stop[4] == opening[4])
    for offset=0,stop[5]-1,256 do
        local n = math.min(256,stop[5]-offset)
        local hex = trace("part",latch,offset,n)
        assert(#hex == n*width*2)
        for i=0,n-1 do
            local data = hex:sub(i*2*width+1,(i+1)*2*width):gsub("..",function(s)
                return string.char(tonumber(s,16))
            end)
            fn(data, opening[2]+offset+i)
        end
    end
    assert(trace("clear",latch) == "OK")
    return stop
end
local events, dispatches = {}, {}
local function seal()
    local ending = rows(false,105,begin[1],function(raw,expected)
        local global,cpu,ordinal,tick = string.unpack("<I8BI8I8",raw)
        assert(global == expected)
        local pc,op
        if cpu==0 then pc,op=string.unpack("<I4I2",raw,26)
        else pc,op=string.unpack("<I2B",raw,26) end
        if cpu==0 and pc==0x100808 and op==0x13fc then masked_dispatch=global end
        dispatches[global] = {global=global,cpu=cpu,ordinal=ordinal,tick=tick,pc=pc,op=op}
    end)
    rows(true,strong and 43 or 19,begin[2],function(raw,index)
        local seq,next_dispatch,tag,op,value = string.unpack("<I8I8BBB",raw)
        assert(index==seq and next_dispatch>=begin[1][2] and next_dispatch<=ending[2])
        if tag%2 == 0 then
            local actor = tag // 2
            local owner
            if actor==1 or actor==2 then
                for i=next_dispatch-1,begin[1][2],-1 do
                    local d=assert(dispatches[i])
                    if d.cpu==actor-1 then owner=d; break end
                end
            end
            local e={seq=seq,next=next_dispatch,actor=actor,op=op,value=value,owner=owner}
            if strong then
                e.issue,e.apply,e.native_dispatch=string.unpack("<i8i8i8",raw,20)
                assert(e.native_dispatch==(owner and owner.global or -1),"native actor dispatch")
            end
            events[#events+1]=e
        end
    end)
    dispatches={}
end
local function check()
    local expected={
        {1,0,0xa5,0x100800,0x13fc},{0,1,0xa5},
        {1,0,0x5a,0x100810,0x13fc},{0,1,0x5a},
        {1,0,0x5a,0x100818,0x13fc},{0,1,0x5a},
        {2,2,0x5a,0xf800,0xdb},{2,3,0x00,0xf805,0xd3},{2,2,0x00,0xf807,0xdb},
    }
    for i,e in ipairs(events) do
        local o=e.owner
        report:write(string.format("sequence=%d next=%d actor=%d operation=%d value=%02x",e.seq,e.next,e.actor,e.op,e.value))
        if o then report:write(string.format(" cpu=%d global=%d local=%d tick=%d pc=%06x opcode=%04x",o.cpu,o.global,o.ordinal,o.tick,o.pc,o.op)) end
        if strong then report:write(string.format(" native_write=%d native_apply=%d native_dispatch=%d",e.issue,e.apply,e.native_dispatch)) end
        report:write("\n")
    end
    assert(masked_dispatch,"missing masked MOVE.B dispatch")
    if strong then
        for _,i in ipairs({1,3,5}) do
            assert(events[i].issue==events[i].seq and events[i].apply==-1)
            assert(events[i+1].issue==events[i].seq and events[i+1].apply==events[i+1].seq)
        end
        assert(events[7].issue==events[5].seq and events[7].apply==events[6].seq)
        assert(events[8].issue==-1 and events[8].apply==events[8].seq)
        assert(events[9].issue==-1 and events[9].apply==events[8].seq)
    end
    assert(#events==#expected,"command channel count "..#events)
    for i,v in ipairs(expected) do
        local e=events[i]
        assert(e.actor==v[1] and e.op==v[2] and e.value==v[3],"command row "..i)
        if v[4] then assert(e.owner and e.owner.pc==v[4] and e.owner.op==v[5],"CPU owner "..i) end
    end
    assert(sound.spaces.program:read_u8(0xfa00)==0x5a and sound.spaces.program:read_u8(0xfa01)==0)
    report:write("guest_ram=5a00 masked_low_write=absent overwritten_first_command=a5\nOK\n")
end
local cb
cb=emu.add_machine_frame_notifier(function()
    assert(cb)
    local ok,err=xpcall(function()
        local n=screen:frame_number()
        if phase>=4 or n==prior then return end
        prior=n
        for _,l in ipairs({false,true}) do assert(trace("fence",l,n)=="OK") end
        if phase==0 then
            if machine.system.name=="neocdz" then
                main.spaces.program:write_u16(0xff0182,1)
                main.spaces.program:write_u16(0xff0146,0)
            end
            install(main,bases[1],{0x60fe},true)
            main.state.SR.value=0x2700
            main.state.CURPC.value=bases[1]
            sound.spaces.io:write_u8(0x18,0)
            install(sound,bases[2],{0xf3,0x18,0xfe},false)
            sound.state.HALT.value=0
            sound.state.PC.value=bases[2]
        elseif phase==1 then
            local program={}
            for _,cmd in ipairs({{0xa5,0},{0xe7,1},{0x5a,0},{0x5a,0}}) do
                for _,v in ipairs({0x13fc,cmd[1],0x32,cmd[2]}) do program[#program+1]=v end
            end
            program[#program+1]=0x60fe
            install(main,bases[1],program,true)
            main.state.CURPC.value=bases[1]
            arm(n)
        elseif phase==2 then
            seal()
            -- IN A,(0); store; clear latch using OUT (0),A; IN again; store; HALT.
            install(sound,bases[2],{0xdb,0x00,0x32,0x00,0xfa,0xd3,0x00,0xdb,0x00,0x32,0x01,0xfa,0x76},false)
            install(sound,0xfa00,{0xee,0xee},false)
            sound.state.PC.value=bases[2]
            arm(n)
        else
            seal()
            check()
            report:close()
            machine:exit()
        end
        phase=phase+1
    end,debug.traceback)
    if not ok then phase=10;report:write("ERROR ",err,"\n");report:close();machine:exit() end
end)
