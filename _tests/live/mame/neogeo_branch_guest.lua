-- The subroutine copies its actual stack return longword into guest RAM.
local m = manager.machine
local cpu = m.devices[":maincpu"]
local base = 0x100800
local words = {
    0x223c,0x1234,0x0002,       -- MOVE.L #$12340002,D1
    0x50c9,0x0008,              -- DBT: counter unchanged
    0x51c9,0xfffe,              -- DBF: turn twice, then fall through
    0x6100,0x0008,              -- BSR.W -> +24, return site +18
    0x6000,0xffec,0x4e71,       -- BRA.W -> +0; NOP
    0x2617,                     -- MOVE.L (A7),D3
    0x23c3,0x0010,0x0900,       -- MOVE.L D3,$100900
    0x4e75                      -- RTS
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
