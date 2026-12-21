-- Run with a local Neo Geo driver/media, -debug -debugger none, and a debugscript containing "go".
-- Set EMUCAP_MAME_PROFILE and EMUCAP_M68K_TEST_RESULT. Exercises the native CPU and pad endpoints.
local cpu = manager.machine.devices[":maincpu"]
local screen = manager.machine.screens[":screen"]
local memory = cpu.spaces.program
local arcade = assert(os.getenv("EMUCAP_MAME_PROFILE")) == "neogeo_mvs"
local report = assert(io.open(assert(os.getenv("EMUCAP_M68K_TEST_RESULT")), "w"))
local pc, dest = 0x100800, 0x100a00
local phase, trial, opening, start_frame = "seek", 1, nil
local function main(cmd, a, b) return cpu.debug:emucap_m68k_trace(cmd, a or 0, b or 0) end
local function pad(cmd, a, b, plan) return cpu.debug:emucap_neopad_trace(cmd, a or 0, b or 0, plan or "") end
local function log(s) report:write(s, "\n"); report:flush() end
local function checked(fn)
    return function()
        local ok, err = pcall(fn)
        if not ok then log("FAIL " .. tostring(err)); manager.machine:exit() end
    end
end
local function guest()
    local cursor = pc
    local function word(v) memory:write_u16(cursor,v); cursor = cursor + 2 end
    local function long(v) word(v >> 16); word(v & 0xffff) end
    -- MOVE.W/B absolute long, absolute long. Each result is copied by the guest.
    for i, address in ipairs({0x300002,0x340006,0x380004,0x300001,0x300080}) do
        word((i == 2 or i == 4) and 0x13f9 or 0x33f9)
        long(address); long(dest + 2 * (i-1))
    end
    word(0x4e72); word(0x2700)
    cpu.state.SR.value = 0x2700
    cpu.state.CURPC.value = pc
end
local sub
sub = emu.add_machine_frame_notifier(checked(function()
    local frame = screen:frame_number()
    assert(main("fence",frame) == "OK" and pad("fence",frame) == "OK")
    if phase == "seek" then phase = "arm"; emu.pause()
    elseif phase == "run" and frame == start_frame + 1 then phase = "finish"; emu.pause() end
end))
emu.register_periodic(checked(function()
    if not sub or not manager.machine.paused or not manager.machine.state_io_ready then return end
    if phase == "arm" then
        guest()
        local frame = screen:frame_number()
        start_frame = frame
        assert(pad("available") == "OK")
        assert(main("start",frame,131072):match("^%d+ "))
        local plan = "07e0013d0020100" .. (arcade and "" or "0ac00")
        assert(pad("start",frame,8192,"10001") == "BAD_TRACE_REQUEST")
        opening = pad("start",frame,8192,trial == 1 and plan or "1ff00")
        assert(opening:match("^%d+ "),opening)
        -- This debugger read must neither consume the plan nor increment a guest-read cursor.
        memory:read_u16(0x300002)
        phase = "run"; emu.unpause()
    elseif phase == "finish" then
        local close = pad("finish")
        if trial == 2 then
            assert(close == "TRACE_LOST",close)
            main("clear"); log("wrong selector rejected"); log("OK"); phase = "done";manager.machine:exit()
            return
        end
        local expected = arcade and 3 or 4
        assert(close:match(" " .. expected .. " " .. expected .. "$"),close)
        local data = pad("part",0,expected):gsub("..",function(h) return string.char(tonumber(h,16)) end)
        assert(#data == 40 * expected)
        local supplied = {0x7e00,0x3d00,0x0100,0xac00}
        for i=1,expected do
            local idx,next_cpu,tick,address,lanes,mask,native,word,applied,selector,replayed =
                string.unpack("<I8I8I8I4I2I2I2I2I2BB",data,(i-1)*40+1)
            assert(address == ({0x300002,0x340006,0x380004,0x300080})[i])
            assert(selector == ({0,1,2,0})[i] and lanes == (i==2 and 0xff00 or 0xffff))
            assert(mask == (i==3 and (arcade and 0x0500 or 0x0f00) or 0xff00))
            assert(word == supplied[i] and replayed == 1 and applied == ((native & ~mask) | word))
            local result_addr = dest + (i==4 and 8 or 2*(i-1))
            if i==2 then assert(memory:read_u8(result_addr) == (applied >> 8))
            else assert(memory:read_u16(result_addr) == applied) end
            log(string.format("index=%d cpu_next=%d tick=%d address=%06x mask=%04x native=%04x applied=%04x",
                idx,next_cpu,tick,address,mask,native,applied))
        end
        log("open " .. opening); log("close " .. close)
        assert(main("finish"):match("^%d+ "))
        assert(main("clear") == "OK")
        trial = 2; phase = "arm"
    end
end))
