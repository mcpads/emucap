-- Self-modifying word branch. Its two runtime targets both reach the EORI.
local m = manager.machine
local cpu = m.devices[":maincpu"]
local base = 0x100800
local words = {
    0x7000, 0x6700,0x0004, 0x4e71,  -- MOVEQ #0; BEQ.W taken -> +8
    0x7001, 0x6700,0x0004,         -- MOVEQ #1; BEQ.W falls through -> +14
    0x6000,0x0004, 0x4e71, 0x4e71,-- BRA.W +4/+6 -> +20/+22
    0x0a79,0x0002,0x0010,0x0810,  -- EORI.W #2,($100810).L
    0x6100,0x0008,                -- BSR.W -> +40 (outside consumed profile)
    0x6000,0xffdc, 0x4e71, 0x4e75 -- BRA.W back; NOP; RTS
}
local phase, subscription = 0, nil
subscription = emu.add_machine_frame_notifier(function()
    if phase == 0 then
        for i,w in ipairs(words) do cpu.spaces.program:write_u16(base+2*i-2,w) end
        cpu.state.SR.value = 0x2700
        cpu.state.SP.value = 0x109000
        cpu.state.CURPC.value = base
        phase = 1
    elseif phase == 1 then
        phase = 2
        emu.pause()
    end
end)
emu.register_periodic(function()
    if phase == 2 and m.paused and m.state_io_ready then
        assert(m:state_file_io(false, assert(os.getenv("EMUCAP_NEO_CONTROLLER_STATE")))=="completed")
        phase = 3
        m:exit()
    end
end)
