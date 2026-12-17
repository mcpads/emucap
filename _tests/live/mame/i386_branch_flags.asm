; Each 80386 Jcc sees every combination of CF, PF, ZF, SF and OF.
bits 16
    cli
    cld
    push cs
    pop ds
restart:
    call base
base:
    pop si
    add si, flag_table - base
    mov cx, 32
row:
    lodsw
    push ax
    popf
%assign cc 0
%rep 16
    db 0x70 + cc, 1           ; taken skips the following NOP
    nop
%assign cc cc+1
%endrep
    loop row
    jmp restart
flag_table:
%assign flags 0
%rep 32
    dw 2 | (flags & 1) | ((flags & 2) << 1) | ((flags & 4) << 4) | ((flags & 8) << 4) | ((flags & 16) << 7)
%assign flags flags+1
%endrep
