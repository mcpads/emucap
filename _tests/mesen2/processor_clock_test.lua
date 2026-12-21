local dir = os.getenv("EMUCAP_ADAPTER_DIR") or "adapters/mesen2"
local Clock = dofile(dir .. "/emucap_processor_clock.lua")
local Mapping = dofile(dir .. "/emucap_execution_mapping.lua")
local null = {}
local count, epoch = (1 << 53) + 1, 91
local api = {
  cpuType = {gba=4}, memType = {gbaMemory=4, gbaPrgRom=11, gbaIntWorkRam=12},
  getCpuCycleCount = function(cpu) assert(cpu == 4); return count end,
  getControlState = function() return {generation=2, instructionBoundaries=88} end,
  getMasterClock = function() return count end,
  getProcessorClockEpoch = function() return epoch end,
}
local sys = {cpu_type = "gba", cpu_target = {id="arm7"}}
local clock = assert(Clock.new(api, sys, "test", 256, null))
local st = {["cpu.r15"]=0x08000008, ["cpu.pipeline.execute.address"]=0x08000000}
local observed = clock.at_safe_halt(st)
assert(observed.pc == 0x08000000 and observed.clock.value == 9007199254740993)
assert(observed.master_clock == observed.clock.value and observed.clock_epoch == epoch)
count, epoch = -1, epoch + 1
local invalid = clock.observe(0, "cpu_callback")
assert(not invalid.clock.valid and invalid.clock.value == null and invalid.master_clock == null)
assert(invalid.clock_epoch ~= observed.clock_epoch)
assert(Clock.new(api, sys, "", 256, null) == nil)
api.getProcessorClockEpoch = nil
assert(Clock.new(api, sys, "test", 256, null) == nil)

local mapped
api.convertAddress = function(addr, mt, cpu)
  assert(addr == 0x08000000 and mt == 4 and cpu == 4)
  return mapped
end
local translator = Mapping.new(api)
local target = {id="arm7", memory_type="gbaMemory", native=4}
local function resolve()
  return translator.resolve(target, 0x08000000)
end
assert(resolve().status == "unmapped")
mapped = {address=0, memType=11}
assert(resolve().offset == 0 and resolve().memory_type == "gbaPrgRom")
mapped = {address=23, memType=12}
assert(resolve().offset == 23 and resolve().memory_type == "gbaIntWorkRam")
mapped = {address=0, memType=999}
assert(resolve().status == "unavailable")
api.convertAddress = function() error("native range check") end
assert(resolve().status == "unavailable")
print("Mesen clock width, GBA pipeline PC, epoch and physical mapping passed")
