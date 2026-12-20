pub(super) fn build_supported_systems_value() -> serde_json::Value {
    serde_json::json!([
        {
            "system": "snes",
            "adapter": "mesen2",
            "content": ["sfc", "smc"],
        },
        {
            "system": "gamegear",
            "aliases": ["gg", "game-gear", "sms", "master-system"],
            "adapter": "mesen2",
            "content": ["gg", "sms"],
        },
        {
            "system": "gb",
            "aliases": ["gameboy", "game-boy", "dmg"],
            "adapter": "mesen2",
            "content": ["gb"],
        },
        {
            "system": "gbc",
            "aliases": ["gbcolor", "gameboycolor", "game-boy-color", "cgb"],
            "adapter": "mesen2",
            "content": ["gbc"],
            "notes": "GB and GBC share the emucap-gb.lua entry (Mesen gameboy console / SM83 CPU)."
        },
        {
            "system": "gba",
            "aliases": ["gameboyadvance", "game-boy-advance", "agb"],
            "adapter": "mesen2",
            "content": ["gba"],
            "notes": "ARM7TDMI: disassembly and a frozen native best-effort call stack are supported together with memory, state, breakpoints, save/load, input, screenshot, and exact main-CPU instruction stepping."
        },
        {
            "system": "nes",
            "aliases": ["famicom", "fc", "nintendo"],
            "adapter": "mesen2",
            "content": ["nes"],
            "notes": "6502/2A03: disassemble/call_stack/break_on_reset supported; memory/state/BP/save/input/screenshot supported."
        },
        {
            "system": "n64",
            "aliases": ["nintendo64", "nintendo-64"],
            "adapter": "mupen64plus",
            "content": ["z64", "n64", "v64"],
            "notes": "The pinned Mupen64Plus pure-interpreter adapter keeps the Rice renderer in both modes; display controls window visibility. Both modes expose rendered-frame, input-poll, and R4300 instruction stepping together with input, PNG capture, native save/load, pause/resume/reset, R4300 state and memory, breakpoints, events, disassembly, and a bounded frozen best-effort call stack. RSP state is not exposed."
        },
        {
            "system": "msx",
            "aliases": ["msx2+", "msx2plus", "openmsx"],
            "adapter": "openmsx",
            "content": ["rom", "mx1", "mx2", "ri", "sg"],
            "notes": "Pinned openMSX 22.0 C-BIOS MSX2+ cartridge profile. It exposes Z80 exec/read/write breakpoints with atomic evidence and disassembly in addition to frame/instruction control, memory, state, input, and visible frozen screenshots. Generic .rom files require system=msx."
        },
        {
            "system": "msx1",
            "aliases": [],
            "adapter": "openmsx",
            "content": ["rom", "mx1", "mx2", "ri", "sg", "cas", "tsx", "wav"],
            "notes": "Pinned Philips VG 8020 real-firmware profile. Set EMUCAP_OPENMSX_FIRMWARE to an absolute firmware directory. Cartridge and cassette media are admitted; disk is not."
        },
        {
            "system": "msx2",
            "aliases": [],
            "adapter": "openmsx",
            "content": ["rom", "mx1", "mx2", "ri", "sg", "dsk", "cas", "tsx", "wav"],
            "notes": "Pinned Philips NMS 8250 real-firmware profile. Set EMUCAP_OPENMSX_FIRMWARE to an absolute firmware directory. Mutable media is mounted from an isolated working copy."
        },
        {
            "system": "msx2p",
            "aliases": [],
            "adapter": "openmsx",
            "content": ["rom", "mx1", "mx2", "ri", "sg", "dsk", "cas", "tsx", "wav"],
            "notes": "Pinned Panasonic FS-A1WSX real-firmware profile. It is not the legacy msx2+ alias. Set EMUCAP_OPENMSX_FIRMWARE to an absolute firmware directory."
        },
        {
            "system": "saturn",
            "aliases": ["ss"],
            "adapter": "mednafen",
            "content": ["cue", "chd"],
        },
        {
            "system": "psx",
            "aliases": ["ps1", "playstation"],
            "adapter": "mednafen",
            "content": ["cue", "bin", "chd", "iso"],
        },
        {
            "system": "pce",
            "aliases": ["pcengine", "pc-engine", "pce-cd"],
            "adapter": "mednafen",
            "content": ["cue", "pce", "chd"],
            "force_module": "pce"
        },
        {
            "system": "pcfx",
            "aliases": ["pc-fx"],
            "adapter": "mednafen",
            "content": ["cue", "ccd", "toc", "m3u"],
            "force_module": "pcfx",
            "required_firmware": ["pcfx.rom"],
            "notes": "Disc formats are ambiguous; pass system=pcfx explicitly. V810 call_stack is a best-effort trace-derived shadow stack."
        },
        {
            "system": "md",
            "aliases": ["genesis", "megadrive", "mega-drive"],
            "adapter": "mednafen",
            "content": ["md", "gen", "smd", "bin"],
            "force_module": "md",
            "notes": ".bin is only inferred as MD when a Mega Drive/Genesis header is present; otherwise pass system=md explicitly"
        },
        {
            "system": "wswan",
            "aliases": ["ws", "wsc", "wonderswan", "wonderswan-color", "wonderswancolor", "wonderswan_color"],
            "adapter": "mednafen",
            "content": ["ws", "wsc", "wsr"],
            "force_module": "wswan",
            "notes": "WonderSwan and WonderSwan Color share the Mednafen wswan module."
        },
        {
            "system": "ngp",
            "aliases": ["ngpc", "neo-geo-pocket", "neo-geo-pocket-color", "neogeo-pocket", "neogeo-pocket-color"],
            "adapter": "mednafen",
            "content": ["ngp", "ngpc", "ngc", "npc"],
            "force_module": "ngp",
            "notes": "Neo Geo Pocket and Pocket Color share the patched Mednafen ngp module. Its TLCS-900/H profile exposes side-effect-free RAM/ROM/BIOS views, RAM writes, exact instruction step, safe disassembly, and exec-only breakpoints. Sound-Z80 state, read/write breakpoints, trace, and call-stack classification are not exposed."
        },
        {
            "system": "pc98",
            "aliases": ["pc-98", "mame-pc98"],
            "adapter": "mame_pc98",
            "selectable_backends": ["mame", "np2kai"],
            "content": ["hdi", "hdm", "d88"],
            "notes": "MAME remains the default backend. Both backends expose the common PC-98 Control/Debug method set. Select pc98_backend=np2kai explicitly for validated HDI compatibility; launch_plan recommends it for consistent 256-byte-sector HDI geometry but never switches automatically.",
        },
        {
            "system": "neogeo_mvs",
            "aliases": ["neo-geo-mvs", "neogeo-mvs", "mvs"],
            "adapter": "mame_neogeo",
            "content": ["zip"],
            "required_firmware": ["neogeo.zip"],
            "notes": ".zip is not auto-inferred; pass system=neogeo_mvs explicitly. AES, CD, Pocket/Color, and Hyper Neo Geo 64 are separate targets and are not accepted as aliases."
        },
        {
            "system": "neogeo_aes",
            "aliases": ["neo-geo-aes", "neogeo-aes", "aes"],
            "adapter": "mame_neogeo",
            "content": ["zip"],
            "required_firmware": ["aes.zip"],
            "notes": ".zip is not auto-inferred; pass system=neogeo_aes explicitly. The ZIP stem must name an AES-compatible entry in the pinned MAME Neo Geo software list."
        },
        {
            "system": "neogeo_cd",
            "aliases": ["neo-geo-cd", "neogeo-cd", "ngcd"],
            "adapter": "mame_neogeo",
            "content": ["cue"],
            "required_firmware": ["neocdz.zip"],
            "notes": "CUE is ambiguous; pass system=neogeo_cd explicitly. The content identity covers the CUE and every referenced file. Native save/load is not advertised."
        },
        {
            "system": "dc",
            "aliases": ["dreamcast", "flycast"],
            "adapter": "flycast",
            "content": ["gdi", "cdi", "chd", "cue"],
        },
        {
            "system": "nds",
            "aliases": ["ds", "nintendo-ds", "desmume"],
            "adapter": "desmume_nds",
            "content": ["nds"],
            "notes": "The shared ARM9/ARM7 scheduler supports exact VBlank-start frame stepping as well as routed instruction stepping. Frozen best-effort call stacks use PC/LR and the APCS r11 chain for the selected CPU."
        },
        {
            "system": "psp",
            "aliases": ["ppsspp", "playstation-portable"],
            "adapter": "ppsspp",
            "content": ["iso", "cso", "pbp"],
            "notes": ".iso is shared with Saturn/PSX/PCE/MD/Dreamcast — a PSP GAME ISO9660 header disambiguates automatically; otherwise pass system=psp explicitly. The pinned fork exposes exact emulated VBlank-start frame stepping and PPSSPP's frozen native best-effort MIPS stack walk."
        },
        {
            "system": "ps2",
            "aliases": ["pcsx2", "playstation2", "playstation-2"],
            "adapter": "pcsx2",
            "content": ["iso"],
            "required_environment": ["EMUCAP_PCSX2_BIOS"],
            "notes": "An ISO9660 SYSTEM.CNF BOOT2 entry is inferred automatically. The pinned PCSX2 fork and Rust bridge are required."
        },
        {
            "system": "gamecube",
            "aliases": ["gc", "ngc", "game-cube"],
            "adapter": "dolphin",
            "content": ["gcm", "iso", "rvz", "gcz"],
            "notes": ".gcm and the GameCube disc magic are inferred automatically; shared container extensions require system=gamecube."
        },
        {
            "system": "wii",
            "aliases": ["nintendo-wii"],
            "adapter": "dolphin",
            "content": ["wbfs", "iso", "rvz", "wia", "gcz"],
            "notes": ".wbfs and the Wii disc magic are inferred automatically; shared container extensions require system=wii."
        },
        {
            "system": "xbox",
            "aliases": ["original-xbox", "ogxbox"],
            "adapter": "xemu",
            "content": ["xiso", "iso"],
            "required_firmware": ["mcpx_1.0.bin", "Complex_4627.bin", "xbox_hdd.qcow2"],
            "notes": ".xiso is inferred automatically. Shared .iso content requires system=xbox. Managed launch uses the pinned xemu fork and generation-isolated machine storage. Frozen save/load binds VM/HDD, EEPROM, exact current disc, host build, and controller topology and remains valid only within that launch generation. Loose XBE and later Xbox platforms are not accepted."
        }
    ])
}
