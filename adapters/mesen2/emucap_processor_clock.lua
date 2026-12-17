-- The CPU callback and the safe main-CPU halt both run synchronously on the
-- emulation thread. The caller supplies the PC from that exact boundary.
local M = {}
local domains = {
  snes = "snes.65816_cycle",
  spc = "snes.spc700_cycle",
  nes = "nes.rp2a03_cycle",
  gameboy = "gb.sm83_cycle",
  gba = "gba.arm7_cycle",
  sms = "sms.z80_cycle",
}

function M.new(api, sys, launch_id, event_capacity, null)
  local domain = domains[sys.cpu_type]
  if not domain or not launch_id or launch_id == "" or
      type(api.getProcessorClockEpoch) ~= "function" or type(api.getCpuCycleCount) ~= "function"
      or type(api.getMasterClock) ~= "function" or type(api.getControlState) ~= "function" then
    return nil
  end
  local target_domains = {[sys.cpu_target.id] = domain}
  for _, target in ipairs(sys.auxiliary_cpu_targets or {}) do
    if target.native ~= nil then target_domains[target.id] = domains[target.cpu_type] end
  end
  local self = {capability = {
    domain = domain, unit = "native_cpu_cycle", model = "mesen",
    epoch = "host_reset_deserialize_console_replacement", cpu = sys.cpu_target.id,
    bulk = "nonpausing_exec_breakpoints", event_capacity = event_capacity,
    overflow = "reported_dropped", master_clock_domain = sys.cpu_type == "snes" and "snes_master_clock" or domain,
    cpu_domains = target_domains,
  }}
  function self.observe(pc, boundary, target, control)
    target = target or sys.cpu_target
    local target_domain = target_domains[target.id]
    if not target_domain then return nil end
    local cpu = target.native or api.cpuType[sys.cpu_type]
    control = control or api.getControlState(cpu)
    local count = api.getCpuCycleCount(cpu)
    local master = api.getMasterClock()
    local epoch = api.getProcessorClockEpoch()
    local valid = math.type(count) == "integer" and count >= 0
    assert(math.type(epoch) == "integer" and epoch >= 0, "invalid native processor clock epoch")
    assert(math.type(pc) == "integer" and pc >= 0, "invalid instruction boundary PC")
    return {
      runtime_generation = launch_id, clock_epoch = epoch, cpu = target.id,
      boundary = boundary, pc = pc, debugger_generation = control.generation,
      instruction_ordinal = control.instructionBoundaries,
      master_clock = math.type(master) == "integer" and master >= 0 and master or null,
      clock = {
        domain = target_domain, unit = self.capability.unit, value = valid and count or null, valid = valid,
      },
    }
  end
  function self.at_safe_halt(st)
    local pc = st["cpu.pc"]
    if sys.cpu_type == "gba" then pc = st["cpu.pipeline.execute.address"] end
    if sys.cpu_type == "snes" then pc = (st["cpu.k"] << 16) | pc end
    return self.observe(pc, "instruction_halt")
  end
  return self
end

return M
