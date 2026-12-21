local M={block="nes_rp2a03_irq_block",fence="nes_rp2a03_irq_fence",width=46,error_prefix="nes_irq",revisions={
-- NES_CAPS
  ["8461fce647bc7b99c5642ed1bbf37cf197893410fcb5b84b79017e85744f4c94"]="4497145337d8f8242026f0bbb90575154df780e67f7824dd97055e258d96cc6e",
  ["154f03add300124c352aa5d17ad050a5c2acb8e52064683489c363b584c8d070"]="d55d8ae8825d7c760818d313f9529c71ca71c04638ec76cb4cd1debb8654116e",
}}
local function number(path,max)
  return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff}
end
M.contracts={
  [M.block]={digest="931c173d0dbfeb65f9b30b85f135282b1822e51337658dac8037b213f17a79ad",clock="mesen_main_cycle",
    payload_fields={number("ordinal"),number("rows",256),{path="data",kind="bytes",min=46,max=11776}}},
  [M.fence]={digest="472bad402386a0cebbb2360144c8bd78083b04c0de946bf9f891b885f3d24f3f",clock="mesen_main_cycle",
    payload_fields={number("count"),number("fetches"),number("master"),number("epoch"),{path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"}}}
}
M.apu={block="nes_apu_frame_irq_block",fence="nes_apu_frame_irq_fence",width=46,error_prefix="nes_apu_irq",revisions={
  ["4497145337d8f8242026f0bbb90575154df780e67f7824dd97055e258d96cc6e"]="5ba1a515aa305f28a19ec8a680fb19bc9e5dbcebd9222eaed77f8e51e4b1ec78",
  ["d55d8ae8825d7c760818d313f9529c71ca71c04638ec76cb4cd1debb8654116e"]="67f3982428d7e926fca2c4351560c2521004aa20c37a82cc8df51e0a07df8cff",
}}
M.contracts[M.apu.block]={digest="e828804590e01c3a42d3fb607636685b4cf7f1767f808c650f587a43e4e4b9aa",clock="mesen_main_cycle",payload_fields=M.contracts[M.block].payload_fields}
M.contracts[M.apu.fence]={digest="adc0fd893d15bf620eeb4e7b09cb9cf8a288c1ebab070c3458a2adc060cdeb1e",clock="mesen_main_cycle",payload_fields=M.contracts[M.fence].payload_fields}
M.dmc={block="nes_dmc_irq_block",fence="nes_dmc_irq_fence",width=51,error_prefix="nes_dmc_irq",revisions={
  ["5ba1a515aa305f28a19ec8a680fb19bc9e5dbcebd9222eaed77f8e51e4b1ec78"]="0c0265cc90a228187b1486e718fb5b4a140256aa99ed9f112031bfd5d14d0744",
  ["67f3982428d7e926fca2c4351560c2521004aa20c37a82cc8df51e0a07df8cff"]="db45952077e2d569b8d67256919a1c29ddb7e653c9fcbd71af346017b4bd5637",
}}
M.contracts[M.dmc.block]={digest="6ebcb75e95abe959d3dd1de194d7884a977c4f442a16f789bcfa408badb31565",clock="mesen_main_cycle",
  payload_fields={number("ordinal"),number("rows",256),{path="data",kind="bytes",min=51,max=13056}}}
M.contracts[M.dmc.fence]={digest="668e4234c5fbd750a4054c551a8e50c68b9890dce402275977d99784f4e8119d",clock="mesen_main_cycle",payload_fields=M.contracts[M.fence].payload_fields}
function M.selected(classes)
  for _,profile in ipairs({M,M.apu,M.dmc}) do
    if classes[profile.fence] or classes[profile.block] then return profile end
  end
end
local write_frame=require("emucap_irq_frame")
function M.frame(state,...)
  return write_frame(M.selected(state.selected),state,...)
end
return M
