-- A pipeline service snapshots the writer of each physical byte. A later store
-- can replace RAM while the CPU still holds the earlier instruction.
local M = {}
function M.resolve(open, close, as_array)
  assert(open.epoch==close.epoch and open.offset==close.offset, "GBA EWRAM observation epoch changed")
  assert(close.count==#close.rows and open.count==0, "incomplete native GBA EWRAM interval")
  local memory,services,executions={},{},{}
  local cpu,dma,reads,total=0,0,0,0
  local tick=open.tick
  for i,r in ipairs(close.rows) do
    local w=r.width
    local lane=r.address & 3
    assert(r.index==i and r.tick>=tick and r.tick<=close.tick, "invalid GBA EWRAM event order")
    assert(r.address>>24==2 and (r.address & 0x3fffc)==open.offset and (w==1 or w==2 or w==4)
      and (r.address & (w-1))==0, "invalid GBA EWRAM physical span")
    tick=r.tick
    if r.kind<2 then
      local writer={index=i,tick=tick,address=r.address,value=r.value,width=w}
      if r.kind==0 then
        cpu=cpu+1
        writer.actor="cpu_other"
        if r.owner_width~=0 then
          writer.actor="cpu_instruction"
          writer.dispatch={ordinal=r.ordinal,pc=r.owner_pc,opcode=r.owner_opcode,width=r.owner_width}
        end
      else
        dma=dma+1
        assert(r.channel<=3 and r.source_tick<=tick,"invalid GBA DMA source")
        writer.actor="dma"
        writer.channel=r.channel
        writer.source_tick=r.source_tick
        writer.source_kind=r.source==0xffffffff and "retained_latch" or "memory_read"
        if r.source~=0xffffffff then writer.source=r.source end
      end
      for j=0,w-1 do memory[lane+j]={value=(r.value>>(8*j))&255,writer=writer} end
    elseif r.kind==2 then
      local bytes={}
      for j=0,w-1 do
        local b=(r.value>>(8*j))&255
        local last=memory[lane+j]
        assert(not last or last.value==b,"serviced EWRAM byte differs from last commit")
        bytes[j+1]={value=b,offset=open.offset+lane+j,writer=last and last.writer}
      end
      services[i]={index=i,tick=tick,address=r.address,width=w,opcode=r.value,bytes=as_array(bytes)}
      reads=reads+1
    else
      assert(r.kind==3 and r.ordinal>=open.ordinal and r.ordinal<close.ordinal,"invalid EWRAM dispatch")
      local s=services[r.service]
      assert(r.service==0 or (s and s.address==r.address and s.width==w and s.opcode==r.value),
        "EWRAM execute slot differs from serviced pipeline read")
      if s then services[r.service]=nil end
      total=total+1
      if total<=128 then executions[total]={ordinal=r.ordinal,tick=tick,address=r.address,width=w,opcode=r.value,
        service=s,fetched_before_interval=r.service==0} end
    end
  end
  return {opening=open,closing={epoch=close.epoch,count=close.count,ordinal=close.ordinal,tick=close.tick},
    cpu_writes=cpu,dma_writes=dma,services=reads,execution_count=total,omitted=math.max(0,total-128),executions=as_array(executions)}
end
return M
