-- Serviced primary Z80 M1 reads with the byte pointer chosen by the mapper.
local joint = require("emucap_snes_joint")
local M = {block="sms_cartridge_fetch_block",fence="sms_cartridge_fetch_fence",revisions={
  ["318ca65dc2564066ba71e36ad3bc4e5b667819f0419f0dac9d287122e63a1292"]="00c05ff5ebcb47c2a298d33759b72aedfb7c519f29e694d27516f819499ccdb7",
  ["4ab936d95af569b539c4096675775b6df7231e6efbce2093ab48487dc4db8fc2"]="2efe464901e2360013679ed1156eb06980079d3be57547bc7739083a077ca338",
  ["3defce5b785eaa0889a0f3889c209e38f6987866b794098d5bce0cbffc837662"]="42d304f7f8a4cd0beb3a02aa4c1362f3527273d50895f7fe133c9b79abce1a67",
  ["ec5e3a6e426e383997809f8aa7cdb81fd11522f73ae7622b03c60e1389eed71d"]="e007106e0600a5e978545f67fd26f707e7c14aa7426346b7d88a120d41142642",
}}
local clock = "mesen.sms_m1_order"
local function n(path,max) return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff} end
local function sha(path) return {path=path,kind="sha256"} end
M.contracts = {
  [M.block]={digest="53bbc1b69245df7e04787e73a38a40b8249d656fccb7d75506ceb19b1dfb8ffe",clock=clock,payload_fields={
    n("ordinal"),n("rows",256),{path="data",kind="bytes",min=32,max=8192}}},
  [M.fence]={digest="4f1a717eaa1bdbb37e27225f4e63e450c91d9f90d2e3fb2a0c92443495797f5e",clock=clock,payload_fields={
    n("count"),n("tick"),n("master"),n("epoch"),n("mapper",2),n("model",1),n("prg_base",512),
    n("prg_bytes",4194304),n("image_bytes",16777216),sha("image_sha256"),{path="closing",kind="boolean"},sha("rows_sha256")}}
}
local function position(n) return n.count end
function M.frame(...) return joint.buffered_frame(M,32,position,...) end
local P = {block="sms_program_read_block",fence="sms_program_read_fence",revisions={
  ["00c05ff5ebcb47c2a298d33759b72aedfb7c519f29e694d27516f819499ccdb7"]="c078e714a4fe865ae8e00c43f35c0a3c497fe68d8f3aaa7c5f2acb052c09df2a",
  ["2efe464901e2360013679ed1156eb06980079d3be57547bc7739083a077ca338"]="ef74b9bf2b96506a18771bafa142b75af34470e47611050e049a5245a20aa2b4",
  ["42d304f7f8a4cd0beb3a02aa4c1362f3527273d50895f7fe133c9b79abce1a67"]="e0cb2567e5549d6eb747c1d4dd66287a224e383416edc70cf3365949b9e4b8ff",
  ["e007106e0600a5e978545f67fd26f707e7c14aa7426346b7d88a120d41142642"]="26bdb9996f910747c9601b5fc84a832fa37726f5ff2ed837984fc029c00c0c72",
}}
local clock = "mesen.sms_program_read_order"
P.contracts = {
  [P.block]={digest="afdf63eb8b7f5848d3982228a2639a8cd097b2c213987dc7f8954bd72ce01bbe",clock=clock,payload_fields={
    n("ordinal"),n("rows",256),{path="data",kind="bytes",min=40,max=10240}}},
  [P.fence]={digest="3b2d77fabdf087426bfbe51fade1439bf1a80cdeb063852af3d20f1739ba71d4",clock=clock,payload_fields={
    n("count"),n("opcodes"),n("tick"),n("master"),n("epoch"),n("mapper",2),n("model",1),n("prg_base",512),
    n("prg_bytes",4194304),n("image_bytes",16777216),sha("image_sha256"),{path="closing",kind="boolean"},sha("rows_sha256")}}
}
local function position(n) return n.count end
function P.frame(...) return joint.buffered_frame(P,40,position,...) end
M.program = P
return M
