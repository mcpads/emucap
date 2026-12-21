-- Native RAM rows are never inferred from dispatch callbacks or a final dump.
-- Keep the launch's other recording capabilities when this profile is absent.
local joint = require("emucap_snes_joint")
local M = {contracts = {}}
local advertised

local function number(path, max, min)
  return {path=path,kind="integer",min=min or 0,max=max or 0x1fffffffffffff}
end

local function profile(name, size, limit, block_hash, fence_hash, revisions)
  local p = {block=name.."_bus_block", fence=name.."_writer_fence", revisions=revisions}
  local clock = "mesen."..name.."_order"
  M.contracts[p.block] = {digest=block_hash, clock=clock, payload_fields={
    number("ordinal"), number("rows", 256, 1), {path="data", kind="bytes", min=size, max=size*256},
  }}
  local fields = {number("cpu"), number("writes")}
  local pipeline = name == "gba_ewram"
  if pipeline then fields[#fields+1] = number("services") end
  for _,key in ipairs({"master", "epoch", "host_write_generation"}) do
    fields[#fields+1] = number(key)
  end
  fields[#fields+1] = {path="closing", kind="boolean"}
  fields[#fields+1] = {path="rows_sha256", kind="sha256"}
  M.contracts[p.fence] = {digest=fence_hash, clock=clock, payload_fields=fields}

  local function position(fence)
    return fence.cpu + fence.writes + (pipeline and fence.services or 0)
  end
  function p.interval(action)
    local result = p.native(action, limit)
    if action ~= 2 and (type(result) ~= "table" or type(result.native_sha256) ~= "string") then
      p.native(2)
      error("missing native RAM writer digest")
    end
    return result
  end
  function p.frame(...)
    return joint.buffered_frame(p, size, position, ...)
  end
  return p
end

M.nes = profile("nes_wram", 32, 100000,
  "869a882c2b682d5ff21e22b002b372a0bb533552327af32c0775f7fa92442a7a",
  "8bf2cbafbbdbc14ea0340e4ab2605129d5835a998d72bee3c029432b22abbe67", {
    ["0c0265cc90a228187b1486e718fb5b4a140256aa99ed9f112031bfd5d14d0744"] =
      "57bb29bcf8a316ca4edad40c477878035a9421c035aefb147307f60ec1d447b6",
    ["2fa37443683119be7ac252719e8224e0b5c374217b0abcafab1dcc3f0295bc72"] =
      "82abc566d1ed07127eaf80e7c9e06c65c004d2cdabb7b228e683875ce17b1355",
    ["497c3363f1965852bb30080eed765cb8d82941702a0e0e690e95c4382c44f344"] =
      "6a45955e47497680370857af9ff482d3f387d20767c4bd707d7db974b43a87b7",
    ["4b64f7651cf47857d9f0567f6aa68eec74c157c5cc4f3e8c927bb7419634e356"] =
      "2d77936274c811851bbc773ddd30c5a7ef98e9ea482e8d6a1f77bc219d02600f",
    ["54b4a9054eba31cb7824a7cddd79ac46960a78b4c22afdbd4792f632dc44a05a"] =
      "363bee90c4a8da0994cdde58f015f45a959b83316ccb1beb87b083642d8e58b0",
    ["737620a9070aad560dc241122f20b341527dbeeb3d28015824987897d3abaf48"] =
      "615d77333d17485ee6989891109ebfafed29d50a269d314836f460ed0eadc200",
    ["db45952077e2d569b8d67256919a1c29ddb7e653c9fcbd71af346017b4bd5637"] =
      "e1ea23ef36c9d1010573ff949621b562de19b65d13c77d015d19beae1fe2cfd9",
    ["ea05525b28395f9623f2e42bd691f196416969ea65b6d4276a072a26b3c30d09"] =
      "d5a23d341796d090d56981d56abcdce191b077a238d60054f7ab1725b724ec90",
  })

M.gba = profile("gba_ewram", 48, 400000,
  "fd8196565109fcbc9a6dc855d0fdae2f0c0e2680a9c84a85d2d0188327f20115",
  "f041bcee85eb71804cf103d99d27c8f7e22f9dce345115f81ca28627cf1296ff", {
    ["1e992e5955ff9704a0e882a2c05fa45be4fd62bb575dc16c548b966366217000"] =
      "0f0e4f284a4729068dd9050468a3e415268f0bee2065798b2732a1d030160c44",
    ["41d8c2732d15c28489dfe6802a4733fba85d5e4bdfd1c151edd124d4b61e1fee"] =
      "5a64088b0d7d97bcbb26d2228d11e2ae2b328bdc3cca843d72e6c7b778597bb9",
    ["553968ba0bca9c1d8758047a38578c3a05e74995189c91feeb1a363bb7e58e34"] =
      "bc6ae39896d9ba1b1eeeff4c4cf73c47e1236029a9ad95c6765440d904a45fd1",
    ["ceda90b5a2f191c4224e97c6a7f3abd81a8f2dbefe8a5947ead54d581b20c10d"] =
      "cca03bac965d2803be2ae5ac8770ec0beb97c83b681d1916a73c506db99d48c2",
  })

function M.advertise(capability, system, as_array)
  advertised = nil
  local p = M[system]
  if not p or not p.native or not p.native(3) then return capability.revision end
  local revision = p.revisions[capability.revision]
  if not revision then return capability.revision end
  for _,id in ipairs({p.block, p.fence}) do
    local contract = M.contracts[id]
    local classes = capability.event_classes
    classes[#classes+1] = {id=id, contract_sha256=contract.digest, clock_domains=as_array({contract.clock}), exact=true}
  end
  advertised = p
  capability.revision = revision
  return revision
end

function M.selected(selected)
  if selected[M.gba.block] or selected[M.gba.fence] then return M.gba end
  if selected[M.nes.block] or selected[M.nes.fence] then return M.nes end
end

function M.valid(params, selected, count)
  local p = M.selected(selected)
  if not p then return true end
  return p == advertised and count == 4 and selected[p.block] and selected[p.fence]
    and selected.frame_boundary and selected.frame_completed
    and (params.origin == "launch_first_instruction" or params.origin == "next_frame_boundary")
    and (params.warmup_frames or 0) == 0 and not params.input_movie and not params.poll_replay
    and not params.initial_state and not params.save_start and not params.start_on and not params.stop_on
    and not (params.event_filters and #params.event_filters > 0)
end
return M
