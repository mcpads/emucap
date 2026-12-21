-- Exercise first M1, repeated HALT, bank writes and CD audio RAM on generated code.
local machine = manager.machine
local sound, main = machine.devices[":audiocpu"], machine.devices[":maincpu"]
local screen = machine.screens[":screen"]
local cd = machine.system.name == "neocdz"
local log = assert(io.open(os.getenv("EMUCAP_Z80_RESULT"), "w"))
local function command(cmd, a, b) return sound.debug:emucap_neoz80_trace(cmd,a or 0,b or 0) end
local phase, old, expected_byte = 0, 0, nil
local bytes = {0xf3,0x31,0xf0,0xff,0x01,0x0b,0x37,0xed,0x78,0xdd,0x21,0x34,0x12,0x76}
local frame_cb
frame_cb = emu.add_machine_frame_notifier(function()
    if phase > 5 then return end
    local n = screen:frame_number()
    if n == old then return end
    old = n
    assert(command("available") == "OK")
    assert(command("fence", n) == "OK")
    if phase == 0 then
        main.spaces.program:write_u16(0x100800,0x60fe)
        main.state.CURPC.value = 0x100800
        if cd then
            main.spaces.program:write_u16(0xff0182,1)
            main.spaces.program:write_u16(0xff0146,0)
        end
    elseif phase == 1 then
        for i,b in ipairs(bytes) do sound.spaces.program:write_u8(0xf800+i-1,b) end
        sound.state.PC.value = 0xf800
        assert(command("start",n,131072):match("^%d"), "could not arm")
    elseif phase == 2 then
        local result=command("finish"); log:write("fence ", result," flags ",command("status"),"\n")
        local count=assert(tonumber(result:match(" (%d+)$")),result)
        local matched = 0
        for offset=0,count-1,256 do
            local len=math.min(256,count-offset)
            local hex=command("part",offset,len)
            assert(#hex == len*122)
            for j=0,len-1 do
                local raw=hex:sub(j*122+1,(j+1)*122):gsub("..",function(x) return string.char(tonumber(x,16)) end)
                local _,tick,pc,op=string.unpack("<I8I8I2I1",raw)
                if pc>=0xf800 and pc<=0xf80d then
                    local expected={{0xf800,0xf3},{0xf801,0x31},{0xf804,0x01},{0xf807,0xed},{0xf809,0xdd},{0xf80d,0x76}}
                    matched=matched+1; assert(expected[matched] and pc==expected[matched][1] and op==expected[matched][2])
                    local kind,map=string.unpack("<I1I4",raw,51)
                    assert(kind==(cd and 4 or 3) and map==(cd and pc or (pc-0xf800)))
                    if matched>=5 and not cd then assert(raw:byte(61)==0x37) end
                    if matched==6 then assert(string.unpack("<I2",raw,36)==0x1234) end
                    log:write("row ",pc," ",op," ",tick," ",kind," ",map,"\n")
                end
            end
        end
        assert(matched==6,matched)
        assert(command("clear")=="OK")
        assert(command("start",n,131072):match("^%d"))
    elseif phase == 3 then
        local last=command("finish")
        log:write("halt ",last," status ",command("status"),"\n")
        assert(last:match(" 0$"),last)
        assert(command("status"):match("^%d+ %d+ %d+ %d+ %d+ %d+ 1$"))
        assert(command("clear")=="OK")
        if cd then
            main.spaces.program:write_u16(0xff0126,0)
            main.spaces.program:write_u16(0xff0182,0)
        else
            expected_byte=sound.spaces.program:read_u8(0x8000)
            sound.state.HALT.value=0
            sound.state.PC.value=0x8000
            assert(command("start",n,131072):match("^%d"))
        end
    elseif phase == 4 then
        if cd then
            assert(command("status"):match(" 1 1 [01]$"),command("status"))
            assert(command("start",n,131072):match("^%d"))
        else
            local result=command("finish")
            assert((tonumber(result:match(" (%d+)$")) or 0)>0,result)
            local data=command("part",0,1):gsub("..",function(x)return string.char(tonumber(x,16))end)
            local pc,opcode=string.unpack("<I2I1",data,17)
            local kind,offset=string.unpack("<I1I4",data,51)
            assert(pc==0x8000 and opcode==expected_byte and kind==1 and offset>=0x10000 and data:byte(61)==0x37)
            log:write("banked ",opcode," ",offset,"\nOK\n")
            log:close();phase=6;machine:exit();return
        end
    else
        local last=command("finish")
        assert(last:match(" 0$") and command("status"):match(" 1 1 [01]$"),last)
        log:write("external-halt-reset ",last," ",command("status"),"\nOK\n")
        log:close();phase=6;machine:exit();return
    end
    log:flush()
    phase=phase+1
end)
