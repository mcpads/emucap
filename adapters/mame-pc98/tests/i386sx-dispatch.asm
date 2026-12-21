; Generated RAM program for the pc9801rs interpreter. No external disk.
bits 16
org 0xc000
cli
xor ax,ax
mov ds,ax
mov ss,ax
mov sp,0xa000
mov ax,0x5000
mov es,ax
mov esi,0x200
mov ebx,4
mov dword [es:esi+ebx*4+0x1010],0x78563412
xor di,di
mov cx,0xffff
mov al,0x31
rep stosb
lgdt [gdtptr]
lidt [idtptr]
mov eax,cr0
or al,1
mov cr0,eax
jmp dword 8:in32
align 8
gdt:
    dq 0,0x00cf9a000000ffff,0x00cf92000000ffff
gdtptr:
    dw $-gdt-1
    dd gdt
idtptr:
    dw 0x7ff
    dd 0x8000
bits 32
in32:
    mov ax,16
    mov ds,ax
    mov ss,ax
    mov es,ax
    mov esp,0xa000
    mov edi,0x11000
    mov eax,3
    mov ecx,256
.populate:
    stosd
    add eax,0x1000
    loop .populate
    mov dword [0x10000],0x11003
    mov dword [0x11000+2*4],0
    mov eax,0x10000
    mov cr3,eax
    mov eax,cr0
    or eax,0x80000000
    mov cr0,eax
    mov word [0x8000+14*8],fault
    mov word [0x8000+14*8+2],8
    mov dword [0x8000+14*8+4],0x00008e00
    mov word [0x1ffe],0x42b8 ; MOV EAX,imm32: delivered opcode+one immediate byte
    jmp 0x1ffe
fault:
    cli
    ; The MAME i386 wakes HLT on a raised external IRQ line even while IF=0.
    ; Mask both PICs to obtain an actual quiet halt interval.
    mov al,0xff
    out 2,al
    out 0xa,al
    hlt
    jmp fault

; A separate path selected after soft reset in the fixture uses the PC-98
; master 8259 and PIT channel 0 to deliver hardware vector 0x30 at 0xc250.
bits 16
times 0x200-($-$$) db 0
cli
xor ax,ax
mov ds,ax
mov ss,ax
mov sp,0xa000
mov word [0x30*4],irq_handler
mov word [0x30*4+2],0
mov al,0x11
out 0,al
mov al,0x30
out 2,al
mov al,0x80
out 2,al
mov al,1
out 2,al
mov al,0xfe
out 2,al
mov al,0x34
out 0x77,al
mov al,0xff
out 0x71,al
out 0x71,al
sti
hlt
cli
hlt
times 0x250-($-$$) db 0
irq_handler:
    inc byte [0x2000]
    cli
    hlt
times 0x280-($-$$) db 0
cli
xor ax,ax
mov es,ax
mov di,smc+1
mov cx,2
mov ax,0xf4ab
cld
smc: rep stosb
nop
hlt
