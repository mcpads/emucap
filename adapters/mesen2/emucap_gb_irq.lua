-- Independent CPU-owned phase and opcode-fetch counts with guest-cycle timestamps.
local M={block="gb_sm83_irq_block",fence="gb_sm83_irq_fence"}
local function number(path,max)
  return {path=path,kind="integer",min=0,max=max or 0x1fffffffffffff}
end
M.contracts={
  [M.block]={digest="6fdc69864d9343f8a30dd64c464c44560a5dc728b39cbcded9ee786e240d89ee",clock="mesen_main_cycle",
    payload_fields={number("ordinal"),number("rows",256),{path="data",kind="bytes",min=38,max=9728}}},
  [M.fence]={digest="edf59a6742b2c2572db41b711f07c951ce48ab5539fb4ffea95d72959bff51ec",clock="mesen_main_cycle",
    payload_fields={number("count"),number("fetches"),number("epoch"),{path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"}}}
}
M.source={block="gb_sm83_irq_source_block", fence="gb_sm83_irq_source_fence", revisions={
  ["096d9e9d39eb21038ad63608bf59056ad92bf34181e64c4dc5b72682baa079cb"]="9edba21405130338497de42628ceab0aacc7d5f3b820b1aec93c4654d72eccbe",
  ["ff99266d2a5923e66421125a93dc1cc5d1b8f000e9f70d32a419997438efe162"]="90801cd0666649be7cba1a4446680956b431b5e92a4003c5598f7eebc2042c84",
  ["91a1250f3033893968d5aa8e5a5c73af46f7cccbf56cfb086f2e6071359021e0"]="aed6213b52b3ca31f55083b036499826fd206e4a3cc431b4896aa5f1b4e01852",
}}
M.contracts[M.source.block]={digest="7eed2070c9ddd559f7180c653436b6a84b6650b65b3877869c4cef78692e6321",clock="mesen_main_cycle",payload_fields=M.contracts[M.block].payload_fields}
M.contracts[M.source.fence]={digest="5d0fcbad282bb12810481d0af2c66d90b3f1610fe01f530022584b540fc16d51",clock="mesen_main_cycle",
  payload_fields={number("count"),number("fetches"),number("epoch"),number("iflags",31),{path="closing",kind="boolean"},{path="rows_sha256",kind="sha256"}}}
M.revisions={
-- REVISIONS
  ["fb566609cd0971b25aad860da71de689d08d8df863dcca9c5bb06a014e421fa9"]="096d9e9d39eb21038ad63608bf59056ad92bf34181e64c4dc5b72682baa079cb",
  ["a14d298c8ca093339d8fcdba33c3c2cbb343ca84f7511bd974e1be62757d1c53"]="ff99266d2a5923e66421125a93dc1cc5d1b8f000e9f70d32a419997438efe162",
  ["5b6f439f2296d0f5fd0679e090020bf167248484d201b63073ec65b90decc703"]="91a1250f3033893968d5aa8e5a5c73af46f7cccbf56cfb086f2e6071359021e0",
}
M.write_frame=require("emucap_irq_frame")
function M.frame(state,...)
  return M.write_frame(state.selected[M.source.fence] and M.source or M,state,...)
end
return M
