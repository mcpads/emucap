-- Exercise feature negotiation using the functions present in the running native host.
local modules=assert(os.getenv("EMUCAP_NES_IRQ_MODULES"))
package.path=modules.."/?.lua;"..package.path
local profile=require("emucap_nes_irq")
profile.interval=emu.nesIrqInterval
profile.apu.interval=emu.nesApuIrqInterval
profile.dmc.interval=emu.nesDmcIrqInterval
local recording=require("emucap_recording")
local cap=recording.capability(function(t) return t end,false,false,false,false,nil,false,true,"nes",true,false,true)
local ids={}
for _,c in ipairs(cap.event_classes) do ids[c.id]=true end
local expected=os.getenv("EMUCAP_EXPECT_APU_IRQ")=="1"
assert(ids[profile.fence] and ids[profile.block])
assert((ids[profile.apu.fence]==true)==expected and (ids[profile.apu.block]==true)==expected)
local dmc=os.getenv("EMUCAP_EXPECT_DMC_IRQ")=="1"
assert((ids[profile.dmc.fence]==true)==dmc and (ids[profile.dmc.block]==true)==dmc)
assert(cap.revision==(dmc and "db45952077e2d569b8d67256919a1c29ddb7e653c9fcbd71af346017b4bd5637" or expected and "67f3982428d7e926fca2c4351560c2521004aa20c37a82cc8df51e0a07df8cff"
  or "d55d8ae8825d7c760818d313f9529c71ca71c04638ec76cb4cd1debb8654116e"))
emu.stop(0)
