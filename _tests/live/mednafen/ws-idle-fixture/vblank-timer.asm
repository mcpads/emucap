; Periodically wake a halted V30MZ with the WonderSwan VBlank timer.
bits 16
org 0
times 0x10000 db 0
bank:
    cli
    xor ax, ax
    mov ds, ax
    mov ss, ax
    mov sp, 0x3ff0
    xor bx, bx
    xor dx, dx
    mov [0x0200], bx
    mov [0x0202], dx
    mov [0x0204], al
    mov word [0x0094], service-bank ; Vector base 20h + VBlank Timer IRQ 5.
    mov word [0x0096], 0xf000
    mov al, 0x20
    out 0xb0, al
%ifdef MASK_TIMER
    xor al, al
%endif
    out 0xb2, al
    mov al, 0xff
    out 0xb6, al
    mov al, 4
    out 0xa6, al
    xor al, al
    out 0xa7, al
    mov al, 0x0c
    out 0xa2, al
    sti
    jmp park
times 0x80 - ($ - bank) db 0
park:
    hlt
    inc dx
    mov [0x0202], dx
    jmp park
times 0x100 - ($ - bank) db 0
service:
    in al, 0xb6                 ; Highest priority active interrupt source.
    mov [0x0204], al
    inc bx
    mov [0x0200], bx
    mov al, 0x20
    out 0xb6, al
    iret
times 0x1fff0 - ($ - $$) db 0
    jmp 0xf000:0
    nop
    times 8 db 0
    dw 0                        ; Cartridge checksum filled by the builder.
