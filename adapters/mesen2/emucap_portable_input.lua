-- Port decoding and CPU identity follow the pinned native MMIO read paths.
local profiles = {
  nes = {
    cpu = "nes_rp2a03_dispatch", cpu_type = "nes",
    joint = "nes_controller_latch_with_cpu", joint_digest = "7a6b0b410de5e03b282ade3d16caf1a12af51e5313136285c4255f1ecb3176c8",
    fence = "nes_controller_latch_fence", fence_digest = "345ad2372c8bdcd1efb9c0f15cf327615a8b48a8d6061ac03ecfc4a0d88d6048",
    revision = "8461fce647bc7b99c5642ed1bbf37cf197893410fcb5b84b79017e85744f4c94",
    valid = function(selector) return selector == 0x4016 end,
  },
  gb = {
    cpu = "gb_sm83_dispatch", cpu_type = "gameboy",
    joint = "gb_p1_read_with_cpu", joint_digest = "afbd6415c44c89fd0098daac7a197e3b316757e598f8debe5116cbfd8ce716d5",
    fence = "gb_p1_read_fence", fence_digest = "54a23123f1b19ddca76d30df04844e095d66b1745fe22990a79eaf78fc45a103",
    revision = "8ba2124596a26cdbcc62a3b836cbea4b8dd19c24adc9a28d133c58c2356a31d9",
    valid = function(selector, word) return selector == (0xff00 | (word & 0x30)) end,
  },
  gba = {
    cpu = "gba_arm7tdmi_dispatch", cpu_type = "gba",
    joint = "gba_keyinput_read_with_cpu", joint_digest = "285ba70ae1ee5af71ad9645bd5eb86cdc6f160e446a2a9715b7ae59356af6209",
    fence = "gba_keyinput_read_fence", fence_digest = "323f8365cdaf50a97f21477b937d4c99de43d2603d26ade7993e9d1e4e4a26ca",
    revision = "f5bd0557434917056c3d4642f23b80438deb56da331a8ae4d5a1775a4abd1627",
    valid = function(selector, word) return selector == 0x130 or selector == 0x131 end,
  },
  gg = {
    cpu = "sms_z80_dispatch", cpu_type = "sms",
    joint = "gg_controller_read_with_cpu", joint_digest = "edb589666ac2286dce9678fc4ce20e0f43091b51424ad3a87f590b79b0f54bfe",
    fence = "gg_controller_read_fence", fence_digest = "2a2c3820049d66cc9590b6811e8d2d0ce9b2d26794391518b6fbaddb2f936c41",
    revision = "4538f348e739c573581f970a3a38a2f5e0946053059172f6634d9ba166fd76ca",
    valid = function(selector, word) return selector == 0 or selector == 0xc0 or selector == 0xdc end,
  },
  sms = {
    cpu = "sms_z80_dispatch", cpu_type = "sms",
    joint = "sms_controller_read_with_cpu", joint_digest = "b1edb4d1631ef25e5569cae826d2c6b28ac39e80322ac3c8436b65ef148f48bd",
    fence = "sms_controller_read_fence", fence_digest = "62fc6e43a82c94f49e08d76a218044e5d8f507267bd978f466c8cfc79b111338",
    revision = "2e58349fa90286240c5c9dcdc2d43ab6662f5d28e6bff484d9744513a103b010",
    valid = function(selector, word) return selector <= 0xff and (selector & 0xc1) == 0xc0 end,
  },
}
local M = {profiles=profiles, classes={}}
for _, profile in pairs(profiles) do
  M.classes[profile.joint] = profile
  M.classes[profile.fence] = profile
end

function M.for_console(system, api)
  if system == "gamegear" then
    -- SmsConsole chooses its hardware model from the loaded VirtualFile extension.
    local name = api.getRomInfo().name
    system = name and name:lower():match("%.([^.]+)$")
    if system ~= "sms" and system ~= "gg" then return end
  end
  return profiles[system]
end
return M
