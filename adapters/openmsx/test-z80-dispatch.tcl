# Run with a Z80-only C-BIOS machine and EMUCAP_Z80_TEST_RESULT set to a private result path.
set throttle off
set renderer none
set trace_phase 0
proc check_z80_frame {} {
    set ::pause on
    after realtime 0.01 {inspect_z80_frame}
}
proc inspect_z80_frame {} {
    if {[catch {inspect_z80_frame_inner} reason]} {
        set channel [open $::env(EMUCAP_Z80_TEST_RESULT) w]
        puts $channel "failed: $reason"
        close $channel
        exit
    }
}
proc inspect_z80_frame_inner {} {
    set trace {machine_info emucap_z80_trace}
    lassign [{*}$trace position] frame ordinal tick epoch
    switch $::trace_phase {
        0 {
            set ::initial [{*}$trace start $frame 1]
            if {![catch {{*}$trace start $frame 65536}]} {error "accepted concurrent trace"}
        }
        1 {
            if {![catch {{*}$trace finish} reason] || $reason ne "Z80 trace incomplete or record bound exceeded"} {
                error "expected record budget refusal: $reason"
            }
            {*}$trace clear
            set ::initial [{*}$trace start $frame 65536]
        }
        2 {
            lassign $::initial firstFrame start startTick firstEpoch
            set closing [{*}$trace finish]
            lassign $closing endFrame end endTick endEpoch count
            if {$endFrame != $firstFrame+1 || $end != $start+$count || $endTick <= $startTick ||
                $endEpoch != $firstEpoch || $endEpoch != $epoch || $count < 2} {error "invalid fence: $closing"}
            if {![catch {{*}$trace part $count 1}]} {error "accepted out-of-range part"}
            if {![catch {{*}$trace part 0 1025}]} {error "accepted oversized part"}
            for {set offset 0} {$offset < $count} {incr offset $n} {
                set n [expr {min(1024,$count-$offset)}]
                set rows [{*}$trace part $offset $n]
                if {[string length $rows] != 92*$n || ![string is xdigit $rows]} {error "invalid packed size"}
                for {set j 0} {$j < $n} {incr j} {
                    set row [binary decode hex [string range $rows [expr {$j*92}] [expr {$j*92+91}]]]
                    binary scan $row w ordinalInRow
                    if {$ordinalInRow != $start+$offset+$j} {error "ordinal mismatch"}
                }
            }
            {*}$trace clear
            set channel [open $::env(EMUCAP_Z80_TEST_RESULT) w]
            puts $channel "passed $::initial / $closing"
            close $channel
            exit
            return
        }
    }
    incr ::trace_phase
    set ::pause off
}
debug probe set_bp emucap.vdp_frame_boundary {} {check_z80_frame}
