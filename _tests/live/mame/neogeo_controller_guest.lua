-- Prepare a native state containing a small 68000 program in writable guest RAM.
-- A later managed launch marks its own settled screen boundary.
local machine = manager.machine
local cpu = machine.devices[":maincpu"]
local base = 0x100800
local words = {
    0x207c, 0x0010, 0x2000,         -- MOVEA.L #$102000,A0
    0x30f9, 0x0030, 0x0000,         -- MOVE.W P1,(A0)+
    0x30f9, 0x0034, 0x0000,         -- MOVE.W P2,(A0)+
    0x30f9, 0x0038, 0x0000,         -- MOVE.W SYSTEM,(A0)+
    0x10f9, 0x0030, 0x0002,         -- MOVE.B P1 mirror,(A0)+
    0x10f9, 0x0034, 0x0002,         -- MOVE.B P2 mirror,(A0)+
    0x1239, 0x0030, 0x0001,         -- MOVE.B low byte,D1 (no controller bits)
    0x303c, 0x03ff,                 -- MOVE.W #1023,D0
    0x51c8, 0xfffe,                 -- DBRA D0,*
    0x60d2,                         -- BRA.S to first P1 read
}
local overflow = os.getenv("EMUCAP_NEO_CONTROLLER_OVERFLOW") == "1"
if overflow then
    -- Ten short P1 loads per branch, exceeding the 8192-read frame capacity.
    words = { 0x227c, 0x0030, 0x0000 }
    for i = 1, 10 do words[#words + 1] = 0x3011 end -- MOVE.W (A1),D0
    words[#words + 1] = 0x60ea -- BRA.S back to the first of the ten loads
end
if not overflow and machine.system.name ~= "aes" and machine.system.name ~= "neocdz" then
    -- The MVS TEST register is not a P1 mirror despite sharing the surrounding page.
    table.insert(words,22,0x3239)
    table.insert(words,23,0x0030)
    table.insert(words,24,0x0080)
    words[#words] = 0x60cc
end
local phase = 0
local subscription
subscription = emu.add_machine_frame_notifier(function()
    if phase == 0 then
        for i, word in ipairs(words) do cpu.spaces.program:write_u16(base + 2*i - 2, word) end
        cpu.state.SR.value = 0x2700
        cpu.state.CURPC.value = base
        phase = 1
    elseif phase == 1 then
        phase = 2
        emu.pause()
    end
end)
emu.register_periodic(function()
    if subscription and phase == 2 and machine.paused and machine.state_io_ready then
        if overflow then
            assert(cpu.state.A1.value == 0x300000)
        else
            assert(cpu.state.A0.value >= 0x102008 and cpu.state.A0.value < 0x103000)
        end
        assert(machine:state_file_io(false, assert(os.getenv("EMUCAP_NEO_CONTROLLER_STATE"))) == "completed")
        phase = 3
        machine:exit()
    end
end)
