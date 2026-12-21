proc trace {args} {machine_info emucap_z80_trace {*}$args}
proc armPsg {} {
    lassign [trace saved_position] frame ordinal tick epoch
    trace start_saved $frame 65536
    # Distinct held values make a replayed pin distinguishable from its source.
    debug write emucap_joystick_override 0 0x36
    debug write emucap_joystick_override 1 0x29
    set mode $::env(MODE)
    switch -- $mode {
        observe  {set args {3 observe}}
        replay   {set args {3 replay 62 45 91}}
        short    {set args {3 replay 62 45}}
        surplus  {set args {4 replay 62 45 91 1}}
        swapped  {set args {3 replay 126 45 91}}
        overflow {set args {2 observe}}
    }
    if {[trace psg_arm {*}$args] != 0 || ![catch {trace psg_arm {*}$args}]} {
        error "duplicate PSG ownership or nonzero restored cursor"
    }
    # Reading debugger I/O and PSG register views must not consume a guest sample.
    set views [debug list]
    set psgView "PSG regs"
    if {$psgView ni $views} {error "missing debugger PSG view: $views"}
    for {set i 0} {$i < 3} {incr i} {
        if {([debug read ioports 0xa2] & 63) != 0x36 || ([debug read $psgView 14] & 63) != 0x36} {
            error "debugger read consumed or applied a planned entry"
        }
    }
    debug probe set_bp emucap.vdp_frame_boundary {} {set ::pause on; after realtime 0.01 {check sealedPsg}}
    debug cont
    set ::pause off
}
proc sealedPsg {} {
    set mode $::env(MODE)
    if {$mode in {short swapped overflow}} {
        if {![catch {trace finish} reason] || ![catch {trace psg_part 0 1}]} {error "incomplete interval accepted"}
        set expected [expr {$mode eq "overflow" ? "record bound exceeded" : "PSG replay selector or count differs"}]
        if {[string first $expected $reason] < 0} {error "unexpected $mode failure: $reason"}
    } elseif {$mode eq "surplus"} {
        trace finish
        if {[trace psg_finish more] ne "0 3 1" || ![catch {trace psg_finish final}]} {
            error "replay surplus accepted as final"
        }
    } else {
        trace finish
        if {[trace psg_finish final] ne "0 3 0"} {error "native PSG count differs"}
        foreach row [split [string trim [trace psg_part 0 3]] "\n"] {
            set owner [lindex $row 1]
            puts $::output "$row [trace part $owner 2]"
        }
        set ram {}
        for {set addr 0xc100} {$addr <= 0xc103} {incr addr} {lappend ram [debug read memory $addr]}
        puts $::output $ram
    }
    trace clear
    if {![catch {trace psg_finish final}]} {error "stale interval after clear"}
    puts $::output PASS
    close $::output
    exit
}
