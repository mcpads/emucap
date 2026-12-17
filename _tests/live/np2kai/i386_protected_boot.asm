; PC-98 bootstrap at physical 1fc00h. GDT entries use the bootstrap as their base.
bits 16
org 0
    cli
    push cs
    pop ds
    lgdt [cs:gdtr]
    mov eax, cr0
    or al, 1
    mov cr0, eax
    jmp 8:start32

align 8
gdt:
    dq 0
    dq 0x00409a01fc00ffff       ; base 1fc00h, 64 KiB, D=1
    dq 0x00409201fc00ffff       ; base 1fc00h, 64 KiB, B=1
gdtr:
    dw gdtr - gdt - 1
    dd 0x1fc00 + gdt

bits 32
start32:
    mov ax, 16
    mov ds, ax
    mov ss, ax
    mov esp, 0x700
again:
    mov eax, 0x12345678
    mov ax, 0xabcd
    call increment
    mov ecx, 0x10000
    a16 jcxz short_counter
    hlt
short_counter:
    cmp eax, 0x1234abce
    je equal
    hlt
equal:
    mov ecx, 2
count:
    loop count
    jmp short again
increment:
    inc eax
    ret
