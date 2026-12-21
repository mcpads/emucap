-- Serviced RP2A03 bus fetches with the byte pointer chosen by the mapper.
local joint = require("emucap_snes_joint")
local M = {block="nes_cartridge_fetch_block",fence="nes_cartridge_fetch_fence",revisions={
  ["db45952077e2d569b8d67256919a1c29ddb7e653c9fcbd71af346017b4bd5637"]="a1f40bdd24eb433db758d9bf39ab6e7b3e4a58e3f8682283364a608f6eb8d74f",
  ["9c2d372e76edb3585a1d9b2c0b3d3717d670774b8aa3a6673c6b89d8fbb77a3b"]="735f9004a60d6289659a325a7bccb02acfd973e3104b0c3b920eb405f2e791b0",
  ["0c0265cc90a228187b1486e718fb5b4a140256aa99ed9f112031bfd5d14d0744"]="e0f93d797bfb008df5d1fc58a078c2ab58a61114fd51cf011be00ea99a388d4d",
  ["81c572691cb078a9aaf2455dc979df94c84a44ba00edbb6e92c5fa997c3e7e64"]="b302c1068b9bd3653363fa523f2b555828cec266aefcc372bbb15c3313b44440",
}}
local clock = "mesen.nes_opcode_read_order"
local function n(path,max) return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff} end
local function sha(path) return {path=path,kind="sha256"} end
M.contracts = {
  [M.block]={digest="1b9d7c30800cded3d16a9b2ad8d4cc43fa184efeb98089dc4fb465d2567c6da1",clock=clock,payload_fields={
    n("ordinal"),n("rows",256),{path="data",kind="bytes",min=32,max=8192}}},
  [M.fence]={digest="45382d894587d8d99dc8eaf76403b757a9fde01849fc9e6f2481cbde29464095",clock=clock,payload_fields={
    n("count"),n("tick"),n("master"),n("epoch"),n("mapper",2),n("submapper",15),n("prg_base",528),
    n("prg_bytes",4194304),n("image_bytes",16777216),sha("image_sha256"),{path="closing",kind="boolean"},sha("rows_sha256")}}
}
local function position(n) return n.count end
function M.frame(...) return joint.buffered_frame(M,32,position,...) end
local P = {block="nes_program_read_block",fence="nes_program_read_fence",revisions={
  ["a1f40bdd24eb433db758d9bf39ab6e7b3e4a58e3f8682283364a608f6eb8d74f"]="737620a9070aad560dc241122f20b341527dbeeb3d28015824987897d3abaf48",
  ["735f9004a60d6289659a325a7bccb02acfd973e3104b0c3b920eb405f2e791b0"]="497c3363f1965852bb30080eed765cb8d82941702a0e0e690e95c4382c44f344",
  ["e0f93d797bfb008df5d1fc58a078c2ab58a61114fd51cf011be00ea99a388d4d"]="2fa37443683119be7ac252719e8224e0b5c374217b0abcafab1dcc3f0295bc72",
  ["b302c1068b9bd3653363fa523f2b555828cec266aefcc372bbb15c3313b44440"]="ea05525b28395f9623f2e42bd691f196416969ea65b6d4276a072a26b3c30d09",
}}
local clock = "mesen.nes_program_read_order"
P.contracts = {
  [P.block]={digest="faa95b58ccfe1639bc14b7c2db655bca4fcefe332a27ab0ff020cf35122a01b3",clock=clock,payload_fields={
    n("ordinal"),n("rows",256),{path="data",kind="bytes",min=40,max=10240}}},
  [P.fence]={digest="8abfd451e3824f1419d83e2ca094fb2ce9b04346fa442631f0e3f3656708aa9c",clock=clock,payload_fields={
    n("count"),n("opcodes"),n("tick"),n("master"),n("epoch"),n("mapper",2),n("submapper",15),n("prg_base",528),
    n("prg_bytes",4194304),n("image_bytes",16777216),sha("image_sha256"),{path="closing",kind="boolean"},sha("rows_sha256")}}
}
local function position(n) return n.count end
function P.frame(...) return joint.buffered_frame(P,40,position,...) end
M.program = P
return M
