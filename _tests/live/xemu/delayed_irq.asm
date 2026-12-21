; A one-shot PIT IRQ wakes the real-mode CPU after multiple NV2A fields.
bits 16
org 0x700
cli
xor ax,ax
mov ds,ax
mov ss,ax
mov sp,0x6800
mov word [0x30*4],irq0
mov word [0x30*4+2],ax
mov al,0x11
out 0x20,al
out 0xa0,al
mov al,0x30
out 0x21,al
mov al,0x38
out 0xa1,al
mov al,4
out 0x21,al
mov al,2
out 0xa1,al
mov al,1
out 0x21,al
out 0xa1,al
mov al,0xff
out 0xa1,al
out 0x21,al
; Mode 0, initial count 65535. Clear the pending PIC edge before waiting.
%ifdef PERIODIC_IRQ
mov al,0x34
%else
mov al,0x30
%endif
out 0x43,al
mov al,0xff
out 0x40,al
out 0x40,al
mov al,0xfe
out 0x21,al
sti
wait_irq: hlt
%ifdef PERIODIC_IRQ
jmp short wait_irq
%else
cli
hlt
%endif
irq0:
inc word [0x5100]
mov al,0x20
out 0x20,al
iret
