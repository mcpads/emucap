; Boot sector for the generated PC-98 HDI. No original game data.
bits 16
org 0
cli
xor ax,ax
mov ds,ax
mov word [6*4], fault
mov [6*4+2],cs
mov ax,0x2000
mov es,ax
mov ax,0x3000
mov ss,ax
mov sp,0xff00
cld
loop16:
    mov esi,0x3000
    mov ebx,0x100
    mov eax,0x1234abcd
    mov dword [es:esi+ebx*4+0x1234],0x78563412
    xor ax,ax
    jne short fault
    mov cx,0xf000
    xor di,di
    rep stosb
    ud2
    cmp byte [es:0xfff0],1
    je protected
    cmp byte [es:0xfff0],2
    je sleep
    jmp loop16
fault:
    push bp
    mov bp,sp
    add word [ss:bp+2],2
    pop bp
    iret
sleep:
    mov ecx,120000
.delay:
    dec ecx
    jnz .delay
    cli
    hlt
    jmp sleep
protected:
    lgdt [cs:gdtptr]
    mov eax,cr0
    or al,1
    mov cr0,eax
    jmp dword 8:loop32
align 8
gdt:
    dq 0
    dw 0xffff,0xfc00
    db 1,0x9a,0xcf,0
    dw 0xffff,0
    db 2,0x92,0xcf,0
gdtptr:
    dw $-gdt-1
    dd 0x1fc00+gdt
bits 32
loop32:
    mov ax,16
    mov ds,ax
    mov es,ax
    mov esi,0x200
    mov ebx,0x100
    mov dword [esi+ebx*4+0x1234],0x87654321
    xor eax,eax
    jne short loop32
    mov ecx,0x10000
    xor edi,edi
    rep stosb
    jmp loop32
