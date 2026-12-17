-- Run with -debug -debugger none, a debugger script containing "go", and -autoboot_script.
-- Set EMUCAP_MAME_PROFILE to neogeo_mvs, neogeo_aes or neogeo_cd, and supply two output paths:
-- EMUCAP_M68K_TEST_RESULT (text) and EMUCAP_M68K_TEST_STATE (raw MAMESAVE).
-- EMUCAP_M68K_TEST_PAD=1 switches to a partial MOVEM.L from P1 on native 0026.
-- EMUCAP_M68K_PREVIOUS_STATE optionally loads a raw file made by this fixture on the same driver.
local machine = manager.machine
local cpu = machine.devices[":maincpu"]
local screen = machine.screens[":screen"]
local memory = cpu.spaces.program
local substate = emu.item(assert(cpu.items["0/m_inst_substate"]))
local report = assert(io.open(assert(os.getenv("EMUCAP_M68K_TEST_RESULT")), "w"))
local save = assert(os.getenv("EMUCAP_M68K_TEST_STATE"))
local input = os.getenv("EMUCAP_M68K_PREVIOUS_STATE") or save
local base = 0x100800
local test_pad = os.getenv("EMUCAP_M68K_TEST_PAD") == "1"
local phase, frame, tick, epoch, previous_row = "install"
local previous_reads
local function trace(command, arg, count)
    return cpu.debug:emucap_m68k_trace(command, arg or 0, count or 0)
end
local function pad(command, arg, count, plan)
    return cpu.debug:emucap_neopad_trace(command, arg or 0, count or 0, plan or "")
end
local function emit(line)
    report:write(line, "\n")
    report:flush()
end
local function checked(callback)
    return function()
        local ok, err = pcall(callback)
        if not ok then
            emit("FAIL " .. tostring(err))
            machine:exit()
        end
    end
end
local function coordinate(text)
    local f, o, t, e = text:match("^(%d+) (%d+) (%d+) (%d+)$")
    assert(f, text)
    return tonumber(f), tonumber(o), tonumber(t), tonumber(e)
end

-- Keep the subscription alive for the lifetime of this run.
local frame_subscription
frame_subscription = emu.add_machine_frame_notifier(checked(function()
    local n = screen:frame_number()
    assert(trace("fence", n) == "OK")
    if test_pad then assert(pad("fence", n) == "OK") end
    if phase == "install" then
        assert(trace("savedavailable") == "OK" and trace("savedposition") == "OFF_FENCE")
        -- Either transfer the whole register file to RAM or read eight longwords from P1.
        memory:write_u16(base, test_pad and 0x4cd0 or 0x48d0)
        memory:write_u16(base + 2, test_pad and 0x00ff or 0xffff)
        memory:write_u16(base + 4, 0x60fa) -- BRA.S back to MOVEM
        cpu.state.SR.value = 0x2700
        cpu.state.A0.value = test_pad and 0x300000 or base + 0x100
        cpu.state.CURPC.value = base
        phase = "seek"
    elseif phase == "seek" and substate:read(0) ~= 0 and cpu.state.CURPC.value == base then
        emit(string.format("partial MOVEM substate=%d parked_pc=%x", substate:read(0), base))
        if test_pad then
            -- The in-flight MOVEM remains in the pipeline. Stop after it and its branch.
            memory:write_u16(base, 0x4e72)
            memory:write_u16(base + 2, 0x2700)
        end
        phase = "save"
        emu.pause()
    elseif phase == "running" and n == frame + 1 then
        phase = "close"
        emu.pause()
    end
end))

emu.register_periodic(checked(function()
    if not frame_subscription or not machine.paused or not machine.state_io_ready then return end
    if phase == "save" then
        local f, _, t = coordinate(trace("position"))
        assert(f == screen:frame_number())
        frame, tick = f, t
        assert(machine:state_file_io(false, save) == "completed")
        assert(trace("savedposition") == "OFF_FENCE")
        phase = "restore"
    end
    if phase == "restore" then
        assert(machine:state_file_io(true, input) == "completed")
        local f, o, t, e = coordinate(trace("savedposition"))
        assert(f == frame and t == tick and o == 0 and e > (epoch or 0))
        assert(trace("savedstart", f + 1, 131072) == "BAD_TRACE_REQUEST")
        if not epoch then
            assert(trace("savedinvalidate") == "OK" and trace("savedposition") == "OFF_FENCE")
            assert(machine:state_file_io(true, input) == "completed")
        end
        if test_pad then assert(pad("savedposition"):match("^%d+ 0 ")) end
        local opening = trace("savedposition")
        assert(trace("savedstart", f, 131072) == opening and trace("savedposition") == "OFF_FENCE")
        if test_pad then assert(pad("savedstart", f, 8192, "-"):match("^%d+ 0 ")) end
        local _, _, _, opening_epoch = coordinate(opening)
        epoch = opening_epoch
        emit("open " .. opening)
        phase = "running"
        emu.unpause()
    elseif phase == "close" then
        local close = trace("finish")
        local f, n, _, e, count = close:match("^(%d+) (%d+) (%d+) (%d+) (%d+)$")
        assert(tonumber(f) == frame + 1 and tonumber(n) == tonumber(count) and tonumber(e) == epoch and tonumber(count) > 0, close)
        local row = trace("part", 0, 1)
        assert(#row == 192, row)
        local bytes = row:gsub("..", function(h) return string.char(tonumber(h, 16)) end)
        local ordinal, first_tick, pc, opcode = string.unpack("<I8I8I4I2", bytes)
        assert(ordinal == 0 and first_tick >= tick and pc == base + 4 and opcode == 0x60fa)
        if test_pad then
            local closed = pad("finish")
            local count = assert(tonumber(closed:match(" (%d+) 0$")), closed)
            assert(count >= 1 and count <= 16)
            local raw = pad("part", 0, count)
            assert(#raw == count * 80 and (not previous_reads or raw == previous_reads))
            previous_reads = raw
            local reads = raw:gsub("..", function(h) return string.char(tonumber(h, 16)) end)
            for i = 0, count - 1 do
                local index, next_cpu, read_tick, address = string.unpack("<I8I8I8I4", reads, i * 40 + 1)
                emit(string.format("read %d next %d tick %d addr %x",index,next_cpu,read_tick,address))
                assert(index == i and next_cpu == 0 and read_tick >= tick and read_tick <= first_tick)
                assert(address >= 0x300000 and address <= 0x300020)
            end
            emit("controller " .. closed)
            emit("pre_dispatch_reads " .. raw)
        end
        emit("close " .. close)
        emit("first " .. row)
        assert(trace("clear") == "OK")
        if previous_row then
            assert(previous_row == row)
            emit("OK")
            phase = "done"
            machine:exit()
        else
            previous_row = row
            phase = "restore"
        end
    end
end))
