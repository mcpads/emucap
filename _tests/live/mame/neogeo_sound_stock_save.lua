-- Capture the original machine without modifying either CPU or accessing either latch.
local m=manager.machine
local frame=assert(tonumber(os.getenv("EMUCAP_NEO_STOCK_FRAME")))
local pending=false
local sub
sub=emu.add_machine_frame_notifier(function()
    if sub and not pending and m.screens[":screen"]:frame_number()==frame then
        pending=true
        emu.pause()
    end
end)
emu.register_periodic(function()
    if pending and m.paused and m.state_io_ready then
        pending=false
        assert(m:state_file_io(false,assert(os.getenv("EMUCAP_NEO_CONTROLLER_STATE")))=="completed")
        m:exit()
    end
end)
