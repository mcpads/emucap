-- Run with MAME's debugger on the three supported drivers.
local machine = manager.machine
local main, sound = machine.devices[":maincpu"], machine.devices[":audiocpu"]
local screen = machine.screens[":screen"]
local cd = machine.system.name == "neocdz"
local log = assert(io.open(os.getenv("EMUCAP_Z80_RESULT"), "w"))
local function call(cmd,latch,a,b)
    return main.debug:emucap_neojoint_trace(cmd,latch,a or 0,b or 0)
end
local function numbers(text)
    local out = {}
    for value in text:gmatch("%d+") do out[#out+1]=assert(tonumber(value)) end
    return out
end
local function localpos(device, op, frame)
    local d = device.debug
    return numbers(device==main and d:emucap_m68k_trace(op,frame,0) or d:emucap_neoz80_trace(op,frame,0))
end
local function rows(latch,width,count,fn)
    for offset=0,count-1,128 do
        local size=math.min(128,count-offset)
        local hex=call("part",latch,offset,size)
        assert(#hex==size*width*2,hex:sub(1,40))
        for i=0,size-1 do
            local raw=hex:sub(i*width*2+1,(i+1)*width*2):gsub("..",function(a) return string.char(tonumber(a,16)) end)
            fn(offset+i,raw)
        end
    end
end
local phase,old,opened,locals=0,-1,{},{}
local function arm(n)
    for i=1,2 do opened[i]=numbers(call("start",i==2,n,i==2 and 131072 or 262144));assert(#opened[i]==4) end
    locals={localpos(main,"position",n),localpos(sound,"position",n)}
end
local function stop(n,halt)
    local j,l=numbers(call("finish",false)),numbers(call("finish",true))
    assert(#j==5 and #l==5)
    local seen={0,0};local kinds={};local switches=0;local prev=nil
    rows(false,105,j[5],function(i,raw)
        local seq,id,ordinal=string.unpack("<I8BI8",raw)
        assert(seq==opened[1][2]+i and id<=1 and ordinal==locals[id+1][2]+seen[id+1])
        seen[id+1]=seen[id+1]+1
        if prev and prev~=id then switches=switches+1 end
        prev=id
    end)
    for i,device in ipairs({main,sound}) do assert(localpos(device,"position",n)[2]==locals[i][2]+seen[i]) end
    rows(true,19,l[5],function(i,raw)
        local seq,before,tag,op,val=string.unpack("<I8I8BBB",raw)
        local channel,actor=tag%2,tag//2
        assert(actor<=3)
        assert(seq==opened[2][2]+i and before>=opened[1][2] and before<=j[2] and channel<=1 and op<=4)
        if val==0x5a then
            local expected_actor = op==1 and 0 or ((channel==0)==(op==0) and 1 or 2)
            if actor==expected_actor then kinds[channel*8+op]=true end
        end
    end)
    if halt then
        assert(seen[1]>0 and seen[2]==0)
        if cd then assert(sound.debug:emucap_neoz80_trace("status",0,0):match(" 1 1 [01]$")) end
    else
        assert(seen[1]>0 and seen[2]>0 and switches>0)
        for _,k in ipairs({0,1,2,8,9,10}) do assert(kinds[k],"missing latch operation "..k) end
    end
    log:write(string.format("%d m68k=%d z80=%d switches=%d latches=%d halt=%s\n",n,seen[1],seen[2],switches,l[5],tostring(halt)))
    for _,latch in ipairs({false,true}) do assert(call("clear",latch)=="OK") end
end
local cb
local function sample()
    if phase>5 then return end
    local n=screen:frame_number();if n==old then return end;old=n
    localpos(main,"fence",n);localpos(sound,"fence",n)
    for _,latch in ipairs({false,true}) do assert(call("fence",latch,n)=="OK") end
    if phase==0 then
        for i,v in ipairs({0x46fc,0x2700,0x13fc,0x005a,0x0032,0x0000,0x1039,0x0032,0x0000,0x60f8}) do
            main.spaces.program:write_u16(0x100800+2*i-2,v)
        end
        main.state.CURPC.value=0x100800
        if cd then main.spaces.program:write_u16(0xff0182,1);main.spaces.program:write_u16(0xff0146,0) end
    elseif phase==1 then
        -- Capture the main proposal, synchronized application, Z80 read/response, and 68k reply read.
        for i,b in ipairs({0xf3,0xdb,0x00,0xfe,0x5a,0x20,0xfa,0xd3,0x0c,0x76}) do
            sound.spaces.program:write_u8(0xf800+i-1,b)
        end
        sound.state.HALT.value=0;sound.state.PC.value=0xf800
        main.state.CURPC.value=0x100800
        arm(n)
    elseif phase==2 then
        stop(n,false)
        if cd then main.spaces.program:write_u16(0xff0126,0);main.spaces.program:write_u16(0xff0182,0) end
    elseif phase==3 then arm(n)
    elseif phase==4 then
        stop(n,true)
        for _,latch in ipairs({false,true}) do assert(call("start",latch,n,1):match("^%d")) end
    elseif phase==5 then
        for _,latch in ipairs({false,true}) do
            assert(call("finish",latch)=="TRACE_LOST")
            assert(call("clear",latch)=="OK")
        end
        log:write("both bounded rings rejected truncation\nOK\n");log:close();machine:exit()
    end
    phase=phase+1
end
cb=emu.add_machine_frame_notifier(function()
    assert(cb) -- Keep the notifier subscription alive while its callback is registered.
    local ok,err=xpcall(sample,debug.traceback)
    if not ok then log:write("ERROR ",err,"\n");log:close();phase=10;machine:exit() end
end)
