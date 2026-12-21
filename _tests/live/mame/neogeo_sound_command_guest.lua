-- Snapshot two running guest programs for independent managed joint recordings.
local m=manager.machine
local main=m.devices[":maincpu"]
local sound=m.devices[":audiocpu"]
local phase=0
local sub
sub=emu.add_machine_frame_notifier(function()
    if phase==0 then
        if m.system.name=="neocdz" then
            main.spaces.program:write_u16(0xff0182,1)
            main.spaces.program:write_u16(0xff0146,0)
        end
        main.spaces.program:write_u16(0x100800,0x60fe)
        main.state.SR.value=0x2700
        main.state.CURPC.value=0x100800
        sound.spaces.io:write_u8(0x18,0)
        sound.spaces.program:write_u8(0xf800,0x18)
        sound.spaces.program:write_u8(0xf801,0xfe)
        sound.state.HALT.value=0
        sound.state.PC.value=0xf800
        phase=1
    elseif phase==1 then
        local words={}
        for _,message in ipairs({{0xa5,0},{0xe7,1},{0x5a,0},{0x5a,0}}) do
            for _,w in ipairs({0x13fc,message[1],0x0032,message[2]}) do words[#words+1]=w end
        end
        for _,w in ipairs({0x1239,0x0032,0,0x13c1,0x0010,0x2000,0x303c,0x0100,0x51c8,0xfffe,0x4ef9,0x0010,0x0800}) do words[#words+1]=w end
        for i,w in ipairs(words) do main.spaces.program:write_u16(0x100800+i*2-2,w) end
        main.state.SR.value=0x2700
        main.state.CURPC.value=0x100800
        sound.spaces.io:write_u8(0x18,0)
        -- Poll P0, store into Z80 RAM, echo back on P0C, repeat after guest delay.
        local bytes={0xf3,0x06,0x20,0x10,0xfe,0xdb,0,0x32,0,0xfa,0xd3,0x0c,0xc3,0x01,0xf8}
        for i,b in ipairs(bytes) do sound.spaces.program:write_u8(0xf800+i-1,b) end
        sound.state.HALT.value=0
        sound.state.PC.value=0xf800
        phase=2
    elseif phase==2 then phase=3;emu.pause() end
end)
emu.register_periodic(function()
    if sub and phase==3 and m.paused and m.state_io_ready then
        local get=function(cpu,addr)return cpu.spaces.program:read_u8(addr) end
        assert(get(sound,0xfa00)==0x5a or get(sound,0xfa00)==0xa5)
        assert(get(main,0x102000)==0x5a or get(main,0x102000)==0xa5)
        assert(m:state_file_io(false,assert(os.getenv("EMUCAP_NEO_CONTROLLER_STATE")))=="completed")
        phase=4;m:exit()
    end
end)
