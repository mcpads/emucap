-- The test runner mounts only newly generated scratch images before executing this program.
local machine=manager.machine
local cpu=machine.devices[":maincpu"]
local mem=cpu.spaces.program
local f=assert(io.open(os.getenv("EMUCAP_I386_TEST_CODE"),"rb"))
local code=f:read("*a");f:close()
local report=assert(io.open(os.getenv("EMUCAP_I386_TEST_RESULT"),"w"))
local frames=0
local function generation(name) return cpu.debug:emucap_i386_trace(name,0,0) end
emucap_i386_media_subscription=emu.add_machine_frame_notifier(function()
    local ok,msg=pcall(function()
        frames=frames+1
        if frames==1 then
            local found={}
            for _,image in pairs(machine.images) do
                if image.exists then
                    local wanted = ({flop1=os.getenv("EMUCAP_FLOPPY_FIXTURE"),hard=os.getenv("EMUCAP_HDI_FIXTURE")})[image.brief_instance_name]
                    assert(wanted and image.filename==wanted,"test requires generated media")
                    found[image.brief_instance_name]=true
                end
            end
            assert(found.flop1 and found.hard)
            local floppy=generation("floppystatus");local hard=generation("harddiskstatus")
            assert(floppy:find("flop1,1,0",1,true) and hard=="HARDDISK:hard,1,0,raw",floppy.." "..hard)
            report:write("initial ",floppy," ",hard,"\n")
        elseif frames==501 then
            assert(cpu.state.CR0.value & 1 == 0)
            for i=1,#code do mem:write_u8(0xc000+i-1,code:byte(i)) end
            cpu.state.CS.value=0;cpu.state.EIP.value=0xc000
        elseif frames>501 and mem:read_u16(0x700)==0xaced then
            local floppy=generation("floppystatus");local hard=generation("harddiskstatus")
            assert(tonumber(floppy:match("flop1,1,(%d+)"))>0 and hard=="HARDDISK:hard,1,1,raw",floppy.." "..hard)
            report:write("updated ",floppy," ",hard,"\npassed\n");report:close();machine:exit()
        else assert(frames<1000,"guest writes did not complete") end
    end)
    if not ok then report:write("failed ",tostring(msg),"\n");report:close();machine:exit() end
end)
