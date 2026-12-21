source [file join [file dirname [info script]] psg-interval.tcl]
set throttle off
set renderer none
set output [open $::env(RESULT) w]
proc check {cmd} {
    if {[catch {uplevel #0 $cmd} why options]} {
        puts $::output [dict get $options -errorinfo]
        close $::output
        exit
    }
}
proc sample {} {
    puts $::output "[reg PC] [machine_info time emucap_ticks] [reg A]"
}
proc nextWord {} {
    sample
    debug write emucap_joystick_override 0 0x2d
}
proc finished {} {
    sample
    set bytes {}
    for {set addr 0xc100} {$addr <= 0xc103} {incr addr} {lappend bytes [debug read memory $addr]}
    puts $::output $bytes
    puts $::output PASS
    close $::output
    exit
}
proc start {} {
    lassign $::env(PCS) first second other tone end
    debug remove_bp $::bpid
    if {$::env(MODE) eq "original"} {
        store_machine [machine] $::env(SAVE)
    } else {
        set new [restore_machine $::env(SAVE) -emucap-cart $::env(CART)]
        activate_machine $new
        set ::pause on
        debug break
        lassign [machine_info emucap_z80_trace saved_position] frame ordinal tick epoch
        if {[reg PC] != $first || $ordinal != 0 || $tick != [machine_info time emucap_ticks]} {
            error "first restored Z80 coordinate differs"
        }
    }
    if {$::env(MODE) ni {original restored}} {armPsg; return}
    debug write emucap_joystick_override 0 0x3e
    debug write emucap_joystick_override 1 0x1b
    sample
    debug set_bp $second {} {check nextWord}
    debug set_bp $other {} {check sample}
    debug set_bp $tone {} {check sample}
    debug set_bp $end {} {check finished}
    debug cont
    set ::pause off
}
proc park {} {
    set ::pause on
    debug break
    after realtime 0.01 {check start}
}
set bpid [debug set_bp [lindex $::env(PCS) 0] {} park]
after realtime 30 {puts $::output TIMEOUT; close $::output; exit}
