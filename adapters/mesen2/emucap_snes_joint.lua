-- Every lane and mailbox end shares an observation sequence; CPU clock rates remain separate.
local M = {block="snes_joint_bus_block", fence="snes_joint_bus_fence"}
M.revisions = {
  ["206b5e5cf4eef8312d693c00a0fb5b03ebc53009b9e679aab07204706d249695"]="174f28e29c5dc9190ba5e31ba971cd01011d3eb5f3f338280ed04fa2d71f90cc",
  ["f6ac50116f4ba27daffd3b0a9abf828228bf2fa06714bb1efe9fc109ba6e54a7"]="7140a8c480fbecd1dab1ab57c2c32e7ddf9bad3c34af0ad6861c261939652c5d",
  ["c65d0db00a66037c59208f460b510ffda0444ed14b409c9b600cc1d26667c128"]="0c644303d63c7d1f65085fdbfa724b75de65041ffd57521bdbb05361750207e4",
  ["7f63c71acbd4558e53a8a3a1a767d8da1e10f0bc60bb87be207fd1dc9eadbe7b"]="3a811a937e16024a3902a5bca3187fe637bd946af56a84149974fab6005e3332",
}
local function integer(path, max)
  return {path=path, kind="integer", min=0, max=max or 0x1fffffffffffff}
end
local function hex(bytes)
  return (bytes:gsub(".", M.hex))
end
M.hex = {}
for n=0,255 do M.hex[string.char(n)] = string.format("%02x", n) end
M.contracts = {
  [M.block]={digest="615aede81e9ddd1fe844339fa747de0c6d7aca7205a327f5b1483c5b6f54c2cf", clock="mesen.snes_bus_order",
    payload_fields={integer("ordinal"), integer("rows",256), {path="data",kind="bytes", min=52,max=13312}}},
  [M.fence]={digest="200f4b49283063a14296f136182241bc31b1a60f11f7f3095a2384cc1cb04e94", clock="mesen.snes_bus_order",
    payload_fields={integer("cpu"),integer("spc"),integer("ports"),integer("master"),
      integer("spc_cycle"),integer("epoch"),{path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"}}},
}
local function position(n)
  return n.cpu + n.spc + n.ports
end
function M.buffered_frame(profile, size, position, state, frame, endpoint, closing, write, finish)
  local native = profile.interval(closing and 1 or 0, 100000)
  local bytes = native.rows
  native.rows = nil
  local pixels = native.pixels
  native.pixels = nil
  if profile.output then
    local function valid_size(n)
      return math.type(n) == "integer" and n >= 0 and n <= 5242880 and closing == (n > 0)
    end
    if type(pixels) ~= "string" or not valid_size(native.pixel_bytes)
        or (profile.display_writers and not valid_size(native.display_bytes))
        or #pixels ~= native.pixel_bytes + (profile.display_writers and native.display_bytes or 0) then
      return finish(state,"failed","adapter_error","lossy",endpoint,"invalid_pixel_buffer")
    end
  end
  local count = position(native)
  if closing then
    local n = count - state.joint_start
    if native.epoch ~= state.joint_epoch or n < 0 then
      return finish(state,"failed","adapter_error","unverifiable",endpoint,"joint_epoch_changed")
    end
    if #bytes ~= n * size then
      return finish(state,"failed","adapter_error","lossy",endpoint,"joint_native_buffer_overflow")
    end
    for offset=0,n-1,256 do
      local rows = math.min(256,n-offset)
      local effect = write(state,profile.block,frame,state.joint_start+offset,endpoint,
        {ordinal=state.joint_start+offset,rows=rows,data=hex(bytes:sub(1+offset*size,(offset+rows)*size))})
      if effect then return effect end
    end
    if profile.output then
      for i=1,#pixels,8192 do
        local effect = write(state,profile.output,frame,count,endpoint,{offset=i-1,data=hex(pixels:sub(i,i+8191))})
        if effect then return effect end
      end
    end
  else
    state.joint_start, state.joint_epoch = count, native.epoch
  end
  native.closing = closing
  native.rows_sha256 = native.native_sha256 or require("emucap_front_auth").sha256_hex(bytes)
  native.native_sha256 = nil
  return write(state,profile.fence,frame,count,endpoint,native)
end
function M.frame(...)
  return M.buffered_frame(M,52,position,...)
end
return M
