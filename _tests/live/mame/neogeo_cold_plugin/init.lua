-- Drive the installed native 68000 observer from the initial device-reset notification.
local exports = {}
function exports.startplugin()
    local pipe = assert(io.open(assert(os.getenv("EMUCAP_NEO_COLD_PIPE")), "wb"))
    local target = assert(tonumber(os.getenv("EMUCAP_NEO_COLD_FRAMES")))
    local page_rows = assert(tonumber(os.getenv("EMUCAP_NEO_PAGE_ROWS")))
    local cpu, screen, field, first = nil, nil, 0, true
    local function cmd(name, a, n)
        return cpu.debug:emucap_m68k_trace(name, a or 0, n or 0)
    end
    local function arm()
        assert(cmd("clear") == "OK")
        local result = cmd("start", field, 131072)
        assert(result:match("^%d+ "), result)
        pipe:write("O ",result,"\n")
    end
    exports.reset = emu.add_machine_reset_notifier(function()
        assert(first, "unexpected device reset inside cold campaign")
        first = false
        cpu = manager.machine.devices[":maincpu"]
        screen = manager.machine.screens[":screen"]
        assert(screen:frame_number() == 0 and cmd("available") == "OK")
        assert(cmd("fence", 0) == "OK" and cmd("position") == "0 0 0 1")
        pipe:write(string.format("V %08x %08x\n",cpu.spaces.program:read_u32(0),cpu.spaces.program:read_u32(4)))
        exports.ack = cpu.spaces["cpu_space"]:install_read_tap(0xfffff2,0xffffff,"emucap-cold-ack",
            function(address,data,mask)
                pipe:write(string.format("I %x %x %x %x\n",field,address,data,mask))
            end)
        arm()
    end)
    exports.frame = emu.add_machine_frame_notifier(function()
        if not cpu or field >= target then return end -- pre-reset UI refresh
        assert(screen:frame_number() == field, "non-contiguous screen field callback")
        field = field + 1
        assert(cmd("fence",field) == "OK")
        local closing=cmd("finish")
        local count=assert(tonumber(closing:match(" (%d+)$")),closing)
        pipe:write("C ",closing,"\n")
        for offset=0,count-1,page_rows do
            local n=math.min(page_rows,count-offset)
            local page=cmd("part",offset,n)
            assert(#page==n*192,"incomplete native page")
            pipe:write("P ",page,"\n")
        end
        -- Read 256 bytes of low work RAM using the debugger's side-effect-free context.
        local values={}
        for i=0,63 do values[#values+1]=string.format("%08x",cpu.spaces.program:read_u32(0x100000+4*i)) end
        pipe:write("R ",table.concat(values),"\n")
        if field == target then
            pipe:write("E\n");pipe:flush();pipe:close()
            manager.machine:exit()
        else arm() end
    end)
end
return exports
