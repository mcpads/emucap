-- The RP2A03 has no opcode prefetch queue. Only the selected physical byte is traced.
local M = {}

function M.resolve(open, close, as_array)
  assert(open.count == 0 and close.count == #close.rows and open.epoch == close.epoch
      and open.offset == close.offset, "NES WRAM counters or epoch differ")
  local last, matches, writes, known = nil, {}, 0, 0
  local previous_tick = open.tick
  for i, row in ipairs(close.rows) do
    assert(row.address < 0x2000 and (row.address & 0x7ff) == open.offset
        and row.tick >= previous_tick and row.tick <= close.tick, "NES WRAM coordinates differ")
    previous_tick = row.tick
    if row.kind == 0 then
      assert(row.pc == row.address and row.opcode == row.value and row.ordinal >= open.cpu
          and row.ordinal < close.cpu, "NES WRAM opcode identity differs")
      if last then
        assert(last.value == row.value, "NES WRAM fetch differs from committed byte")
        known = known + 1
      end
      matches[#matches + 1] = {fetch=row,last_write=last}
    else
      assert(row.kind == 1 or row.kind == 2, "unexpected NES WRAM write source")
      last = {index=i,tick=row.tick,address=row.address,value=row.value,
          actor=row.kind == 1 and "cpu_instruction" or "cpu_other"}
      if row.kind == 1 then
        last.dispatch = {pc=row.pc,opcode=row.opcode,ordinal=row.ordinal}
      end
      writes = writes + 1
    end
  end
  return {matches=as_array(matches),known=known,unknown=#matches-known,writes=writes,
      offset=open.offset,epoch=open.epoch,opening_tick=open.tick,closing_tick=close.tick,
      opening_cpu=open.cpu,closing_cpu=close.cpu,observed=close.count}
end

return M
