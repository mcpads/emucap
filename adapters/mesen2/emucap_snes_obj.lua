-- Lossless transport for consecutive PPU reads at one callback coordinate.
-- The authenticated sink expands each run to the existing NDJSON before
-- publication. All producer limits and progress still count expanded records.
local M = {
  class = "snes_ppu_obj_consumption_read",
  format = "snes-obj-v1",
  max_events = 1000000,
  max_bytes = 320 * 1024 * 1024,
}

-- Qualified SNES capabilities, with/without native pad context and repeatability.
-- Older profiles retain their existing revision and ceilings.
M.revisions = {
  ["59a54fc2a350090a340d9a03ae109271fa361b0e71ce49e67ba48cc7b08c5310"] = "eac89988be23448bff4ed92feb5c016af2dacf429d9e27f1c7d89fe03eb6492f",
  ["1062b2ceb9afdafe4246812f125c7c7e046e43cc26bd961940ceba2c000d9311"] = "2cbc65c3473ea73c9abd4c300f9ee7e06c2d804c2a1f17e153abe77b39e4a3c7",
  ["32f8b78a92ffe54ec662e333b044de74f07089e259e3e8000231c8bce795a727"] = "b3e0448ed8a4f1737d993fbd2d31d3619b5707c4fbc0f600a74db544a6d1e63c",
  ["8d36362afef61bbda7a9f5ce9ae38099d0a54f0776d32297211a4e030c7f5673"] = "0f3a3097cd050b4c75b28830dde8d0aa3eca03678a9a31d119888d60b9392a3a",
}

function M.matches(run, frame, tick, p)
  return #run.rows < 256 and run.frame == frame and run.tick == tick
    and run.scanline == p.scanline and run.dot == p.dot and run.hclock == p.hclock
end

-- Same numeric key order as the ordinary JSON encoder. The Rust sink
-- independently counts expanded bytes before accepting any part of a run.
function M.payload(p)
  return string.format('{"address":%d,"dot":%d,"hclock":%d,"memory_kind":%d,"scanline":%d,"value":%d}',
    p.address, p.dot, p.hclock, p.memory_kind, p.scanline, p.value)
end

function M.append(state, frame, tick, p, bytes)
  local run = state.obj_run
  if not run then
    run = {frame=frame, tick=tick, scanline=p.scanline, dot=p.dot, hclock=p.hclock, rows={}, bytes=0}
    state.obj_run = run
  end
  run.rows[#run.rows + 1] = string.format("%d%04x%02x", p.memory_kind, p.address, p.value)
  run.bytes = run.bytes + bytes
  return #run.rows
end

function M.flush(state)
  local run = state.obj_run
  if not run then return true end
  state.obj_run = nil -- Never resend a partial run during terminal cleanup.
  local count = #run.rows
  local wire = string.format('["%s",%d,%d,%d,%d,%d,%d,%d,%d,"%s"]\n',
    M.format, state.events, run.frame, run.tick, run.scanline, run.dot, run.hclock,
    count, run.bytes, table.concat(run.rows))
  local ok, sent, err, partial = pcall(state.sink.write, wire)
  if not ok or (sent ~= true and sent ~= #wire) then
    if ok and (tonumber(partial) or tonumber(sent) or 0) > 0 then state.truncated = true end
    state.dropped = state.dropped + count
    state.class_dropped[M.class] = (state.class_dropped[M.class] or 0) + count
    return nil, "sink_write_failed: " .. tostring(ok and (err or "partial OBJ run") or sent)
  end
  state.events = state.events + count
  state.class_counts[M.class] = (state.class_counts[M.class] or 0) + count
  state.event_scope_end = math.max(state.event_scope_end, run.frame + 1)
  state.complete_bytes = state.complete_bytes + run.bytes
  state.physical_bytes = state.physical_bytes + run.bytes
  return true
end

return M
