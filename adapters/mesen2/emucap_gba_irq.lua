-- Hardware IRQ acceptance and executed IRQ SPSR restores in the native GBA CPU.
local M = {
  block="gba_arm7tdmi_irq_block", fence="gba_arm7tdmi_irq_fence",
  width=65, error_prefix="gba_irq", revisions={
    ["4340ed2916f8474a60e5037de7c8acf82083d83cece2077423ee187f4798f87b"]="41d8c2732d15c28489dfe6802a4733fba85d5e4bdfd1c151edd124d4b61e1fee",
    ["f5bd0557434917056c3d4642f23b80438deb56da331a8ae4d5a1775a4abd1627"]="1af0286809b80c4891a75de5b2d891dc8429c08b592a4a899ccc4bfac3959919",
    ["14cb886c39f75f63064a28c2216b6cd1ced2cf23f8305e20082d697f739140ed"]="ceda90b5a2f191c4224e97c6a7f3abd81a8f2dbefe8a5947ead54d581b20c10d",
  },
}
local function number(path,max)
  return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff}
end
M.contracts={
  [M.block]={digest="005898a638ca849a44c525e9b05312d181b42c90a984a170e9f08fcd4bb4d353", clock="gba.irq_master",
    payload_fields={number("ordinal"),number("rows",256),{path="data",kind="bytes",min=65,max=16640}}},
  [M.fence]={digest="e04b2d190a7134c568c36270dde13528b6b7411fc465dcaa23f238c8df9b2faf", clock="gba.irq_master",
    payload_fields={number("count"),number("fetches"),number("epoch"),
      {path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"}}},
}
local write_frame=require("emucap_irq_frame")
function M.frame(state,...)
  return write_frame(M,state,...)
end
return M
