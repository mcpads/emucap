local hex={}
for i=0,255 do hex[string.char(i)]=string.format("%02x",i) end
return function(profile,state,frame,endpoint,closing,write,finish)
  local width=profile.width or 38
  local prefix=profile.error_prefix or "gb_irq"
  local n=profile.interval(closing and 1 or 0,32768)
  local bytes,tick=n.rows,n.tick
  n.rows,n.tick=nil,nil
  if closing then
    local start=state.irq_start
    state.irq_start=nil
    if not start or n.epoch~=start.epoch or n.count<start.count or n.fetches<start.fetches or tick<start.tick then
      return finish(state,"failed","adapter_error","unverifiable",endpoint,prefix.."_boundary_changed")
    end
    local count=n.count-start.count
    if #bytes~=count*width then
      return finish(state,"failed","adapter_error","lossy",endpoint,prefix.."_buffer_overflow")
    end
    for i=0,count-1,256 do
      local rows=math.min(256,count-i)
      local raw=bytes:sub(i*width+1,(i+rows)*width)
      local cycle=string.unpack("<I8",raw,9)
      local effect=write(state,profile.block,frame,cycle,endpoint,{ordinal=start.count+i,rows=rows,data=raw:gsub(".",hex)})
      if effect then return effect end
    end
  else
    state.irq_start={count=n.count,epoch=n.epoch,tick=tick,fetches=n.fetches}
  end
  n.closing=closing
  n.rows_sha256=require("emucap_front_auth").sha256_hex(bytes)
  return write(state,profile.fence,frame,tick,endpoint,n)
end
