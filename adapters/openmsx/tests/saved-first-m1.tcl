# Executed by saved-first-m1.py in separate native processes.
set throttle off
set renderer none
set channel [open $::env(RESULT) w]
proc report {msg} {puts $::channel $msg; flush $::channel}
proc check {body} {
    if {[catch {uplevel #0 $body} why options]} {
        report "FAILED: [dict get $options -errorinfo]"
        exit
    }
}
proc tracecmd {args} {machine_info emucap_z80_trace {*}$args}
proc bp {} {
    set ::pause on
    debug break
    after realtime 0.01 {check parked}
}
proc parked {} {
    debug remove_bp $::bpid
    if {$::env(MODE) eq "save"} {
        if {![catch {tracecmd saved_position}]} {error "ordinary breakpoint claimed loaded origin"}
        store_machine [machine] $::env(SAVE)
        report "saved [reg PC] [machine_info VDP_frame_count]"
        report PASS
        exit
        return
    }
    set old [machine]
    if {$::env(MODE) in {"wrong-bytes" "wrong-mapper"}} {
        if {![catch {restore_machine $::env(SAVE) -emucap-cart $::env(CART)} cause]} {error "accepted different cartridge"}
        report "rejected $cause"
        if {[machine] ne $old || [reg PC] != 0x4013} {error "changed active machine"}
        report PASS
        exit
        return
    }
    set new [restore_machine $::env(SAVE) -emucap-cart $::env(CART)]
    activate_machine $new
    set ::pause on
    debug break
    if {![catch {tracecmd position}] || ![catch {tracecmd reset_position}]} {error "wrong origin"}
    if {[reg PC] != 0x4013} {error "wrong restore PC"}
    set ::pos [tracecmd saved_position]
    lassign $::pos f n tick epoch
    if {$n != 0 || $f != [machine_info VDP_frame_count] || !$epoch} {error "invalid opening"}
    if {[tracecmd start_saved $f 65536] ne $::pos} {error "opening changed"}
    if {$::env(MODE) eq "divert"} {reg PC 0x4014}
    debug probe set_bp emucap.vdp_frame_boundary {} {set ::pause on; after realtime 0.01 {check sealed}}
    debug cont
    set ::pause off
}
proc sealed {} {
    if {$::env(MODE) eq "divert"} {
        if {![catch {tracecmd finish} cause]} {error "wrong first M1 published"}
        report "rejected $cause"
    } else {
        lassign $::pos f n tick epoch
        set result [tracecmd finish]
        lassign $result end ordinal endTick endEpoch count
        binary scan [binary decode hex [tracecmd part 0 1]] wwsuc row rowTick pc byte
        report "opening=$::pos closing=$result row=$row,$rowTick,$pc,[expr {$byte & 255}]"
        if {$row || $rowTick != $tick || $pc != 0x4013 || ($byte & 255) != 0x3c ||
            $end != $f+1 || $endEpoch != $epoch || $ordinal != $count || $count < 1} {
            error "invalid restored interval"
        }
        if {[tracecmd position] ne [lrange $result 0 3]} {error "stale closing fence"}
    }
    tracecmd clear
    if {![catch {tracecmd saved_position}]} {error "reused restore origin"}
    report PASS
    exit
}
set bpid [debug set_bp 0x4013 {} bp]
after realtime 15 {report TIMEOUT; exit}
