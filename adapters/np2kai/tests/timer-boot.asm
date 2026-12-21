; Generated PC-98 HDI boot block. IRQ0 uses the master PIC's default vector 08h.
bits 16
org 0
cli
xor ax, ax
mov ds, ax
mov ax, 0x3000
mov ss, ax
mov sp, 0xff00
mov word [8*4], handler
mov [8*4+2], cs
xor ax, ax
mov [0x5000], ax
mov [0x5002], ax
mov word [0x5004], 0x98a5
mov al, 0xfe
out 0x02, al         ; unmask only IRQ0
mov al, 0x36
out 0x77, al         ; PIT channel 0, write low/high, square-wave
mov ax, 50000
out 0x71, al
mov al, ah
out 0x71, al
sti
wait_irq:
hlt
inc word [0x5002]
jmp wait_irq
handler:
inc word [0x5000]
mov al, 0x20
out 0x00, al          ; non-specific EOI to master PIC
iret
